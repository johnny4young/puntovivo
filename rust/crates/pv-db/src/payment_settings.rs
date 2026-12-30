//! Payment provider rail settings (`paymentSettings.{getAll,updateRail}`).

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::companies::read_tenant_settings_json;
use crate::{DbError, now_iso_utc};

pub const PROVIDER_RAIL_IDS: &[&str] = &[
    "wompi",
    "bold",
    "epayco",
    "mercado_pago",
    "nequi",
    "daviplata",
];

#[derive(Debug, Clone, Copy)]
pub struct CredentialFieldDescriptor {
    pub key: &'static str,
    pub required: bool,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct RailManifest {
    pub rail_id: &'static str,
    pub label: &'static str,
    pub country_focus: &'static [&'static str],
    pub live_integration: bool,
    pub fields: &'static [CredentialFieldDescriptor],
}

const WOMPI_FIELDS: &[CredentialFieldDescriptor] = &[
    CredentialFieldDescriptor {
        key: "publicKey",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "privateKey",
        required: true,
        sensitive: true,
    },
];
const BOLD_FIELDS: &[CredentialFieldDescriptor] = &[
    CredentialFieldDescriptor {
        key: "apiKey",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "secret",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "merchantId",
        required: true,
        sensitive: true,
    },
];
const EPAYCO_FIELDS: &[CredentialFieldDescriptor] = &[
    CredentialFieldDescriptor {
        key: "customerId",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "publicKey",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "privateKey",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "pKey",
        required: true,
        sensitive: true,
    },
];
const MERCADO_PAGO_FIELDS: &[CredentialFieldDescriptor] = &[CredentialFieldDescriptor {
    key: "accessToken",
    required: true,
    sensitive: true,
}];
const WALLET_KEY_MERCHANT_FIELDS: &[CredentialFieldDescriptor] = &[
    CredentialFieldDescriptor {
        key: "apiKey",
        required: true,
        sensitive: true,
    },
    CredentialFieldDescriptor {
        key: "merchantId",
        required: true,
        sensitive: true,
    },
];

pub const RAIL_MANIFESTS: &[RailManifest] = &[
    RailManifest {
        rail_id: "wompi",
        label: "Wompi",
        country_focus: &["CO"],
        live_integration: false,
        fields: WOMPI_FIELDS,
    },
    RailManifest {
        rail_id: "bold",
        label: "Bold",
        country_focus: &["CO"],
        live_integration: false,
        fields: BOLD_FIELDS,
    },
    RailManifest {
        rail_id: "epayco",
        label: "ePayco",
        country_focus: &["CO"],
        live_integration: false,
        fields: EPAYCO_FIELDS,
    },
    RailManifest {
        rail_id: "mercado_pago",
        label: "Mercado Pago",
        country_focus: &["AR", "BR", "CL", "CO", "MX", "PE", "UY"],
        live_integration: false,
        fields: MERCADO_PAGO_FIELDS,
    },
    RailManifest {
        rail_id: "nequi",
        label: "Nequi",
        country_focus: &["CO"],
        live_integration: false,
        fields: WALLET_KEY_MERCHANT_FIELDS,
    },
    RailManifest {
        rail_id: "daviplata",
        label: "Daviplata",
        country_focus: &["CO"],
        live_integration: false,
        fields: WALLET_KEY_MERCHANT_FIELDS,
    },
];

pub fn find_rail_manifest(rail_id: &str) -> Option<&'static RailManifest> {
    RAIL_MANIFESTS.iter().find(|m| m.rail_id == rail_id)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRailCredentialView {
    pub key: &'static str,
    pub value: String,
    pub has_stored_value: bool,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRailValidationIssue {
    pub code: &'static str,
    pub message: String,
    pub field: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRailValidationResult {
    pub ok: bool,
    pub issues: Vec<PaymentRailValidationIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRailSettingsEntry {
    pub rail_id: &'static str,
    pub label: &'static str,
    pub country_focus: &'static [&'static str],
    pub live_integration: bool,
    pub credentials: Vec<PaymentRailCredentialView>,
    pub validation: PaymentRailValidationResult,
}

#[derive(Debug)]
pub enum PaymentSettingsError {
    UnknownField {
        rail_id: String,
        unknown_key: String,
    },
    InvalidRail {
        rail_id: String,
    },
    Db(DbError),
}

impl From<DbError> for PaymentSettingsError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for PaymentSettingsError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub fn mask_credential_value(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let utf16_len: usize = value.encode_utf16().count();
    if utf16_len <= 4 {
        return "••••".to_string();
    }
    let tail: String = value
        .chars()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("••••••••{tail}")
}

fn read_rail_credentials(settings: &Value, manifest: &RailManifest) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(creds) = settings
        .get("payments")
        .and_then(Value::as_object)
        .and_then(|p| p.get(manifest.rail_id))
        .and_then(Value::as_object)
        .and_then(|r| r.get("credentials"))
        .and_then(Value::as_object)
    else {
        return out;
    };
    for field in manifest.fields {
        if let Some(raw) = creds.get(field.key).and_then(Value::as_str)
            && !raw.trim().is_empty()
        {
            out.insert(field.key.to_string(), raw.to_string());
        }
    }
    out
}

fn build_rail_entry(settings: &Value, manifest: &RailManifest) -> PaymentRailSettingsEntry {
    let stored = read_rail_credentials(settings, manifest);
    let mut credentials = Vec::with_capacity(manifest.fields.len());
    let mut issues = Vec::new();
    for field in manifest.fields {
        let raw = stored.get(field.key).map(String::as_str).unwrap_or("");
        let has_stored_value = !raw.is_empty();
        let value = if field.sensitive {
            mask_credential_value(raw)
        } else {
            raw.to_string()
        };
        credentials.push(PaymentRailCredentialView {
            key: field.key,
            value,
            has_stored_value,
            sensitive: field.sensitive,
        });
        if field.required && !has_stored_value {
            issues.push(PaymentRailValidationIssue {
                code: "PAYMENT_CREDENTIAL_MISSING",
                message: format!(
                    "Required credential {} is not configured for {}",
                    field.key, manifest.rail_id
                ),
                field: field.key,
            });
        }
    }
    PaymentRailSettingsEntry {
        rail_id: manifest.rail_id,
        label: manifest.label,
        country_focus: manifest.country_focus,
        live_integration: manifest.live_integration,
        credentials,
        validation: PaymentRailValidationResult {
            ok: issues.is_empty(),
            issues,
        },
    }
}

pub fn get_all_payment_rail_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<PaymentRailSettingsEntry>, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    Ok(RAIL_MANIFESTS
        .iter()
        .map(|m| build_rail_entry(&settings, m))
        .collect())
}

pub fn update_payment_rail_settings_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    rail_id: &str,
    patch: &BTreeMap<String, Option<String>>,
) -> Result<PaymentRailSettingsEntry, PaymentSettingsError> {
    let Some(manifest) = find_rail_manifest(rail_id) else {
        return Err(PaymentSettingsError::InvalidRail {
            rail_id: rail_id.to_string(),
        });
    };

    for key in patch.keys() {
        if !manifest.fields.iter().any(|f| f.key == key) {
            return Err(PaymentSettingsError::UnknownField {
                rail_id: rail_id.to_string(),
                unknown_key: key.clone(),
            });
        }
    }

    let existing = read_tenant_settings_json(tx, tenant_id)?;
    let mut base = existing.as_object().cloned().unwrap_or_default();
    let mut payments_branch = base
        .get("payments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut rail_branch = payments_branch
        .get(rail_id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut creds_branch = rail_branch
        .get("credentials")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    for (key, val) in patch {
        match val {
            None => {
                creds_branch.remove(key);
            }
            Some(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    creds_branch.remove(key);
                } else {
                    creds_branch.insert(key.clone(), Value::String(trimmed.to_string()));
                }
            }
        }
    }

    rail_branch.insert("credentials".to_string(), Value::Object(creds_branch));
    payments_branch.insert(rail_id.to_string(), Value::Object(rail_branch));
    base.insert("payments".to_string(), Value::Object(payments_branch));
    let next_settings = Value::Object(Map::from_iter(base));
    let serialized =
        serde_json::to_string(&next_settings).map_err(DbError::InvalidTenantSettings)?;
    let now = now_iso_utc();

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![serialized, now, tenant_id],
    )?;

    Ok(build_rail_entry(&next_settings, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_short_and_long_credentials() {
        assert_eq!(mask_credential_value(""), "");
        assert_eq!(mask_credential_value("1234"), "••••");
        assert_eq!(mask_credential_value("pub_test_abc123"), "••••••••123");
    }
}
