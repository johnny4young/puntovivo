//! Pharmacy compliance domain: Res. 1403/2007 environmental temperature & humidity
//! logbook/reports, and Res. 1478/2006 FNE controlled-substances authorizations,
//! append-only ledger, and monthly report.

use std::collections::HashMap;

use chrono::{NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::complete_command_in_tx;
use crate::inventory_write::round_quantity;
use crate::locale::{assert_tenant_business_clock_current, resolve_tenant_business_clock};
use crate::pharmacy::{PharmacyCommandMeta, PharmacyError, clamp_pharmacy_page};
use crate::pharmacy_custody::find_effective_pharmacy_authorization;
use crate::{DbError, nanoid_21};

// ============================================================================
// Environmental Logs & Report (Res. 1403/2007 CO)
// ============================================================================

pub struct EnvironmentalThreshold {
    pub min_temp_c: f64,
    pub max_temp_c: f64,
    pub max_humidity_percent: Option<f64>,
}

pub fn res_1403_environmental_defaults(zone: &str) -> EnvironmentalThreshold {
    if zone == "refrigerator" {
        EnvironmentalThreshold {
            min_temp_c: 2.0,
            max_temp_c: 8.0,
            max_humidity_percent: None,
        }
    } else {
        EnvironmentalThreshold {
            min_temp_c: 15.0,
            max_temp_c: 30.0,
            max_humidity_percent: Some(70.0),
        }
    }
}

pub fn evaluate_environmental_range(
    temperature_c: f64,
    humidity_percent: Option<f64>,
    threshold: &EnvironmentalThreshold,
) -> (bool, Vec<&'static str>) {
    let mut reasons = Vec::new();
    if temperature_c < threshold.min_temp_c {
        reasons.push("temp_low");
    }
    if temperature_c > threshold.max_temp_c {
        reasons.push("temp_high");
    }
    if let (Some(h), Some(max_h)) = (humidity_percent, threshold.max_humidity_percent)
        && h > max_h
    {
        reasons.push("humidity_high");
    }
    (!reasons.is_empty(), reasons)
}

#[derive(Debug, Clone)]
pub struct RecordEnvironmentalLogInput {
    pub site_id: Option<String>,
    pub period: String,
    pub zone: String,
    pub temperature_c: f64,
    pub humidity_percent: Option<f64>,
    pub corrective_action: Option<String>,
    pub instrument_code: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordEnvironmentalLogResult {
    pub id: String,
    pub site_id: String,
    pub business_date: String,
    pub period: String,
    pub zone: String,
    pub temperature_c: f64,
    pub humidity_percent: Option<f64>,
    pub min_temp_c: f64,
    pub max_temp_c: f64,
    pub max_humidity_percent: Option<f64>,
    pub is_out_of_range: bool,
    pub deviation_reasons: Vec<&'static str>,
    pub recorded_at: String,
}

pub fn record_pharmacy_environmental_log(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &RecordEnvironmentalLogInput,
) -> Result<RecordEnvironmentalLogResult, PharmacyError> {
    let site_id = input
        .site_id
        .as_deref()
        .or(meta.site_id)
        .ok_or_else(|| PharmacyError::BadRequest {
            error_code: "CASH_SESSION_SITE_REQUIRED",
            message: "Select an active site before recording environmental readings".to_string(),
            details: None,
        })?
        .to_string();

    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let business_date = clock.business_date.clone();
    let threshold = res_1403_environmental_defaults(&input.zone);
    let humidity_percent = input.humidity_percent;

    if input.zone == "ambient" && humidity_percent.is_none() {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_ENVIRONMENTAL_INVALID",
            message: "Relative humidity is required for ambient storage readings (Res. 1403/2007)"
                .to_string(),
            details: None,
        });
    }

    let (is_out_of_range, reasons) =
        evaluate_environmental_range(input.temperature_c, humidity_percent, &threshold);
    let corrective_action = input
        .corrective_action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if is_out_of_range && corrective_action.is_none() {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_ENVIRONMENTAL_CORRECTIVE_ACTION_REQUIRED",
            message: "An out-of-range reading requires a corrective action".to_string(),
            details: Some(json!({ "reasons": reasons })),
        });
    }
    let instrument_code = input
        .instrument_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let notes = input
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    let site_exists: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![site_id, meta.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if site_exists.is_none() {
        return Err(PharmacyError::NotFound {
            error_code: "AUTHORITY_SITE_NOT_FOUND",
            message: "Active site not found for this tenant".to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO pharmacy_environmental_logs (
            id, tenant_id, site_id, business_date, period, zone, temperature_c,
            humidity_percent, min_temp_c, max_temp_c, max_humidity_percent,
            is_out_of_range, corrective_action, instrument_code, notes,
            recorded_by, recorded_at, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17
         )",
        params![
            id,
            meta.tenant_id,
            site_id,
            business_date,
            input.period,
            input.zone,
            input.temperature_c,
            humidity_percent,
            threshold.min_temp_c,
            threshold.max_temp_c,
            threshold.max_humidity_percent,
            i64::from(is_out_of_range),
            corrective_action,
            instrument_code,
            notes,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    let after_val = json!({
        "siteId": site_id,
        "businessDate": business_date,
        "period": input.period,
        "zone": input.zone,
        "temperatureC": input.temperature_c,
        "humidityPercent": humidity_percent,
        "isOutOfRange": is_out_of_range,
        "deviationReasons": reasons,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.environmental_log.record",
            resource_type: "pharmacy_environmental_log",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = RecordEnvironmentalLogResult {
        id,
        site_id,
        business_date,
        period: input.period.clone(),
        zone: input.zone.clone(),
        temperature_c: input.temperature_c,
        humidity_percent,
        min_temp_c: threshold.min_temp_c,
        max_temp_c: threshold.max_temp_c,
        max_humidity_percent: threshold.max_humidity_percent,
        is_out_of_range,
        deviation_reasons: reasons,
        recorded_at: clock.now_iso,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup(),
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentalLogItemView {
    pub id: String,
    pub site_id: String,
    pub business_date: String,
    pub period: String,
    pub zone: String,
    pub temperature_c: f64,
    pub humidity_percent: Option<f64>,
    pub min_temp_c: f64,
    pub max_temp_c: f64,
    pub max_humidity_percent: Option<f64>,
    pub is_out_of_range: bool,
    pub corrective_action: Option<String>,
    pub instrument_code: Option<String>,
    pub notes: Option<String>,
    pub recorded_by_name: String,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentalLogsListView {
    pub items: Vec<EnvironmentalLogItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

#[allow(clippy::too_many_arguments)]
pub fn list_pharmacy_environmental_logs(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    from_date: Option<&str>,
    to_date: Option<&str>,
    zone: Option<&str>,
    only_deviations: bool,
    requested_page: i64,
    per_page: i64,
) -> Result<EnvironmentalLogsListView, PharmacyError> {
    let only_dev_flag: Option<i64> = if only_deviations { Some(1) } else { None };
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_environmental_logs
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND (?3 IS NULL OR business_date >= ?3)
           AND (?4 IS NULL OR business_date <= ?4)
           AND (?5 IS NULL OR zone = ?5)
           AND (?6 IS NULL OR is_out_of_range = 1)",
        params![tenant_id, site_id, from_date, to_date, zone, only_dev_flag],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT l.id, l.site_id, l.business_date, l.period, l.zone, l.temperature_c,
                l.humidity_percent, l.min_temp_c, l.max_temp_c, l.max_humidity_percent,
                l.is_out_of_range, l.corrective_action, l.instrument_code, l.notes,
                u.name, l.recorded_at
         FROM pharmacy_environmental_logs l
         INNER JOIN users u ON u.id = l.recorded_by AND u.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.site_id = ?2
           AND (?3 IS NULL OR l.business_date >= ?3)
           AND (?4 IS NULL OR l.business_date <= ?4)
           AND (?5 IS NULL OR l.zone = ?5)
           AND (?6 IS NULL OR l.is_out_of_range = 1)
         ORDER BY l.business_date DESC, l.recorded_at DESC
         LIMIT ?7 OFFSET ?8",
    )?;
    let items = stmt
        .query_map(
            params![
                tenant_id,
                site_id,
                from_date,
                to_date,
                zone,
                only_dev_flag,
                per_page,
                offset,
            ],
            |r| {
                Ok(EnvironmentalLogItemView {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    business_date: r.get(2)?,
                    period: r.get(3)?,
                    zone: r.get(4)?,
                    temperature_c: r.get(5)?,
                    humidity_percent: r.get(6)?,
                    min_temp_c: r.get(7)?,
                    max_temp_c: r.get(8)?,
                    max_humidity_percent: r.get(9)?,
                    is_out_of_range: r.get::<_, i64>(10)? != 0,
                    corrective_action: r.get(11)?,
                    instrument_code: r.get(12)?,
                    notes: r.get(13)?,
                    recorded_by_name: r.get(14)?,
                    recorded_at: r.get(15)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(EnvironmentalLogsListView {
        items,
        total,
        page,
        per_page,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentalReportReadingView {
    pub id: String,
    pub business_date: String,
    pub period: String,
    pub zone: String,
    pub temperature_c: f64,
    pub humidity_percent: Option<f64>,
    pub min_temp_c: f64,
    pub max_temp_c: f64,
    pub max_humidity_percent: Option<f64>,
    pub is_out_of_range: bool,
    pub corrective_action: Option<String>,
    pub instrument_code: Option<String>,
    pub notes: Option<String>,
    pub recorded_by_name: String,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentalZoneSummaryView {
    pub count: usize,
    pub deviations: usize,
    pub min_temp_c: Option<f64>,
    pub max_temp_c: Option<f64>,
    pub max_humidity_percent: Option<f64>,
    pub morning_count: usize,
    pub afternoon_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentalReportView {
    pub standard: &'static str,
    pub from_date: String,
    pub to_date: String,
    pub site_name: String,
    pub company_name: Option<String>,
    pub company_tax_id: Option<String>,
    pub total_readings: usize,
    pub deviation_count: usize,
    pub ambient: EnvironmentalZoneSummaryView,
    pub refrigerator: EnvironmentalZoneSummaryView,
    pub readings: Vec<EnvironmentalReportReadingView>,
}

fn summarize_zone(
    readings: &[EnvironmentalReportReadingView],
    zone: &str,
) -> EnvironmentalZoneSummaryView {
    let zone_rows: Vec<&EnvironmentalReportReadingView> =
        readings.iter().filter(|r| r.zone == zone).collect();
    let min_temp_c = zone_rows.iter().map(|r| r.temperature_c).reduce(f64::min);
    let max_temp_c = zone_rows.iter().map(|r| r.temperature_c).reduce(f64::max);
    let max_humidity_percent = zone_rows
        .iter()
        .filter_map(|r| r.humidity_percent)
        .reduce(f64::max);
    EnvironmentalZoneSummaryView {
        count: zone_rows.len(),
        deviations: zone_rows.iter().filter(|r| r.is_out_of_range).count(),
        min_temp_c,
        max_temp_c,
        max_humidity_percent,
        morning_count: zone_rows.iter().filter(|r| r.period == "morning").count(),
        afternoon_count: zone_rows.iter().filter(|r| r.period == "afternoon").count(),
    }
}

pub fn get_pharmacy_environmental_report(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    from_date: &str,
    to_date: &str,
    zone: Option<&str>,
) -> Result<EnvironmentalReportView, PharmacyError> {
    let site: Option<(String, String)> = conn
        .query_row(
            "SELECT name, company_id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (site_name, company_name, company_tax_id) = if let Some((sname, company_id)) = site {
        let comp: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT name, tax_id FROM companies WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![company_id, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match comp {
            Some((cname, tax_id)) => (sname, Some(cname), tax_id),
            None => (sname, None, None),
        }
    } else {
        (site_id.to_string(), None, None)
    };

    let mut stmt = conn.prepare_cached(
        "SELECT l.id, l.business_date, l.period, l.zone, l.temperature_c, l.humidity_percent,
                l.min_temp_c, l.max_temp_c, l.max_humidity_percent, l.is_out_of_range,
                l.corrective_action, l.instrument_code, l.notes, u.name, l.recorded_at
         FROM pharmacy_environmental_logs l
         INNER JOIN users u ON u.id = l.recorded_by AND u.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.site_id = ?2
           AND l.business_date >= ?3
           AND l.business_date <= ?4
           AND (?5 IS NULL OR l.zone = ?5)
         ORDER BY l.business_date ASC, l.recorded_at ASC",
    )?;
    let readings: Vec<EnvironmentalReportReadingView> = stmt
        .query_map(params![tenant_id, site_id, from_date, to_date, zone], |r| {
            Ok(EnvironmentalReportReadingView {
                id: r.get(0)?,
                business_date: r.get(1)?,
                period: r.get(2)?,
                zone: r.get(3)?,
                temperature_c: r.get(4)?,
                humidity_percent: r.get(5)?,
                min_temp_c: r.get(6)?,
                max_temp_c: r.get(7)?,
                max_humidity_percent: r.get(8)?,
                is_out_of_range: r.get::<_, i64>(9)? != 0,
                corrective_action: r.get(10)?,
                instrument_code: r.get(11)?,
                notes: r.get(12)?,
                recorded_by_name: r.get(13)?,
                recorded_at: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_readings = readings.len();
    let deviation_count = readings.iter().filter(|r| r.is_out_of_range).count();
    let ambient = summarize_zone(&readings, "ambient");
    let refrigerator = summarize_zone(&readings, "refrigerator");

    Ok(EnvironmentalReportView {
        standard: "Resolución 1403 de 2007 (Colombia)",
        from_date: from_date.to_string(),
        to_date: to_date.to_string(),
        site_name,
        company_name,
        company_tax_id,
        total_readings,
        deviation_count,
        ambient,
        refrigerator,
        readings,
    })
}

// ============================================================================
// FNE Controlled Medicines (Res. 1478/2006 CO)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveFneAuthorizationView {
    pub id: String,
    pub resolution_number: String,
    pub issuing_authority: String,
    pub site_id: Option<String>,
    pub responsible_user_id: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
}

pub fn find_effective_fne_authorization(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    country_code: &str,
    business_date: &str,
) -> Result<Option<ActiveFneAuthorizationView>, PharmacyError> {
    let mut stmt = conn.prepare_cached(
        "SELECT f.id, f.resolution_number, f.issuing_authority, f.site_id,
                f.responsible_user_id, f.valid_from, f.valid_until
         FROM pharmacy_fne_authorizations f
         INNER JOIN users u
           ON u.id = f.responsible_user_id AND u.tenant_id = ?1 AND u.is_active = 1
         WHERE f.tenant_id = ?1
           AND f.country_code = ?2
           AND f.status = 'active'
           AND f.valid_from <= ?3
           AND (f.valid_until IS NULL OR f.valid_until >= ?3)
           AND (
             (?4 IS NOT NULL AND (f.site_id IS NULL OR f.site_id = ?4))
             OR (?4 IS NULL AND f.site_id IS NULL)
           )
         ORDER BY
           CASE WHEN f.site_id IS NULL THEN 0 ELSE 1 END DESC,
           f.valid_from DESC,
           f.created_at DESC,
           f.id DESC",
    )?;
    let candidates: Vec<ActiveFneAuthorizationView> = stmt
        .query_map(
            params![tenant_id, country_code, business_date, site_id],
            |r| {
                Ok(ActiveFneAuthorizationView {
                    id: r.get(0)?,
                    resolution_number: r.get(1)?,
                    issuing_authority: r.get(2)?,
                    site_id: r.get(3)?,
                    responsible_user_id: r.get(4)?,
                    valid_from: r.get(5)?,
                    valid_until: r.get(6)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    for row in candidates {
        let effective_site = site_id.or(row.site_id.as_deref());
        let prof_auth = find_effective_pharmacy_authorization(
            conn,
            tenant_id,
            &row.responsible_user_id,
            effective_site,
            country_code,
            business_date,
        )?;
        if prof_auth.is_some() {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone)]
pub struct CreateFneAuthorizationInput {
    pub site_id: Option<String>,
    pub country_code: String,
    pub resolution_number: String,
    pub issuing_authority: String,
    pub responsible_user_id: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFneAuthorizationResult {
    pub id: String,
    pub resolution_number: String,
    pub status: &'static str,
}

pub fn create_pharmacy_fne_authorization(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &CreateFneAuthorizationInput,
) -> Result<CreateFneAuthorizationResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    if input.country_code != clock.country_code {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_AUTHORIZATION_SUBJECT_INVALID",
            message: "FNE authorization country must match the tenant operating country"
                .to_string(),
            details: None,
        });
    }

    if let Some(ref sid) = input.site_id {
        let site: Option<String> = tx
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
                params![sid, meta.tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if site.is_none() {
            return Err(PharmacyError::NotFound {
                error_code: "AUTHORITY_SITE_NOT_FOUND",
                message: "Site not found for this tenant".to_string(),
                details: None,
            });
        }
    }

    let responsible: Option<String> = tx
        .query_row(
            "SELECT id FROM users WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![input.responsible_user_id, meta.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if responsible.is_none() {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_AUTHORIZATION_SUBJECT_INVALID",
            message: "Responsible pharmacist must be an active user of this tenant".to_string(),
            details: None,
        });
    }

    let effective_from_check = if input.valid_from.as_str() > clock.business_date.as_str() {
        input.valid_from.as_str()
    } else {
        clock.business_date.as_str()
    };
    let has_prof_auth = find_effective_pharmacy_authorization(
        &tx,
        meta.tenant_id,
        &input.responsible_user_id,
        input.site_id.as_deref(),
        &clock.country_code,
        effective_from_check,
    )?;
    if has_prof_auth.is_none() {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_AUTHORIZATION_NOT_EFFECTIVE",
            message: "Responsible pharmacist must hold an effective, authentic professional authorization for this site before enabling FNE".to_string(),
            details: None,
        });
    }

    let duplicate: Option<String> = tx
        .query_row(
            "SELECT id FROM pharmacy_fne_authorizations
             WHERE tenant_id = ?1 AND resolution_number = ?2 AND status = 'active'
             LIMIT 1",
            params![meta.tenant_id, input.resolution_number],
            |r| r.get(0),
        )
        .optional()?;
    if duplicate.is_some() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_FNE_AUTHORIZATION_DUPLICATE",
            message: "An active FNE authorization with this resolution number already exists"
                .to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO pharmacy_fne_authorizations (
            id, tenant_id, site_id, country_code, resolution_number, issuing_authority,
            responsible_user_id, valid_from, valid_until, status, created_by,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', ?10, ?11, ?11)",
        params![
            id,
            meta.tenant_id,
            input.site_id,
            input.country_code,
            input.resolution_number,
            input.issuing_authority,
            input.responsible_user_id,
            input.valid_from,
            input.valid_until,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    let after_val = json!({
        "resolutionNumber": input.resolution_number,
        "countryCode": input.country_code,
        "siteId": input.site_id,
        "responsibleUserId": input.responsible_user_id,
        "validFrom": input.valid_from,
        "validUntil": input.valid_until,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.fne_authorization.create",
            resource_type: "pharmacy_fne_authorization",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = CreateFneAuthorizationResult {
        id,
        resolution_number: input.resolution_number.clone(),
        status: "active",
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup(),
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeFneAuthorizationResult {
    pub id: String,
    pub status: &'static str,
}

pub fn revoke_pharmacy_fne_authorization(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
    reason: &str,
) -> Result<RevokeFneAuthorizationResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, status, resolution_number
             FROM pharmacy_fne_authorizations
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, meta.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((existing_id, status, resolution_number)) = existing else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_FNE_AUTHORIZATION_NOT_FOUND",
            message: "FNE authorization not found".to_string(),
            details: None,
        });
    };
    if status != "active" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_AUTHORIZATION_STATE_INVALID",
            message: "FNE authorization is already revoked".to_string(),
            details: None,
        });
    }

    tx.execute(
        "UPDATE pharmacy_fne_authorizations
         SET status = 'revoked', revoked_by = ?1, revoked_at = ?2, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'active'",
        params![meta.actor_id, clock.now_iso, existing_id, meta.tenant_id],
    )?;

    let before_val = json!({
        "status": "active",
        "resolutionNumber": resolution_number,
    });
    let after_val = json!({
        "status": "revoked",
        "reason": reason,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.fne_authorization.revoke",
            resource_type: "pharmacy_fne_authorization",
            resource_id: &existing_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = RevokeFneAuthorizationResult {
        id: existing_id,
        status: "revoked",
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup(),
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FneAuthorizationItemView {
    pub id: String,
    pub site_id: Option<String>,
    pub site_name: Option<String>,
    pub country_code: String,
    pub resolution_number: String,
    pub issuing_authority: String,
    pub responsible_user_id: String,
    pub responsible_user_name: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
    pub status: String,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FneAuthorizationsListView {
    pub items: Vec<FneAuthorizationItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub fn list_pharmacy_fne_authorizations(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    active_only: bool,
    requested_page: i64,
    per_page: i64,
) -> Result<FneAuthorizationsListView, PharmacyError> {
    let active_flag: Option<i64> = if active_only { Some(1) } else { None };
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_fne_authorizations
         WHERE tenant_id = ?1
           AND (?2 IS NULL OR status = 'active')
           AND (?3 IS NULL OR site_id IS NULL OR site_id = ?3)",
        params![tenant_id, active_flag, site_id],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT f.id, f.site_id, s.name, f.country_code, f.resolution_number,
                f.issuing_authority, f.responsible_user_id, u.name, f.valid_from,
                f.valid_until, f.status, f.revoked_at, f.created_at
         FROM pharmacy_fne_authorizations f
         INNER JOIN users u ON u.id = f.responsible_user_id AND u.tenant_id = ?1
         LEFT JOIN sites s ON s.id = f.site_id AND s.tenant_id = ?1
         WHERE f.tenant_id = ?1
           AND (?2 IS NULL OR f.status = 'active')
           AND (?3 IS NULL OR f.site_id IS NULL OR f.site_id = ?3)
         ORDER BY f.created_at DESC
         LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(
            params![tenant_id, active_flag, site_id, per_page, offset],
            |r| {
                Ok(FneAuthorizationItemView {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    country_code: r.get(3)?,
                    resolution_number: r.get(4)?,
                    issuing_authority: r.get(5)?,
                    responsible_user_id: r.get(6)?,
                    responsible_user_name: r.get(7)?,
                    valid_from: r.get(8)?,
                    valid_until: r.get(9)?,
                    status: r.get(10)?,
                    revoked_at: r.get(11)?,
                    created_at: r.get(12)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(FneAuthorizationsListView {
        items,
        total,
        page,
        per_page,
    })
}

// ============================================================================
// FNE Ledger Appender (shared with custody/fractionation)
// ============================================================================

pub struct FneLedgerScope<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub product_id: &'a str,
    pub business_date: &'a str,
    pub actor_id: &'a str,
    pub occurred_at: &'a str,
}

pub struct FneLedgerMovement<'a> {
    pub lot_id: Option<&'a str>,
    pub lot_number: Option<&'a str>,
    pub movement_type: &'a str,
    pub quantity_delta: f64,
    pub fne_authorization_id: Option<&'a str>,
    pub sale_id: Option<&'a str>,
    pub evidence_id: Option<&'a str>,
    pub retained_formula_digest: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub fn append_fne_ledger_entries_in_tx(
    tx: &Transaction<'_>,
    scope: &FneLedgerScope<'_>,
    movements: &[FneLedgerMovement<'_>],
) -> Result<Vec<String>, DbError> {
    if movements.is_empty() {
        return Ok(Vec::new());
    }
    let deltas: Vec<f64> = movements
        .iter()
        .map(|m| round_quantity(m.quantity_delta, 12))
        .collect();
    let lot_stock: f64 = tx.query_row(
        "SELECT COALESCE(SUM(on_hand), 0)
         FROM inventory_lots
         WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3",
        params![scope.tenant_id, scope.site_id, scope.product_id],
        |r| r.get(0),
    )?;
    let batch_delta = deltas
        .iter()
        .fold(0.0, |sum, &d| round_quantity(sum + d, 12));
    let balance_before = round_quantity(lot_stock - batch_delta, 12);

    let prev_balance: Option<f64> = tx
        .query_row(
            "SELECT balance_after
             FROM pharmacy_fne_ledger
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
             ORDER BY rowid DESC
             LIMIT 1",
            params![scope.tenant_id, scope.site_id, scope.product_id],
            |r| r.get(0),
        )
        .optional()?;

    let insert_row = |m: &FneLedgerMovement<'_>, delta: f64, bal: f64| -> Result<String, DbError> {
        let id = nanoid_21();
        tx.execute(
            "INSERT INTO pharmacy_fne_ledger (
                id, tenant_id, site_id, product_id, lot_id, lot_number, business_date,
                movement_type, quantity_delta, balance_after, fne_authorization_id,
                sale_id, evidence_id, retained_formula_digest, actor_id, notes,
                occurred_at, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17
             )",
            params![
                id,
                scope.tenant_id,
                scope.site_id,
                scope.product_id,
                m.lot_id,
                m.lot_number,
                scope.business_date,
                m.movement_type,
                delta,
                bal,
                m.fne_authorization_id,
                m.sale_id,
                m.evidence_id,
                m.retained_formula_digest,
                scope.actor_id,
                m.notes,
                scope.occurred_at,
            ],
        )?;
        Ok(id)
    };

    let ledger_before = prev_balance.unwrap_or(0.0);
    let gap = round_quantity(balance_before - ledger_before, 12);
    if gap != 0.0 {
        let gap_type = if prev_balance.is_none() && gap > 0.0 {
            "opening_balance"
        } else {
            "reconciliation"
        };
        insert_row(
            &FneLedgerMovement {
                lot_id: None,
                lot_number: None,
                movement_type: gap_type,
                quantity_delta: gap,
                fne_authorization_id: movements[0].fne_authorization_id,
                sale_id: None,
                evidence_id: None,
                retained_formula_digest: None,
                notes: None,
            },
            gap,
            balance_before,
        )?;
    }

    let mut balance = balance_before;
    let mut ids = Vec::with_capacity(movements.len());
    for (m, &delta) in movements.iter().zip(deltas.iter()) {
        balance = round_quantity(balance + delta, 12);
        ids.push(insert_row(m, delta, balance)?);
    }
    Ok(ids)
}

pub fn append_fne_ledger_entry_in_tx(
    tx: &Transaction<'_>,
    scope: &FneLedgerScope<'_>,
    movement: &FneLedgerMovement<'_>,
) -> Result<String, DbError> {
    let ids = append_fne_ledger_entries_in_tx(tx, scope, std::slice::from_ref(movement))?;
    Ok(ids.into_iter().next().unwrap_or_default())
}

// ============================================================================
// FNE Monthly Report
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FneReportSummaryItemView {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub active_ingredient: Option<String>,
    pub concentration: Option<String>,
    pub dosage_form: Option<String>,
    pub sanitary_registration: Option<String>,
    pub cum_code: Option<String>,
    pub opening_balance: f64,
    pub receipts: f64,
    pub supplier_returns: f64,
    pub dispensations: f64,
    pub returns: f64,
    pub destructions: f64,
    pub fractionations_net: f64,
    pub transfers_net: f64,
    pub adjustments_net: f64,
    pub closing_balance: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FneReportEntryView {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub lot_number: Option<String>,
    pub business_date: String,
    pub movement_type: String,
    pub quantity_delta: f64,
    pub balance_after: f64,
    pub actor_name: String,
    pub notes: Option<String>,
    pub occurred_at: String,
    pub has_retained_formula: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FneMonthlyReportView {
    pub month: String,
    pub from_date: String,
    pub to_date: String,
    pub site_name: String,
    pub active_authorization: Option<ActiveFneAuthorizationView>,
    pub summary: Vec<FneReportSummaryItemView>,
    pub entries: Vec<FneReportEntryView>,
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid date");
    first_next
        .pred_opt()
        .expect("valid pred")
        .format("%d")
        .to_string()
        .parse()
        .unwrap_or(28)
}

pub fn get_pharmacy_fne_monthly_report(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    month: &str,
) -> Result<FneMonthlyReportView, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let mut parts = month.split('-');
    let year: i32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(2026);
    let month_num: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let last_day = days_in_month(year, month_num);
    let from_date = format!("{month}-01");
    let to_date = format!("{month}-{last_day:02}");

    let site_name: String = conn
        .query_row(
            "SELECT name FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| site_id.to_string());

    let active_authorization = find_effective_fne_authorization(
        conn,
        tenant_id,
        Some(site_id),
        &clock.country_code,
        &clock.business_date,
    )?;

    struct ControlledMed {
        product_id: String,
        name: String,
        sku: String,
        active_ingredient: Option<String>,
        concentration: Option<String>,
        dosage_form: Option<String>,
        sanitary_registration: Option<String>,
        cum_code: Option<String>,
    }
    let mut prod_stmt = conn.prepare_cached(
        "SELECT p.id, p.name, p.sku, pp.active_ingredient, pp.concentration,
                pp.dosage_form, pp.sanitary_registration, pp.cum_code
         FROM products p
         INNER JOIN pharmacy_product_profiles pp
           ON pp.product_id = p.id
          AND pp.tenant_id = ?1
          AND pp.classification = 'controlled'
         WHERE p.tenant_id = ?1
         ORDER BY p.name ASC",
    )?;
    let controlled_products: Vec<ControlledMed> = prod_stmt
        .query_map(params![tenant_id], |r| {
            Ok(ControlledMed {
                product_id: r.get(0)?,
                name: r.get(1)?,
                sku: r.get(2)?,
                active_ingredient: r.get(3)?,
                concentration: r.get(4)?,
                dosage_form: r.get(5)?,
                sanitary_registration: r.get(6)?,
                cum_code: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut entries_stmt = conn.prepare_cached(
        "SELECT l.id, l.product_id, p.name, p.sku, l.lot_number, l.business_date,
                l.movement_type, l.quantity_delta, l.balance_after,
                l.retained_formula_digest, u.name, l.notes, l.occurred_at
         FROM pharmacy_fne_ledger l
         INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
         INNER JOIN users u ON u.id = l.actor_id AND u.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.site_id = ?2
           AND l.business_date >= ?3
           AND l.business_date <= ?4
         ORDER BY l.business_date ASC, l.occurred_at ASC, l.rowid ASC",
    )?;
    let entries: Vec<FneReportEntryView> = entries_stmt
        .query_map(params![tenant_id, site_id, from_date, to_date], |r| {
            let retained: Option<String> = r.get(9)?;
            Ok(FneReportEntryView {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                product_sku: r.get(3)?,
                lot_number: r.get(4)?,
                business_date: r.get(5)?,
                movement_type: r.get(6)?,
                quantity_delta: r.get(7)?,
                balance_after: r.get(8)?,
                actor_name: r.get(10)?,
                notes: r.get(11)?,
                occurred_at: r.get(12)?,
                has_retained_formula: retained.is_some_and(|s| !s.is_empty()),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut prior_stmt = conn.prepare_cached(
        "SELECT product_id, COALESCE(SUM(quantity_delta), 0)
         FROM pharmacy_fne_ledger
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND business_date < ?3
         GROUP BY product_id",
    )?;
    let prior_rows: Vec<(String, f64)> = prior_stmt
        .query_map(params![tenant_id, site_id, from_date], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let prior_by_product: HashMap<String, f64> = prior_rows.into_iter().collect();

    let add = |total: f64, delta: f64| round_quantity(total + delta, 12);
    let mut summary = Vec::with_capacity(controlled_products.len());
    for med in controlled_products {
        let mut receipts = 0.0;
        let mut supplier_returns = 0.0;
        let mut dispensations = 0.0;
        let mut returns = 0.0;
        let mut destructions = 0.0;
        let mut fractionations_net = 0.0;
        let mut transfers_net = 0.0;
        let mut adjustments_net = 0.0;
        let mut opening_in_month = 0.0;

        for row in entries.iter().filter(|e| e.product_id == med.product_id) {
            let delta = row.quantity_delta;
            match row.movement_type.as_str() {
                "receipt" => receipts = add(receipts, delta),
                "supplier_return" => supplier_returns = add(supplier_returns, -delta),
                "dispensation" => dispensations = add(dispensations, -delta),
                "return" => returns = add(returns, delta),
                "destruction" => destructions = add(destructions, -delta),
                "fractionation_in" | "fractionation_out" => {
                    fractionations_net = add(fractionations_net, delta);
                }
                "transfer_in" | "transfer_out" => {
                    transfers_net = add(transfers_net, delta);
                }
                "opening_balance" => opening_in_month = add(opening_in_month, delta),
                "count_adjustment" | "reconciliation" => {
                    adjustments_net = add(adjustments_net, delta);
                }
                _ => {}
            }
        }
        let opening_balance = round_quantity(
            prior_by_product
                .get(&med.product_id)
                .copied()
                .unwrap_or(0.0)
                + opening_in_month,
            12,
        );
        let closing_balance = round_quantity(
            opening_balance + receipts - supplier_returns - dispensations + returns - destructions
                + fractionations_net
                + transfers_net
                + adjustments_net,
            12,
        );
        summary.push(FneReportSummaryItemView {
            product_id: med.product_id,
            name: med.name,
            sku: med.sku,
            active_ingredient: med.active_ingredient,
            concentration: med.concentration,
            dosage_form: med.dosage_form,
            sanitary_registration: med.sanitary_registration,
            cum_code: med.cum_code,
            opening_balance,
            receipts,
            supplier_returns,
            dispensations,
            returns,
            destructions,
            fractionations_net,
            transfers_net,
            adjustments_net,
            closing_balance,
        });
    }

    Ok(FneMonthlyReportView {
        month: month.to_string(),
        from_date,
        to_date,
        site_name,
        active_authorization,
        summary,
        entries,
    })
}
