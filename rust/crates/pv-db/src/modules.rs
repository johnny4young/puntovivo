//! Tenant module activation manifest, presets, and mutation repository mirroring
//! `packages/server/src/services/modules/{manifest,presets}.ts` and
//! `packages/server/src/trpc/routers/modules.ts`.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::{DbError, now_iso_utc};

#[derive(Debug)]
pub enum ModuleWriteError {
    BadRequest {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for ModuleWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ModuleWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

pub const VERTICAL_PRESET_IDS: &[&str] = &[
    "retail",
    "restaurant",
    "quickservice",
    "wholesale",
    "hardware",
    "butchery",
    "pharmacy",
];

pub fn resolve_preset_patch(preset_id: &str) -> Option<&'static [(&'static str, bool)]> {
    match preset_id {
        "retail" | "pharmacy" => Some(&[
            ("operations-center", true),
            ("quotations", false),
            ("pos-touch", false),
            ("kds", false),
            ("customer-display", false),
            ("mobile-waiter", false),
            ("dine-in", false),
            ("delivery", false),
        ]),
        "restaurant" => Some(&[
            ("operations-center", true),
            ("quotations", false),
            ("pos-touch", true),
            ("kds", true),
            ("customer-display", false),
            ("mobile-waiter", true),
            ("dine-in", true),
            ("delivery", false),
        ]),
        "quickservice" => Some(&[
            ("operations-center", true),
            ("quotations", false),
            ("pos-touch", true),
            ("kds", true),
            ("customer-display", false),
            ("mobile-waiter", false),
            ("dine-in", false),
            ("delivery", false),
        ]),
        "wholesale" | "hardware" => Some(&[
            ("operations-center", true),
            ("quotations", true),
            ("pos-touch", false),
            ("kds", false),
            ("customer-display", false),
            ("mobile-waiter", false),
            ("dine-in", false),
            ("delivery", false),
        ]),
        "butchery" => Some(&[
            ("operations-center", true),
            ("quotations", false),
            ("pos-touch", true),
            ("kds", false),
            ("customer-display", false),
            ("mobile-waiter", false),
            ("dine-in", false),
            ("delivery", false),
        ]),
        _ => None,
    }
}

pub fn find_module_descriptor(module_id: &str) -> Option<&'static ModuleDescriptor> {
    MODULES_MANIFEST.iter().find(|d| d.id == module_id)
}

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
        id: "dine-in",
        default_enabled: false,
        admin_visibility_role: "admin",
        i18n_key: "dineIn",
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

fn resolve_configured_modules_state(
    stored: Option<&Map<String, Value>>,
) -> HashMap<&'static str, bool> {
    let mut out = HashMap::with_capacity(MODULES_MANIFEST.len());
    for desc in MODULES_MANIFEST {
        let enabled = stored
            .and_then(|m| m.get(desc.id))
            .and_then(Value::as_bool)
            .unwrap_or(desc.default_enabled);
        out.insert(desc.id, enabled);
    }
    out
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleListItem {
    pub id: &'static str,
    pub i18n_key: &'static str,
    pub admin_visibility_role: &'static str,
    pub default_enabled: bool,
    pub enabled: bool,
    pub is_explicit: bool,
    pub customized: bool,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleListResponse {
    pub business_type: Option<String>,
    pub modules: Vec<ModuleListItem>,
}

pub fn list_modules(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
) -> Result<ModuleListResponse, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let blob: Option<Value> = raw.as_deref().and_then(|s| serde_json::from_str(s).ok());
    let stored = blob
        .as_ref()
        .and_then(|v| v.get("modules"))
        .and_then(Value::as_object);
    let configured = resolve_configured_modules_state(stored);

    let business_type = blob
        .as_ref()
        .and_then(|v| v.get("businessType"))
        .and_then(Value::as_str)
        .filter(|bt| VERTICAL_PRESET_IDS.contains(bt))
        .map(ToString::to_string);

    let mut baseline: HashMap<&'static str, bool> = HashMap::new();
    if let Some(ref bt) = business_type {
        for desc in MODULES_MANIFEST {
            baseline.insert(desc.id, desc.is_core);
        }
        if let Some(patch) = resolve_preset_patch(bt) {
            for &(id, val) in patch {
                baseline.insert(id, val);
            }
        }
    }

    let role = match actor_role {
        "admin" | "manager" | "cashier" | "viewer" => actor_role,
        _ => "viewer",
    };

    let mut modules = Vec::new();
    for desc in MODULES_MANIFEST {
        let visible = match desc.admin_visibility_role {
            "admin" => role == "admin",
            "manager" => role == "admin" || role == "manager",
            _ => role != "viewer",
        };
        if !visible {
            continue;
        }
        let is_explicit = stored
            .and_then(|m| m.get(desc.id))
            .is_some_and(Value::is_boolean);
        let enabled = configured
            .get(desc.id)
            .copied()
            .unwrap_or(desc.default_enabled);
        let expected = baseline
            .get(desc.id)
            .copied()
            .unwrap_or(desc.default_enabled);
        modules.push(ModuleListItem {
            id: desc.id,
            i18n_key: desc.i18n_key,
            admin_visibility_role: desc.admin_visibility_role,
            default_enabled: desc.default_enabled,
            enabled,
            is_explicit,
            customized: enabled != expected,
            available: desc.available,
        });
    }

    Ok(ModuleListResponse {
        business_type,
        modules,
    })
}

fn assert_dine_in_can_be_disabled(
    tx: &Transaction<'_>,
    tenant_id: &str,
) -> Result<(), ModuleWriteError> {
    let open_service: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_services WHERE tenant_id = ?1 AND status = 'open' LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let table_draft: Option<String> = tx
        .query_row(
            "SELECT id FROM sales WHERE tenant_id = ?1 AND status = 'draft' AND table_id IS NOT NULL LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if open_service.is_some() || table_draft.is_some() {
        return Err(ModuleWriteError::Conflict {
            error_code: "RESTAURANT_MODULE_HAS_OPEN_WORK",
            message: "Settle or cancel every table check before disabling dine-in",
        });
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModuleActiveResult {
    pub module_id: String,
    pub enabled: bool,
    pub changed: bool,
}

pub fn set_module_active_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: Option<&str>,
    module_id: &str,
    enabled: bool,
) -> Result<SetModuleActiveResult, ModuleWriteError> {
    let Some(descriptor) = find_module_descriptor(module_id) else {
        return Err(ModuleWriteError::BadRequest {
            error_code: "MODULE_UNKNOWN",
            message: "Unknown moduleId",
            details: Some(json!({ "moduleId": module_id })),
        });
    };
    if enabled && !descriptor.available {
        return Err(ModuleWriteError::BadRequest {
            error_code: "MODULE_NOT_AVAILABLE",
            message: "This module does not have an operational workflow in this version",
            details: Some(json!({ "moduleId": module_id })),
        });
    }

    let before_raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let before_val: Option<Value> = before_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let before_blob = before_val
        .as_ref()
        .and_then(|v| v.get("modules"))
        .and_then(Value::as_object);
    let before_configured = resolve_configured_modules_state(before_blob);
    let was_explicit = before_blob.is_some_and(|m| m.contains_key(module_id));
    let before_enabled = before_configured
        .get(descriptor.id)
        .copied()
        .unwrap_or(descriptor.default_enabled);

    if module_id == "dine-in" && !enabled {
        assert_dine_in_can_be_disabled(tx, tenant_id)?;
    }

    if before_enabled == enabled {
        return Ok(SetModuleActiveResult {
            module_id: module_id.to_string(),
            enabled,
            changed: false,
        });
    }

    let now = now_iso_utc();
    let mut root = before_val
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = root.as_object_mut() {
        let mods = obj
            .entry("modules".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !mods.is_object() {
            *mods = Value::Object(Map::new());
        }
        if let Some(m) = mods.as_object_mut() {
            m.insert(module_id.to_string(), Value::Bool(enabled));
        }
    }
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![root.to_string(), now, tenant_id],
    )?;

    let before_snap = json!({ "enabled": before_enabled });
    let after_snap = json!({ "enabled": enabled });
    let meta = json!({
        "moduleId": module_id,
        "wasExplicit": was_explicit,
        "defaultEnabled": descriptor.default_enabled,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "module.toggle",
            resource_type: "tenant_module",
            resource_id: module_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta),
            operation_id,
            id: None,
            created_at: None,
        },
    )?;

    Ok(SetModuleActiveResult {
        module_id: module_id.to_string(),
        enabled,
        changed: true,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedModuleChange {
    pub module_id: &'static str,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyModulePresetResult {
    pub preset_id: String,
    pub changed: bool,
    pub applied: Vec<AppliedModuleChange>,
}

pub fn apply_module_preset_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: Option<&str>,
    preset_id: &str,
) -> Result<ApplyModulePresetResult, ModuleWriteError> {
    let Some(patch) = resolve_preset_patch(preset_id) else {
        return Err(ModuleWriteError::BadRequest {
            error_code: "MODULE_PRESET_INVALID",
            message: "Unknown vertical preset",
            details: Some(json!({ "presetId": preset_id })),
        });
    };

    let before_raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let before_val: Option<Value> = before_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let before_blob = before_val
        .as_ref()
        .and_then(|v| v.get("modules"))
        .and_then(Value::as_object);
    let before_configured = resolve_configured_modules_state(before_blob);

    let changes: Vec<(&'static str, bool)> = patch
        .iter()
        .copied()
        .filter(|&(id, target)| before_configured.get(id).copied() != Some(target))
        .collect();

    let before_bt = before_val
        .as_ref()
        .and_then(|v| v.get("businessType"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let bt_changed = before_bt.as_deref() != Some(preset_id);

    if patch.iter().any(|&(id, val)| id == "dine-in" && !val) {
        assert_dine_in_can_be_disabled(tx, tenant_id)?;
    }

    if changes.is_empty() && !bt_changed {
        return Ok(ApplyModulePresetResult {
            preset_id: preset_id.to_string(),
            changed: false,
            applied: Vec::new(),
        });
    }

    let now = now_iso_utc();
    let mut root = before_val
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = root.as_object_mut() {
        if bt_changed {
            obj.insert(
                "businessType".to_string(),
                Value::String(preset_id.to_string()),
            );
        }
        if !changes.is_empty() {
            let mods = obj
                .entry("modules".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if !mods.is_object() {
                *mods = Value::Object(Map::new());
            }
            if let Some(m) = mods.as_object_mut() {
                for &(id, target) in &changes {
                    m.insert(id.to_string(), Value::Bool(target));
                }
            }
        }
    }
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![root.to_string(), now, tenant_id],
    )?;

    let mut before_map = Map::new();
    let mut after_map = Map::new();
    for &(id, target) in &changes {
        let prev = before_configured.get(id).copied().unwrap_or(false);
        before_map.insert(id.to_string(), Value::Bool(prev));
        after_map.insert(id.to_string(), Value::Bool(target));
    }
    if bt_changed {
        before_map.insert(
            "businessType".to_string(),
            before_bt.map_or(Value::Null, Value::String),
        );
        after_map.insert(
            "businessType".to_string(),
            Value::String(preset_id.to_string()),
        );
    }
    let before_snap = Value::Object(before_map);
    let after_snap = Value::Object(after_map);
    let meta = json!({
        "presetId": preset_id,
        "changedCount": changes.len(),
        "businessTypeChanged": bt_changed,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "module.preset_applied",
            resource_type: "tenant_module",
            resource_id: preset_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: Some(&meta),
            operation_id,
            id: None,
            created_at: None,
        },
    )?;

    Ok(ApplyModulePresetResult {
        preset_id: preset_id.to_string(),
        changed: true,
        applied: changes
            .into_iter()
            .map(|(module_id, enabled)| AppliedModuleChange { module_id, enabled })
            .collect(),
    })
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
