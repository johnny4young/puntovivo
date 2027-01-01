//! Admin-only launch-migration tRPC procedures (all 12 mutations) mirroring
//! `packages/server/src/trpc/routers/launchMigration.ts` and
//! `packages/server/src/trpc/schemas/launchMigration.ts`.

use std::collections::HashSet;

use pv_db::js_string_len;
use pv_db::launch_migration::{
    CommitCustomerBalanceImportInput, CommitCustomerImportInput, CommitFiscalProfileImportInput,
    CommitOpeningCashImportInput, CommitProductImportInput, CommitProviderImportInput,
    CustomerBalanceImportRowInput, CustomerBalanceImportRowValues, CustomerImportRowInput,
    CustomerImportRowValues, FiscalProfileImportRowInput, FiscalProfileImportRowValues,
    ImportDecimalFormat, LaunchImportActor, LaunchImportDataMode, LaunchMigrationError,
    OpeningCashImportRowInput, OpeningCashImportRowValues, PreviewCustomerBalanceImportInput,
    PreviewCustomerImportInput, PreviewFiscalProfileImportInput, PreviewOpeningCashImportInput,
    PreviewProductImportInput, PreviewProviderImportInput, ProductImportRowInput,
    ProductImportRowValues, ProviderImportRowInput, ProviderImportRowValues,
    commit_launch_customer_balance_import, commit_launch_customer_import,
    commit_launch_fiscal_profile_import, commit_launch_opening_cash_import,
    commit_launch_product_import, commit_launch_provider_import, normalize_launch_json,
    preview_launch_customer_balance_import, preview_launch_customer_import,
    preview_launch_fiscal_profile_import, preview_launch_opening_cash_import,
    preview_launch_product_import, preview_launch_provider_import,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const MAX_CELL_LEN: usize = 4_000;
const MAX_SOURCE_NAME_LEN: usize = 240;
const MIN_ROW_NUMBER: i64 = 2;
const MAX_ROW_NUMBER: i64 = 1_000_000;
const MAX_PRODUCT_ROWS: usize = 2_000;
const MAX_STANDARD_ROWS: usize = 500;
const MAX_FISCAL_PROFILE_ROWS: usize = 50;

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_err(err: LaunchMigrationError) -> TrpcError {
    match err {
        LaunchMigrationError::BadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        LaunchMigrationError::Db(e) => TrpcError::from(e),
    }
}

fn parse_raw_input<T: for<'de> Deserialize<'de>>(
    raw_input: Option<Value>,
    procedure: &str,
) -> Result<T, TrpcError> {
    let value = raw_input.ok_or_else(|| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {procedure} input: input is required"),
        )
    })?;
    serde_json::from_value(value).map_err(|e| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {procedure} input: {e}"),
        )
    })
}

fn validate_source_name(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim().to_string();
    let len = js_string_len(&trimmed);
    if len == 0 || len > MAX_SOURCE_NAME_LEN {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid sourceName")
            .with_zod_field_error(
                "sourceName",
                "String must contain between 1 and 240 character(s)",
            ));
    }
    Ok(trimmed)
}

fn validate_cell(value: Option<&str>) -> Result<(), TrpcError> {
    if let Some(s) = value
        && js_string_len(s) > MAX_CELL_LEN
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Import cell exceeds maximum length",
        ));
    }
    Ok(())
}

fn validate_rows_bounds(
    row_numbers: impl ExactSizeIterator<Item = i64>,
    max_rows: usize,
    too_many_message: &str,
) -> Result<(), TrpcError> {
    let count = row_numbers.len();
    if count == 0 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "At least one import row is required")
                .with_zod_field_error("rows", "At least one import row is required"),
        );
    }
    if count > max_rows {
        return Err(TrpcError::new(TrpcCode::BadRequest, too_many_message)
            .with_zod_field_error("rows", too_many_message));
    }
    let mut seen = HashSet::with_capacity(count);
    for rn in row_numbers {
        if !(MIN_ROW_NUMBER..=MAX_ROW_NUMBER).contains(&rn) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Import row number is out of range",
            ));
        }
        if !seen.insert(rn) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Import row numbers must be unique",
            ));
        }
    }
    Ok(())
}

fn validate_commit_envelope(
    data_mode: LaunchImportDataMode,
    confirmed_real_data: bool,
    preview_hash: &str,
) -> Result<(), TrpcError> {
    if data_mode != LaunchImportDataMode::Real || !confirmed_real_data {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Demo imports are preview-only. Confirm real data before importing.",
        ));
    }
    let valid_hash = preview_hash.len() == 64
        && preview_hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid_hash {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid previewHash")
            .with_zod_field_error("previewHash", "Invalid"));
    }
    Ok(())
}

fn parse_envelope_ids(header: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(raw) = header else {
        return (None, None);
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (None, None);
    };
    let op_id = val
        .get("operationId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let idem = val
        .get("idempotencyKey")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    (op_id, idem)
}

fn to_js_json_output<T: serde::Serialize>(data: T) -> Result<ProcedureOutput, TrpcError> {
    let val = serde_json::to_value(data)
        .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
    Ok(ProcedureOutput::ok(normalize_launch_json(&val)))
}

// ============================================================================
// Strict wire input DTOs (mirroring Zod `.strict()` + optional non-null cells)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireProductValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    sku: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    barcode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    unit: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    price: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    price2: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    price3: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cost: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    stock: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    min_stock: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_rate: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tracks_stock: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tracks_lots: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireProductRow {
    row_number: i64,
    values: WireProductValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewProducts {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireProductRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitProducts {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireProductRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_product_rows(
    rows: Vec<WireProductRow>,
) -> Result<Vec<ProductImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_PRODUCT_ROWS,
        "A single product import can contain at most 2000 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.name.as_deref(),
            row.values.sku.as_deref(),
            row.values.description.as_deref(),
            row.values.barcode.as_deref(),
            row.values.unit.as_deref(),
            row.values.price.as_deref(),
            row.values.price2.as_deref(),
            row.values.price3.as_deref(),
            row.values.cost.as_deref(),
            row.values.stock.as_deref(),
            row.values.min_stock.as_deref(),
            row.values.tax_name.as_deref(),
            row.values.tax_rate.as_deref(),
            row.values.tracks_stock.as_deref(),
            row.values.tracks_lots.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(ProductImportRowInput {
            row_number: row.row_number,
            values: ProductImportRowValues {
                name: row.values.name,
                sku: row.values.sku,
                description: row.values.description,
                barcode: row.values.barcode,
                unit: row.values.unit,
                price: row.values.price,
                price2: row.values.price2,
                price3: row.values.price3,
                cost: row.values.cost,
                stock: row.values.stock,
                min_stock: row.values.min_stock,
                tax_name: row.values.tax_name,
                tax_rate: row.values.tax_rate,
                tracks_stock: row.values.tracks_stock,
                tracks_lots: row.values.tracks_lots,
            },
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCustomerValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    phone: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    address: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    city: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    state: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    postal_code: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    country: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCustomerRow {
    row_number: i64,
    values: WireCustomerValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewCustomers {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireCustomerRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitCustomers {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireCustomerRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_customer_rows(
    rows: Vec<WireCustomerRow>,
) -> Result<Vec<CustomerImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_STANDARD_ROWS,
        "A single import can contain at most 500 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.name.as_deref(),
            row.values.tax_id.as_deref(),
            row.values.email.as_deref(),
            row.values.phone.as_deref(),
            row.values.address.as_deref(),
            row.values.city.as_deref(),
            row.values.state.as_deref(),
            row.values.postal_code.as_deref(),
            row.values.country.as_deref(),
            row.values.notes.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(CustomerImportRowInput {
            row_number: row.row_number,
            values: CustomerImportRowValues {
                name: row.values.name,
                tax_id: row.values.tax_id,
                email: row.values.email,
                phone: row.values.phone,
                address: row.values.address,
                city: row.values.city,
                state: row.values.state,
                postal_code: row.values.postal_code,
                country: row.values.country,
                notes: row.values.notes,
            },
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireProviderValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    phone: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    address: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    contact_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    city_code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireProviderRow {
    row_number: i64,
    values: WireProviderValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewProviders {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireProviderRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitProviders {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireProviderRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_provider_rows(
    rows: Vec<WireProviderRow>,
) -> Result<Vec<ProviderImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_STANDARD_ROWS,
        "A single import can contain at most 500 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.name.as_deref(),
            row.values.tax_id.as_deref(),
            row.values.email.as_deref(),
            row.values.phone.as_deref(),
            row.values.address.as_deref(),
            row.values.contact_name.as_deref(),
            row.values.city_code.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(ProviderImportRowInput {
            row_number: row.row_number,
            values: ProviderImportRowValues {
                name: row.values.name,
                tax_id: row.values.tax_id,
                email: row.values.email,
                phone: row.values.phone,
                address: row.values.address,
                contact_name: row.values.contact_name,
                city_code: row.values.city_code,
            },
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCustomerBalanceValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    opening_balance: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCustomerBalanceRow {
    row_number: i64,
    values: WireCustomerBalanceValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewCustomerBalances {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireCustomerBalanceRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitCustomerBalances {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireCustomerBalanceRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_customer_balance_rows(
    rows: Vec<WireCustomerBalanceRow>,
) -> Result<Vec<CustomerBalanceImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_STANDARD_ROWS,
        "A single import can contain at most 500 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.tax_id.as_deref(),
            row.values.email.as_deref(),
            row.values.opening_balance.as_deref(),
            row.values.note.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(CustomerBalanceImportRowInput {
            row_number: row.row_number,
            values: CustomerBalanceImportRowValues {
                tax_id: row.values.tax_id,
                email: row.values.email,
                opening_balance: row.values.opening_balance,
                note: row.values.note,
            },
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireOpeningCashValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    register_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    opening_float: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    denominations: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireOpeningCashRow {
    row_number: i64,
    values: WireOpeningCashValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewOpeningCash {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireOpeningCashRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitOpeningCash {
    data_mode: LaunchImportDataMode,
    source_name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    decimal_format: Option<ImportDecimalFormat>,
    rows: Vec<WireOpeningCashRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_opening_cash_rows(
    rows: Vec<WireOpeningCashRow>,
) -> Result<Vec<OpeningCashImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_STANDARD_ROWS,
        "A single import can contain at most 500 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.site_name.as_deref(),
            row.values.register_name.as_deref(),
            row.values.opening_float.as_deref(),
            row.values.denominations.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(OpeningCashImportRowInput {
            row_number: row.row_number,
            values: OpeningCashImportRowValues {
                site_name: row.values.site_name,
                register_name: row.values.register_name,
                opening_float: row.values.opening_float,
                denominations: row.values.denominations,
            },
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireFiscalProfileValues {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    country_code: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_identifier: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    economic_activity_code: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    issue_location: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    administrative_area_code: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    environment: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    resolution_number: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    resolution_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    numbering_prefix: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    range_from: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    range_to: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    valid_from: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    valid_until: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireFiscalProfileRow {
    row_number: i64,
    values: WireFiscalProfileValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePreviewFiscalProfiles {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireFiscalProfileRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireCommitFiscalProfiles {
    data_mode: LaunchImportDataMode,
    source_name: String,
    rows: Vec<WireFiscalProfileRow>,
    confirmed_real_data: bool,
    preview_hash: String,
}

fn convert_fiscal_profile_rows(
    rows: Vec<WireFiscalProfileRow>,
) -> Result<Vec<FiscalProfileImportRowInput>, TrpcError> {
    validate_rows_bounds(
        rows.iter().map(|r| r.row_number),
        MAX_FISCAL_PROFILE_ROWS,
        "A fiscal-profile import can contain at most 50 rows",
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        for cell in [
            row.values.country_code.as_deref(),
            row.values.tax_identifier.as_deref(),
            row.values.economic_activity_code.as_deref(),
            row.values.issue_location.as_deref(),
            row.values.administrative_area_code.as_deref(),
            row.values.environment.as_deref(),
            row.values.site_name.as_deref(),
            row.values.resolution_number.as_deref(),
            row.values.resolution_date.as_deref(),
            row.values.numbering_prefix.as_deref(),
            row.values.range_from.as_deref(),
            row.values.range_to.as_deref(),
            row.values.valid_from.as_deref(),
            row.values.valid_until.as_deref(),
        ] {
            validate_cell(cell)?;
        }
        out.push(FiscalProfileImportRowInput {
            row_number: row.row_number,
            values: FiscalProfileImportRowValues {
                country_code: row.values.country_code,
                tax_identifier: row.values.tax_identifier,
                economic_activity_code: row.values.economic_activity_code,
                issue_location: row.values.issue_location,
                administrative_area_code: row.values.administrative_area_code,
                environment: row.values.environment,
                site_name: row.values.site_name,
                resolution_number: row.values.resolution_number,
                resolution_date: row.values.resolution_date,
                numbering_prefix: row.values.numbering_prefix,
                range_from: row.values.range_from,
                range_to: row.values.range_to,
                valid_from: row.values.valid_from,
                valid_until: row.values.valid_until,
            },
        });
    }
    Ok(out)
}

// ============================================================================
// 12 Procedure Handlers
// ============================================================================

async fn run_blocking<F>(f: F) -> ProcedureOutcome
where
    F: FnOnce() -> Result<ProcedureOutput, TrpcError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn preview_products(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewProducts") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewProducts =
        match parse_raw_input(raw_input, "launchMigration.previewProducts") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_product_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewProductImportInput {
        data_mode: wire.data_mode,
        source_name,
        decimal_format: wire.decimal_format.unwrap_or_default(),
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_product_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_products(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "launchMigration.importProducts") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WireCommitProducts =
        match parse_raw_input(raw_input, "launchMigration.importProducts") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_product_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitProductImportInput {
        preview: PreviewProductImportInput {
            data_mode: wire.data_mode,
            source_name,
            decimal_format: wire.decimal_format.unwrap_or_default(),
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| commit_launch_product_import(conn, anchor.as_ref(), &actor, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn preview_customers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewCustomers") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewCustomers =
        match parse_raw_input(raw_input, "launchMigration.previewCustomers") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_customer_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewCustomerImportInput {
        data_mode: wire.data_mode,
        source_name,
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_customer_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_customers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "launchMigration.importCustomers") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WireCommitCustomers =
        match parse_raw_input(raw_input, "launchMigration.importCustomers") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_customer_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitCustomerImportInput {
        preview: PreviewCustomerImportInput {
            data_mode: wire.data_mode,
            source_name,
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| commit_launch_customer_import(conn, anchor.as_ref(), &actor, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn preview_providers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewProviders") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewProviders =
        match parse_raw_input(raw_input, "launchMigration.previewProviders") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_provider_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewProviderImportInput {
        data_mode: wire.data_mode,
        source_name,
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_provider_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_providers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "launchMigration.importProviders") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WireCommitProviders =
        match parse_raw_input(raw_input, "launchMigration.importProviders") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_provider_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitProviderImportInput {
        preview: PreviewProviderImportInput {
            data_mode: wire.data_mode,
            source_name,
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| commit_launch_provider_import(conn, anchor.as_ref(), &actor, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn preview_customer_balances(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewCustomerBalances")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewCustomerBalances =
        match parse_raw_input(raw_input, "launchMigration.previewCustomerBalances") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_customer_balance_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewCustomerBalanceImportInput {
        data_mode: wire.data_mode,
        source_name,
        decimal_format: wire.decimal_format.unwrap_or_default(),
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_customer_balance_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_customer_balances(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_admin(state, ctx, "launchMigration.importCustomerBalances") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let wire: WireCommitCustomerBalances =
        match parse_raw_input(raw_input, "launchMigration.importCustomerBalances") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_customer_balance_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitCustomerBalanceImportInput {
        preview: PreviewCustomerBalanceImportInput {
            data_mode: wire.data_mode,
            source_name,
            decimal_format: wire.decimal_format.unwrap_or_default(),
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| {
                commit_launch_customer_balance_import(conn, anchor.as_ref(), &actor, &input)
            })
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn preview_opening_cash(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewOpeningCash") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewOpeningCash =
        match parse_raw_input(raw_input, "launchMigration.previewOpeningCash") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_opening_cash_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewOpeningCashImportInput {
        data_mode: wire.data_mode,
        source_name,
        decimal_format: wire.decimal_format.unwrap_or_default(),
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_opening_cash_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_opening_cash(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "launchMigration.importOpeningCash") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WireCommitOpeningCash =
        match parse_raw_input(raw_input, "launchMigration.importOpeningCash") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_opening_cash_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitOpeningCashImportInput {
        preview: PreviewOpeningCashImportInput {
            data_mode: wire.data_mode,
            source_name,
            decimal_format: wire.decimal_format.unwrap_or_default(),
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| {
                commit_launch_opening_cash_import(conn, anchor.as_ref(), &actor, &input)
            })
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn preview_fiscal_profiles(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "launchMigration.previewFiscalProfiles") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WirePreviewFiscalProfiles =
        match parse_raw_input(raw_input, "launchMigration.previewFiscalProfiles") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_fiscal_profile_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = PreviewFiscalProfileImportInput {
        data_mode: wire.data_mode,
        source_name,
        rows,
    };
    let db = state.db.clone();
    run_blocking(move || {
        let out = db
            .with_conn(|conn| preview_launch_fiscal_profile_import(conn, &tenant_id, &input))
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}

pub async fn import_fiscal_profiles(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "launchMigration.importFiscalProfiles")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let wire: WireCommitFiscalProfiles =
        match parse_raw_input(raw_input, "launchMigration.importFiscalProfiles") {
            Ok(i) => i,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) =
        validate_commit_envelope(wire.data_mode, wire.confirmed_real_data, &wire.preview_hash)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let source_name = match validate_source_name(&wire.source_name) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let rows = match convert_fiscal_profile_rows(wire.rows) {
        Ok(r) => r,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let input = CommitFiscalProfileImportInput {
        preview: PreviewFiscalProfileImportInput {
            data_mode: wire.data_mode,
            source_name,
            rows,
        },
        confirmed_real_data: wire.confirmed_real_data,
        preview_hash: wire.preview_hash,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let site_id = ctx.site_id.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or(ctx.request_device_id.clone());
    let (op_id, idem_key) = parse_envelope_ids(ctx.command_envelope_header.as_deref());
    run_blocking(move || {
        let actor = LaunchImportActor {
            tenant_id: &tenant_id,
            user_id: &user.id,
            site_id: site_id.as_deref(),
            paired_site_id: paired_site_id.as_deref(),
            device_id: device_id.as_deref(),
            operation_id: op_id.as_deref(),
            idempotency_key: idem_key.as_deref(),
        };
        let out = db
            .with_conn(|conn| {
                commit_launch_fiscal_profile_import(conn, anchor.as_ref(), &actor, &input)
            })
            .map_err(map_err)?;
        to_js_json_output(out)
    })
    .await
}
