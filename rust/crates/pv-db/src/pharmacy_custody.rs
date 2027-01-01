//! Pharmacy custody domain: professional authorizations, sealed prescription
//! evidence, recalls & affected sales, lot transitions/destruction, and
//! regulated lot fractionation.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::complete_command_in_tx;
use crate::inventory_lots::{
    ExactLotAllocation, ReceiveInventoryLotParams, consume_exact_inventory_lots_in_tx,
    is_lot_expired_at, receive_inventory_lot_in_tx,
};
use crate::inventory_write::{
    apply_inventory_balance_delta_full_in_tx, get_product_stock_total_in_tx, round_quantity,
    to_cents_i128,
};
use crate::locale::{assert_tenant_business_clock_current, resolve_tenant_business_clock};
use crate::money::round_money;
use crate::pharmacy::{
    InventoryLotEventSnapshot, PharmacyCommandMeta, PharmacyError, PharmacySecretContext,
    PharmacySecretPurpose, PolicyProfileCheck, QUANTITY_EPSILON, StoredPrescriptionEvidence,
    StoredProfessionalCredential, assert_pharmacy_product_policy, clamp_pharmacy_page,
    digest_pharmacy_reference_v1, digest_pharmacy_reference_v2, is_calendar_date_expired,
    normalize_sanitary_registration, pharmacy_equivalence_key, read_lot_events_page_newest_first,
    require_authentic_prescription_evidence, require_authentic_professional_credential,
    require_pharmacy_evidence_keys, resolve_doses_per_pack, resolve_pharmacy_policy,
    seal_pharmacy_evidence_v2, write_inventory_lot_event_in_tx,
};
use crate::pharmacy_compliance::{
    FneLedgerMovement, FneLedgerScope, append_fne_ledger_entry_in_tx,
    find_effective_fne_authorization,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, row_payload_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const RECALL_LINEAGE_BATCH_SIZE: usize = 250;

// ============================================================================
// Professional Authorizations
// ============================================================================

#[derive(Debug, Clone)]
pub struct EffectivePharmacyAuthorization {
    pub id: String,
    pub user_id: String,
    pub site_id: Option<String>,
    pub country_code: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PharmacyAuthorizationSnapshot {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub user_is_active: Option<bool>,
    pub site_id: Option<String>,
    pub country_code: String,
    pub credential_type: String,
    pub credential_digest: String,
    pub sealed_credential: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct PharmacyApprovalCapability {
    pub authorization: Option<EffectivePharmacyAuthorization>,
    pub error_code: Option<&'static str>,
}

pub fn inspect_pharmacy_authorization_snapshot(
    conn: &Connection,
    authorization: Option<&PharmacyAuthorizationSnapshot>,
    tenant_id: &str,
    site_id: Option<&str>,
    country_code: &str,
    business_date: &str,
) -> Result<Option<&'static str>, PharmacyError> {
    let Some(auth) = authorization else {
        return Ok(Some("PHARMACY_AUTHORIZATION_NOT_EFFECTIVE"));
    };
    if auth.tenant_id != tenant_id
        || auth.country_code != country_code
        || auth.status != "active"
        || !auth.user_is_active.unwrap_or(false)
        || auth.valid_from.as_str() > business_date
        || auth
            .valid_until
            .as_deref()
            .is_some_and(|vu| vu < business_date)
        || auth
            .site_id
            .as_deref()
            .is_some_and(|sid| Some(sid) != site_id)
    {
        return Ok(Some("PHARMACY_AUTHORIZATION_NOT_EFFECTIVE"));
    }

    match require_authentic_professional_credential(
        conn,
        &StoredProfessionalCredential {
            id: &auth.id,
            tenant_id: &auth.tenant_id,
            country_code: &auth.country_code,
            credential_type: &auth.credential_type,
            credential_digest: &auth.credential_digest,
            sealed_credential: &auth.sealed_credential,
        },
    ) {
        Ok(_) => Ok(None),
        Err(PharmacyError::PreconditionFailed {
            error_code:
                code @ ("PHARMACY_AUTHORIZATION_INVALID" | "PHARMACY_EVIDENCE_KEY_UNAVAILABLE"),
            ..
        }) => Ok(Some(code)),
        Err(other) => Err(other),
    }
}

pub fn find_effective_pharmacy_authorization(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    site_id: Option<&str>,
    country_code: &str,
    business_date: &str,
) -> Result<Option<EffectivePharmacyAuthorization>, PharmacyError> {
    struct Row {
        id: String,
        tenant_id: String,
        user_id: String,
        site_id: Option<String>,
        country_code: String,
        credential_type: String,
        credential_digest: String,
        sealed_credential: String,
        valid_from: String,
        valid_until: Option<String>,
    }
    let row: Option<Row> = conn
        .query_row(
            "SELECT a.id, a.tenant_id, a.user_id, a.site_id, a.country_code,
                    a.credential_type, a.credential_digest, a.sealed_credential,
                    a.valid_from, a.valid_until
             FROM pharmacy_professional_authorizations a
             INNER JOIN users u
               ON u.id = a.user_id AND u.tenant_id = ?1 AND u.is_active = 1
             WHERE a.tenant_id = ?1
               AND a.user_id = ?2
               AND a.country_code = ?3
               AND a.status = 'active'
               AND a.valid_from <= ?4
               AND (a.valid_until IS NULL OR a.valid_until >= ?4)
               AND (
                 (?5 IS NOT NULL AND (a.site_id IS NULL OR a.site_id = ?5))
                 OR (?5 IS NULL AND a.site_id IS NULL)
               )
             ORDER BY
               CASE WHEN a.site_id IS NULL THEN 0 ELSE 1 END DESC,
               a.valid_from DESC,
               a.created_at DESC,
               a.id DESC
             LIMIT 1",
            params![tenant_id, user_id, country_code, business_date, site_id],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    user_id: r.get(2)?,
                    site_id: r.get(3)?,
                    country_code: r.get(4)?,
                    credential_type: r.get(5)?,
                    credential_digest: r.get(6)?,
                    sealed_credential: r.get(7)?,
                    valid_from: r.get(8)?,
                    valid_until: r.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(auth) = row else {
        return Ok(None);
    };
    require_authentic_professional_credential(
        conn,
        &StoredProfessionalCredential {
            id: &auth.id,
            tenant_id: &auth.tenant_id,
            country_code: &auth.country_code,
            credential_type: &auth.credential_type,
            credential_digest: &auth.credential_digest,
            sealed_credential: &auth.sealed_credential,
        },
    )?;
    Ok(Some(EffectivePharmacyAuthorization {
        id: auth.id,
        user_id: auth.user_id,
        site_id: auth.site_id,
        country_code: auth.country_code,
        valid_from: auth.valid_from,
        valid_until: auth.valid_until,
    }))
}

pub fn inspect_pharmacy_approval_capability(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    site_id: Option<&str>,
    country_code: &str,
    business_date: &str,
) -> Result<PharmacyApprovalCapability, PharmacyError> {
    match find_effective_pharmacy_authorization(
        conn,
        tenant_id,
        user_id,
        site_id,
        country_code,
        business_date,
    ) {
        Ok(auth) => Ok(PharmacyApprovalCapability {
            authorization: auth,
            error_code: None,
        }),
        Err(PharmacyError::PreconditionFailed {
            error_code:
                code @ ("PHARMACY_AUTHORIZATION_INVALID" | "PHARMACY_EVIDENCE_KEY_UNAVAILABLE"),
            ..
        }) => Ok(PharmacyApprovalCapability {
            authorization: None,
            error_code: Some(code),
        }),
        Err(other) => Err(other),
    }
}

#[derive(Debug, Clone)]
pub struct CreateAuthorizationInput {
    pub user_id: String,
    pub site_id: Option<String>,
    pub country_code: String,
    pub credential_type: String,
    pub credential: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusIdResult {
    pub id: String,
    pub status: &'static str,
}

pub fn create_pharmacy_authorization(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &CreateAuthorizationInput,
) -> Result<StatusIdResult, PharmacyError> {
    let keys = require_pharmacy_evidence_keys(conn, "Pharmacy secret protection is unavailable")?;
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    if input.country_code != clock.country_code {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_AUTHORIZATION_SUBJECT_INVALID",
            message: "Authorization country must match the tenant country".to_string(),
            details: None,
        });
    }

    let id = nanoid_21();
    let digest = digest_pharmacy_reference_v2(
        &keys,
        &input.credential,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::ProfessionalCredential,
            tenant_id: meta.tenant_id,
            subject_id: &input.country_code,
        },
    )
    .ok_or_else(|| PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_KEY_UNAVAILABLE",
        message: "Pharmacy secret protection is unavailable".to_string(),
        details: None,
    })?;
    let legacy_digest = digest_pharmacy_reference_v1(
        &keys,
        &input.credential,
        PharmacySecretPurpose::ProfessionalCredential,
    );
    let sealed_credential = seal_pharmacy_evidence_v2(
        &keys,
        &json!({
            "reference": input.credential,
            "notes": input.credential_type,
        }),
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::ProfessionalCredential,
            tenant_id: meta.tenant_id,
            subject_id: &id,
        },
    )
    .ok_or_else(|| PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_KEY_UNAVAILABLE",
        message: "Pharmacy secret protection is unavailable".to_string(),
        details: None,
    })?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    let subject_ok: Option<String> = tx
        .query_row(
            "SELECT id FROM users WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![input.user_id, meta.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let site_ok = if let Some(ref sid) = input.site_id {
        tx.query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![sid, meta.tenant_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some()
    } else {
        true
    };
    if subject_ok.is_none() || !site_ok {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_AUTHORIZATION_SUBJECT_INVALID",
            message: "Authorization subject or site is invalid".to_string(),
            details: None,
        });
    }

    let mut cred_stmt = tx.prepare_cached(
        "SELECT user_id
         FROM pharmacy_professional_authorizations
         WHERE tenant_id = ?1
           AND country_code = ?2
           AND credential_digest IN (?3, ?4)",
    )?;
    let bound_users: Vec<String> = cred_stmt
        .query_map(
            params![meta.tenant_id, input.country_code, digest, legacy_digest],
            |r| r.get(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(cred_stmt);
    if bound_users.iter().any(|uid| uid != &input.user_id) {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_AUTHORIZATION_SUBJECT_INVALID",
            message: "Professional credential is already bound to another employee".to_string(),
            details: None,
        });
    }

    let overlapping: Option<String> = tx
        .query_row(
            "SELECT id
             FROM pharmacy_professional_authorizations
             WHERE tenant_id = ?1
               AND country_code = ?2
               AND credential_digest IN (?3, ?4)
               AND status = 'active'
               AND (?5 IS NULL OR site_id IS NULL OR site_id = ?5)
               AND (?6 IS NULL OR valid_from <= ?6)
               AND (valid_until IS NULL OR valid_until >= ?7)
             LIMIT 1",
            params![
                meta.tenant_id,
                input.country_code,
                digest,
                legacy_digest,
                input.site_id,
                input.valid_until,
                input.valid_from,
            ],
            |r| r.get(0),
        )
        .optional()?;
    if overlapping.is_some() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_AUTHORIZATION_DUPLICATE",
            message: "Professional credential already has an overlapping active authorization"
                .to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO pharmacy_professional_authorizations (
            id, tenant_id, user_id, site_id, country_code, credential_type,
            credential_digest, sealed_credential, valid_from, valid_until,
            status, version, created_by, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'active', 0, ?11, ?12, ?12
         )",
        params![
            id,
            meta.tenant_id,
            input.user_id,
            input.site_id,
            input.country_code,
            input.credential_type,
            digest,
            sealed_credential,
            input.valid_from,
            input.valid_until,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    let after_val = json!({
        "userId": input.user_id,
        "siteId": input.site_id,
        "countryCode": input.country_code,
        "credentialType": input.credential_type,
        "validFrom": input.valid_from,
        "validUntil": input.valid_until,
        "status": "active",
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.authorization.create",
            resource_type: "pharmacy_authorization",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": id,
        "userId": input.user_id,
        "siteId": input.site_id,
        "countryCode": input.country_code,
        "credentialType": input.credential_type,
        "validFrom": input.valid_from,
        "validUntil": input.valid_until,
        "status": "active",
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_professional_authorizations",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = StatusIdResult {
        id,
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
pub struct PharmacyAuthorizationItemView {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_is_active: bool,
    pub site_id: Option<String>,
    pub site_name: Option<String>,
    pub country_code: String,
    pub credential_type: String,
    pub valid_from: String,
    pub valid_until: Option<String>,
    pub status: String,
    pub version: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PharmacyAuthorizationsListView {
    pub items: Vec<PharmacyAuthorizationItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub fn list_pharmacy_authorizations(
    conn: &Connection,
    tenant_id: &str,
    user_id: Option<&str>,
    site_id: Option<&str>,
    active_only: bool,
    requested_page: i64,
    per_page: i64,
) -> Result<PharmacyAuthorizationsListView, PharmacyError> {
    let active_flag: Option<i64> = if active_only { Some(1) } else { None };
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_professional_authorizations
         WHERE tenant_id = ?1
           AND (?2 IS NULL OR user_id = ?2)
           AND (?3 IS NULL OR site_id = ?3)
           AND (?4 IS NULL OR status = 'active')",
        params![tenant_id, user_id, site_id, active_flag],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT a.id, a.user_id, u.name, u.is_active, a.site_id, s.name,
                a.country_code, a.credential_type, a.valid_from, a.valid_until,
                a.status, a.version, a.created_at
         FROM pharmacy_professional_authorizations a
         INNER JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1
         LEFT JOIN sites s ON s.id = a.site_id AND s.tenant_id = ?1
         WHERE a.tenant_id = ?1
           AND (?2 IS NULL OR a.user_id = ?2)
           AND (?3 IS NULL OR a.site_id = ?3)
           AND (?4 IS NULL OR a.status = 'active')
         ORDER BY a.created_at DESC, a.id DESC
         LIMIT ?5 OFFSET ?6",
    )?;
    let items = stmt
        .query_map(
            params![tenant_id, user_id, site_id, active_flag, per_page, offset],
            |r| {
                Ok(PharmacyAuthorizationItemView {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    user_name: r.get(2)?,
                    user_is_active: r.get::<_, Option<bool>>(3)? == Some(true),
                    site_id: r.get(4)?,
                    site_name: r.get(5)?,
                    country_code: r.get(6)?,
                    credential_type: r.get(7)?,
                    valid_from: r.get(8)?,
                    valid_until: r.get(9)?,
                    status: r.get(10)?,
                    version: r.get(11)?,
                    created_at: r.get(12)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(PharmacyAuthorizationsListView {
        items,
        total,
        page,
        per_page,
    })
}

pub fn revoke_pharmacy_authorization(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
    reason: &str,
) -> Result<StatusIdResult, PharmacyError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, status, version
             FROM pharmacy_professional_authorizations
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, meta.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((existing_id, status, version)) = existing else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_AUTHORIZATION_NOT_FOUND",
            message: "Professional authorization not found".to_string(),
            details: None,
        });
    };
    if status == "revoked" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_AUTHORIZATION_STATE_INVALID",
            message: "Professional authorization is already revoked".to_string(),
            details: None,
        });
    }
    let changed = tx.execute(
        "UPDATE pharmacy_professional_authorizations
         SET status = 'revoked', revoked_by = ?1, revoked_at = ?2,
             updated_at = ?2, version = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND version = ?6",
        params![
            meta.actor_id,
            now,
            version + 1,
            existing_id,
            meta.tenant_id,
            version,
        ],
    )?;
    if changed != 1 {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_AUTHORIZATION_STATE_INVALID",
            message: "Professional authorization changed before revocation".to_string(),
            details: None,
        });
    }

    let before_val = json!({ "status": status });
    let after_val = json!({ "status": "revoked" });
    let meta_val = json!({ "reason": reason });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.authorization.revoke",
            resource_type: "pharmacy_authorization",
            resource_id: &existing_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": existing_id,
        "status": "revoked",
        "revokedAt": now,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_professional_authorizations",
            entity_id: &existing_id,
            operation: "update",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = StatusIdResult {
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

// ============================================================================
// Prescription Evidence
// ============================================================================

struct MedicineForEvidence {
    classification: String,
    sanitary_registration: Option<String>,
    registration_expires_at: Option<String>,
}

fn get_medicine_and_customer(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    customer_id: &str,
) -> Result<MedicineForEvidence, PharmacyError> {
    let medicine: Option<MedicineForEvidence> = conn
        .query_row(
            "SELECT pp.classification, pp.sanitary_registration, pp.registration_expires_at
             FROM products p
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?1
             WHERE p.id = ?2 AND p.tenant_id = ?1 AND p.is_active = 1
             LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok(MedicineForEvidence {
                    classification: r.get(0)?,
                    sanitary_registration: r.get(1)?,
                    registration_expires_at: r.get(2)?,
                })
            },
        )
        .optional()?;
    let Some(medicine) = medicine else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_PRODUCT_PROFILE_REQUIRED",
            message: "Pharmacy product profile not found".to_string(),
            details: None,
        });
    };

    let customer: Option<String> = conn
        .query_row(
            "SELECT id FROM customers
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 AND privacy_status = 'active'
             LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if customer.is_none() {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_CUSTOMER_REQUIRED",
            message: "Customer not found for this tenant".to_string(),
            details: None,
        });
    }
    Ok(medicine)
}

#[derive(Debug, Clone)]
pub struct RecordEvidenceInput {
    pub product_id: String,
    pub customer_id: String,
    pub reference: String,
    pub prescriber_name: Option<String>,
    pub prescriber_credential: Option<String>,
    pub buyer_document: Option<String>,
    pub notes: Option<String>,
    pub authorized_quantity: f64,
    pub valid_from: String,
    pub expires_at: String,
}

impl RecordEvidenceInput {
    fn field_value(&self, field: &str) -> Option<&str> {
        match field {
            "prescriberName" => self.prescriber_name.as_deref(),
            "prescriberCredential" => self.prescriber_credential.as_deref(),
            "buyerDocument" => self.buyer_document.as_deref(),
            _ => None,
        }
    }
}

pub fn record_pharmacy_evidence(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &RecordEvidenceInput,
) -> Result<StatusIdResult, PharmacyError> {
    let keys =
        require_pharmacy_evidence_keys(conn, "Prescription evidence encryption is unavailable")?;
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let id = nanoid_21();
    let digest = digest_pharmacy_reference_v2(
        &keys,
        &input.reference,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: meta.tenant_id,
            subject_id: &input.product_id,
        },
    )
    .ok_or_else(|| PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_KEY_UNAVAILABLE",
        message: "Prescription evidence encryption is unavailable".to_string(),
        details: None,
    })?;
    let legacy_digest =
        digest_pharmacy_reference_v1(&keys, &input.reference, PharmacySecretPurpose::Prescription);
    let sealed_evidence = seal_pharmacy_evidence_v2(
        &keys,
        &json!({
            "reference": input.reference,
            "prescriberName": input.prescriber_name,
            "prescriberCredential": input.prescriber_credential,
            "buyerDocument": input.buyer_document,
            "notes": input.notes,
        }),
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: meta.tenant_id,
            subject_id: &id,
        },
    )
    .ok_or_else(|| PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_KEY_UNAVAILABLE",
        message: "Prescription evidence encryption is unavailable".to_string(),
        details: None,
    })?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    let medicine =
        get_medicine_and_customer(&tx, meta.tenant_id, &input.product_id, &input.customer_id)?;
    let fne_authorized = medicine.classification == "controlled"
        && find_effective_fne_authorization(
            &tx,
            meta.tenant_id,
            meta.site_id,
            &clock.country_code,
            &clock.business_date,
        )?
        .is_some();
    let policy = assert_pharmacy_product_policy(
        &PolicyProfileCheck {
            classification: &medicine.classification,
            sanitary_registration: medicine.sanitary_registration.as_deref(),
            registration_expires_at: medicine.registration_expires_at.as_deref(),
            registration_inactive: false,
        },
        &clock.country_code,
        &clock.business_date,
        Some(&input.customer_id),
        fne_authorized,
    )?;
    if !policy.evidence_required
        || (medicine.classification != "prescription" && medicine.classification != "controlled")
    {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_EVIDENCE_INVALID",
            message: "Prescription evidence is not valid for this product classification"
                .to_string(),
            details: None,
        });
    }
    if let Some(&missing_field) = policy.required_evidence_fields.iter().find(|&&field| {
        input
            .field_value(field)
            .map(str::trim)
            .is_none_or(str::is_empty)
    }) {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_EVIDENCE_INVALID",
            message: "The effective policy requires additional prescription evidence".to_string(),
            details: Some(json!({
                "field": missing_field,
                "policyVersion": policy.policy_version,
            })),
        });
    }

    let duplicate: Option<String> = tx
        .query_row(
            "SELECT id
             FROM pharmacy_prescription_evidence
             WHERE tenant_id = ?1
               AND product_id = ?2
               AND reference_digest IN (?3, ?4)
             LIMIT 1",
            params![meta.tenant_id, input.product_id, digest, legacy_digest],
            |r| r.get(0),
        )
        .optional()?;
    if duplicate.is_some() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_ALREADY_EXISTS",
            message: "Prescription reference is already registered for this product".to_string(),
            details: None,
        });
    }

    let insert_res = tx.execute(
        "INSERT INTO pharmacy_prescription_evidence (
            id, tenant_id, product_id, customer_id, country_code, policy_version,
            reference_digest, sealed_evidence, authorized_quantity, dispensed_quantity,
            valid_from, expires_at, status, created_by, version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11, 'pending', ?12, 0, ?13, ?13
         )",
        params![
            id,
            meta.tenant_id,
            input.product_id,
            input.customer_id,
            clock.country_code,
            policy.policy_version,
            digest,
            sealed_evidence,
            input.authorized_quantity,
            input.valid_from,
            input.expires_at,
            meta.actor_id,
            clock.now_iso,
        ],
    );
    if let Err(err) = insert_res {
        if let rusqlite::Error::SqliteFailure(code, _) = &err
            && code.extended_code == 2067
        {
            return Err(PharmacyError::Conflict {
                error_code: "PHARMACY_EVIDENCE_ALREADY_EXISTS",
                message: "Prescription reference is already registered for this product"
                    .to_string(),
                details: None,
            });
        }
        return Err(PharmacyError::Db(DbError::Sqlite(err)));
    }

    let after_val = json!({
        "productId": input.product_id,
        "customerId": input.customer_id,
        "countryCode": clock.country_code,
        "policyVersion": policy.policy_version,
        "authorizedQuantity": input.authorized_quantity,
        "validFrom": input.valid_from,
        "expiresAt": input.expires_at,
        "status": "pending",
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.evidence.record",
            resource_type: "pharmacy_prescription_evidence",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": id,
        "productId": input.product_id,
        "customerId": input.customer_id,
        "countryCode": clock.country_code,
        "policyVersion": policy.policy_version,
        "authorizedQuantity": input.authorized_quantity,
        "dispensedQuantity": 0,
        "validFrom": input.valid_from,
        "expiresAt": input.expires_at,
        "status": "pending",
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_prescription_evidence",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = StatusIdResult {
        id,
        status: "pending",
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
pub struct PharmacyEvidenceItemView {
    pub id: String,
    pub product_id: String,
    pub product_name: String,
    pub customer_id: String,
    pub customer_name: String,
    pub country_code: String,
    pub policy_version: String,
    pub authorized_quantity: f64,
    pub dispensed_quantity: f64,
    pub valid_from: String,
    pub expires_at: String,
    pub status: String,
    pub approved_by: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub policy_mismatch: bool,
    pub approval_error_code: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PharmacyEvidenceListView {
    pub items: Vec<PharmacyEvidenceItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

#[allow(clippy::too_many_arguments)]
pub fn list_pharmacy_evidence(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    product_id: Option<&str>,
    customer_id: Option<&str>,
    status: Option<&str>,
    requested_page: i64,
    per_page: i64,
) -> Result<PharmacyEvidenceListView, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_prescription_evidence
         WHERE tenant_id = ?1
           AND (?2 IS NULL OR product_id = ?2)
           AND (?3 IS NULL OR customer_id = ?3)
           AND (?4 IS NULL OR status = ?4)",
        params![tenant_id, product_id, customer_id, status],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    struct RawRow {
        id: String,
        product_id: String,
        product_name: String,
        product_classification: Option<String>,
        customer_id: String,
        customer_name: String,
        country_code: String,
        policy_version: String,
        authorized_quantity: f64,
        dispensed_quantity: f64,
        valid_from: String,
        expires_at: String,
        status: String,
        approved_by: Option<String>,
        version: i64,
        created_at: String,
        auth: Option<PharmacyAuthorizationSnapshot>,
    }

    let mut stmt = conn.prepare_cached(
        "SELECT e.id, e.product_id, p.name, pp.classification, e.customer_id, c.name,
                e.country_code, e.policy_version, e.authorized_quantity, e.dispensed_quantity,
                e.valid_from, e.expires_at, e.status, e.approved_by, e.version, e.created_at,
                a.id, a.tenant_id, a.user_id, u.is_active, a.site_id, a.country_code,
                a.credential_type, a.credential_digest, a.sealed_credential,
                a.valid_from, a.valid_until, a.status
         FROM pharmacy_prescription_evidence e
         INNER JOIN products p ON p.id = e.product_id AND p.tenant_id = ?1
         LEFT JOIN pharmacy_product_profiles pp
           ON pp.product_id = e.product_id AND pp.tenant_id = ?1
         INNER JOIN customers c ON c.id = e.customer_id AND c.tenant_id = ?1
         LEFT JOIN pharmacy_professional_authorizations a
           ON a.id = e.approval_authorization_id
          AND a.tenant_id = ?1
          AND a.user_id = e.approved_by
          AND a.country_code = e.country_code
         LEFT JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1
         WHERE e.tenant_id = ?1
           AND (?2 IS NULL OR e.product_id = ?2)
           AND (?3 IS NULL OR e.customer_id = ?3)
           AND (?4 IS NULL OR e.status = ?4)
         ORDER BY e.created_at DESC, e.id DESC
         LIMIT ?5 OFFSET ?6",
    )?;
    let rows: Vec<RawRow> = stmt
        .query_map(
            params![tenant_id, product_id, customer_id, status, per_page, offset],
            |r| {
                let auth_id: Option<String> = r.get(16)?;
                let auth_tenant: Option<String> = r.get(17)?;
                let auth_user: Option<String> = r.get(18)?;
                let auth_user_active: Option<i64> = r.get(19)?;
                let auth_site: Option<String> = r.get(20)?;
                let auth_country: Option<String> = r.get(21)?;
                let auth_cred_type: Option<String> = r.get(22)?;
                let auth_cred_digest: Option<String> = r.get(23)?;
                let auth_sealed: Option<String> = r.get(24)?;
                let auth_vf: Option<String> = r.get(25)?;
                let auth_vu: Option<String> = r.get(26)?;
                let auth_status: Option<String> = r.get(27)?;
                let auth = match (
                    auth_id,
                    auth_tenant,
                    auth_user,
                    auth_country,
                    auth_cred_type,
                    auth_cred_digest,
                    auth_sealed,
                    auth_vf,
                    auth_status,
                ) {
                    (
                        Some(id),
                        Some(tenant_id),
                        Some(user_id),
                        Some(country_code),
                        Some(credential_type),
                        Some(credential_digest),
                        Some(sealed_credential),
                        Some(valid_from),
                        Some(status),
                    ) => Some(PharmacyAuthorizationSnapshot {
                        id,
                        tenant_id,
                        user_id,
                        user_is_active: auth_user_active.map(|v| v != 0),
                        site_id: auth_site,
                        country_code,
                        credential_type,
                        credential_digest,
                        sealed_credential,
                        valid_from,
                        valid_until: auth_vu,
                        status,
                    }),
                    _ => None,
                };
                Ok(RawRow {
                    id: r.get(0)?,
                    product_id: r.get(1)?,
                    product_name: r.get(2)?,
                    product_classification: r.get(3)?,
                    customer_id: r.get(4)?,
                    customer_name: r.get(5)?,
                    country_code: r.get(6)?,
                    policy_version: r.get(7)?,
                    authorized_quantity: r.get(8)?,
                    dispensed_quantity: r.get(9)?,
                    valid_from: r.get(10)?,
                    expires_at: r.get(11)?,
                    status: r.get(12)?,
                    approved_by: r.get(13)?,
                    version: r.get(14)?,
                    created_at: r.get(15)?,
                    auth,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut fne_checked: Option<bool> = None;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let current_policy = match row.product_classification.as_deref() {
            Some(cls) => {
                let fne_authorized = if cls == "controlled" {
                    if let Some(cached) = fne_checked {
                        cached
                    } else {
                        let found = find_effective_fne_authorization(
                            conn,
                            tenant_id,
                            site_id,
                            &clock.country_code,
                            &clock.business_date,
                        )?
                        .is_some();
                        fne_checked = Some(found);
                        found
                    }
                } else {
                    false
                };
                Some(resolve_pharmacy_policy(
                    &clock.country_code,
                    &clock.business_date,
                    cls,
                    fne_authorized,
                ))
            }
            None => None,
        };
        let policy_mismatch = match current_policy {
            None => true,
            Some(p) => {
                row.country_code != clock.country_code
                    || !p.allowed
                    || !p.evidence_required
                    || p.policy_version != row.policy_version
            }
        };
        let approval_error_code = if row.status == "approved" {
            inspect_pharmacy_authorization_snapshot(
                conn,
                row.auth.as_ref(),
                tenant_id,
                site_id,
                &clock.country_code,
                &clock.business_date,
            )?
        } else {
            None
        };
        items.push(PharmacyEvidenceItemView {
            id: row.id,
            product_id: row.product_id,
            product_name: row.product_name,
            customer_id: row.customer_id,
            customer_name: row.customer_name,
            country_code: row.country_code,
            policy_version: row.policy_version,
            authorized_quantity: row.authorized_quantity,
            dispensed_quantity: row.dispensed_quantity,
            valid_from: row.valid_from,
            expires_at: row.expires_at,
            status: row.status,
            approved_by: row.approved_by,
            version: row.version,
            created_at: row.created_at,
            policy_mismatch,
            approval_error_code,
        });
    }

    Ok(PharmacyEvidenceListView {
        items,
        total,
        page,
        per_page,
    })
}

pub fn approve_pharmacy_evidence(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
) -> Result<StatusIdResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    struct EvRow {
        id: String,
        tenant_id: String,
        product_id: String,
        customer_id: String,
        country_code: String,
        policy_version: String,
        reference_digest: String,
        sealed_evidence: String,
        valid_from: String,
        expires_at: String,
        status: String,
        approved_by: Option<String>,
        approval_authorization_id: Option<String>,
        version: i64,
    }

    let evidence: Option<EvRow> = tx
        .query_row(
            "SELECT id, tenant_id, product_id, customer_id, country_code, policy_version,
                    reference_digest, sealed_evidence, valid_from, expires_at, status,
                    approved_by, approval_authorization_id, version
             FROM pharmacy_prescription_evidence
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, meta.tenant_id],
            |r| {
                Ok(EvRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    product_id: r.get(2)?,
                    customer_id: r.get(3)?,
                    country_code: r.get(4)?,
                    policy_version: r.get(5)?,
                    reference_digest: r.get(6)?,
                    sealed_evidence: r.get(7)?,
                    valid_from: r.get(8)?,
                    expires_at: r.get(9)?,
                    status: r.get(10)?,
                    approved_by: r.get(11)?,
                    approval_authorization_id: r.get(12)?,
                    version: r.get(13)?,
                })
            },
        )
        .optional()?;
    let Some(ev) = evidence else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_EVIDENCE_NOT_FOUND",
            message: "Prescription evidence not found".to_string(),
            details: None,
        });
    };
    if ev.status == "consumed" || ev.status == "revoked" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_STATE_INVALID",
            message: "Consumed or revoked evidence cannot be approved".to_string(),
            details: None,
        });
    }

    let previous_approval_error = if ev.status == "approved" {
        let prev_auth: Option<PharmacyAuthorizationSnapshot> =
            if let (Some(auth_id), Some(app_by)) = (
                ev.approval_authorization_id.as_deref(),
                ev.approved_by.as_deref(),
            ) {
                tx.query_row(
                    "SELECT a.id, a.tenant_id, a.user_id, u.is_active, a.site_id, a.country_code,
                            a.credential_type, a.credential_digest, a.sealed_credential,
                            a.valid_from, a.valid_until, a.status
                     FROM pharmacy_professional_authorizations a
                     INNER JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1
                     WHERE a.id = ?2
                       AND a.tenant_id = ?1
                       AND a.user_id = ?3
                       AND a.country_code = ?4
                     LIMIT 1",
                    params![meta.tenant_id, auth_id, app_by, ev.country_code],
                    |r| {
                        Ok(PharmacyAuthorizationSnapshot {
                            id: r.get(0)?,
                            tenant_id: r.get(1)?,
                            user_id: r.get(2)?,
                            user_is_active: Some(r.get::<_, Option<bool>>(3)? == Some(true)),
                            site_id: r.get(4)?,
                            country_code: r.get(5)?,
                            credential_type: r.get(6)?,
                            credential_digest: r.get(7)?,
                            sealed_credential: r.get(8)?,
                            valid_from: r.get(9)?,
                            valid_until: r.get(10)?,
                            status: r.get(11)?,
                        })
                    },
                )
                .optional()?
            } else {
                None
            };
        inspect_pharmacy_authorization_snapshot(
            &tx,
            prev_auth.as_ref(),
            meta.tenant_id,
            meta.site_id,
            &clock.country_code,
            &clock.business_date,
        )?
    } else {
        None
    };

    if ev.status == "approved" && previous_approval_error.is_none() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_STATE_INVALID",
            message: "Prescription evidence already has an effective approval".to_string(),
            details: None,
        });
    }

    let evidence_payload = require_authentic_prescription_evidence(
        &tx,
        &StoredPrescriptionEvidence {
            id: &ev.id,
            tenant_id: &ev.tenant_id,
            product_id: &ev.product_id,
            reference_digest: &ev.reference_digest,
            sealed_evidence: &ev.sealed_evidence,
        },
    )?;

    if ev.country_code != clock.country_code
        || ev.valid_from.as_str() > clock.business_date.as_str()
        || is_calendar_date_expired(Some(&ev.expires_at), &clock.business_date)
    {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_EVIDENCE_EXPIRED",
            message: "Prescription evidence is not effective today".to_string(),
            details: None,
        });
    }

    let medicine = get_medicine_and_customer(&tx, meta.tenant_id, &ev.product_id, &ev.customer_id)?;
    let fne_authorized = medicine.classification == "controlled"
        && find_effective_fne_authorization(
            &tx,
            meta.tenant_id,
            meta.site_id,
            &clock.country_code,
            &clock.business_date,
        )?
        .is_some();
    let current_policy = assert_pharmacy_product_policy(
        &PolicyProfileCheck {
            classification: &medicine.classification,
            sanitary_registration: medicine.sanitary_registration.as_deref(),
            registration_expires_at: medicine.registration_expires_at.as_deref(),
            registration_inactive: false,
        },
        &clock.country_code,
        &clock.business_date,
        Some(&ev.customer_id),
        fne_authorized,
    )?;
    if !current_policy.evidence_required || current_policy.policy_version != ev.policy_version {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_EVIDENCE_INVALID",
            message: "Prescription evidence does not match the effective product policy"
                .to_string(),
            details: None,
        });
    }
    if let Some(&missing_field) = current_policy
        .required_evidence_fields
        .iter()
        .find(|&&field| {
            evidence_payload
                .field_value(field)
                .map(str::trim)
                .is_none_or(str::is_empty)
        })
    {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_EVIDENCE_INVALID",
            message: "Prescription evidence is incomplete for the effective policy".to_string(),
            details: Some(json!({
                "field": missing_field,
                "policyVersion": current_policy.policy_version,
            })),
        });
    }

    let authorization = find_effective_pharmacy_authorization(
        &tx,
        meta.tenant_id,
        meta.actor_id,
        meta.site_id,
        &clock.country_code,
        &clock.business_date,
    )?
    .ok_or_else(|| PharmacyError::Forbidden {
        error_code: "PHARMACY_AUTHORIZATION_NOT_EFFECTIVE",
        message: "The approving user has no effective professional authorization".to_string(),
        details: None,
    })?;

    let changed = tx.execute(
        "UPDATE pharmacy_prescription_evidence
         SET status = 'approved', approved_by = ?1, approval_authorization_id = ?2,
             version = ?3, updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6 AND status = ?7 AND version = ?8",
        params![
            meta.actor_id,
            authorization.id,
            ev.version + 1,
            clock.now_iso,
            ev.id,
            meta.tenant_id,
            ev.status,
            ev.version,
        ],
    )?;
    if changed != 1 {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_STATE_INVALID",
            message: "Prescription evidence changed before approval".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": ev.status,
        "authorizationId": ev.approval_authorization_id,
    });
    let after_val = json!({
        "status": "approved",
        "authorizationId": authorization.id,
    });
    let metadata_val = if ev.status == "approved" {
        Some(json!({
            "reapproval": true,
            "replacedAuthorizationId": ev.approval_authorization_id,
            "previousApprovalError": previous_approval_error,
        }))
    } else {
        None
    };
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.evidence.approve",
            resource_type: "pharmacy_prescription_evidence",
            resource_id: &ev.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: metadata_val.as_ref(),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": ev.id,
        "status": "approved",
        "approvedBy": meta.actor_id,
        "approvalAuthorizationId": authorization.id,
        "version": ev.version + 1,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_prescription_evidence",
            entity_id: &ev.id,
            operation: "update",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = StatusIdResult {
        id: ev.id,
        status: "approved",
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

pub fn revoke_pharmacy_evidence(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
    reason: &str,
) -> Result<StatusIdResult, PharmacyError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, status, version
             FROM pharmacy_prescription_evidence
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, meta.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((ev_id, status, version)) = existing else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_EVIDENCE_NOT_FOUND",
            message: "Prescription evidence not found".to_string(),
            details: None,
        });
    };
    if status == "consumed" || status == "revoked" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_STATE_INVALID",
            message: "Consumed or revoked evidence cannot be revoked again".to_string(),
            details: None,
        });
    }
    let changed = tx.execute(
        "UPDATE pharmacy_prescription_evidence
         SET status = 'revoked', revoked_by = ?1, revoked_at = ?2,
             version = ?3, updated_at = ?2
         WHERE id = ?4 AND tenant_id = ?5 AND version = ?6",
        params![
            meta.actor_id,
            now,
            version + 1,
            ev_id,
            meta.tenant_id,
            version,
        ],
    )?;
    if changed != 1 {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_EVIDENCE_STATE_INVALID",
            message: "Prescription evidence changed before revocation".to_string(),
            details: None,
        });
    }

    let before_val = json!({ "status": status });
    let after_val = json!({ "status": "revoked" });
    let meta_val = json!({ "reason": reason });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.evidence.revoke",
            resource_type: "pharmacy_prescription_evidence",
            resource_id: &ev_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": ev_id,
        "status": "revoked",
        "revokedAt": now,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_prescription_evidence",
            entity_id: &ev_id,
            operation: "update",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = StatusIdResult {
        id: ev_id,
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

// ============================================================================
// Recalls & Affected Sales
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateRecallInput {
    pub scope_type: String,
    pub product_id: Option<String>,
    pub lot_id: Option<String>,
    pub provider_id: Option<String>,
    pub sanitary_registration: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRecallResult {
    pub id: String,
    pub status: &'static str,
    pub lot_count: usize,
}

#[derive(Debug, Clone)]
struct RecallLotRow {
    id: String,
    site_id: String,
    product_id: String,
    on_hand: f64,
    status: String,
    sync_version: Option<i64>,
}

fn expand_transfer_and_fractionation_lineage(
    conn: &Connection,
    tenant_id: &str,
    seed_lot_ids: &[String],
) -> Result<HashSet<String>, DbError> {
    let mut known: HashSet<String> = seed_lot_ids.iter().cloned().collect();
    let mut frontier: Vec<String> = known.iter().cloned().collect();

    while !frontier.is_empty() {
        let mut candidates: HashSet<String> = HashSet::new();
        for batch in frontier.chunks(RECALL_LINEAGE_BATCH_SIZE) {
            let batch_json = serde_json::to_string(batch).unwrap_or_else(|_| "[]".to_string());
            let mut tr_stmt = conn.prepare_cached(
                "SELECT toil.source_lot_id, toil.destination_lot_id
                 FROM transfer_order_item_lots toil
                 INNER JOIN transfer_order_items toi ON toi.id = toil.transfer_order_item_id
                 INNER JOIN transfer_orders t
                   ON t.id = toi.transfer_order_id AND t.tenant_id = ?1
                 WHERE toil.tenant_id = ?1
                   AND t.status <> 'void'
                   AND toil.destination_lot_id IS NOT NULL
                   AND (
                     toil.source_lot_id IN (SELECT value FROM json_each(?2))
                     OR toil.destination_lot_id IN (SELECT value FROM json_each(?2))
                   )",
            )?;
            let tr_edges: Vec<(String, Option<String>)> = tr_stmt
                .query_map(params![tenant_id, batch_json], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (src, dst) in tr_edges {
                if !known.contains(&src) {
                    candidates.insert(src);
                }
                if let Some(d) = dst
                    && !known.contains(&d)
                {
                    candidates.insert(d);
                }
            }

            let mut fr_stmt = conn.prepare_cached(
                "SELECT source_lot_id, target_lot_id
                 FROM pharmacy_lot_fractionations
                 WHERE tenant_id = ?1
                   AND (
                     source_lot_id IN (SELECT value FROM json_each(?2))
                     OR target_lot_id IN (SELECT value FROM json_each(?2))
                   )",
            )?;
            let fr_edges: Vec<(String, String)> = fr_stmt
                .query_map(params![tenant_id, batch_json], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (src, dst) in fr_edges {
                if !known.contains(&src) {
                    candidates.insert(src);
                }
                if !known.contains(&dst) {
                    candidates.insert(dst);
                }
            }
        }

        let cand_vec: Vec<String> = candidates.into_iter().collect();
        let mut next = Vec::new();
        for batch in cand_vec.chunks(RECALL_LINEAGE_BATCH_SIZE) {
            let batch_json = serde_json::to_string(batch).unwrap_or_else(|_| "[]".to_string());
            let mut lot_stmt = conn.prepare_cached(
                "SELECT id FROM inventory_lots
                 WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
            )?;
            let valid_ids: Vec<String> = lot_stmt
                .query_map(params![tenant_id, batch_json], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for lid in valid_ids {
                if known.insert(lid.clone()) {
                    next.push(lid);
                }
            }
        }
        frontier = next;
    }

    Ok(known)
}

fn load_recall_lots(
    conn: &Connection,
    tenant_id: &str,
    lot_ids: &HashSet<String>,
) -> Result<Vec<RecallLotRow>, DbError> {
    let all_ids: Vec<String> = lot_ids.iter().cloned().collect();
    let mut rows = Vec::new();
    for batch in all_ids.chunks(RECALL_LINEAGE_BATCH_SIZE) {
        let batch_json = serde_json::to_string(batch).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare_cached(
            "SELECT id, site_id, product_id, on_hand, status, sync_version
             FROM inventory_lots
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        let part: Vec<RecallLotRow> = stmt
            .query_map(params![tenant_id, batch_json], |r| {
                Ok(RecallLotRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    on_hand: r.get(3)?,
                    status: r.get(4)?,
                    sync_version: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.extend(part);
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rows)
}

fn recall_scope_exists(
    conn: &Connection,
    tenant_id: &str,
    input: &CreateRecallInput,
) -> Result<bool, DbError> {
    let found: Option<String> = match input.scope_type.as_str() {
        "lot" => conn
            .query_row(
                "SELECT l.id
                 FROM inventory_lots l
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = l.product_id AND pp.tenant_id = ?1
                 WHERE l.tenant_id = ?1 AND l.id = ?2
                 LIMIT 1",
                params![tenant_id, input.lot_id],
                |r| r.get(0),
            )
            .optional()?,
        "product" => conn
            .query_row(
                "SELECT p.id
                 FROM products p
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = p.id AND pp.tenant_id = ?1
                 WHERE p.tenant_id = ?1 AND p.id = ?2
                 LIMIT 1",
                params![tenant_id, input.product_id],
                |r| r.get(0),
            )
            .optional()?,
        "provider" => conn
            .query_row(
                "SELECT id FROM providers WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, input.provider_id],
                |r| r.get(0),
            )
            .optional()?,
        _ => {
            let norm = input
                .sanitary_registration
                .as_deref()
                .map(normalize_sanitary_registration);
            conn.query_row(
                "SELECT product_id
                 FROM pharmacy_product_profiles
                 WHERE tenant_id = ?1 AND sanitary_registration_normalized = ?2
                 LIMIT 1",
                params![tenant_id, norm],
                |r| r.get(0),
            )
            .optional()?
        }
    };
    Ok(found.is_some())
}

fn resolve_recall_lots(
    conn: &Connection,
    tenant_id: &str,
    input: &CreateRecallInput,
) -> Result<Vec<RecallLotRow>, DbError> {
    let root_ids: Vec<String> = match input.scope_type.as_str() {
        "lot" => {
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT l.id
                 FROM inventory_lots l
                 INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = p.id AND pp.tenant_id = ?1
                 WHERE l.tenant_id = ?1 AND l.id = ?2",
            )?;
            stmt.query_map(params![tenant_id, input.lot_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        }
        "product" => {
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT l.id
                 FROM inventory_lots l
                 INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = p.id AND pp.tenant_id = ?1
                 WHERE l.tenant_id = ?1 AND l.product_id = ?2",
            )?;
            stmt.query_map(params![tenant_id, input.product_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        }
        "sanitary_registration" => {
            let norm = input
                .sanitary_registration
                .as_deref()
                .map(normalize_sanitary_registration);
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT l.id
                 FROM inventory_lots l
                 INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = p.id AND pp.tenant_id = ?1
                 WHERE l.tenant_id = ?1 AND pp.sanitary_registration_normalized = ?2",
            )?;
            stmt.query_map(params![tenant_id, norm], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        }
        _ => {
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT l.id
                 FROM inventory_lots l
                 INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
                 INNER JOIN pharmacy_product_profiles pp
                   ON pp.product_id = p.id AND pp.tenant_id = ?1
                 INNER JOIN purchase_item_lots pil
                   ON pil.inventory_lot_id = l.id AND pil.tenant_id = ?1
                 INNER JOIN purchase_items pi
                   ON pi.id = pil.purchase_item_id AND pi.product_id = p.id
                 INNER JOIN purchases pur
                   ON pur.id = pi.purchase_id
                  AND pur.tenant_id = ?1
                  AND pur.provider_id = ?2
                  AND pur.status <> 'voided'
                 WHERE l.tenant_id = ?1",
            )?;
            stmt.query_map(params![tenant_id, input.provider_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    if root_ids.is_empty() {
        return Ok(Vec::new());
    }
    let expanded = expand_transfer_and_fractionation_lineage(conn, tenant_id, &root_ids)?;
    load_recall_lots(conn, tenant_id, &expanded)
}

pub fn create_pharmacy_recall(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &CreateRecallInput,
) -> Result<CreateRecallResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let id = nanoid_21();
    let sanitary_registration = if input.scope_type == "sanitary_registration" {
        input
            .sanitary_registration
            .as_deref()
            .map(normalize_sanitary_registration)
    } else {
        None
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    if !recall_scope_exists(&tx, meta.tenant_id, input)? {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_RECALL_NO_LOTS",
            message: "The pharmacy recall scope was not found for this tenant".to_string(),
            details: None,
        });
    }
    let lots = resolve_recall_lots(&tx, meta.tenant_id, input)?;
    if input.scope_type == "lot" && lots.is_empty() {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_RECALL_NO_LOTS",
            message: "The exact pharmacy lot is unavailable for recall".to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO pharmacy_recalls (
            id, tenant_id, scope_type, product_id, lot_id, provider_id,
            sanitary_registration, reason, status, initiated_by, initiated_at,
            created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9, ?10, ?10, ?10
         )",
        params![
            id,
            meta.tenant_id,
            input.scope_type,
            input.product_id,
            input.lot_id,
            input.provider_id,
            sanitary_registration,
            input.reason,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    let mut mutated_lot_ids = Vec::with_capacity(lots.len());
    for lot in &lots {
        tx.execute(
            "INSERT INTO pharmacy_recall_lots (recall_id, lot_id, tenant_id, previous_status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, lot.id, meta.tenant_id, lot.status, clock.now_iso],
        )?;
        let link_id = format!("{id}:{}", lot.id);
        let link_data = json!({
            "recallId": id,
            "lotId": lot.id,
            "previousStatus": lot.status,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "pharmacy_recall_lots",
                entity_id: &link_id,
                operation: "create",
                data: &link_data,
                device_id: Some(meta.device_id),
                idempotency_key: Some(meta.idempotency_key),
                operation_id: Some(meta.operation_id),
            },
        )?;

        let next_sv = lot.sync_version.unwrap_or(0) + 1;
        let changed = if let Some(sv) = lot.sync_version {
            tx.execute(
                "UPDATE inventory_lots
                 SET status = 'recalled', sync_status = 'pending',
                     sync_version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version = ?6",
                params![
                    next_sv,
                    clock.now_iso,
                    lot.id,
                    meta.tenant_id,
                    lot.status,
                    sv
                ],
            )?
        } else {
            tx.execute(
                "UPDATE inventory_lots
                 SET status = 'recalled', sync_status = 'pending',
                     sync_version = ?1, updated_at = ?2
                 WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version IS NULL",
                params![next_sv, clock.now_iso, lot.id, meta.tenant_id, lot.status],
            )?
        };
        if changed != 1 {
            return Err(PharmacyError::Conflict {
                error_code: "PHARMACY_LOT_STATE_INVALID",
                message: "A recalled lot changed concurrently".to_string(),
                details: None,
            });
        }

        write_inventory_lot_event_in_tx(
            &tx,
            meta,
            &InventoryLotEventSnapshot {
                tenant_id: meta.tenant_id,
                site_id: &lot.site_id,
                product_id: &lot.product_id,
                lot_id: &lot.id,
                event_type: "recall",
                previous_status: Some(&lot.status),
                next_status: "recalled",
                quantity_snapshot: lot.on_hand,
                reason: &input.reason,
                reference_type: Some("pharmacy_recall"),
                reference_id: Some(&id),
                actor_id: meta.actor_id,
                occurred_at: &clock.now_iso,
            },
        )?;

        let lot_sync = json!({
            "id": lot.id,
            "status": "recalled",
            "recallId": id,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: meta.tenant_id,
                entity_type: "inventory_lots",
                entity_id: &lot.id,
                operation: "update",
                data: &lot_sync,
                device_id: Some(meta.device_id),
                idempotency_key: Some(meta.idempotency_key),
                operation_id: Some(meta.operation_id),
            },
        )?;
        mutated_lot_ids.push(lot.id.clone());
    }

    let after_val = json!({
        "scopeType": input.scope_type,
        "productId": input.product_id,
        "lotId": input.lot_id,
        "providerId": input.provider_id,
        "sanitaryRegistration": sanitary_registration,
        "status": "active",
        "lotCount": lots.len(),
    });
    let meta_val = json!({ "reason": input.reason });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.recall.create",
            resource_type: "pharmacy_recall",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let recall_sync = json!({
        "id": id,
        "scopeType": input.scope_type,
        "productId": input.product_id,
        "lotId": input.lot_id,
        "providerId": input.provider_id,
        "sanitaryRegistration": sanitary_registration,
        "reason": input.reason,
        "status": "active",
        "lotIds": mutated_lot_ids,
        "initiatedAt": clock.now_iso,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_recalls",
            entity_id: &id,
            operation: "create",
            data: &recall_sync,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = CreateRecallResult {
        id,
        status: "active",
        lot_count: lots.len(),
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
pub struct RecallListItemView {
    pub id: String,
    pub scope_type: String,
    pub product_id: Option<String>,
    pub lot_id: Option<String>,
    pub provider_id: Option<String>,
    pub sanitary_registration: Option<String>,
    pub reason: String,
    pub status: String,
    pub initiated_by: String,
    pub initiated_at: String,
    pub closed_at: Option<String>,
    pub product_name: Option<String>,
    pub lot_number: Option<String>,
    pub provider_name: Option<String>,
    pub lot_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallListView {
    pub items: Vec<RecallListItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub fn list_pharmacy_recalls(
    conn: &Connection,
    tenant_id: &str,
    status: Option<&str>,
    requested_page: i64,
    per_page: i64,
) -> Result<RecallListView, PharmacyError> {
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_recalls
         WHERE tenant_id = ?1 AND (?2 IS NULL OR status = ?2)",
        params![tenant_id, status],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT r.id, r.scope_type, r.product_id, r.lot_id, r.provider_id,
                r.sanitary_registration, r.reason, r.status, r.initiated_by,
                r.initiated_at, r.closed_at, p.name, l.lot_number, pr.name,
                (SELECT count(*) FROM pharmacy_recall_lots prl
                 WHERE prl.recall_id = r.id AND prl.tenant_id = ?1)
         FROM pharmacy_recalls r
         LEFT JOIN products p ON p.id = r.product_id AND p.tenant_id = ?1
         LEFT JOIN inventory_lots l ON l.id = r.lot_id AND l.tenant_id = ?1
         LEFT JOIN providers pr ON pr.id = r.provider_id AND pr.tenant_id = ?1
         WHERE r.tenant_id = ?1 AND (?2 IS NULL OR r.status = ?2)
         ORDER BY r.initiated_at DESC, r.id DESC
         LIMIT ?3 OFFSET ?4",
    )?;
    let items = stmt
        .query_map(params![tenant_id, status, per_page, offset], |r| {
            Ok(RecallListItemView {
                id: r.get(0)?,
                scope_type: r.get(1)?,
                product_id: r.get(2)?,
                lot_id: r.get(3)?,
                provider_id: r.get(4)?,
                sanitary_registration: r.get(5)?,
                reason: r.get(6)?,
                status: r.get(7)?,
                initiated_by: r.get(8)?,
                initiated_at: r.get(9)?,
                closed_at: r.get(10)?,
                product_name: r.get(11)?,
                lot_number: r.get(12)?,
                provider_name: r.get(13)?,
                lot_count: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(RecallListView {
        items,
        total,
        page,
        per_page,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallLotDetailView {
    pub lot_id: String,
    pub lot_number: String,
    pub site_id: String,
    pub product_id: String,
    pub product_name: String,
    pub expires_at: Option<String>,
    pub on_hand: f64,
    pub status: String,
    pub previous_status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallDetailView {
    pub id: String,
    pub tenant_id: String,
    pub scope_type: String,
    pub product_id: Option<String>,
    pub lot_id: Option<String>,
    pub provider_id: Option<String>,
    pub sanitary_registration: Option<String>,
    pub reason: String,
    pub status: String,
    pub initiated_by: String,
    pub initiated_at: String,
    pub closed_by: Option<String>,
    pub closed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub product_name: Option<String>,
    pub lot_number: Option<String>,
    pub provider_name: Option<String>,
    pub lots: Vec<RecallLotDetailView>,
    pub lots_total: i64,
    pub lots_page: i64,
    pub lots_per_page: i64,
}

struct RecallHeaderRow {
    id: String,
    tenant_id: String,
    scope_type: String,
    product_id: Option<String>,
    lot_id: Option<String>,
    provider_id: Option<String>,
    sanitary_registration: Option<String>,
    reason: String,
    status: String,
    initiated_by: String,
    initiated_at: String,
    closed_by: Option<String>,
    closed_at: Option<String>,
    created_at: String,
    updated_at: String,
    product_name: Option<String>,
    lot_number: Option<String>,
    provider_name: Option<String>,
}

fn require_pharmacy_recall(
    conn: &Connection,
    tenant_id: &str,
    recall_id: &str,
) -> Result<RecallHeaderRow, PharmacyError> {
    conn.query_row(
        "SELECT r.id, r.tenant_id, r.scope_type, r.product_id, r.lot_id, r.provider_id,
                r.sanitary_registration, r.reason, r.status, r.initiated_by, r.initiated_at,
                r.closed_by, r.closed_at, r.created_at, r.updated_at,
                p.name, l.lot_number, pr.name
         FROM pharmacy_recalls r
         LEFT JOIN products p ON p.id = r.product_id AND p.tenant_id = ?1
         LEFT JOIN inventory_lots l ON l.id = r.lot_id AND l.tenant_id = ?1
         LEFT JOIN providers pr ON pr.id = r.provider_id AND pr.tenant_id = ?1
         WHERE r.id = ?2 AND r.tenant_id = ?1
         LIMIT 1",
        params![tenant_id, recall_id],
        |r| {
            Ok(RecallHeaderRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                scope_type: r.get(2)?,
                product_id: r.get(3)?,
                lot_id: r.get(4)?,
                provider_id: r.get(5)?,
                sanitary_registration: r.get(6)?,
                reason: r.get(7)?,
                status: r.get(8)?,
                initiated_by: r.get(9)?,
                initiated_at: r.get(10)?,
                closed_by: r.get(11)?,
                closed_at: r.get(12)?,
                created_at: r.get(13)?,
                updated_at: r.get(14)?,
                product_name: r.get(15)?,
                lot_number: r.get(16)?,
                provider_name: r.get(17)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| PharmacyError::NotFound {
        error_code: "PHARMACY_RECALL_NOT_FOUND",
        message: "Pharmacy recall not found".to_string(),
        details: None,
    })
}

pub fn get_pharmacy_recall(
    conn: &Connection,
    tenant_id: &str,
    recall_id: &str,
    requested_page: i64,
    per_page: i64,
) -> Result<RecallDetailView, PharmacyError> {
    let header = require_pharmacy_recall(conn, tenant_id, recall_id)?;
    let lots_total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_recall_lots
         WHERE recall_id = ?1 AND tenant_id = ?2",
        params![recall_id, tenant_id],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(lots_total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT l.id, l.lot_number, l.site_id, l.product_id, p.name,
                l.expires_at, l.on_hand, l.status, prl.previous_status
         FROM pharmacy_recall_lots prl
         INNER JOIN inventory_lots l ON l.id = prl.lot_id AND l.tenant_id = ?1
         INNER JOIN products p ON p.id = l.product_id AND p.tenant_id = ?1
         WHERE prl.recall_id = ?2 AND prl.tenant_id = ?1
         ORDER BY p.name ASC, l.lot_number ASC, l.id ASC
         LIMIT ?3 OFFSET ?4",
    )?;
    let lots = stmt
        .query_map(params![tenant_id, recall_id, per_page, offset], |r| {
            Ok(RecallLotDetailView {
                lot_id: r.get(0)?,
                lot_number: r.get(1)?,
                site_id: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                expires_at: r.get(5)?,
                on_hand: r.get(6)?,
                status: r.get(7)?,
                previous_status: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(RecallDetailView {
        id: header.id,
        tenant_id: header.tenant_id,
        scope_type: header.scope_type,
        product_id: header.product_id,
        lot_id: header.lot_id,
        provider_id: header.provider_id,
        sanitary_registration: header.sanitary_registration,
        reason: header.reason,
        status: header.status,
        initiated_by: header.initiated_by,
        initiated_at: header.initiated_at,
        closed_by: header.closed_by,
        closed_at: header.closed_at,
        created_at: header.created_at,
        updated_at: header.updated_at,
        product_name: header.product_name,
        lot_number: header.lot_number,
        provider_name: header.provider_name,
        lots,
        lots_total,
        lots_page: page,
        lots_per_page: per_page,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallAffectedSaleItemView {
    pub sale_id: String,
    pub sale_number: String,
    pub sold_at: String,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub customer_email: Option<String>,
    pub customer_phone: Option<String>,
    pub sale_item_id: String,
    pub product_id: String,
    pub product_name: Option<String>,
    pub lot_id: String,
    pub lot_number: String,
    pub quantity: f64,
    pub customer_identity_restricted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallAffectedSalesView {
    pub items: Vec<RecallAffectedSaleItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub fn list_recall_affected_sales(
    conn: &Connection,
    tenant_id: &str,
    recall_id: &str,
    requested_page: i64,
    per_page: i64,
    include_customer_identity: bool,
    paired_site_id: Option<&str>,
) -> Result<RecallAffectedSalesView, PharmacyError> {
    require_pharmacy_recall(conn, tenant_id, recall_id)?;

    let total: i64 = conn.query_row(
        "SELECT count(DISTINCT sil.sale_item_id || char(0) || sil.lot_id)
         FROM pharmacy_recall_lots prl
         INNER JOIN inventory_lots l ON l.id = prl.lot_id AND l.tenant_id = ?1
         INNER JOIN sale_item_lots sil ON sil.lot_id = l.id AND sil.tenant_id = ?1
         INNER JOIN sale_items si ON si.id = sil.sale_item_id
         INNER JOIN sales s
           ON s.id = si.sale_id AND s.tenant_id = ?1 AND s.status IN ('completed', 'voided')
         WHERE prl.recall_id = ?2
           AND prl.tenant_id = ?1
           AND (
             ?3 IS NULL OR s.cash_session_id IN (
               SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?1 AND cs.site_id = ?3
             )
           )",
        params![tenant_id, recall_id, paired_site_id],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.sale_number, s.created_at, s.customer_id,
                c.name, c.email, c.phone,
                si.id, si.product_id, si.product_name_snapshot,
                l.id, l.lot_number, SUM(sil.quantity)
         FROM pharmacy_recall_lots prl
         INNER JOIN inventory_lots l ON l.id = prl.lot_id AND l.tenant_id = ?1
         INNER JOIN sale_item_lots sil ON sil.lot_id = l.id AND sil.tenant_id = ?1
         INNER JOIN sale_items si ON si.id = sil.sale_item_id
         INNER JOIN sales s
           ON s.id = si.sale_id AND s.tenant_id = ?1 AND s.status IN ('completed', 'voided')
         LEFT JOIN customers c ON c.id = s.customer_id AND c.tenant_id = ?1
         WHERE prl.recall_id = ?2
           AND prl.tenant_id = ?1
           AND (
             ?3 IS NULL OR s.cash_session_id IN (
               SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?1 AND cs.site_id = ?3
             )
           )
         GROUP BY s.id, s.sale_number, s.created_at, s.customer_id,
                  c.name, c.email, c.phone,
                  si.id, si.product_id, si.product_name_snapshot,
                  l.id, l.lot_number
         ORDER BY s.created_at DESC, si.id DESC, l.id DESC
         LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(
            params![tenant_id, recall_id, paired_site_id, per_page, offset],
            |r| {
                let raw_customer_id: Option<String> = r.get(3)?;
                let raw_name: Option<String> = r.get(4)?;
                let raw_email: Option<String> = r.get(5)?;
                let raw_phone: Option<String> = r.get(6)?;
                let restricted = !include_customer_identity && raw_customer_id.is_some();
                Ok(RecallAffectedSaleItemView {
                    sale_id: r.get(0)?,
                    sale_number: r.get(1)?,
                    sold_at: r.get(2)?,
                    customer_id: if include_customer_identity {
                        raw_customer_id
                    } else {
                        None
                    },
                    customer_name: if include_customer_identity {
                        raw_name
                    } else {
                        None
                    },
                    customer_email: if include_customer_identity {
                        raw_email
                    } else {
                        None
                    },
                    customer_phone: if include_customer_identity {
                        raw_phone
                    } else {
                        None
                    },
                    sale_item_id: r.get(7)?,
                    product_id: r.get(8)?,
                    product_name: r.get(9)?,
                    lot_id: r.get(10)?,
                    lot_number: r.get(11)?,
                    quantity: r.get(12)?,
                    customer_identity_restricted: restricted,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(RecallAffectedSalesView {
        items,
        total,
        page,
        per_page,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseRecallResult {
    pub id: String,
    pub status: &'static str,
    pub lots_remain_blocked: bool,
}

pub fn close_pharmacy_recall(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
    reason: &str,
) -> Result<CloseRecallResult, PharmacyError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id, status FROM pharmacy_recalls WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, meta.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((recall_id, status)) = existing else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_RECALL_NOT_FOUND",
            message: "Pharmacy recall not found".to_string(),
            details: None,
        });
    };
    if status != "active" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "Only an active recall can be closed".to_string(),
            details: None,
        });
    }
    let changed = tx.execute(
        "UPDATE pharmacy_recalls
         SET status = 'closed', closed_by = ?1, closed_at = ?2, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = 'active'",
        params![meta.actor_id, now, recall_id, meta.tenant_id],
    )?;
    if changed != 1 {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "The recall changed before it could be closed".to_string(),
            details: None,
        });
    }

    let before_val = json!({ "status": "active" });
    let after_val = json!({ "status": "closed" });
    let meta_val = json!({ "reason": reason, "lotsRemainBlocked": true });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.recall.close",
            resource_type: "pharmacy_recall",
            resource_id: &recall_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": recall_id,
        "status": "closed",
        "closedAt": now,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "pharmacy_recalls",
            entity_id: &recall_id,
            operation: "update",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = CloseRecallResult {
        id: recall_id,
        status: "closed",
        lots_remain_blocked: true,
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

// ============================================================================
// Lot Transitions & Destruction
// ============================================================================

fn resolve_underlying_recall_status(
    conn: &Connection,
    tenant_id: &str,
    lot_id: &str,
) -> Result<Option<String>, DbError> {
    let mut offset = 0_i64;
    loop {
        let page = read_lot_events_page_newest_first(conn, tenant_id, lot_id, offset)?;
        if page.is_empty() {
            return Ok(None);
        }
        let len = page.len() as i64;
        for event in page {
            if event.next_status != "recalled" {
                return Ok(None);
            }
            if event.previous_status.as_deref() == Some("recalled") {
                continue;
            }
            return Ok(event.previous_status);
        }
        if len < 128 {
            return Ok(None);
        }
        offset += len;
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionLotResult {
    pub id: String,
    pub previous_status: String,
    pub status: String,
}

pub fn transition_pharmacy_lot(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    lot_id: &str,
    action: &str,
    reason: &str,
) -> Result<TransitionLotResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    struct LotState {
        id: String,
        site_id: String,
        product_id: String,
        expires_at: Option<String>,
        on_hand: f64,
        status: String,
        sync_version: Option<i64>,
    }

    let lot: Option<LotState> = tx
        .query_row(
            "SELECT l.id, l.site_id, l.product_id, l.expires_at, l.on_hand, l.status, l.sync_version
             FROM inventory_lots l
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = l.product_id AND pp.tenant_id = ?1
             WHERE l.id = ?2 AND l.tenant_id = ?1
             LIMIT 1",
            params![meta.tenant_id, lot_id],
            |r| {
                Ok(LotState {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    expires_at: r.get(3)?,
                    on_hand: r.get(4)?,
                    status: r.get(5)?,
                    sync_version: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(lot) = lot else {
        return Err(PharmacyError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "Pharmacy lot not found".to_string(),
            details: None,
        });
    };

    let active_recall: Option<String> = tx
        .query_row(
            "SELECT r.id
             FROM pharmacy_recall_lots prl
             INNER JOIN pharmacy_recalls r
               ON r.id = prl.recall_id AND r.tenant_id = ?1 AND r.status = 'active'
             WHERE prl.tenant_id = ?1 AND prl.lot_id = ?2
             LIMIT 1",
            params![meta.tenant_id, lot.id],
            |r| r.get(0),
        )
        .optional()?;

    let next_status: &'static str = match action {
        "release" => {
            if (lot.status != "quarantined" && lot.status != "recalled") || active_recall.is_some()
            {
                return Err(PharmacyError::PreconditionFailed {
                    error_code: if active_recall.is_some() {
                        "PHARMACY_RECALL_ACTIVE"
                    } else {
                        "PHARMACY_LOT_STATE_INVALID"
                    },
                    message: "This lot cannot be released".to_string(),
                    details: None,
                });
            }
            if lot.status == "recalled" {
                let underlying = resolve_underlying_recall_status(&tx, meta.tenant_id, &lot.id)?;
                let Some(underlying_status) = underlying.filter(|s| s != "recalled") else {
                    return Err(PharmacyError::PreconditionFailed {
                        error_code: "PHARMACY_LOT_STATE_INVALID",
                        message: "The pre-recall lot state cannot be proven".to_string(),
                        details: None,
                    });
                };
                if underlying_status == "expired"
                    || is_lot_expired_at(
                        lot.expires_at.as_deref(),
                        &clock.now_iso,
                        Some(&clock.business_date),
                    )
                {
                    "expired"
                } else if underlying_status == "quarantined" {
                    "quarantined"
                } else if lot.on_hand > 0.0 {
                    "active"
                } else {
                    "depleted"
                }
            } else if is_lot_expired_at(
                lot.expires_at.as_deref(),
                &clock.now_iso,
                Some(&clock.business_date),
            ) {
                "expired"
            } else if lot.on_hand > 0.0 {
                "active"
            } else {
                "depleted"
            }
        }
        "expiration" => {
            if lot.status == "recalled" {
                return Err(PharmacyError::Conflict {
                    error_code: "PHARMACY_LOT_STATE_INVALID",
                    message: "Recall state takes precedence over expiration".to_string(),
                    details: None,
                });
            }
            "expired"
        }
        _ => {
            if lot.status == "recalled" || lot.status == "expired" {
                return Err(PharmacyError::Conflict {
                    error_code: if lot.status == "recalled" {
                        "PHARMACY_RECALL_ACTIVE"
                    } else {
                        "PHARMACY_LOT_STATE_INVALID"
                    },
                    message: "Recall or expiration state takes precedence over quarantine"
                        .to_string(),
                    details: None,
                });
            }
            "quarantined"
        }
    };

    if next_status == lot.status {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "The requested lot state is already active".to_string(),
            details: None,
        });
    }

    let next_sv = lot.sync_version.unwrap_or(0) + 1;
    let changed = if let Some(sv) = lot.sync_version {
        tx.execute(
            "UPDATE inventory_lots
             SET status = ?1, sync_status = 'pending', sync_version = ?2, updated_at = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7",
            params![
                next_status,
                next_sv,
                clock.now_iso,
                lot.id,
                meta.tenant_id,
                lot.status,
                sv,
            ],
        )?
    } else {
        tx.execute(
            "UPDATE inventory_lots
             SET status = ?1, sync_status = 'pending', sync_version = ?2, updated_at = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL",
            params![
                next_status,
                next_sv,
                clock.now_iso,
                lot.id,
                meta.tenant_id,
                lot.status,
            ],
        )?
    };
    if changed != 1 {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "The lot state changed concurrently".to_string(),
            details: None,
        });
    }

    let event_type = if action == "cold_chain_incident" {
        "cold_chain_incident"
    } else {
        action
    };
    write_inventory_lot_event_in_tx(
        &tx,
        meta,
        &InventoryLotEventSnapshot {
            tenant_id: meta.tenant_id,
            site_id: &lot.site_id,
            product_id: &lot.product_id,
            lot_id: &lot.id,
            event_type,
            previous_status: Some(&lot.status),
            next_status,
            quantity_snapshot: lot.on_hand,
            reason,
            reference_type: None,
            reference_id: None,
            actor_id: meta.actor_id,
            occurred_at: &clock.now_iso,
        },
    )?;

    let before_val = json!({ "status": lot.status });
    let after_val = json!({ "status": next_status });
    let meta_val = json!({ "eventType": event_type, "reason": reason });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.lot.transition",
            resource_type: "inventory_lot",
            resource_id: &lot.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({ "id": lot.id, "status": next_status });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_lots",
            entity_id: &lot.id,
            operation: "update",
            data: &sync_data,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = TransitionLotResult {
        id: lot.id,
        previous_status: lot.status,
        status: next_status.to_string(),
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
pub struct DestroyLotResult {
    pub lot_id: String,
    pub movement_id: String,
    pub destroyed_quantity: f64,
    pub on_hand: f64,
    pub status: String,
}

fn to_inventory_cents_i64(amount: f64) -> Result<i64, PharmacyError> {
    let c = to_cents_i128(amount).ok_or_else(|| PharmacyError::BadRequest {
        error_code: "LOT_COST_INVALID",
        message: "Inventory value exceeds the exact cent range".to_string(),
        details: None,
    })?;
    i64::try_from(c).map_err(|_| PharmacyError::BadRequest {
        error_code: "LOT_COST_INVALID",
        message: "Inventory value overflow".to_string(),
        details: None,
    })
}

pub fn destroy_pharmacy_lot(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    lot_id: &str,
    quantity: f64,
    reason: &str,
) -> Result<DestroyLotResult, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let movement_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    struct DestroyLotRow {
        id: String,
        site_id: String,
        product_id: String,
        lot_number: String,
        on_hand: f64,
        classification: String,
    }
    let lot: Option<DestroyLotRow> = tx
        .query_row(
            "SELECT l.id, l.site_id, l.product_id, l.lot_number, l.on_hand, pp.classification
             FROM inventory_lots l
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = l.product_id AND pp.tenant_id = ?1
             WHERE l.id = ?2 AND l.tenant_id = ?1
             LIMIT 1",
            params![meta.tenant_id, lot_id],
            |r| {
                Ok(DestroyLotRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    on_hand: r.get(4)?,
                    classification: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(lot) = lot else {
        return Err(PharmacyError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "Pharmacy lot not found".to_string(),
            details: None,
        });
    };

    let balance: Option<f64> = tx
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
             LIMIT 1",
            params![meta.tenant_id, lot.site_id, lot.product_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(site_on_hand) = balance.filter(|&v| v.is_finite() && v + QUANTITY_EPSILON >= quantity)
    else {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "The site balance cannot reconcile this lot destruction".to_string(),
            details: Some(json!({
                "lotId": lot.id,
                "siteBalance": balance,
                "requested": quantity,
            })),
        });
    };

    let previous_stock = get_product_stock_total_in_tx(&tx, meta.tenant_id, &lot.product_id)?;
    if !previous_stock.is_finite() || previous_stock + QUANTITY_EPSILON < quantity {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "Tenant stock cannot reconcile this lot destruction".to_string(),
            details: Some(json!({
                "lotId": lot.id,
                "tenantStock": previous_stock,
                "requested": quantity,
            })),
        });
    }

    let previous_on_hand = lot.on_hand;
    let consumed_list = consume_exact_inventory_lots_in_tx(
        &tx,
        meta.tenant_id,
        &lot.site_id,
        &lot.product_id,
        &[ExactLotAllocation {
            lot_id: lot.id.clone(),
            quantity,
        }],
        &clock.now_iso,
        Some(&clock.business_date),
    )?;
    let Some(consumed) = consumed_list.into_iter().next() else {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "The lot destruction did not produce an exact allocation".to_string(),
            details: None,
        });
    };
    let (new_on_hand, new_status): (f64, String) = tx.query_row(
        "SELECT on_hand, status FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        params![lot.id, meta.tenant_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    apply_inventory_balance_delta_full_in_tx(
        &tx,
        meta.tenant_id,
        &lot.site_id,
        &lot.product_id,
        -quantity,
        site_on_hand,
        None,
        true,
        false,
        &clock.now_iso,
    )?;

    let new_stock = round_quantity(previous_stock - quantity, 12);
    let derived_stock = get_product_stock_total_in_tx(&tx, meta.tenant_id, &lot.product_id)?;
    if (derived_stock - new_stock).abs() > QUANTITY_EPSILON {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "Lot destruction did not reconcile the tenant stock rollup".to_string(),
            details: Some(json!({
                "lotId": lot.id,
                "expected": new_stock,
                "actual": derived_stock,
            })),
        });
    }

    let neg_cents = to_inventory_cents_i64(-consumed.total_cost)?;
    let reference = format!("pharmacy-destruction:{}", lot.id);
    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type, inventory_value_delta_cents,
            cogs_value_delta_cents, quantity, previous_stock, new_stock, reference,
            notes, created_by, sync_status, sync_version, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, 'adjustment', ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12
         )",
        params![
            movement_id,
            meta.tenant_id,
            lot.product_id,
            lot.site_id,
            neg_cents,
            quantity,
            previous_stock,
            new_stock,
            reference,
            reason,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    write_inventory_lot_event_in_tx(
        &tx,
        meta,
        &InventoryLotEventSnapshot {
            tenant_id: meta.tenant_id,
            site_id: &lot.site_id,
            product_id: &lot.product_id,
            lot_id: &lot.id,
            event_type: "destruction",
            previous_status: Some(&consumed.source_status),
            next_status: &new_status,
            quantity_snapshot: new_on_hand,
            reason,
            reference_type: Some("inventory_movement"),
            reference_id: Some(&movement_id),
            actor_id: meta.actor_id,
            occurred_at: &clock.now_iso,
        },
    )?;

    if lot.classification == "controlled" {
        let fne_auth = find_effective_fne_authorization(
            &tx,
            meta.tenant_id,
            Some(&lot.site_id),
            &clock.country_code,
            &clock.business_date,
        )?;
        append_fne_ledger_entry_in_tx(
            &tx,
            &FneLedgerScope {
                tenant_id: meta.tenant_id,
                site_id: &lot.site_id,
                product_id: &lot.product_id,
                business_date: &clock.business_date,
                actor_id: meta.actor_id,
                occurred_at: &clock.now_iso,
            },
            &FneLedgerMovement {
                lot_id: Some(&lot.id),
                lot_number: Some(&lot.lot_number),
                movement_type: "destruction",
                quantity_delta: -quantity,
                fne_authorization_id: fne_auth.as_ref().map(|a| a.id.as_str()),
                sale_id: None,
                evidence_id: None,
                retained_formula_digest: None,
                notes: Some(reason),
            },
        )?;
    }

    let before_val = json!({
        "onHand": previous_on_hand,
        "status": consumed.source_status,
    });
    let after_val = json!({
        "onHand": new_on_hand,
        "status": new_status,
    });
    let meta_val = json!({
        "movementId": movement_id,
        "quantity": quantity,
        "reason": reason,
        "inventoryValueDeltaCents": neg_cents,
        "cogsValueDeltaCents": neg_cents,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.lot.destroy",
            resource_type: "inventory_lot",
            resource_id: &lot.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let lot_sync = json!({
        "id": lot.id,
        "onHand": new_on_hand,
        "status": new_status,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_lots",
            entity_id: &lot.id,
            operation: "update",
            data: &lot_sync,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;
    let mov_sync = json!({
        "id": movement_id,
        "inventoryValueDeltaCents": neg_cents,
        "cogsValueDeltaCents": neg_cents,
        "productId": lot.product_id,
        "siteId": lot.site_id,
        "quantity": quantity,
        "reference": "pharmacy-destruction",
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &movement_id,
            operation: "create",
            data: &mov_sync,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = DestroyLotResult {
        lot_id: lot.id,
        movement_id,
        destroyed_quantity: quantity,
        on_hand: new_on_hand,
        status: new_status,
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

// ============================================================================
// Regulated Lot Fractionation
// ============================================================================

#[derive(Debug, Clone)]
pub struct FractionateLotInput {
    pub source_lot_id: String,
    pub target_product_id: String,
    pub source_quantity: f64,
    pub target_quantity: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FractionateLotResult {
    pub id: String,
    pub source_lot_id: String,
    pub source_on_hand: f64,
    pub target_lot_id: String,
    pub target_on_hand: f64,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub sanitary_registration: Option<String>,
    pub transferred_value_cents: i64,
}

fn classification_rank(cls: &str) -> i32 {
    match cls {
        "otc" => 0,
        "prescription" => 1,
        "controlled" => 2,
        _ => -1,
    }
}

pub fn fractionate_pharmacy_lot(
    conn: &mut Connection,
    meta: &PharmacyCommandMeta<'_>,
    anchor: Option<&AuditAnchorKey>,
    input: &FractionateLotInput,
) -> Result<FractionateLotResult, PharmacyError> {
    let units_per_source = round_quantity(input.target_quantity / input.source_quantity, 6);
    if !units_per_source.is_finite() || units_per_source <= 0.0 {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Fractionation ratio (targetQuantity / sourceQuantity) is out of range"
                .to_string(),
            details: None,
        });
    }

    let clock = resolve_tenant_business_clock(conn, meta.tenant_id, Utc::now())?;
    let fractionation_id = nanoid_21();
    let source_movement_id = nanoid_21();
    let target_movement_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, meta.tenant_id, &clock, Utc::now())?;

    struct SourceLot {
        id: String,
        site_id: String,
        product_id: String,
        lot_number: String,
        expires_at: Option<String>,
        on_hand: f64,
        status: String,
    }
    let source_lot: Option<SourceLot> = tx
        .query_row(
            "SELECT id, site_id, product_id, lot_number, expires_at, on_hand, status
             FROM inventory_lots
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![input.source_lot_id, meta.tenant_id],
            |r| {
                Ok(SourceLot {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    product_id: r.get(2)?,
                    lot_number: r.get(3)?,
                    expires_at: r.get(4)?,
                    on_hand: r.get(5)?,
                    status: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(source_lot) = source_lot else {
        return Err(PharmacyError::NotFound {
            error_code: "LOT_NOT_FOUND",
            message: "Source pharmacy lot not found".to_string(),
            details: None,
        });
    };

    if meta.site_id != Some(source_lot.site_id.as_str()) {
        return Err(PharmacyError::Forbidden {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Source lot does not belong to the active operating site".to_string(),
            details: None,
        });
    }

    let active_site: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![source_lot.site_id, meta.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if active_site.is_none() {
        return Err(PharmacyError::BadRequest {
            error_code: "AUTHORITY_SITE_NOT_FOUND",
            message: "Operating site is inactive or not found".to_string(),
            details: None,
        });
    }

    if source_lot.product_id == input.target_product_id {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Target medicine SKU must differ from the source SKU".to_string(),
            details: None,
        });
    }
    if source_lot.status != "active" {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "Only active lots can be fractionated".to_string(),
            details: Some(json!({ "lotId": source_lot.id, "status": source_lot.status })),
        });
    }
    if is_lot_expired_at(
        source_lot.expires_at.as_deref(),
        &clock.now_iso,
        Some(&clock.business_date),
    ) {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "Expired lots cannot be fractionated".to_string(),
            details: Some(json!({
                "lotId": source_lot.id,
                "expiresAt": source_lot.expires_at,
            })),
        });
    }

    let active_recall: Option<String> = tx
        .query_row(
            "SELECT prl.recall_id
             FROM pharmacy_recall_lots prl
             INNER JOIN pharmacy_recalls r
               ON r.id = prl.recall_id AND r.tenant_id = ?1 AND r.status = 'active'
             WHERE prl.tenant_id = ?1 AND prl.lot_id = ?2
             LIMIT 1",
            params![meta.tenant_id, source_lot.id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(recall_id) = active_recall {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_RECALL_ACTIVE",
            message: "A lot under an active recall cannot be fractionated".to_string(),
            details: Some(json!({ "lotId": source_lot.id, "recallId": recall_id })),
        });
    }

    struct FracProfile {
        product_id: String,
        is_active: bool,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        active_ingredient: Option<String>,
        concentration: Option<String>,
        dosage_form: Option<String>,
        sanitary_registration: Option<String>,
        sanitary_registration_normalized: Option<String>,
        registration_expires_at: Option<String>,
        classification: String,
        presentation: Option<String>,
        doses_per_pack: Option<i64>,
    }
    let profiles: Vec<FracProfile> = {
        let mut stmt = tx.prepare_cached(
            "SELECT p.id, p.is_active, p.tracks_stock, p.tracks_lots, p.tracks_serials,
                    pp.active_ingredient, pp.concentration, pp.dosage_form,
                    pp.sanitary_registration, pp.sanitary_registration_normalized,
                    pp.registration_expires_at, pp.classification, pp.presentation,
                    pp.doses_per_pack
             FROM products p
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?1
             WHERE p.tenant_id = ?1 AND p.id IN (?2, ?3)",
        )?;
        stmt.query_map(
            params![
                meta.tenant_id,
                source_lot.product_id,
                input.target_product_id
            ],
            |r| {
                Ok(FracProfile {
                    product_id: r.get(0)?,
                    is_active: r.get::<_, Option<bool>>(1)? == Some(true),
                    tracks_stock: r.get::<_, i64>(2)? != 0,
                    tracks_lots: r.get::<_, i64>(3)? != 0,
                    tracks_serials: r.get::<_, i64>(4)? != 0,
                    active_ingredient: r.get(5)?,
                    concentration: r.get(6)?,
                    dosage_form: r.get(7)?,
                    sanitary_registration: r.get(8)?,
                    sanitary_registration_normalized: r.get(9)?,
                    registration_expires_at: r.get(10)?,
                    classification: r.get(11)?,
                    presentation: r.get(12)?,
                    doses_per_pack: r.get(13)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?
    };

    let source_profile = profiles
        .iter()
        .find(|p| p.product_id == source_lot.product_id)
        .ok_or_else(|| PharmacyError::NotFound {
            error_code: "PHARMACY_PRODUCT_PROFILE_REQUIRED",
            message: "Both source and target products must carry a pharmacy medicine profile"
                .to_string(),
            details: None,
        })?;
    let target_profile = profiles
        .iter()
        .find(|p| p.product_id == input.target_product_id)
        .ok_or_else(|| PharmacyError::NotFound {
            error_code: "PHARMACY_PRODUCT_PROFILE_REQUIRED",
            message: "Both source and target products must carry a pharmacy medicine profile"
                .to_string(),
            details: None,
        })?;

    if !source_profile.is_active || !target_profile.is_active {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Both source and target medicines must be active".to_string(),
            details: None,
        });
    }
    if !source_profile.tracks_stock
        || !source_profile.tracks_lots
        || source_profile.tracks_serials
        || !target_profile.tracks_stock
        || !target_profile.tracks_lots
        || target_profile.tracks_serials
    {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_PRODUCT_LOT_TRACKING_REQUIRED",
            message: "Fractionation requires lot-tracked medicine SKUs without serial tracking"
                .to_string(),
            details: None,
        });
    }

    let same_ing = pharmacy_equivalence_key(source_profile.active_ingredient.as_deref()).is_some()
        && pharmacy_equivalence_key(source_profile.active_ingredient.as_deref())
            == pharmacy_equivalence_key(target_profile.active_ingredient.as_deref());
    let same_conc = pharmacy_equivalence_key(source_profile.concentration.as_deref()).is_some()
        && pharmacy_equivalence_key(source_profile.concentration.as_deref())
            == pharmacy_equivalence_key(target_profile.concentration.as_deref());
    let same_form = pharmacy_equivalence_key(source_profile.dosage_form.as_deref()).is_some()
        && pharmacy_equivalence_key(source_profile.dosage_form.as_deref())
            == pharmacy_equivalence_key(target_profile.dosage_form.as_deref());
    if !same_ing || !same_conc || !same_form {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message:
                "Source and target SKUs must match in active ingredient, concentration, and dosage form"
                    .to_string(),
            details: None,
        });
    }

    let source_doses = resolve_doses_per_pack(
        source_profile.doses_per_pack,
        source_profile.presentation.as_deref(),
    );
    let target_doses = resolve_doses_per_pack(
        target_profile.doses_per_pack,
        target_profile.presentation.as_deref(),
    );
    let (Some(sd), Some(td)) = (source_doses, target_doses) else {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_DOSES_MISMATCH",
            message: "Source and target SKUs must declare their doses per pack to fractionate"
                .to_string(),
            details: None,
        });
    };
    let source_total_doses = round_quantity(input.source_quantity * sd as f64, 6);
    let target_total_doses = round_quantity(input.target_quantity * td as f64, 6);
    if (source_total_doses - target_total_doses).abs() > QUANTITY_EPSILON {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_DOSES_MISMATCH",
            message: "Target quantity must hold exactly the doses of the source quantity"
                .to_string(),
            details: Some(json!({
                "sourceTotalDoses": source_total_doses,
                "targetTotalDoses": target_total_doses,
            })),
        });
    }

    let Some(ref src_reg_norm) = source_profile
        .sanitary_registration_normalized
        .as_ref()
        .filter(|s| !s.is_empty())
    else {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Source and target SKUs must carry the same non-empty sanitary registration"
                .to_string(),
            details: None,
        });
    };
    if target_profile.sanitary_registration_normalized.as_deref() != Some(src_reg_norm.as_str()) {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Source and target SKUs must carry the same non-empty sanitary registration"
                .to_string(),
            details: None,
        });
    }
    if (source_profile.registration_expires_at.is_some()
        && is_calendar_date_expired(
            source_profile.registration_expires_at.as_deref(),
            &clock.business_date,
        ))
        || (target_profile.registration_expires_at.is_some()
            && is_calendar_date_expired(
                target_profile.registration_expires_at.as_deref(),
                &clock.business_date,
            ))
    {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_PRODUCT_REGISTRATION_EXPIRED",
            message: "Cannot fractionate a medicine with an expired sanitary registration"
                .to_string(),
            details: None,
        });
    }
    if classification_rank(&target_profile.classification)
        != classification_rank(&source_profile.classification)
    {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_FRACTIONATION_INVALID",
            message: "Source and target SKUs must share the same regulatory classification"
                .to_string(),
            details: None,
        });
    }

    let active_scope_recall: Option<String> = tx
        .query_row(
            "SELECT id
             FROM pharmacy_recalls
             WHERE tenant_id = ?1
               AND status = 'active'
               AND (
                 (scope_type = 'product' AND product_id IN (?2, ?3))
                 OR (scope_type = 'sanitary_registration' AND sanitary_registration = ?4)
               )
             LIMIT 1",
            params![
                meta.tenant_id,
                source_lot.product_id,
                target_profile.product_id,
                src_reg_norm,
            ],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(recall_id) = active_scope_recall {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_RECALL_ACTIVE",
            message: "Cannot fractionate into or from a medicine covered by an active recall"
                .to_string(),
            details: Some(json!({ "recallId": recall_id })),
        });
    }

    let existing_target_lot: Option<(String, String)> = tx
        .query_row(
            "SELECT id, status
             FROM inventory_lots
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 AND lot_number = ?4
             LIMIT 1",
            params![
                meta.tenant_id,
                source_lot.site_id,
                target_profile.product_id,
                source_lot.lot_number,
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((tl_id, tl_status)) = existing_target_lot
        && matches!(tl_status.as_str(), "recalled" | "quarantined" | "expired")
    {
        return Err(PharmacyError::Conflict {
            error_code: if tl_status == "recalled" {
                "PHARMACY_RECALL_ACTIVE"
            } else {
                "PHARMACY_LOT_STATE_INVALID"
            },
            message:
                "Target lot is in a non-sellable custody state and cannot receive fractionated stock"
                    .to_string(),
            details: Some(json!({ "targetLotId": tl_id, "status": tl_status })),
        });
    }

    let fne_auth = if source_profile.classification == "controlled" {
        find_effective_fne_authorization(
            &tx,
            meta.tenant_id,
            Some(&source_lot.site_id),
            &clock.country_code,
            &clock.business_date,
        )?
    } else {
        None
    };
    if source_profile.classification == "controlled" && fne_auth.is_none() {
        return Err(PharmacyError::Forbidden {
            error_code: "PHARMACY_CONTROLLED_NOT_ENABLED",
            message:
                "Controlled medicines require an active FNE authorization before fractionation"
                    .to_string(),
            details: None,
        });
    }

    let source_balance: Option<f64> = tx
        .query_row(
            "SELECT on_hand FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
             LIMIT 1",
            params![meta.tenant_id, source_lot.site_id, source_lot.product_id],
            |r| r.get(0),
        )
        .optional()?;
    let previous_source_stock =
        get_product_stock_total_in_tx(&tx, meta.tenant_id, &source_lot.product_id)?;
    let previous_target_stock =
        get_product_stock_total_in_tx(&tx, meta.tenant_id, &target_profile.product_id)?;
    let Some(src_bal) = source_balance.filter(|&v| {
        v.is_finite()
            && v + QUANTITY_EPSILON >= input.source_quantity
            && previous_source_stock + QUANTITY_EPSILON >= input.source_quantity
    }) else {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "Site balance cannot satisfy this fractionation quantity".to_string(),
            details: None,
        });
    };

    // 1. Consume exact source lot quantity
    let previous_source_on_hand = source_lot.on_hand;
    let consumed_list = consume_exact_inventory_lots_in_tx(
        &tx,
        meta.tenant_id,
        &source_lot.site_id,
        &source_lot.product_id,
        &[ExactLotAllocation {
            lot_id: source_lot.id.clone(),
            quantity: input.source_quantity,
        }],
        &clock.now_iso,
        Some(&clock.business_date),
    )?;
    let Some(consumed) = consumed_list.into_iter().next() else {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "Source lot consumption failed during fractionation".to_string(),
            details: None,
        });
    };

    apply_inventory_balance_delta_full_in_tx(
        &tx,
        meta.tenant_id,
        &source_lot.site_id,
        &source_lot.product_id,
        -input.source_quantity,
        src_bal,
        None,
        true,
        false,
        &clock.now_iso,
    )?;

    let transferred_value_cents = to_inventory_cents_i64(consumed.total_cost)?;
    let new_source_stock =
        get_product_stock_total_in_tx(&tx, meta.tenant_id, &source_lot.product_id)?;
    let frac_ref = format!("pharmacy-fractionation:{fractionation_id}");

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type, inventory_value_delta_cents,
            cogs_value_delta_cents, quantity, previous_stock, new_stock, reference,
            notes, created_by, sync_status, sync_version, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, 'transformation', ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12
         )",
        params![
            source_movement_id,
            meta.tenant_id,
            source_lot.product_id,
            source_lot.site_id,
            -transferred_value_cents,
            -input.source_quantity,
            previous_source_stock,
            new_source_stock,
            frac_ref,
            input.reason,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    // 2. Receive exact target lot preserving lotNumber, expiresAt, and cent-exact totalCost
    let target_unit_cost = round_money(consumed.total_cost / input.target_quantity);
    let target_notes = format!("Fraccionado desde lote {}", source_lot.lot_number);
    let received_target = receive_inventory_lot_in_tx(
        &tx,
        &ReceiveInventoryLotParams {
            tenant_id: meta.tenant_id,
            site_id: &source_lot.site_id,
            product_id: &target_profile.product_id,
            lot_number: &source_lot.lot_number,
            expires_at: source_lot.expires_at.as_deref(),
            quantity: input.target_quantity,
            unit_cost: target_unit_cost,
            total_cost: Some(consumed.total_cost),
            notes: Some(&target_notes),
            incoming_status: None,
            require_exact_expiry: true,
            now: &clock.now_iso,
            business_date: Some(&clock.business_date),
        },
    )?;

    apply_inventory_balance_delta_full_in_tx(
        &tx,
        meta.tenant_id,
        &source_lot.site_id,
        &target_profile.product_id,
        input.target_quantity,
        0.0,
        None,
        true,
        false,
        &clock.now_iso,
    )?;
    let new_target_stock =
        get_product_stock_total_in_tx(&tx, meta.tenant_id, &target_profile.product_id)?;

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id, type, inventory_value_delta_cents,
            cogs_value_delta_cents, quantity, previous_stock, new_stock, reference,
            notes, created_by, sync_status, sync_version, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, 'transformation', ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12
         )",
        params![
            target_movement_id,
            meta.tenant_id,
            target_profile.product_id,
            source_lot.site_id,
            transferred_value_cents,
            input.target_quantity,
            previous_target_stock,
            new_target_stock,
            frac_ref,
            input.reason,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    write_inventory_lot_event_in_tx(
        &tx,
        meta,
        &InventoryLotEventSnapshot {
            tenant_id: meta.tenant_id,
            site_id: &source_lot.site_id,
            product_id: &target_profile.product_id,
            lot_id: &received_target.lot_id,
            event_type: "activation",
            previous_status: received_target.previous_status.as_deref(),
            next_status: &received_target.status,
            quantity_snapshot: received_target.on_hand,
            reason: &input.reason,
            reference_type: Some("pharmacy_lot_fractionation"),
            reference_id: Some(&fractionation_id),
            actor_id: meta.actor_id,
            occurred_at: &clock.now_iso,
        },
    )?;

    let sanitary_registration = source_profile
        .sanitary_registration
        .clone()
        .or_else(|| target_profile.sanitary_registration.clone());

    tx.execute(
        "INSERT INTO pharmacy_lot_fractionations (
            id, tenant_id, site_id, source_product_id, source_lot_id,
            target_product_id, target_lot_id, source_quantity, target_quantity,
            units_per_source, source_lot_number, target_lot_number, expires_at,
            sanitary_registration, transferred_value_cents, source_movement_id,
            target_movement_id, reason, actor_id, occurred_at, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?19
         )",
        params![
            fractionation_id,
            meta.tenant_id,
            source_lot.site_id,
            source_lot.product_id,
            source_lot.id,
            target_profile.product_id,
            received_target.lot_id,
            input.source_quantity,
            input.target_quantity,
            units_per_source,
            source_lot.lot_number,
            source_lot.expires_at,
            sanitary_registration,
            transferred_value_cents,
            source_movement_id,
            target_movement_id,
            input.reason,
            meta.actor_id,
            clock.now_iso,
        ],
    )?;

    if source_profile.classification == "controlled"
        && let Some(ref fne) = fne_auth
    {
        append_fne_ledger_entry_in_tx(
            &tx,
            &FneLedgerScope {
                tenant_id: meta.tenant_id,
                site_id: &source_lot.site_id,
                product_id: &source_lot.product_id,
                business_date: &clock.business_date,
                actor_id: meta.actor_id,
                occurred_at: &clock.now_iso,
            },
            &FneLedgerMovement {
                lot_id: Some(&source_lot.id),
                lot_number: Some(&source_lot.lot_number),
                movement_type: "fractionation_out",
                quantity_delta: -input.source_quantity,
                fne_authorization_id: Some(&fne.id),
                sale_id: None,
                evidence_id: None,
                retained_formula_digest: None,
                notes: Some(&input.reason),
            },
        )?;
        append_fne_ledger_entry_in_tx(
            &tx,
            &FneLedgerScope {
                tenant_id: meta.tenant_id,
                site_id: &source_lot.site_id,
                product_id: &target_profile.product_id,
                business_date: &clock.business_date,
                actor_id: meta.actor_id,
                occurred_at: &clock.now_iso,
            },
            &FneLedgerMovement {
                lot_id: Some(&received_target.lot_id),
                lot_number: Some(&source_lot.lot_number),
                movement_type: "fractionation_in",
                quantity_delta: input.target_quantity,
                fne_authorization_id: Some(&fne.id),
                sale_id: None,
                evidence_id: None,
                retained_formula_digest: None,
                notes: Some(&input.reason),
            },
        )?;
    }

    let source_new_on_hand: f64 = tx.query_row(
        "SELECT on_hand FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        params![source_lot.id, meta.tenant_id],
        |r| r.get(0),
    )?;

    let before_val = json!({
        "sourceLotId": source_lot.id,
        "sourceOnHand": previous_source_on_hand,
    });
    let after_val = json!({
        "sourceLotId": source_lot.id,
        "sourceOnHand": source_new_on_hand,
        "targetLotId": received_target.lot_id,
        "targetOnHand": received_target.on_hand,
        "lotNumber": source_lot.lot_number,
        "expiresAt": source_lot.expires_at,
        "transferredValueCents": transferred_value_cents,
    });
    let meta_val = json!({
        "sourceProductId": source_lot.product_id,
        "targetProductId": target_profile.product_id,
        "sourceQuantity": input.source_quantity,
        "targetQuantity": input.target_quantity,
        "sanitaryRegistration": sanitary_registration,
        "reason": input.reason,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: meta.tenant_id,
            actor_id: meta.actor_id,
            action: "pharmacy.lot.fractionate",
            resource_type: "pharmacy_lot_fractionation",
            resource_id: &fractionation_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let updated_source_lot =
        row_payload_in_tx(&tx, "inventory_lots", meta.tenant_id, &source_lot.id)?;
    let updated_target_lot = row_payload_in_tx(
        &tx,
        "inventory_lots",
        meta.tenant_id,
        &received_target.lot_id,
    )?;
    let source_mov_payload = json!({
        "id": source_movement_id,
        "tenantId": meta.tenant_id,
        "productId": source_lot.product_id,
        "siteId": source_lot.site_id,
        "type": "transformation",
        "inventoryValueDeltaCents": -transferred_value_cents,
        "cogsValueDeltaCents": -transferred_value_cents,
        "quantity": -input.source_quantity,
        "previousStock": previous_source_stock,
        "newStock": new_source_stock,
        "reference": frac_ref,
        "notes": input.reason,
        "createdBy": meta.actor_id,
        "syncStatus": "pending",
        "syncVersion": 1,
        "createdAt": clock.now_iso,
    });
    let target_mov_payload = json!({
        "id": target_movement_id,
        "tenantId": meta.tenant_id,
        "productId": target_profile.product_id,
        "siteId": source_lot.site_id,
        "type": "transformation",
        "inventoryValueDeltaCents": transferred_value_cents,
        "cogsValueDeltaCents": transferred_value_cents,
        "quantity": input.target_quantity,
        "previousStock": previous_target_stock,
        "newStock": new_target_stock,
        "reference": frac_ref,
        "notes": input.reason,
        "createdBy": meta.actor_id,
        "syncStatus": "pending",
        "syncVersion": 1,
        "createdAt": clock.now_iso,
    });

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_lots",
            entity_id: &source_lot.id,
            operation: "update",
            data: &updated_source_lot,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_lots",
            entity_id: &received_target.lot_id,
            operation: if received_target.created {
                "create"
            } else {
                "update"
            },
            data: &updated_target_lot,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &source_movement_id,
            operation: "create",
            data: &source_mov_payload,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_movements",
            entity_id: &target_movement_id,
            operation: "create",
            data: &target_mov_payload,
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;

    let result = FractionateLotResult {
        id: fractionation_id,
        source_lot_id: source_lot.id,
        source_on_hand: source_new_on_hand,
        target_lot_id: received_target.lot_id,
        target_on_hand: received_target.on_hand,
        lot_number: source_lot.lot_number,
        expires_at: source_lot.expires_at,
        sanitary_registration,
        transferred_value_cents,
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
pub struct FractionationListItemView {
    pub id: String,
    pub site_id: String,
    pub source_product_id: String,
    pub source_lot_id: String,
    pub target_product_id: String,
    pub target_lot_id: String,
    pub source_quantity: f64,
    pub target_quantity: f64,
    pub units_per_source: f64,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub sanitary_registration: Option<String>,
    pub transferred_value_cents: i64,
    pub reason: String,
    pub actor_name: String,
    pub occurred_at: String,
    pub source_product_name: String,
    pub source_product_sku: String,
    pub target_product_name: String,
    pub target_product_sku: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FractionationsListView {
    pub items: Vec<FractionationListItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

pub fn list_pharmacy_fractionations(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    requested_page: i64,
    per_page: i64,
) -> Result<FractionationsListView, PharmacyError> {
    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_lot_fractionations
         WHERE tenant_id = ?1 AND (?2 IS NULL OR site_id = ?2)",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    struct FracRow {
        id: String,
        site_id: String,
        source_product_id: String,
        source_lot_id: String,
        target_product_id: String,
        target_lot_id: String,
        source_quantity: f64,
        target_quantity: f64,
        units_per_source: f64,
        lot_number: String,
        expires_at: Option<String>,
        sanitary_registration: Option<String>,
        transferred_value_cents: i64,
        reason: String,
        actor_name: String,
        occurred_at: String,
    }
    let mut stmt = conn.prepare_cached(
        "SELECT f.id, f.site_id, f.source_product_id, f.source_lot_id,
                f.target_product_id, f.target_lot_id, f.source_quantity, f.target_quantity,
                f.units_per_source, f.source_lot_number, f.expires_at, f.sanitary_registration,
                f.transferred_value_cents, f.reason, u.name, f.occurred_at
         FROM pharmacy_lot_fractionations f
         INNER JOIN users u ON u.id = f.actor_id AND u.tenant_id = ?1
         WHERE f.tenant_id = ?1 AND (?2 IS NULL OR f.site_id = ?2)
         ORDER BY f.occurred_at DESC
         LIMIT ?3 OFFSET ?4",
    )?;
    let rows: Vec<FracRow> = stmt
        .query_map(params![tenant_id, site_id, per_page, offset], |r| {
            Ok(FracRow {
                id: r.get(0)?,
                site_id: r.get(1)?,
                source_product_id: r.get(2)?,
                source_lot_id: r.get(3)?,
                target_product_id: r.get(4)?,
                target_lot_id: r.get(5)?,
                source_quantity: r.get(6)?,
                target_quantity: r.get(7)?,
                units_per_source: r.get(8)?,
                lot_number: r.get(9)?,
                expires_at: r.get(10)?,
                sanitary_registration: r.get(11)?,
                transferred_value_cents: r.get(12)?,
                reason: r.get(13)?,
                actor_name: r.get(14)?,
                occurred_at: r.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut prod_ids_set = HashSet::new();
    for r in &rows {
        prod_ids_set.insert(r.source_product_id.clone());
        prod_ids_set.insert(r.target_product_id.clone());
    }
    let mut prod_map: HashMap<String, (String, String)> = HashMap::new();
    if !prod_ids_set.is_empty() {
        let ids_vec: Vec<String> = prod_ids_set.into_iter().collect();
        let ids_json = serde_json::to_string(&ids_vec).unwrap_or_else(|_| "[]".to_string());
        let mut p_stmt = conn.prepare_cached(
            "SELECT id, name, sku FROM products
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        for pair in p_stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })? {
            let (pid, info) = pair?;
            prod_map.insert(pid, info);
        }
    }

    let items = rows
        .into_iter()
        .map(|row| {
            let (src_name, src_sku) = prod_map
                .get(&row.source_product_id)
                .cloned()
                .unwrap_or_else(|| (row.source_product_id.clone(), String::new()));
            let (tgt_name, tgt_sku) = prod_map
                .get(&row.target_product_id)
                .cloned()
                .unwrap_or_else(|| (row.target_product_id.clone(), String::new()));
            FractionationListItemView {
                id: row.id,
                site_id: row.site_id,
                source_product_id: row.source_product_id,
                source_lot_id: row.source_lot_id,
                target_product_id: row.target_product_id,
                target_lot_id: row.target_lot_id,
                source_quantity: row.source_quantity,
                target_quantity: row.target_quantity,
                units_per_source: row.units_per_source,
                lot_number: row.lot_number,
                expires_at: row.expires_at,
                sanitary_registration: row.sanitary_registration,
                transferred_value_cents: row.transferred_value_cents,
                reason: row.reason,
                actor_name: row.actor_name,
                occurred_at: row.occurred_at,
                source_product_name: src_name,
                source_product_sku: src_sku,
                target_product_name: tgt_name,
                target_product_sku: tgt_sku,
            }
        })
        .collect();

    Ok(FractionationsListView {
        items,
        total,
        page,
        per_page,
    })
}

// Keep unused imports silent if needed.
#[allow(dead_code)]
fn _tx_anchor(_: &Transaction<'_>, _: &Value) {}
