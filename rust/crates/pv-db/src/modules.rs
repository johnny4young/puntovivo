//! Tenant module activation manifest and resolver mirroring
//! `packages/server/src/services/modules/manifest.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use crate::DbError;

#[derive(Debug, Clone, Copy)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub default_enabled: bool,
    pub admin_visibility_role: &'static str,
    pub i18n_key: &'static str,
    pub is_core: bool,
    pub available: bool,
}

pub const MODULES_MANIFEST: &[ModuleDescriptor] = &[
    ModuleDescriptor {
        id: "copilot",
        default_enabled: true,
        admin_visibility_role: "admin",
        i18n_key: "copilot",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "operations-center",
        default_enabled: true,
        admin_visibility_role: "admin",
        i18n_key: "operationsCenter",
        is_core: true,
        available: true,
    },
    ModuleDescriptor {
        id: "quotations",
        default_enabled: true,
        admin_visibility_role: "admin",
        i18n_key: "quotations",
        is_core: true,
        available: true,
    },
    ModuleDescriptor {
        id: "anomaly-detection",
        default_enabled: true,
        admin_visibility_role: "admin",
        i18n_key: "anomalyDetection",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "semantic-search",
        default_enabled: true,
        admin_visibility_role: "admin",
        i18n_key: "semanticSearch",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "pos-touch",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "posTouch",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "kds",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "kds",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "customer-display",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "customerDisplay",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "mobile-waiter",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "mobileWaiter",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "companion",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "companion",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "events-api",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "eventsApi",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "dine-in",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "dineIn",
        is_core: false,
        available: true,
    },
    ModuleDescriptor {
        id: "delivery",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "delivery",
        is_core: false,
        available: true,
    },
];

pub fn resolve_modules_state(raw_settings: Option<&str>) -> Map<String, Value> {
    let stored = raw_settings
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("modules").cloned())
        .and_then(|v| v.as_object().cloned());

    let mut out = Map::new();
    for desc in MODULES_MANIFEST {
        let enabled = if !desc.available {
            false
        } else {
            stored
                .as_ref()
                .and_then(|m| m.get(desc.id))
                .and_then(Value::as_bool)
                .unwrap_or(desc.default_enabled)
        };
        out.insert(desc.id.to_string(), Value::Bool(enabled));
    }
    out
}

pub fn get_effective_modules(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Map<String, Value>, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(resolve_modules_state(raw.as_deref()))
}

pub fn is_module_active_for_tenant(
    conn: &Connection,
    tenant_id: &str,
    module_id: &str,
) -> Result<bool, DbError> {
    let resolved = get_effective_modules(conn, tenant_id)?;
    Ok(resolved
        .get(module_id)
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_module_defaults_and_overrides() {
        let defaults = resolve_modules_state(None);
        assert_eq!(
            defaults.get("quotations").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(defaults.get("kds").and_then(Value::as_bool), Some(false));
        assert_eq!(
            defaults.get("companion").and_then(Value::as_bool),
            Some(false)
        );

        let custom = resolve_modules_state(Some(r#"{"modules":{"kds":true,"quotations":false}}"#));
        assert_eq!(custom.get("kds").and_then(Value::as_bool), Some(true));
        assert_eq!(
            custom.get("quotations").and_then(Value::as_bool),
            Some(false)
        );
    }
}
