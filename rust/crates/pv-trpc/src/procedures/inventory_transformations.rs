//! Inventory transformation recipes and immutable executions
//! (`inventoryTransformations.{listRecipes,getRecipe,createRecipe,updateRecipe,list,getById,execute,void}`).

use std::collections::HashSet;

use pv_db::inventory_lots::{LotCommandMeta, ensure_tenant_site_exists, is_valid_iso_date_field};
use pv_db::inventory_transformations::{
    ExecInputLine, ExecLotAllocationInput, ExecOutputLine, ExecOutputLotSpec, ExecWasteLine,
    ExecuteTransformationInput, InventoryTransformationsError, RecipeBodyInput,
    RecipeInputLineSpec, RecipeOutputLineSpec, create_transformation_recipe,
    execute_inventory_transformation, get_inventory_transformation, get_transformation_recipe,
    list_inventory_transformations, list_transformation_recipes, update_transformation_recipe,
    void_inventory_transformation,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn map_err(err: InventoryTransformationsError) -> TrpcError {
    match err {
        InventoryTransformationsError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryTransformationsError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryTransformationsError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        InventoryTransformationsError::Conflict {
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
        InventoryTransformationsError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        InventoryTransformationsError::Db(e) => TrpcError::from(e),
    }
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn ensure_site_sync(
    conn: &pv_db::Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), TrpcError> {
    if !ensure_tenant_site_exists(conn, tenant_id, site_id)? {
        return Err(
            TrpcError::new(TrpcCode::NotFound, "Site not found").with_error_code("SITE_NOT_FOUND")
        );
    }
    Ok(())
}

// ============================================================================
// Input schemas
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListRecipesInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default = "default_true")]
    active_only: bool,
    #[serde(default = "default_recipe_limit")]
    limit: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    q: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_recipe_limit() -> i64 {
    200
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecipeInputLineRaw {
    product_id: String,
    base_quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecipeOutputLineRaw {
    product_id: String,
    expected_base_quantity: f64,
    allocation_weight: f64,
    role: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRecipeRaw {
    #[serde(default)]
    site_id: Option<String>,
    name: String,
    kind: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    is_active: Option<bool>,
    inputs: Vec<RecipeInputLineRaw>,
    outputs: Vec<RecipeOutputLineRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateRecipeRaw {
    id: String,
    version: i64,
    #[serde(default)]
    site_id: Option<String>,
    name: String,
    kind: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    is_active: Option<bool>,
    inputs: Vec<RecipeInputLineRaw>,
    outputs: Vec<RecipeOutputLineRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListTransformationsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    recipe_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecLotAllocRaw {
    lot_id: String,
    base_quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecInputLineRaw {
    recipe_input_id: String,
    base_quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_allocations: Option<Vec<ExecLotAllocRaw>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecOutputLotRaw {
    lot_number: String,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecOutputLineRaw {
    recipe_output_id: String,
    base_quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    allocation_weight: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot: Option<ExecOutputLotRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecWasteLineRaw {
    recipe_input_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_id: Option<String>,
    base_quantity: f64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecuteRaw {
    recipe_id: String,
    site_id: String,
    #[serde(default)]
    notes: Option<String>,
    inputs: Vec<ExecInputLineRaw>,
    outputs: Vec<ExecOutputLineRaw>,
    #[serde(default)]
    waste: Vec<ExecWasteLineRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VoidRaw {
    id: String,
    reason: String,
}

fn validate_recipe_body(
    site_id: Option<String>,
    name: String,
    kind: String,
    notes: Option<String>,
    is_active: Option<bool>,
    inputs: Vec<RecipeInputLineRaw>,
    outputs: Vec<RecipeOutputLineRaw>,
) -> Result<RecipeBodyInput, TrpcError> {
    if site_id.as_deref().is_some_and(str::is_empty) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        ));
    }
    let trimmed_name = name.trim().to_string();
    if trimmed_name.is_empty() || trimmed_name.chars().count() > 120 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Recipe name is required")
                .with_zod_field_error("name", "Recipe name is required"),
        );
    }
    if !matches!(kind.as_str(), "assembly" | "disassembly" | "cut" | "recipe") {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid recipe kind"));
    }
    let trimmed_notes = notes.map(|n| n.trim().to_string());
    if trimmed_notes
        .as_ref()
        .is_some_and(|n| n.chars().count() > 1_000)
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Notes too long"));
    }
    if inputs.is_empty() || inputs.len() > 50 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid recipe inputs",
        ));
    }
    if outputs.is_empty() || outputs.len() > 50 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid recipe outputs",
        ));
    }

    let mut seen_in = HashSet::new();
    let mut in_specs = Vec::with_capacity(inputs.len());
    for line in inputs {
        if line.product_id.is_empty()
            || !line.base_quantity.is_finite()
            || line.base_quantity <= 0.0
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid recipe input line",
            ));
        }
        if !seen_in.insert(line.product_id.clone()) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Recipe inputs cannot repeat a product",
            )
            .with_zod_field_error("inputs", "Recipe inputs cannot repeat a product"));
        }
        in_specs.push(RecipeInputLineSpec {
            product_id: line.product_id,
            base_quantity: line.base_quantity,
        });
    }

    let mut seen_out = HashSet::new();
    let mut out_specs = Vec::with_capacity(outputs.len());
    for line in outputs {
        if line.product_id.is_empty()
            || !line.expected_base_quantity.is_finite()
            || line.expected_base_quantity <= 0.0
            || !line.allocation_weight.is_finite()
            || line.allocation_weight <= 0.0
            || !matches!(line.role.as_str(), "primary" | "byproduct" | "remnant")
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid recipe output line",
            ));
        }
        if !seen_out.insert(line.product_id.clone()) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Recipe outputs cannot repeat a product",
            )
            .with_zod_field_error("outputs", "Recipe outputs cannot repeat a product"));
        }
        out_specs.push(RecipeOutputLineSpec {
            product_id: line.product_id,
            expected_base_quantity: line.expected_base_quantity,
            allocation_weight: line.allocation_weight,
            role: line.role,
        });
    }

    Ok(RecipeBodyInput {
        site_id,
        name: trimmed_name,
        kind,
        notes: trimmed_notes,
        is_active,
        inputs: in_specs,
        outputs: out_specs,
    })
}

// ============================================================================
// Handlers
// ============================================================================

pub async fn list_recipes(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str);
    let (_, tenant_id) = match require_manager_or_admin(
        state,
        ctx,
        "inventoryTransformations.listRecipes",
        req_site,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListRecipesInput = match raw_input {
        Some(Value::Null) | None => ListRecipesInput {
            site_id: None,
            active_only: true,
            limit: 200,
            q: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryTransformations.listRecipes input: {e}"),
                )));
            }
        },
    };
    if parsed.limit < 1 || parsed.limit > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )));
    }
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }
    if parsed
        .q
        .as_deref()
        .is_some_and(|s| s.trim().chars().count() > 120)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query too long",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            Ok(list_transformation_recipes(
                conn,
                &tenant_id,
                parsed.site_id.as_deref(),
                parsed.active_only,
                parsed.limit,
                parsed.q.as_deref(),
            )?)
        })?;
        let val = serde_json::to_value(out)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn get_recipe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryTransformations.getRecipe", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryTransformations.getRecipe input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Recipe id is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Recipe id is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rec = db.with_conn(|conn| get_transformation_recipe(conn, &tenant_id, &parsed.id))?;
        let Some(rec) = rec else {
            return Err(TrpcError::new(TrpcCode::NotFound, "Recipe not found")
                .with_error_code("TRANSFORMATION_RECIPE_NOT_FOUND"));
        };
        let val = serde_json::to_value(rec)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn create_recipe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let preview_site: Option<String> = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let (user, tenant_id) = match require_manager_or_admin(
        state,
        ctx,
        "inventoryTransformations.createRecipe",
        preview_site.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryTransformations.createRecipe",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let body = match raw_input {
        Some(v) => match serde_json::from_value::<CreateRecipeRaw>(v) {
            Ok(raw) => validate_recipe_body(
                raw.site_id,
                raw.name,
                raw.kind,
                raw.notes,
                raw.is_active,
                raw.inputs,
                raw.outputs,
            ),
            Err(e) => Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventoryTransformations.createRecipe input: {e}"),
            )),
        },
        None => Err(TrpcError::new(TrpcCode::BadRequest, "Input is required")),
    };
    let body = match body {
        Ok(b) => b,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryTransformations.createRecipe",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryTransformations.createRecipe"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_transformation_recipe(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &body,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.createRecipe",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory.transformation.recipe.create",
                        resource_type: "inventory_transformation_recipe",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.createRecipe",
                    &cmd,
                    &err,
                );
                Err(err)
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

pub async fn update_recipe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let preview_site: Option<String> = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let (user, tenant_id) = match require_manager_or_admin(
        state,
        ctx,
        "inventoryTransformations.updateRecipe",
        preview_site.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryTransformations.updateRecipe",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed_res = match raw_input {
        Some(v) => match serde_json::from_value::<UpdateRecipeRaw>(v) {
            Ok(raw) => {
                if raw.id.is_empty() || raw.version < 0 {
                    Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Valid recipe id and non-negative version are required",
                    ))
                } else {
                    validate_recipe_body(
                        raw.site_id,
                        raw.name,
                        raw.kind,
                        raw.notes,
                        raw.is_active,
                        raw.inputs,
                        raw.outputs,
                    )
                    .map(|body| (raw.id, raw.version, body))
                }
            }
            Err(e) => Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventoryTransformations.updateRecipe input: {e}"),
            )),
        },
        None => Err(TrpcError::new(TrpcCode::BadRequest, "Input is required")),
    };
    let (id, version, body) = match parsed_res {
        Ok(tuple) => tuple,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryTransformations.updateRecipe",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryTransformations.updateRecipe"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            update_transformation_recipe(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &id,
                version,
                &body,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.updateRecipe",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory.transformation.recipe.update",
                        resource_type: "inventory_transformation_recipe",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.updateRecipe",
                    &cmd,
                    &err,
                );
                Err(err)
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

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str);
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryTransformations.list", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListTransformationsInput = match raw_input {
        Some(Value::Null) | None => ListTransformationsInput {
            page: 1,
            per_page: 50,
            site_id: None,
            recipe_id: None,
            status: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryTransformations.list input: {e}"),
                )));
            }
        },
    };
    if parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination parameters",
        )));
    }
    if parsed.site_id.as_deref().is_some_and(str::is_empty)
        || parsed.recipe_id.as_deref().is_some_and(str::is_empty)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Filter id cannot be empty",
        )));
    }
    if let Some(ref st) = parsed.status
        && !matches!(st.as_str(), "completed" | "voided")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid transformation status",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            Ok(list_inventory_transformations(
                conn,
                &tenant_id,
                parsed.page,
                parsed.per_page,
                parsed.site_id.as_deref(),
                parsed.recipe_id.as_deref(),
                parsed.status.as_deref(),
            )?)
        })?;
        let val = serde_json::to_value(out)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryTransformations.getById", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryTransformations.getById input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Transformation id is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Transformation id is required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rec =
            db.with_conn(|conn| get_inventory_transformation(conn, &tenant_id, &parsed.id))?;
        let Some(rec) = rec else {
            return Err(
                TrpcError::new(TrpcCode::NotFound, "Transformation not found")
                    .with_error_code("TRANSFORMATION_NOT_FOUND"),
            );
        };
        let val = serde_json::to_value(rec)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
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

pub async fn execute(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let preview_site: Option<String> = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let (user, tenant_id) = match require_manager_or_admin(
        state,
        ctx,
        "inventoryTransformations.execute",
        preview_site.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryTransformations.execute",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed_res = match raw_input {
        Some(v) => match serde_json::from_value::<ExecuteRaw>(v) {
            Ok(raw) => validate_execute_input(raw),
            Err(e) => Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventoryTransformations.execute input: {e}"),
            )),
        },
        None => Err(TrpcError::new(TrpcCode::BadRequest, "Input is required")),
    };
    let exec_input = match parsed_res {
        Ok(i) => i,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryTransformations.execute",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryTransformations.execute"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            execute_inventory_transformation(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &exec_input,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.execute",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory.transformation.execute",
                        resource_type: "inventory_transformation",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.execute",
                    &cmd,
                    &err,
                );
                Err(err)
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

fn validate_execute_input(raw: ExecuteRaw) -> Result<ExecuteTransformationInput, TrpcError> {
    if raw.recipe_id.is_empty() || raw.site_id.is_empty() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "recipeId and siteId are required",
        ));
    }
    let notes = raw.notes.map(|n| n.trim().to_string());
    if notes.as_ref().is_some_and(|n| n.chars().count() > 1_000) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Notes too long"));
    }
    if raw.inputs.is_empty() || raw.inputs.len() > 50 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid inputs"));
    }
    if raw.outputs.is_empty() || raw.outputs.len() > 50 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid outputs"));
    }
    if raw.waste.len() > 100 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Too many waste lines"));
    }

    let mut inputs = Vec::with_capacity(raw.inputs.len());
    for line in raw.inputs {
        if line.recipe_input_id.is_empty()
            || !line.base_quantity.is_finite()
            || line.base_quantity <= 0.0
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid input line"));
        }
        let lot_allocations = match line.lot_allocations {
            None => None,
            Some(allocs) => {
                if allocs.is_empty() || allocs.len() > 100 {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Invalid lot allocations",
                    ));
                }
                let mut mapped = Vec::with_capacity(allocs.len());
                for a in allocs {
                    if a.lot_id.is_empty() || !a.base_quantity.is_finite() || a.base_quantity <= 0.0
                    {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Invalid lot allocation",
                        ));
                    }
                    mapped.push(ExecLotAllocationInput {
                        lot_id: a.lot_id,
                        base_quantity: a.base_quantity,
                    });
                }
                Some(mapped)
            }
        };
        inputs.push(ExecInputLine {
            recipe_input_id: line.recipe_input_id,
            base_quantity: line.base_quantity,
            lot_allocations,
        });
    }

    let mut outputs = Vec::with_capacity(raw.outputs.len());
    for line in raw.outputs {
        if line.recipe_output_id.is_empty()
            || !line.base_quantity.is_finite()
            || line.base_quantity <= 0.0
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid output line"));
        }
        if line
            .allocation_weight
            .is_some_and(|w| !w.is_finite() || w <= 0.0)
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid allocationWeight",
            ));
        }
        let lot = match line.lot {
            None => None,
            Some(l) => {
                let lnum = l.lot_number.trim().to_string();
                if lnum.is_empty() || lnum.chars().count() > 120 {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid lot number"));
                }
                let lexp = l.expires_at.map(|e| e.trim().to_string());
                if lexp.as_deref().is_some_and(|e| !is_valid_iso_date_field(e)) {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid lot expiry"));
                }
                let lnotes = l.notes.map(|n| n.trim().to_string());
                if lnotes.as_ref().is_some_and(|n| n.chars().count() > 500) {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Lot notes too long"));
                }
                Some(ExecOutputLotSpec {
                    lot_number: lnum,
                    expires_at: lexp,
                    notes: lnotes,
                })
            }
        };
        outputs.push(ExecOutputLine {
            recipe_output_id: line.recipe_output_id,
            base_quantity: line.base_quantity,
            allocation_weight: line.allocation_weight,
            lot,
        });
    }

    let mut waste = Vec::with_capacity(raw.waste.len());
    for w in raw.waste {
        let reason = w.reason.trim().to_string();
        if w.recipe_input_id.is_empty()
            || w.lot_id.as_deref().is_some_and(str::is_empty)
            || !w.base_quantity.is_finite()
            || w.base_quantity <= 0.0
            || reason.is_empty()
            || reason.chars().count() > 500
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid waste line"));
        }
        waste.push(ExecWasteLine {
            recipe_input_id: w.recipe_input_id,
            lot_id: w.lot_id,
            base_quantity: w.base_quantity,
            reason,
        });
    }

    Ok(ExecuteTransformationInput {
        recipe_id: raw.recipe_id,
        site_id: raw.site_id,
        notes,
        inputs,
        outputs,
        waste,
    })
}

pub async fn void_transformation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryTransformations.void", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryTransformations.void",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed = match raw_input {
        Some(v) => match serde_json::from_value::<VoidRaw>(v) {
            Ok(r) => {
                let reason = r.reason.trim().to_string();
                if r.id.is_empty() || reason.chars().count() < 3 || reason.chars().count() > 500 {
                    Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Valid transformation id and reason (3..500 chars) are required",
                    ))
                } else {
                    Ok((r.id, reason))
                }
            }
            Err(e) => Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid inventoryTransformations.void input: {e}"),
            )),
        },
        None => Err(TrpcError::new(TrpcCode::BadRequest, "Input is required")),
    };
    let (id, reason) = match parsed {
        Ok(pair) => pair,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryTransformations.void",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryTransformations.void"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            void_inventory_transformation(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &id,
                &reason,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.void",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory.transformation.void",
                        resource_type: "inventory_transformation",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventoryTransformations.void",
                    &cmd,
                    &err,
                );
                Err(err)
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
