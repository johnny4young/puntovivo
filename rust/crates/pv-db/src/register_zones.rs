//! Tenant register-zone overrides stored under `tenants.settings.registerZones`,
//! matching `packages/shared/src/register-zones.ts` and `trpc/routers/registerZones.ts`.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::{DbError, now_iso_utc};

/// Switchable register zones in canonical matrix order.
pub const SWITCHABLE_REGISTER_ZONE_IDS: &[&str] = &[
    "quick-keys",
    "weight-value",
    "credit",
    "promos-parked",
    "pharmacy-lot",
    "units-cut",
    "quote-delivery",
    "tables",
    "tip-split",
];

pub fn is_switchable_register_zone(zone_id: &str) -> bool {
    SWITCHABLE_REGISTER_ZONE_IDS.contains(&zone_id)
}

/// Returns the default enabled flag for `zone_id` under `business_type`.
pub fn default_register_zone_enabled(business_type: Option<&str>, zone_id: &str) -> bool {
    match business_type {
        Some("retail") | Some("butchery") => {
            matches!(
                zone_id,
                "quick-keys" | "weight-value" | "credit" | "promos-parked"
            )
        }
        Some("pharmacy") => matches!(zone_id, "promos-parked" | "pharmacy-lot"),
        Some("hardware") | Some("wholesale") => {
            matches!(
                zone_id,
                "credit" | "promos-parked" | "units-cut" | "quote-delivery"
            )
        }
        Some("restaurant") => matches!(zone_id, "quick-keys" | "tables" | "tip-split"),
        Some("quickservice") => matches!(zone_id, "quick-keys" | "tip-split"),
        // Without a recognized profile, every zone stays enabled.
        _ => true,
    }
}

pub fn sanitize_register_zone_overrides(raw: Option<&Value>) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let Some(Value::Object(map)) = raw else {
        return out;
    };
    for &zone in SWITCHABLE_REGISTER_ZONE_IDS {
        if let Some(Value::Bool(enabled)) = map.get(zone) {
            out.insert(zone.to_string(), *enabled);
        }
    }
    out
}

pub fn resolve_register_zone(
    business_type: Option<&str>,
    overrides: &BTreeMap<String, bool>,
    zone_id: &str,
) -> bool {
    overrides
        .get(zone_id)
        .copied()
        .unwrap_or_else(|| default_register_zone_enabled(business_type, zone_id))
}

fn overrides_to_json(overrides: &BTreeMap<String, bool>) -> Value {
    let mut map = Map::new();
    for &zone in SWITCHABLE_REGISTER_ZONE_IDS {
        if let Some(&val) = overrides.get(zone) {
            map.insert(zone.to_string(), Value::Bool(val));
        }
    }
    Value::Object(map)
}

pub fn set_register_zone_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    zone_id: &str,
    enabled: bool,
) -> Result<Value, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();

    let parsed = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let business_type = parsed
        .as_ref()
        .and_then(|v| v.get("businessType"))
        .and_then(Value::as_str);
    let stored =
        sanitize_register_zone_overrides(parsed.as_ref().and_then(|v| v.get("registerZones")));
    let was_enabled = resolve_register_zone(business_type, &stored, zone_id);
    let follows_profile = default_register_zone_enabled(business_type, zone_id) == enabled;

    let desired_stored = if follows_profile { None } else { Some(enabled) };
    if stored.get(zone_id).copied() == desired_stored {
        tx.commit()?;
        return Ok(json!({ "overrides": overrides_to_json(&stored) }));
    }

    let mut overrides = stored;
    if follows_profile {
        overrides.remove(zone_id);
    } else {
        overrides.insert(zone_id.to_string(), enabled);
    }

    let overrides_val = overrides_to_json(&overrides);
    let overrides_json = overrides_val.to_string();
    let now = now_iso_utc();

    tx.execute(
        "UPDATE tenants
         SET settings = json_set(COALESCE(settings, '{}'), '$.registerZones', json(?1)),
             updated_at = ?2
         WHERE id = ?3",
        params![overrides_json, now, tenant_id],
    )?;

    if was_enabled != enabled {
        let before = json!({ "enabled": was_enabled });
        let after = json!({ "enabled": enabled });
        let metadata = json!({ "followsProfile": follows_profile });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "register_zone.toggle",
                resource_type: "tenant_register_zone",
                resource_id: zone_id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&metadata),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    }

    tx.commit()?;
    Ok(json!({ "overrides": overrides_val }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_sanitization_match_shared_matrix() {
        assert!(default_register_zone_enabled(Some("retail"), "quick-keys"));
        assert!(!default_register_zone_enabled(Some("retail"), "tables"));
        assert!(default_register_zone_enabled(
            Some("pharmacy"),
            "pharmacy-lot"
        ));
        assert!(default_register_zone_enabled(None, "tables"));

        let cleaned = sanitize_register_zone_overrides(Some(&json!({
            "quick-keys": false,
            "command-bar": false,
            "unknown": true
        })));
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned.get("quick-keys"), Some(&false));
    }
}
