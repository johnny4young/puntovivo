//! Multi-surface POS shell manifest mirroring `packages/server/src/services/surfaces/manifest.ts`
//! and `packages/server/src/trpc/routers/surfaces.ts`.

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;

use crate::DbError;
use crate::modules::get_effective_modules;

#[derive(Debug, Clone, Copy)]
pub struct SurfaceDescriptor {
    pub id: &'static str,
    pub module_id: Option<&'static str>,
    pub default_route: &'static str,
    pub default_role_set: &'static str,
    pub i18n_key: &'static str,
}

pub const SURFACES_MANIFEST: &[SurfaceDescriptor] = &[
    SurfaceDescriptor {
        id: "pos-desktop",
        module_id: None,
        default_route: "/dashboard",
        default_role_set: "cashierOrAbove",
        i18n_key: "posDesktop",
    },
    SurfaceDescriptor {
        id: "pos-touch",
        module_id: Some("pos-touch"),
        default_route: "/touch",
        default_role_set: "cashierOrAbove",
        i18n_key: "posTouch",
    },
    SurfaceDescriptor {
        id: "kds",
        module_id: Some("kds"),
        default_route: "/kds",
        default_role_set: "cashierOrAbove",
        i18n_key: "kds",
    },
    SurfaceDescriptor {
        id: "customer-display",
        module_id: Some("customer-display"),
        default_route: "/customer-display",
        default_role_set: "cashierOrAbove",
        i18n_key: "customerDisplay",
    },
    SurfaceDescriptor {
        id: "mobile-waiter",
        module_id: Some("mobile-waiter"),
        default_route: "/m",
        default_role_set: "cashierOrAbove",
        i18n_key: "mobileWaiter",
    },
    SurfaceDescriptor {
        id: "companion",
        module_id: Some("companion"),
        default_route: "/c/",
        default_role_set: "dashboard",
        i18n_key: "companion",
    },
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceListItem {
    pub id: &'static str,
    pub module_id: Option<&'static str>,
    pub default_route: &'static str,
    pub default_role_set: &'static str,
    pub i18n_key: &'static str,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceListResponse {
    pub surfaces: Vec<SurfaceListItem>,
}

pub fn list_surfaces(conn: &Connection, tenant_id: &str) -> Result<SurfaceListResponse, DbError> {
    let effective = get_effective_modules(conn, tenant_id)?;
    let surfaces = SURFACES_MANIFEST
        .iter()
        .map(|desc| {
            let enabled = match desc.module_id {
                None => true,
                Some(mid) => effective.get(mid).and_then(Value::as_bool).unwrap_or(false),
            };
            SurfaceListItem {
                id: desc.id,
                module_id: desc.module_id,
                default_route: desc.default_route,
                default_role_set: desc.default_role_set,
                i18n_key: desc.i18n_key,
                enabled,
            }
        })
        .collect();
    Ok(SurfaceListResponse { surfaces })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::find_module_descriptor;

    #[test]
    fn surface_manifest_references_valid_modules() {
        for desc in SURFACES_MANIFEST {
            if let Some(mid) = desc.module_id {
                assert!(
                    find_module_descriptor(mid).is_some(),
                    "surface {} references unknown module {mid}",
                    desc.id
                );
            }
        }
    }
}
