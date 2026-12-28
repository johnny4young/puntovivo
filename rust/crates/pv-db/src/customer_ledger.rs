//! Customer accounts receivable ledger (`customerLedger.*`):
//! - `list`, `getBalance`
//! - `addPayment`, `addTillPayment`, `addAdjustment`

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_sessions::{assert_cash_session_still_open, insert_cash_movement_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::money::{round_money, round_payable};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const TILL_PAYMENT_NOTE_MAX: usize = 240;

#[derive(Debug)]
pub enum CustomerLedgerError {
    NotFound(String),
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Internal {
        error_code: Option<&'static str>,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for CustomerLedgerError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for CustomerLedgerError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

/// Mirrors `tryRoundMoneyToSafeCents` in `packages/server/src/lib/money.ts`.
pub fn try_round_money_to_safe_cents(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = round_money(value);
    let cents = (rounded * 100.0).round();
    if cents.abs() > 9_007_199_254_740_991.0 {
        return None;
    }
    Some(rounded)
}

#[derive(Debug, Clone, Copy)]
struct CashPaymentPlan {
    cash_amount: f64,
    residual_amount: f64,
}

fn plan_cash_payment(amount: f64, currency_code: &str) -> CashPaymentPlan {
    let cash_amount = round_payable(amount, Some(currency_code), None);
    CashPaymentPlan {
        cash_amount,
        residual_amount: round_money(cash_amount - amount),
    }
}

fn assert_cash_payment_payable(
    plan: CashPaymentPlan,
    amount: f64,
    owed: f64,
    currency_code: &str,
) -> Result<(), CustomerLedgerError> {
    if plan.residual_amount != 0.0 && amount != owed {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("SALE_TENDER_NOT_PAYABLE_UNIT"),
            message: "Payment amounts must use the currency payable unit".to_string(),
            details: Some(json!({ "currencyCode": currency_code })),
        });
    }
    Ok(())
}

pub fn read_customer_balance(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<f64, DbError> {
    let total: f64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0)
         FROM customer_ledger_entries
         WHERE tenant_id = ?1 AND customer_id = ?2",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    Ok(round_money(total))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerLedgerEntryRow {
    pub id: String,
    pub tenant_id: String,
    pub customer_id: String,
    pub occurred_at: String,
    pub kind: String,
    pub amount: f64,
    pub due_date: Option<String>,
    pub reference_sale_id: Option<String>,
    pub note: Option<String>,
    pub created_by: Option<String>,
    pub created_at: String,
}

pub fn list_customer_ledger_entries(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
    limit: i64,
) -> Result<Vec<CustomerLedgerEntryRow>, DbError> {
    let clamped = limit.clamp(1, 500);
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, customer_id, occurred_at, kind, amount,
                due_date, reference_sale_id, note, created_by, created_at
         FROM customer_ledger_entries
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY occurred_at DESC
         LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, customer_id, clamped], |r| {
            Ok(CustomerLedgerEntryRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                customer_id: r.get(2)?,
                occurred_at: r.get(3)?,
                kind: r.get(4)?,
                amount: r.get(5)?,
                due_date: r.get(6)?,
                reference_sale_id: r.get(7)?,
                note: r.get(8)?,
                created_by: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceSummary {
    pub balance: f64,
    pub credit_limit: f64,
}

pub fn get_customer_balance_summary(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<CustomerBalanceSummary, DbError> {
    let credit_limit: f64 = conn
        .query_row(
            "SELECT coalesce(credit_limit, 0) FROM customers
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0.0);
    let balance = read_customer_balance(conn, tenant_id, customer_id)?;
    Ok(CustomerBalanceSummary {
        balance,
        credit_limit,
    })
}

struct ActiveSessionInfo {
    id: String,
    site_id: String,
    register_name: String,
}

fn find_active_cash_session(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
) -> Result<Option<ActiveSessionInfo>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, site_id, register_name FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, cashier_id],
            |r| {
                Ok(ActiveSessionInfo {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    register_name: r.get(2)?,
                })
            },
        )
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn insert_audited_paid_in_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    session: &ActiveSessionInfo,
    amount: f64,
    reference_id: &str,
    note: &str,
    customer_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(String, String), CustomerLedgerError> {
    if !assert_cash_session_still_open(tx, tenant_id, &session.id)? {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CASH_SESSION_REQUIRED"),
            message:
                "Cash session was closed between the precondition check and the transaction body"
                    .to_string(),
            details: Some(json!({ "cashSessionId": session.id })),
        });
    }
    let now = now_iso_utc();
    let movement_id = insert_cash_movement_in_tx(
        tx,
        tenant_id,
        &session.id,
        "paid_in",
        amount,
        Some(reference_id),
        note,
        actor_id,
        &now,
    )?
    .ok_or_else(|| CustomerLedgerError::Internal {
        error_code: Some("CASH_MOVEMENT_PERSIST_FAILED"),
        message: "insertCashMovement returned null despite amount > 0".to_string(),
    })?;

    let after_val = json!({
        "sessionId": session.id,
        "type": "paid_in",
        "amount": amount,
    });
    let meta_val = json!({
        "siteId": session.site_id,
        "registerName": session.register_name,
        "note": note,
        "customerId": customer_id,
        "ledgerEntryId": reference_id,
    });
    let audit_log_id = write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "cash_session.movement",
            resource_type: "cash_movement",
            resource_id: &movement_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;

    Ok((movement_id, audit_log_id))
}

#[allow(clippy::too_many_arguments)]
fn insert_payable_rounding_residual_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
    residual_entry_id: &str,
    residual_amount: f64,
    currency_code: &str,
    source: &str,
    cash_session_id: Option<&str>,
    payment_entry_id: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<String, CustomerLedgerError> {
    let note = "Payable-unit rounding on full settlement";
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO customer_ledger_entries (
            id, tenant_id, customer_id, occurred_at, kind, amount, note, created_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'adjustment', ?5, ?6, ?7, ?4)",
        params![
            residual_entry_id,
            tenant_id,
            customer_id,
            now,
            residual_amount,
            note,
            actor_id,
        ],
    )?;
    let after_val = json!({
        "ledgerEntryId": residual_entry_id,
        "amount": residual_amount,
        "note": note,
    });
    let meta_val = json!({
        "source": source,
        "cashSessionId": cash_session_id,
        "paymentEntryId": payment_entry_id,
        "currencyCode": currency_code,
    });
    let audit_id = write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "customer.ledger.adjust",
            resource_type: "customer",
            resource_id: customer_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;
    Ok(audit_id)
}

// ============================================================================
// customerLedger.addPayment
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn add_customer_ledger_payment_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    actor_id: &str,
    customer_id: &str,
    raw_amount: f64,
    note: Option<&str>,
    payment_method: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<String, CustomerLedgerError> {
    let customer_name: Option<String> = conn
        .query_row(
            "SELECT name FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cust_name) = customer_name else {
        return Err(CustomerLedgerError::NotFound(
            "CUSTOMER_NOT_FOUND".to_string(),
        ));
    };

    let paid = try_round_money_to_safe_cents(raw_amount.abs());
    let Some(paid) = paid.filter(|&p| raw_amount > 0.0 && p != 0.0) else {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CUSTOMER_LEDGER_INVALID_AMOUNT"),
            message: "CUSTOMER_LEDGER_INVALID_AMOUNT".to_string(),
            details: None,
        });
    };

    let is_cash = payment_method == Some("cash");
    let currency_code = if is_cash {
        Some(resolve_tenant_locale(conn, tenant_id)?.currency)
    } else {
        None
    };
    let plan = match currency_code.as_deref() {
        Some(cc) => plan_cash_payment(paid, cc),
        None => CashPaymentPlan {
            cash_amount: paid,
            residual_amount: 0.0,
        },
    };
    let payment_entry_id = if plan.cash_amount > 0.0 {
        Some(nanoid_21())
    } else {
        None
    };
    let residual_entry_id = if plan.residual_amount != 0.0 {
        Some(nanoid_21())
    } else {
        None
    };

    let active_session = if is_cash {
        match site_id {
            Some(sid) => find_active_cash_session(conn, tenant_id, sid, actor_id)?,
            None => None,
        }
    } else {
        None
    };

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if let (Some(cc), Some(_)) = (currency_code.as_deref(), residual_entry_id.as_ref()) {
        let owed = read_customer_balance(&tx, tenant_id, customer_id)?;
        assert_cash_payment_payable(plan, paid, owed, cc)?;
    }

    if let Some(ref pid) = payment_entry_id {
        tx.execute(
            "INSERT INTO customer_ledger_entries (
                id, tenant_id, customer_id, occurred_at, kind, amount, note, created_by, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'payment', ?5, ?6, ?7, ?4)",
            params![
                pid,
                tenant_id,
                customer_id,
                now,
                -plan.cash_amount,
                note,
                actor_id,
            ],
        )?;
    }

    if let (Some(session), Some(pid)) = (active_session.as_ref(), payment_entry_id.as_deref()) {
        let user_note = note.map(str::trim).filter(|s| !s.is_empty());
        let raw_mov_note = match user_note {
            Some(un) => format!("{cust_name} · {un}"),
            None => cust_name.clone(),
        };
        let mov_note: String = raw_mov_note.chars().take(TILL_PAYMENT_NOTE_MAX).collect();
        insert_audited_paid_in_in_tx(
            &tx,
            tenant_id,
            actor_id,
            session,
            plan.cash_amount,
            pid,
            &mov_note,
            customer_id,
            anchor_key,
        )?;
    }

    if let (Some(cc), Some(rid)) = (currency_code.as_deref(), residual_entry_id.as_deref()) {
        insert_payable_rounding_residual_in_tx(
            &tx,
            tenant_id,
            actor_id,
            customer_id,
            rid,
            plan.residual_amount,
            cc,
            "ledger_payable_rounding",
            active_session.as_ref().map(|s| s.id.as_str()),
            payment_entry_id.as_deref(),
            anchor_key,
        )?;
    }

    tx.commit()?;
    Ok(payment_entry_id.or(residual_entry_id).unwrap_or_default())
}

// ============================================================================
// customerLedger.addTillPayment
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerTillPaymentResult {
    pub ledger_entry_id: String,
    pub movement_id: Option<String>,
    pub residual_entry_id: Option<String>,
    pub balance: f64,
}

#[derive(Debug, Clone)]
pub struct TillPaymentOutcome {
    pub result: CustomerTillPaymentResult,
    pub session_id: String,
    pub cash_amount: f64,
    pub residual_amount: f64,
    pub payment_entry_id: Option<String>,
    pub audit_log_id: Option<String>,
    pub residual_audit_log_id: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn add_customer_till_payment_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    actor_id: &str,
    customer_id: &str,
    raw_amount: f64,
    note: Option<&str>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<TillPaymentOutcome, CustomerLedgerError> {
    let amount = try_round_money_to_safe_cents(raw_amount);
    let Some(amount) = amount.filter(|&a| a > 0.0) else {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CUSTOMER_LEDGER_INVALID_AMOUNT"),
            message: "CUSTOMER_LEDGER_INVALID_AMOUNT".to_string(),
            details: None,
        });
    };

    let currency_code = resolve_tenant_locale(conn, tenant_id)?.currency;
    let plan = plan_cash_payment(amount, &currency_code);

    let Some(sid) = site_id.filter(|s| !s.is_empty()) else {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CASH_SESSION_SITE_REQUIRED"),
            message: "An active site is required before taking a payment at the register"
                .to_string(),
            details: None,
        });
    };

    let customer_name: Option<String> = conn
        .query_row(
            "SELECT name FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cust_name) = customer_name else {
        return Err(CustomerLedgerError::NotFound(
            "CUSTOMER_NOT_FOUND".to_string(),
        ));
    };

    let Some(session) = find_active_cash_session(conn, tenant_id, sid, actor_id)? else {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CASH_SESSION_REQUIRED"),
            message: "An open cash session is required before taking a payment at the register"
                .to_string(),
            details: None,
        });
    };

    let user_note = note.map(str::trim).filter(|s| !s.is_empty());
    let raw_mov_note = match user_note {
        Some(un) => format!("{cust_name} · {un}"),
        None => cust_name,
    };
    let mov_note: String = raw_mov_note.chars().take(TILL_PAYMENT_NOTE_MAX).collect();

    let payment_entry_id = if plan.cash_amount > 0.0 {
        Some(nanoid_21())
    } else {
        None
    };
    let residual_entry_id = if plan.residual_amount != 0.0 {
        Some(nanoid_21())
    } else {
        None
    };

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Always re-verify the cash session inside the writer lock, even when the
    // payment settles a sub-unit payable rounding residual with cash_amount == 0.
    if !assert_cash_session_still_open(&tx, tenant_id, &session.id)? {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CASH_SESSION_REQUIRED"),
            message: "Cash session is no longer open".to_string(),
            details: None,
        });
    }

    let owed = read_customer_balance(&tx, tenant_id, customer_id)?;
    assert_cash_payment_payable(plan, amount, owed, &currency_code)?;
    if amount > owed {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CUSTOMER_TILL_PAYMENT_EXCEEDS_BALANCE"),
            message: "A payment at the register cannot exceed what the customer owes".to_string(),
            details: Some(json!({ "owed": owed, "amount": amount })),
        });
    }

    let mut movement_id: Option<String> = None;
    let mut audit_log_id: Option<String> = None;
    if let Some(ref pid) = payment_entry_id {
        tx.execute(
            "INSERT INTO customer_ledger_entries (
                id, tenant_id, customer_id, occurred_at, kind, amount, note, created_by, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'payment', ?5, ?6, ?7, ?4)",
            params![
                pid,
                tenant_id,
                customer_id,
                now,
                -plan.cash_amount,
                user_note,
                actor_id,
            ],
        )?;
        let (mid, aid) = insert_audited_paid_in_in_tx(
            &tx,
            tenant_id,
            actor_id,
            &session,
            plan.cash_amount,
            pid,
            &mov_note,
            customer_id,
            anchor_key,
        )?;
        movement_id = Some(mid);
        audit_log_id = Some(aid);
    }

    let residual_audit_log_id = if let Some(ref rid) = residual_entry_id {
        Some(insert_payable_rounding_residual_in_tx(
            &tx,
            tenant_id,
            actor_id,
            customer_id,
            rid,
            plan.residual_amount,
            &currency_code,
            "till_payable_rounding",
            Some(&session.id),
            payment_entry_id.as_deref(),
            anchor_key,
        )?)
    } else {
        None
    };

    tx.commit()?;
    let balance = round_money(owed - amount);
    let ledger_entry_id = payment_entry_id
        .clone()
        .or_else(|| residual_entry_id.clone())
        .unwrap_or_default();

    Ok(TillPaymentOutcome {
        result: CustomerTillPaymentResult {
            ledger_entry_id,
            movement_id,
            residual_entry_id,
            balance,
        },
        session_id: session.id,
        cash_amount: plan.cash_amount,
        residual_amount: plan.residual_amount,
        payment_entry_id,
        audit_log_id,
        residual_audit_log_id,
    })
}

// ============================================================================
// customerLedger.addAdjustment
// ============================================================================

pub fn add_customer_ledger_adjustment_tx(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
    raw_amount: f64,
    note: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<String, CustomerLedgerError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(CustomerLedgerError::NotFound(
            "CUSTOMER_NOT_FOUND".to_string(),
        ));
    }

    let amount = try_round_money_to_safe_cents(raw_amount);
    let Some(amount) = amount.filter(|&a| a != 0.0) else {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("CUSTOMER_LEDGER_INVALID_AMOUNT"),
            message: "CUSTOMER_LEDGER_INVALID_AMOUNT".to_string(),
            details: None,
        });
    };

    let currency_code = resolve_tenant_locale(conn, tenant_id)?.currency;
    if round_payable(amount, Some(&currency_code), None) != amount {
        return Err(CustomerLedgerError::BadRequest {
            error_code: Some("SALE_TENDER_NOT_PAYABLE_UNIT"),
            message: "Ledger adjustment amounts must use the currency payable unit".to_string(),
            details: Some(json!({ "currencyCode": currency_code })),
        });
    }

    let id = nanoid_21();
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO customer_ledger_entries (
            id, tenant_id, customer_id, occurred_at, kind, amount, note, created_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'adjustment', ?5, ?6, ?7, ?4)",
        params![id, tenant_id, customer_id, now, amount, note, actor_id],
    )?;

    let after_val = json!({
        "ledgerEntryId": id,
        "amount": amount,
        "note": note,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "customer.ledger.adjust",
            resource_type: "customer",
            resource_id: customer_id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_money_safely_and_plans_cop_payable_settlement() {
        assert_eq!(try_round_money_to_safe_cents(0.004), Some(0.0));
        assert_eq!(try_round_money_to_safe_cents(10.005), Some(10.01));
        assert_eq!(try_round_money_to_safe_cents(f64::INFINITY), None);

        let p = plan_cash_payment(1000.4, "COP");
        assert_eq!(p.cash_amount, 1000.0);
        assert_eq!(p.residual_amount, -0.4);
    }
}
