//! Installation-local first-run setup boundary (`auth.setupStatus`, `auth.completeSetup`).
//!
//! Mirrors `packages/server/src/services/installation/setup.ts`:
//! fresh databases hold an ephemeral 256-bit capability token owned by the
//! process; completed or adopted databases fail closed.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::auth_recovery::{HashedRecoveryCodeEntry, record_password_changed_at_in_tx};
use crate::modules::{MODULES_MANIFEST, resolve_preset_patch};
use crate::{DbError, nanoid_21, now_iso_utc};

const MIGRATION_0125: &str = "0125_unique_product_barcodes";
const FINISH_ID_PREFIX: &str = "0125_unique_product_barcodes:finished:";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupCountryDto {
    pub code: String,
    pub name_en: String,
    pub name_es: String,
    pub currency_code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationSetupStatus {
    pub required: bool,
    pub countries: Vec<SetupCountryDto>,
}

#[derive(Debug)]
pub enum InstallationSetupError {
    AlreadyCompleted,
    TokenInvalid,
    Busy,
    CountryInvalid,
    Db(DbError),
}

impl From<DbError> for InstallationSetupError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for InstallationSetupError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Clone)]
pub struct CompleteInstallationParams<'a> {
    pub owner_name: &'a str,
    pub email: &'a str,
    pub password_hash: &'a str,
    pub business_name: &'a str,
    pub site_name: &'a str,
    pub country_code: &'a str,
    pub preset_id: &'a str,
    pub recovery_entries: &'a [HashedRecoveryCodeEntry],
}

#[derive(Debug)]
struct ControllerInner {
    marker_exists: bool,
    token: Option<[u8; 32]>,
    hashing: bool,
    attempts: u32,
    window_started_at: Instant,
}

/// Process-owned installation capability. Only privileged launchers may read
/// `get_token`; HTTP handlers only inspect `get_status` and validate a presented token.
#[derive(Debug)]
pub struct InstallationSetupController {
    inner: Mutex<ControllerInner>,
}

/// RAII guard that releases the setup hashing slot on drop even if an async
/// request is cancelled mid-hash or before the final transaction runs.
pub struct SetupHashingGuard {
    controller: Arc<InstallationSetupController>,
    completed: bool,
}

impl SetupHashingGuard {
    pub fn mark_completed(&mut self) {
        self.completed = true;
    }
}

impl Drop for SetupHashingGuard {
    fn drop(&mut self) {
        self.controller.release_hashing_slot(self.completed);
    }
}

impl Drop for InstallationSetupController {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(mut tok) = guard.token.take()
        {
            tok.fill(0);
        }
    }
}

fn has_business_identity(conn: &Connection) -> Result<bool, DbError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM tenants
             UNION ALL SELECT 1 FROM users
             UNION ALL SELECT 1 FROM companies
             UNION ALL SELECT 1 FROM sites
             LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn marker_table_exists(conn: &Connection) -> Result<bool, DbError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'installation_setup' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn is_pending_in_db(conn: &Connection, marker_exists: bool) -> Result<bool, DbError> {
    if !marker_exists {
        return Ok(false);
    }
    let completed_at: Option<Option<String>> = conn
        .query_row(
            "SELECT completed_at FROM installation_setup WHERE id = 'local' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(None) = completed_at else {
        return Ok(false);
    };
    Ok(!has_business_identity(conn)?)
}

impl InstallationSetupController {
    /// For a process that must not create the first business: setup reads as not available.
    pub fn closed() -> Self {
        Self::with_token(false, None)
    }

    fn with_token(marker_exists: bool, token: Option<[u8; 32]>) -> Self {
        Self {
            inner: Mutex::new(ControllerInner {
                marker_exists,
                token,
                hashing: false,
                attempts: 0,
                window_started_at: Instant::now(),
            }),
        }
    }

    pub fn init(conn: &Connection) -> Result<Self, DbError> {
        let marker_exists = marker_table_exists(conn)?;
        if marker_exists && has_business_identity(conn)? {
            let now = now_iso_utc();
            conn.execute(
                "UPDATE installation_setup
                 SET completed_at = ?1, completion_kind = 'adopted'
                 WHERE id = 'local' AND completed_at IS NULL",
                params![now],
            )?;
        }
        let token = if is_pending_in_db(conn, marker_exists)? {
            let mut bytes = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut bytes);
            Some(bytes)
        } else {
            None
        };
        Ok(Self::with_token(marker_exists, token))
    }

    pub fn is_pending(&self, conn: &Connection) -> Result<bool, DbError> {
        let (marker_exists, has_token) = {
            let guard = self.inner.lock().expect("installation setup lock");
            (guard.marker_exists, guard.token.is_some())
        };
        if !has_token {
            return Ok(false);
        }
        is_pending_in_db(conn, marker_exists)
    }

    /// Read from the database on every call: Fastify may migrate or complete it after startup.
    pub fn is_settled(conn: &Connection) -> Result<bool, DbError> {
        Ok(marker_table_exists(conn)? && !is_pending_in_db(conn, true)?)
    }

    pub fn get_status(&self, conn: &Connection) -> Result<InstallationSetupStatus, DbError> {
        let required = self.is_pending(conn)?;
        if !required {
            return Ok(InstallationSetupStatus {
                required: false,
                countries: Vec::new(),
            });
        }
        let mut stmt = conn.prepare(
            "SELECT code, name_en, name_es, default_currency_code
             FROM country_catalog
             ORDER BY name_es ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SetupCountryDto {
                code: r.get(0)?,
                name_en: r.get(1)?,
                name_es: r.get(2)?,
                currency_code: r.get(3)?,
            })
        })?;
        let mut countries = Vec::new();
        for row in rows {
            countries.push(row?);
        }
        Ok(InstallationSetupStatus {
            required: true,
            countries,
        })
    }

    pub fn get_token(&self, conn: &Connection) -> Result<Option<String>, DbError> {
        let (marker_exists, token) = {
            let guard = self.inner.lock().expect("installation setup lock");
            (guard.marker_exists, guard.token)
        };
        let Some(bytes) = token else {
            return Ok(None);
        };
        if !is_pending_in_db(conn, marker_exists)? {
            return Ok(None);
        }
        Ok(Some(hex::encode(bytes)))
    }

    /// Validates presented capability token, enforces the 5/min & single-hash guard,
    /// verifies the requested country exists, and reserves the hashing slot.
    pub fn begin_complete(
        self: &Arc<Self>,
        conn: &Connection,
        presented_hex: &str,
        country_code: &str,
    ) -> Result<SetupHashingGuard, InstallationSetupError> {
        let mut guard = self.inner.lock().expect("installation setup lock");
        let Some(expected) = guard.token else {
            return Err(InstallationSetupError::AlreadyCompleted);
        };
        if !is_pending_in_db(conn, guard.marker_exists)? {
            return Err(InstallationSetupError::AlreadyCompleted);
        }
        let Ok(presented_bytes) = hex::decode(presented_hex) else {
            return Err(InstallationSetupError::TokenInvalid);
        };
        if presented_bytes.len() != expected.len()
            || !bool::from(expected.ct_eq(presented_bytes.as_slice()))
        {
            return Err(InstallationSetupError::TokenInvalid);
        }
        if guard.window_started_at.elapsed() >= Duration::from_secs(60) {
            guard.attempts = 0;
            guard.window_started_at = Instant::now();
        }
        if guard.hashing || guard.attempts >= 5 {
            return Err(InstallationSetupError::Busy);
        }
        let country_exists: Option<String> = conn
            .query_row(
                "SELECT code FROM country_catalog WHERE code = ?1 LIMIT 1",
                params![country_code],
                |r| r.get(0),
            )
            .optional()?;
        if country_exists.is_none() {
            return Err(InstallationSetupError::CountryInvalid);
        }
        guard.attempts += 1;
        guard.hashing = true;
        drop(guard);
        Ok(SetupHashingGuard {
            controller: Arc::clone(self),
            completed: false,
        })
    }

    pub fn release_hashing_slot(&self, completed: bool) {
        let mut guard = self.inner.lock().expect("installation setup lock");
        guard.hashing = false;
        if completed && let Some(mut tok) = guard.token.take() {
            tok.fill(0);
        }
    }

    pub fn complete_in_tx(
        &self,
        tx: &Transaction<'_>,
        anchor_key: Option<&AuditAnchorKey>,
        params: &CompleteInstallationParams<'_>,
    ) -> Result<(), InstallationSetupError> {
        let (marker_exists, has_token) = {
            let guard = self.inner.lock().expect("installation setup lock");
            (guard.marker_exists, guard.token.is_some())
        };
        if !has_token || !is_pending_in_db(tx, marker_exists)? {
            return Err(InstallationSetupError::AlreadyCompleted);
        }

        let country: Option<(String, String, String, Option<String>)> = tx
            .query_row(
                "SELECT code, default_currency_code, general_locale, tax_id_types_hint
                 FROM country_catalog WHERE code = ?1 LIMIT 1",
                params![params.country_code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((country_code, default_currency_code, general_locale, tax_id_types_hint)) =
            country
        else {
            return Err(InstallationSetupError::CountryInvalid);
        };

        let now = now_iso_utc();
        let tenant_id = nanoid_21();
        let owner_id = nanoid_21();
        let company_id = nanoid_21();
        let site_id = nanoid_21();

        let mut modules_map = Map::new();
        for desc in MODULES_MANIFEST {
            modules_map.insert(desc.id.to_string(), Value::Bool(desc.is_core));
        }
        if let Some(patch) = resolve_preset_patch(params.preset_id) {
            for (k, v) in patch {
                modules_map.insert((*k).to_string(), Value::Bool(*v));
            }
        }
        let settings_json = json!({
            "businessType": params.preset_id,
            "modules": Value::Object(modules_map),
        })
        .to_string();

        tx.execute(
            "INSERT INTO tenants (id, name, slug, default_currency_code, settings, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
            params![
                tenant_id,
                params.business_name,
                format!("business-{}", tenant_id.to_lowercase()),
                default_currency_code,
                settings_json,
                now,
            ],
        )?;

        tx.execute(
            "INSERT INTO users (id, tenant_id, name, email, password_hash, role, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'admin', 1, ?6, ?6)",
            params![
                owner_id,
                tenant_id,
                params.owner_name,
                params.email,
                params.password_hash,
                now,
            ],
        )?;

        record_password_changed_at_in_tx(tx, &owner_id, &tenant_id, &now, false)?;

        // Seed initial unconfirmed recovery codes.
        tx.execute(
            "DELETE FROM account_recovery_codes WHERE user_id = ?1 AND tenant_id = ?2",
            params![owner_id, tenant_id],
        )?;
        for entry in params.recovery_entries {
            tx.execute(
                "INSERT INTO account_recovery_codes
                 (id, user_id, tenant_id, code_hash, kind, created_at, confirmed_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, 'standard', ?5, NULL, NULL)",
                params![entry.id, owner_id, tenant_id, entry.code_hash, now],
            )?;
        }

        tx.execute(
            "INSERT INTO companies (id, tenant_id, name, email, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![
                company_id,
                tenant_id,
                params.business_name,
                params.email,
                now
            ],
        )?;

        tx.execute(
            "INSERT INTO sites (id, tenant_id, company_id, name, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)",
            params![site_id, tenant_id, company_id, params.site_name, now],
        )?;

        tx.execute(
            "INSERT INTO tenant_locale_settings (tenant_id, country_code, updated_at)
             VALUES (?1, ?2, ?3)",
            params![tenant_id, country_code, now],
        )?;

        let is_es = general_locale == "es";
        let default_units = [
            (
                if is_es { "Unidad" } else { "Unit" },
                "UN",
                "count",
                "EA",
                1.0,
            ),
            (
                if is_es { "Kilogramo" } else { "Kilogram" },
                "kg",
                "mass",
                "KGM",
                1000.0,
            ),
            (
                if is_es { "Gramo" } else { "Gram" },
                "g",
                "mass",
                "GRM",
                1.0,
            ),
            (
                if is_es { "Litro" } else { "Liter" },
                "L",
                "volume",
                "LTR",
                1000.0,
            ),
            (
                if is_es { "Metro" } else { "Meter" },
                "m",
                "length",
                "MTR",
                1.0,
            ),
        ];
        for (name, abbr, dimension, std_code, ref_factor) in default_units {
            tx.execute(
                "INSERT INTO units
                 (id, tenant_id, name, abbreviation, dimension, standard_code, reference_factor, is_active, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
                params![nanoid_21(), tenant_id, name, abbr, dimension, std_code, ref_factor, now],
            )?;
        }

        if country_code == "CO" {
            let co_rates = [
                ("IVA 19%", 19.0, "iva"),
                ("IVA 5%", 5.0, "iva"),
                ("IVA 0% (Exento)", 0.0, "iva"),
                ("INC 8%", 8.0, "inc"),
            ];
            for (name, rate, kind) in co_rates {
                tx.execute(
                    "INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                    params![nanoid_21(), tenant_id, name, rate, kind, now],
                )?;
            }
        }

        for (doc_type, prefix) in [
            ("sale", "POS-"),
            ("purchase", "COMP-"),
            ("order", "PED-"),
            ("quotation", "COT-"),
        ] {
            tx.execute(
                "INSERT INTO sequentials (id, tenant_id, site_id, document_type, prefix, current_value, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6)",
                params![nanoid_21(), tenant_id, site_id, doc_type, prefix, now],
            )?;
        }

        seed_customer_reference_catalogs_in_tx(
            tx,
            &tenant_id,
            &country_code,
            is_es,
            tax_id_types_hint.as_deref(),
            &now,
        )?;

        let completed = tx.execute(
            "UPDATE installation_setup
             SET completed_at = ?1, completion_kind = 'owner_claim'
             WHERE id = 'local' AND completed_at IS NULL",
            params![now],
        )?;
        if completed != 1 {
            return Err(InstallationSetupError::AlreadyCompleted);
        }

        let after_snap = json!({
            "siteId": site_id,
            "businessType": params.preset_id,
            "countryCode": country_code,
        });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id: &tenant_id,
                actor_id: &owner_id,
                action: "installation.owner_created",
                resource_type: "tenant",
                resource_id: &tenant_id,
                before: None,
                after: Some(&after_snap),
                metadata: None,
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;

        record_migration_finish_proof_in_tx(tx, anchor_key, &tenant_id, &owner_id)?;
        Ok(())
    }
}

fn seed_customer_reference_catalogs_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    country_code: &str,
    is_es: bool,
    tax_id_types_hint: Option<&str>,
    now: &str,
) -> Result<(), DbError> {
    let mut fiscal_stmt = tx.prepare(
        "SELECT abbr, name_es, name_en
         FROM fiscal_identification_types
         WHERE country_code = ?1",
    )?;
    let fiscal_rows: Vec<(String, String)> = fiscal_stmt
        .query_map(params![country_code], |r| {
            let abbr: String = r.get(0)?;
            let name_es: String = r.get(1)?;
            let name_en: String = r.get(2)?;
            Ok((abbr, if is_es { name_es } else { name_en }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(fiscal_stmt);

    let identification: Vec<(String, String)> = if !fiscal_rows.is_empty() {
        fiscal_rows
    } else if let Some(raw_hint) = tax_id_types_hint {
        serde_json::from_str::<Vec<String>>(raw_hint)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.clone(), c))
            .collect()
    } else {
        Vec::new()
    };

    for (code, name) in identification {
        tx.execute(
            "INSERT OR IGNORE INTO identification_types
             (id, tenant_id, code, name, description, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, ?5)",
            params![nanoid_21(), tenant_id, code, name, now],
        )?;
    }

    let person_rows: &[(&str, &str)] = if is_es {
        &[
            ("natural", "Persona natural"),
            ("juridica", "Persona jurídica"),
        ]
    } else {
        &[("natural", "Natural person"), ("juridica", "Legal entity")]
    };
    for (code, name) in person_rows {
        tx.execute(
            "INSERT OR IGNORE INTO person_types
             (id, tenant_id, code, name, description, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, ?5)",
            params![nanoid_21(), tenant_id, code, name, now],
        )?;
    }

    if country_code == "CO" {
        for (code, name) in [
            ("48", "Responsable de IVA"),
            ("49", "No responsable de IVA"),
        ] {
            tx.execute(
                "INSERT OR IGNORE INTO regime_types
                 (id, tenant_id, code, name, description, is_active, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, ?5)",
                params![nanoid_21(), tenant_id, code, name, now],
            )?;
        }
    }

    Ok(())
}

fn record_migration_finish_proof_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<(), DbError> {
    let mut stmt = tx.prepare(
        "SELECT id FROM audit_logs
         WHERE tenant_id = ?1 AND substr(id, 1, ?2) = ?3
         ORDER BY id ASC",
    )?;
    let tampered: Vec<String> = stmt
        .query_map(
            params![tenant_id, FINISH_ID_PREFIX.len() as i64, FINISH_ID_PREFIX],
            |r| r.get(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut meta = Map::new();
    meta.insert("source".to_string(), json!("migration"));
    meta.insert("migration".to_string(), json!(MIGRATION_0125));
    if !tampered.is_empty() {
        meta.insert("tamperedIds".to_string(), json!(tampered));
    }
    let meta_val = Value::Object(meta);
    let proof_id = format!("{FINISH_ID_PREFIX}{tenant_id}:{}", nanoid_21());
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "data_migration.finished",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: None,
            after: None,
            metadata: Some(&meta_val),
            operation_id: None,
            id: Some(&proof_id),
            created_at: None,
        },
    )?;
    Ok(())
}
