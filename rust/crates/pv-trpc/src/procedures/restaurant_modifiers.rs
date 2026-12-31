//! Restaurant modifier catalog, modifier groups, product assignments, and recipe BOM procedures
//! (`restaurantModifiers.{list,save,groups,productGroups,saveGroup,getBomComponents}`).

use std::collections::HashSet;

use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::money::round_money;
use pv_db::restaurant_modifiers::{
    MAX_RESTAURANT_GROUP_OPTIONS, MAX_RESTAURANT_GROUP_PRODUCTS, ModifierBomComponentInput,
    RestaurantModifierError, SaveRestaurantModifierArgs, SaveRestaurantModifierGroupArgs,
    get_modifier_bom_components, list_restaurant_modifier_groups, list_restaurant_modifiers,
    product_modifier_groups, save_restaurant_modifier_group_tx, save_restaurant_modifier_tx,
};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err_async,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const MAX_SAFE_INTEGER_MINUS_ONE: i64 = 9_007_199_254_740_990;

fn default_list_limit() -> i64 {
    25
}

fn can_see_archived(requested: bool, role: &str) -> bool {
    requested && matches!(role, "manager" | "admin")
}

fn can_view_product_cost(role: &str) -> bool {
    matches!(role, "manager" | "admin")
}

fn map_modifier_err(err: RestaurantModifierError) -> TrpcError {
    match err {
        RestaurantModifierError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantModifierError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantModifierError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        RestaurantModifierError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        RestaurantModifierError::Db(e) => TrpcError::from(e),
    }
}

async fn require_dine_in_operator(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    manager_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if manager_only {
        if !matches!(user.role.as_str(), "manager" | "admin") {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Only administrators and managers can perform this action",
            ));
        }
    } else if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }

    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "dine-in"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;

    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'dine-in' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "dine-in" })));
    }
    Ok((user_owned, tid))
}

fn validate_id(raw: &str, field: &str, max_len: usize) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 || len > max_len {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}")).with_zod_field_error(
                field,
                &format!("Must be between 1 and {max_len} characters"),
            ),
        );
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListModifiersInput {
    site_id: String,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    search: String,
    #[serde(default = "default_list_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BomComponentRawInput {
    component_product_id: String,
    quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveModifierRawInput {
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    id: Option<String>,
    expected_version: i64,
    name: String,
    unit_price_delta: f64,
    max_quantity: i64,
    requires_manager: bool,
    is_active: bool,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    bom_components: Option<Vec<BomComponentRawInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListModifierGroupsInput {
    site_id: String,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProductModifierGroupsInput {
    site_id: String,
    product_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveModifierGroupRawInput {
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    id: Option<String>,
    expected_version: i64,
    name: String,
    kind: String,
    selection: String,
    min_selections: i64,
    max_selections: i64,
    is_active: bool,
    catalog_ids: Vec<String>,
    product_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetBomComponentsInput {
    site_id: String,
    catalog_id: String,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_operator(state, ctx, "restaurantModifiers.list", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: ListModifiersInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantModifiers.list input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    let site_id = match validate_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let search = parsed.search.trim().to_string();
    if js_string_len(&search) > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid search",
        )
        .with_zod_field_error("search", "At most 80 characters")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid limit",
        )
        .with_zod_field_error("limit", "Limit must be between 1 and 50")));
    }
    if !(0..=1_000_000).contains(&parsed.offset) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid offset",
        )
        .with_zod_field_error("offset", "Offset must be between 0 and 1000000")));
    }

    let include_archived = can_see_archived(parsed.include_archived, &user.role);
    let limit = parsed.limit;
    let offset = parsed.offset;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = list_restaurant_modifiers(
                conn,
                &tenant_id,
                &site_id,
                include_archived,
                &search,
                limit,
                offset,
            )?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn save(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_operator(state, ctx, "restaurantModifiers.save", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantModifiers.save",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let args = (|| -> Result<SaveRestaurantModifierArgs, TrpcError> {
        let parsed: SaveModifierRawInput = serde_json::from_value(raw_for_hash).map_err(|err| {
            TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid restaurantModifiers.save input: {err}"),
            )
        })?;
        let site_id = validate_id(&parsed.site_id, "siteId", 128)?;
        let id = parsed
            .id
            .as_deref()
            .map(|s| validate_id(s, "id", 128))
            .transpose()?;
        if !(0..=MAX_SAFE_INTEGER_MINUS_ONE).contains(&parsed.expected_version) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                    .with_zod_field_error("expectedVersion", "Invalid expected version"),
            );
        }
        let version_ok = if id.is_some() {
            parsed.expected_version > 0
        } else {
            parsed.expected_version == 0
        };
        if !version_ok {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "An existing row requires its exact positive version",
            ));
        }
        let name = validate_id(&parsed.name, "name", 80)?;
        if !parsed.unit_price_delta.is_finite()
            || parsed.unit_price_delta < 0.0
            || parsed.unit_price_delta > 1_000_000_000.0
        {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid unitPriceDelta")
                    .with_zod_field_error("unitPriceDelta", "Must be between 0 and 1000000000"),
            );
        }
        if parsed.unit_price_delta != round_money(parsed.unit_price_delta) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Use at most two decimal places")
                    .with_zod_field_error("unitPriceDelta", "Use at most two decimal places"),
            );
        }
        if !(1..=20).contains(&parsed.max_quantity) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid maxQuantity")
                .with_zod_field_error("maxQuantity", "Must be between 1 and 20"));
        }
        let bom_components = match parsed.bom_components {
            None => None,
            Some(items) => {
                if items.len() > 50 {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "At most 50 BOM components are allowed",
                    )
                    .with_zod_field_error("bomComponents", "At most 50 components"));
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let pid = validate_id(&item.component_product_id, "componentProductId", 128)?;
                    if !item.quantity.is_finite()
                        || item.quantity <= 0.0
                        || item.quantity > 1_000_000.0
                    {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Invalid ingredient quantity",
                        )
                        .with_zod_field_error("bomComponents", "Quantity must be positive"));
                    }
                    out.push(ModifierBomComponentInput {
                        component_product_id: pid,
                        quantity: item.quantity,
                    });
                }
                Some(out)
            }
        };

        Ok(SaveRestaurantModifierArgs {
            site_id,
            id,
            expected_version: parsed.expected_version,
            name,
            unit_price_delta: parsed.unit_price_delta,
            max_quantity: parsed.max_quantity,
            requires_manager: parsed.requires_manager,
            is_active: parsed.is_active,
            bom_components,
        })
    })();

    let args = match args {
        Ok(a) => a,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "restaurantModifiers.save",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let site_check = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &args.site_id));
        match site_check {
            Ok(true) => {}
            Ok(false) => {
                let err = TrpcError::new(TrpcCode::NotFound, "Site not found");
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.save",
                    &cmd,
                    &err,
                );
                return Err(err);
            }
            Err(e) => {
                let err = TrpcError::from(e);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.save",
                    &cmd,
                    &err,
                );
                return Err(err);
            }
        }

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantModifiers.save",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            save_restaurant_modifier_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &cmd.envelope.operation_id,
                &idem_guard,
                &args,
            )
        });
        match tx_res {
            Ok(row) => {
                let val = serde_json::to_value(&row)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.save",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let trpc_err = map_modifier_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.save",
                    &cmd,
                    &trpc_err,
                );
                Err(trpc_err)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn groups(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_operator(state, ctx, "restaurantModifiers.groups", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: ListModifierGroupsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantModifiers.groups input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    let site_id = match validate_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let include_archived = can_see_archived(parsed.include_archived, &user.role);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out =
                list_restaurant_modifier_groups(conn, &tenant_id, &site_id, include_archived)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn product_groups(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_dine_in_operator(
        state,
        ctx,
        "restaurantModifiers.productGroups",
        false,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: ProductModifierGroupsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantModifiers.productGroups input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    let site_id = match validate_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let product_id = match validate_id(&parsed.product_id, "productId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = product_modifier_groups(conn, &tenant_id, &site_id, &product_id)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn save_group(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_operator(state, ctx, "restaurantModifiers.saveGroup", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "restaurantModifiers.saveGroup",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let args = (|| -> Result<SaveRestaurantModifierGroupArgs, TrpcError> {
        let parsed: SaveModifierGroupRawInput =
            serde_json::from_value(raw_for_hash).map_err(|err| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantModifiers.saveGroup input: {err}"),
                )
            })?;
        let site_id = validate_id(&parsed.site_id, "siteId", 128)?;
        let id = parsed
            .id
            .as_deref()
            .map(|s| validate_id(s, "id", 128))
            .transpose()?;
        if !(0..=MAX_SAFE_INTEGER_MINUS_ONE).contains(&parsed.expected_version) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid expectedVersion",
            ));
        }
        let version_ok = if id.is_some() {
            parsed.expected_version > 0
        } else {
            parsed.expected_version == 0
        };
        if !version_ok {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "An existing row requires its exact positive version",
            ));
        }
        let name = validate_id(&parsed.name, "name", 80)?;
        if !matches!(parsed.kind.as_str(), "choice" | "without" | "extra") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid kind")
                .with_zod_field_error("kind", "Must be choice, without, or extra"));
        }
        if !matches!(parsed.selection.as_str(), "single" | "multiple") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid selection")
                .with_zod_field_error("selection", "Must be single or multiple"));
        }
        if !(0..=(MAX_RESTAURANT_GROUP_OPTIONS as i64)).contains(&parsed.min_selections) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid minSelections")
                    .with_zod_field_error("minSelections", "Out of bounds"),
            );
        }
        if !(1..=(MAX_RESTAURANT_GROUP_OPTIONS as i64)).contains(&parsed.max_selections) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid maxSelections")
                    .with_zod_field_error("maxSelections", "Out of bounds"),
            );
        }
        if parsed.catalog_ids.is_empty() || parsed.catalog_ids.len() > MAX_RESTAURANT_GROUP_OPTIONS
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid catalogIds")
                .with_zod_field_error("catalogIds", "Must have between 1 and 20 options"));
        }
        if parsed.product_ids.len() > MAX_RESTAURANT_GROUP_PRODUCTS {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid productIds")
                .with_zod_field_error("productIds", "At most 500 products"));
        }

        let mut catalog_ids = Vec::with_capacity(parsed.catalog_ids.len());
        let mut seen_cat: HashSet<String> = HashSet::with_capacity(parsed.catalog_ids.len());
        for raw_cid in &parsed.catalog_ids {
            let cid = validate_id(raw_cid, "catalogIds", 128)?;
            if !seen_cat.insert(cid.clone()) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Options must be unique")
                        .with_zod_field_error("catalogIds", "Options must be unique"),
                );
            }
            catalog_ids.push(cid);
        }

        let mut product_ids = Vec::with_capacity(parsed.product_ids.len());
        let mut seen_prod: HashSet<String> = HashSet::with_capacity(parsed.product_ids.len());
        for raw_pid in &parsed.product_ids {
            let pid = validate_id(raw_pid, "productIds", 128)?;
            if !seen_prod.insert(pid.clone()) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Products must be unique")
                        .with_zod_field_error("productIds", "Products must be unique"),
                );
            }
            product_ids.push(pid);
        }

        if parsed.selection == "single" && parsed.max_selections != 1 {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Single choice allows one")
                    .with_zod_field_error("maxSelections", "Single choice allows one"),
            );
        }
        if parsed.min_selections > parsed.max_selections {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Minimum exceeds maximum")
                    .with_zod_field_error("minSelections", "Minimum exceeds maximum"),
            );
        }
        if parsed.max_selections > (catalog_ids.len() as i64) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Maximum exceeds options")
                    .with_zod_field_error("maxSelections", "Maximum exceeds options"),
            );
        }

        Ok(SaveRestaurantModifierGroupArgs {
            site_id,
            id,
            expected_version: parsed.expected_version,
            name,
            kind: parsed.kind,
            selection: parsed.selection,
            min_selections: parsed.min_selections,
            max_selections: parsed.max_selections,
            is_active: parsed.is_active,
            catalog_ids,
            product_ids,
        })
    })();

    let args = match args {
        Ok(a) => a,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "restaurantModifiers.saveGroup",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let site_check = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &args.site_id));
        match site_check {
            Ok(true) => {}
            Ok(false) => {
                let err = TrpcError::new(TrpcCode::NotFound, "Site not found");
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.saveGroup",
                    &cmd,
                    &err,
                );
                return Err(err);
            }
            Err(e) => {
                let err = TrpcError::from(e);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.saveGroup",
                    &cmd,
                    &err,
                );
                return Err(err);
            }
        }

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "restaurantModifiers.saveGroup",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            save_restaurant_modifier_group_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &cmd.envelope.operation_id,
                &idem_guard,
                &args,
            )
        });
        match tx_res {
            Ok(saved) => {
                let val = serde_json::to_value(&saved)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.saveGroup",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let trpc_err = map_modifier_err(err);
                crate::envelope::finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "restaurantModifiers.saveGroup",
                    &cmd,
                    &trpc_err,
                );
                Err(trpc_err)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn get_bom_components(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_dine_in_operator(state, ctx, "restaurantModifiers.getBomComponents", false)
            .await
        {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: GetBomComponentsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantModifiers.getBomComponents input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };

    let site_id = match validate_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let catalog_id = match validate_id(&parsed.catalog_id, "catalogId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let show_cost = can_view_product_cost(&user.role);

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out =
                get_modifier_bom_components(conn, &tenant_id, &site_id, &catalog_id, show_cost)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
