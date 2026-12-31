//! HTTP contract tests for all 21 `workforce.payroll.*` procedures:
//! policy (status, setAnnualOverride), profiles (list, get, events, create, end, replace, void),
//! periods (list, get, create, close), and runs (list, get, revision, preparation, create,
//! recalculate, review, approve).

#[path = "../../pv-db/tests/common/mod.rs"]
mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode, header};
use common::seeded_shop;
use http_body_util::BodyExt;
use pv_trpc::{AppState, ServerConfig, build_router, edge, security};
use rusqlite::{Connection, backup::Backup};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const PASSWORD: &str = "CashierPass1!";
const LOCAL: &str = "127.0.0.1:5000";

struct Shop {
    _dir: TempDir,
    config: ServerConfig,
}

impl Shop {
    fn from_conn(conn: &Connection) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payroll.db");
        let mut file = Connection::open(&path).unwrap();
        Backup::new(conn, &mut file).unwrap().step(-1).unwrap();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            db_path: path.to_string_lossy().into_owned(),
            encryption_key: None,
            busy_timeout_ms: 5_000,
            db_pool_size: 1,
            db_cache_size_kb: pv_db::DEFAULT_SQLITE_CACHE_KB,
            db_mmap_size_bytes: pv_db::DEFAULT_SQLITE_MMAP_BYTES,
            jwt_secret: "test-jwt-secret-32-bytes-minimum!".to_string(),
            authority_mode: "device_local".to_string(),
            app_version: "test".to_string(),
            upstream_fastify_url: None,
            cors_origins: vec![],
            force_secure_cookies: false,
            disabled_procedures: HashSet::new(),
            internal_publish_token: None,
            audit_anchor_key: None,
            static_web_dir: None,
            global_rate_limit_max: edge::DEFAULT_GLOBAL_RATE_LIMIT,
        };
        Self { _dir: dir, config }
    }

    fn open_db(&self) -> Connection {
        Connection::open(&self.config.db_path).unwrap()
    }

    fn new(extra_sql: &str) -> Self {
        static HASH: OnceLock<String> = OnceLock::new();
        let hash = HASH.get_or_init(|| security::hash_password_blocking(PASSWORD).unwrap());
        let conn = seeded_shop();
        conn.execute("UPDATE users SET password_hash = ?1", [hash])
            .unwrap();
        conn.execute_batch(
            "UPDATE tenants SET default_currency_code = 'COP' WHERE id = 't';
             INSERT OR REPLACE INTO tenant_locale_settings (tenant_id, country_code) VALUES ('t', 'CO');
             INSERT INTO tenants (id, name, slug, default_currency_code)
               VALUES ('foreign', 'Foreign Tenant', 'foreign-payroll', 'COP');
             INSERT INTO companies (id, tenant_id, name)
               VALUES ('foreign-co', 'foreign', 'Foreign Co');
             INSERT INTO sites (id, tenant_id, company_id, name)
               VALUES ('foreign-site', 'foreign', 'foreign-co', 'Foreign Site');
             INSERT INTO tenant_locale_settings (tenant_id, country_code)
               VALUES ('foreign', 'CO');",
        )
        .unwrap();
        for (id, tid, email, name, role) in [
            ("admin", "t", "admin@t.co", "Admin User", "admin"),
            ("mgr", "t", "mgr@t.co", "Manager User", "manager"),
            ("worker-a", "t", "worker-a@t.co", "Worker A", "cashier"),
            ("worker-b", "t", "worker-b@t.co", "Worker B", "cashier"),
            ("worker-c", "t", "worker-c@t.co", "Worker C", "cashier"),
            (
                "foreign-admin",
                "foreign",
                "foreign-admin@f.co",
                "Foreign Admin",
                "admin",
            ),
            (
                "foreign-worker",
                "foreign",
                "foreign-worker@f.co",
                "Foreign Worker",
                "cashier",
            ),
        ] {
            conn.execute(
                "INSERT INTO users (id, tenant_id, email, name, password_hash, role)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, tid, email, name, hash, role],
            )
            .unwrap();
        }
        conn.execute_batch(extra_sql).unwrap();
        Self::from_conn(&conn)
    }

    fn state(&self) -> AppState {
        AppState::open(self.config.clone()).unwrap()
    }

    fn router(&self) -> Router {
        build_router(self.state())
    }
}

struct AuthSession {
    token: String,
    cookie: String,
    csrf: String,
    device_id: String,
}

async fn body_json(resp: Response<Body>) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn extract_cookies(resp: &Response<Body>) -> (String, String) {
    let mut pairs = Vec::new();
    let mut csrf = String::new();
    for val in resp.headers().get_all(header::SET_COOKIE) {
        if let Ok(s) = val.to_str()
            && let Some(first) = s.split(';').next()
        {
            pairs.push(first.to_string());
            if let Some(rest) = first.strip_prefix("puntovivo_csrf=") {
                csrf = rest.to_string();
            }
        }
    }
    (pairs.join("; "), csrf)
}

async fn login_with_device(app: &Router, email: &str) -> AuthSession {
    let login_req = Request::post("/api/trpc/auth.login")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "email": email, "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    let login_resp = app.clone().oneshot(login_req).await.unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let (cookie, csrf) = extract_cookies(&login_resp);
    let login_json = body_json(login_resp).await;
    let token = login_json["result"]["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    let reg_req = Request::post("/api/trpc/auth.registerDevice")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(
            json!({ "kind": "web", "name": "Payroll POS" }).to_string(),
        ))
        .unwrap();
    let reg_resp = app.clone().oneshot(reg_req).await.unwrap();
    assert_eq!(reg_resp.status(), StatusCode::OK);
    let reg_json = body_json(reg_resp).await;
    let device_id = reg_json["result"]["data"]["deviceId"]
        .as_str()
        .unwrap()
        .to_string();

    AuthSession {
        token,
        cookie,
        csrf,
        device_id,
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn call_query(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: Option<&Value>,
) -> (StatusCode, Value) {
    let url = match input {
        Some(v) => format!("/api/trpc/{path}?input={}", percent_encode(&v.to_string())),
        None => format!("/api/trpc/{path}"),
    };
    let req = Request::get(&url)
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-device-id", &session.device_id)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

async fn call_mutation(
    app: &Router,
    session: &AuthSession,
    path: &str,
    input: &Value,
    op_seed: &str,
) -> (StatusCode, Value) {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in op_seed.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let op_uuid = format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (h >> 32) as u32,
        ((h >> 16) & 0xffff) as u16,
        (h & 0x0fff) as u16,
        ((h >> 4) & 0x0fff) as u16,
        h & 0x0000_ffff_ffff_ffff,
    );
    let h2 = h.rotate_left(17) ^ 0x9e3779b97f4a7c15;
    let idem_uuid = format!(
        "{:08x}-{:04x}-4{:03x}-9{:03x}-{:012x}",
        (h2 >> 32) as u32,
        ((h2 >> 16) & 0xffff) as u16,
        (h2 & 0x0fff) as u16,
        ((h2 >> 4) & 0x0fff) as u16,
        h2 & 0x0000_ffff_ffff_ffff,
    );
    let envelope = json!({
        "operationId": op_uuid,
        "idempotencyKey": idem_uuid,
        "clientCreatedAt": "2026-09-01T12:00:00.000Z",
    })
    .to_string();

    let req = Request::post(format!("/api/trpc/{path}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", session.token))
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("x-device-id", &session.device_id)
        .header("x-puntovivo-envelope", envelope)
        .extension(ConnectInfo(LOCAL.parse::<SocketAddr>().unwrap()))
        .body(Body::from(input.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, body_json(resp).await)
}

fn sample_profile(user_id: &str, site_id: &str, effective_from: &str) -> Value {
    json!({
        "userId": user_id,
        "siteId": site_id,
        "countryCode": "CO",
        "identificationType": "CC",
        "identificationNumber": format!("1000-{user_id}"),
        "contributorType": "01",
        "contributorSubtype": null,
        "contractKind": "indefinite",
        "integralSalary": false,
        "arlRiskClass": 1,
        "healthEntity": "Private health entity",
        "pensionEntity": "Private pension entity",
        "compensationFund": "Private compensation fund",
        "transportAssistanceEligible": false,
        "paymentMethod": "cash",
        "paymentAccountLast4": null,
        "effectiveFrom": effective_from,
        "effectiveUntil": null,
    })
}

fn sample_settlement(user_id: &str) -> Value {
    json!({
        "userId": user_id,
        "payrollDays": 30,
        "ordinaryWorkedSeconds": null,
        "employeeClassification": "private_cst",
        "holidayCalendarReviewed": true,
        "employeeRestDayReviewed": true,
        "contributionExemption": "does_not_apply",
        "contributionBaseAmount": 2_000_000,
        "transportAssistance": "does_not_apply",
        "withholding": {
            "status": "complete",
            "amount": 0,
            "reason": "Reviewed withholding for the current payroll period"
        },
        "benefitsReviewed": true,
        "reviewReason": "Reviewed against private employee payroll evidence",
        "manualConcepts": []
    })
}

#[tokio::test]
async fn payroll_policy_status_and_annual_override_contract() {
    let shop = Shop::new("");
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;
    let mgr = login_with_device(&app, "mgr@t.co").await;

    // Manager forbidden
    let (st, _) = call_query(&app, &mgr, "workforce.payroll.policy.status", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call_mutation(
        &app,
        &mgr,
        "workforce.payroll.policy.setAnnualOverride",
        &json!({
            "year": 2027,
            "minimumMonthlyWage": 1_900_000,
            "transportAssistance": 270_000,
            "note": "Decreto SMMLV 2027 oficial"
        }),
        "mgr-override",
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Status returns CO policies and horizon
    let (st, body) = call_query(&app, &admin, "workforce.payroll.policy.status", None).await;
    assert_eq!(st, StatusCode::OK, "body={body}");
    let data = &body["result"]["data"];
    assert_eq!(data["horizon"]["lastEffectiveUntil"], "2028-01-01");
    assert_eq!(data["policies"].as_array().unwrap().len(), 5);
    assert_eq!(data["overrides"], json!({}));

    // Rejects unsupported non-provisional year 2028
    let (st, body) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &json!({
            "year": 2028,
            "minimumMonthlyWage": 1_900_000,
            "transportAssistance": 270_000,
            "note": "Unsupported future year"
        }),
        "override-2028",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "body={body}");

    // Save 2027 override + replay idempotently
    let override_payload = json!({
        "year": 2027,
        "minimumMonthlyWage": 1_900_000,
        "transportAssistance": 270_000,
        "note": "Decreto SMMLV 2027 oficial"
    });
    let (st, saved) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &override_payload,
        "override-2027-1",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "saved={saved}");
    assert_eq!(saved["result"]["data"]["year"], 2027);
    assert_eq!(saved["result"]["data"]["minimumMonthlyWage"], 1_900_000);

    let (st, replayed) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &override_payload,
        "override-2027-1",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replayed["result"]["data"], saved["result"]["data"]);

    let (st, updated_status) =
        call_query(&app, &admin, "workforce.payroll.policy.status", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_status["result"]["data"]["overrides"]["2027"]["minimumMonthlyWage"],
        1_900_000
    );

    // Exactly one audit log for the replayed command
    let conn = shop.open_db();
    let audit_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM audit_logs WHERE action = 'payroll_policy.annual_override.updated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audit_count, 1);
}

#[tokio::test]
async fn payroll_profiles_lifecycle_pagination_privacy_and_isolation() {
    let shop = Shop::new("");
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;
    let foreign_admin = login_with_device(&app, "foreign-admin@f.co").await;
    let mgr = login_with_device(&app, "mgr@t.co").await;

    let (st, _) = call_query(
        &app,
        &mgr,
        "workforce.payroll.profiles.list",
        Some(&json!({ "limit": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let private_reason = "Reviewed private payroll transport evidence";
    let input_a = json!({
        "profile": sample_profile("worker-a", "s", "2026-01-01"),
        "reason": private_reason,
    });
    let (st, created_a) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &input_a,
        "prof-create-a",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "created_a={created_a}");
    let id_a = created_a["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(created_a["result"]["data"]["version"], 1);

    // Exact replay returns same result
    let (st, replayed) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &input_a,
        "prof-create-a",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replayed["result"]["data"], created_a["result"]["data"]);

    // Mismatched replay -> IDEMPOTENCY_KEY_CONFLICT
    let (st, conflict) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({
            "profile": sample_profile("worker-a", "s", "2026-01-01"),
            "reason": "Reviewed private payroll transport evidence changed",
        }),
        "prof-create-a",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "conflict={conflict}");
    assert_eq!(
        conflict["error"]["data"]["errorCode"],
        "IDEMPOTENCY_KEY_CONFLICT"
    );

    // Privacy check: audit_logs & idempotency_keys never leak private reason or ID number
    {
        let conn = shop.open_db();
        let leaked_audit: i64 = conn
            .query_row(
                "SELECT count(*) FROM audit_logs
                 WHERE coalesce(before, '') LIKE '%1000-worker-a%'
                    OR coalesce(after, '') LIKE '%1000-worker-a%'
                    OR coalesce(metadata, '') LIKE '%transport evidence%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked_audit, 0);
        let leaked_idem: i64 = conn
            .query_row(
                "SELECT count(*) FROM idempotency_keys
                 WHERE coalesce(result_ref, '') LIKE '%1000-worker-a%'
                    OR coalesce(result_ref, '') LIKE '%transport evidence%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leaked_idem, 0);
    }

    // Overlap rejected
    let (st, overlap) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({
            "profile": sample_profile("worker-a", "s", "2026-02-01"),
            "reason": private_reason,
        }),
        "prof-overlap-a",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "overlap={overlap}");
    assert_eq!(
        overlap["error"]["data"]["errorCode"],
        "PAYROLL_PROFILE_OVERLAP"
    );

    // Create worker-b, worker-c, and a foreign tenant profile
    let (st, created_b) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({ "profile": sample_profile("worker-b", "s", "2026-02-01"), "reason": private_reason }),
        "prof-create-b",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let id_b = created_b["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, created_c) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({ "profile": sample_profile("worker-c", "s", "2026-03-01"), "reason": private_reason }),
        "prof-create-c",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let id_c = created_c["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, foreign) = call_mutation(
        &app,
        &foreign_admin,
        "workforce.payroll.profiles.create",
        &json!({ "profile": sample_profile("foreign-worker", "foreign-site", "2026-01-01"), "reason": private_reason }),
        "prof-create-foreign",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let foreign_id = foreign["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Cross-tenant get -> PAYROLL_NOT_FOUND
    let (st, err) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.get",
        Some(&json!({ "id": foreign_id, "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "err={err}");
    assert_eq!(err["error"]["data"]["errorCode"], "PAYROLL_NOT_FOUND");

    // Keyset pagination on list
    let (st, page1) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.list",
        Some(&json!({ "limit": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        page1["result"]["data"]["items"].as_array().unwrap().len(),
        2
    );
    let cursor = &page1["result"]["data"]["nextCursor"];
    assert!(!cursor.is_null());

    let (st, page2) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.list",
        Some(&json!({ "limit": 2, "cursor": cursor })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        page2["result"]["data"]["items"].as_array().unwrap().len(),
        1
    );
    assert!(page2["result"]["data"]["nextCursor"].is_null());

    // End profile A, then replace profile B, then void profile C
    let (st, ended_a) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.end",
        &json!({
            "id": id_a,
            "siteId": "s",
            "expectedVersion": 1,
            "effectiveUntil": "2026-06-01",
            "reason": "Ending payroll profile after site reassignment"
        }),
        "prof-end-a",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "ended_a={ended_a}");
    assert_eq!(ended_a["result"]["data"]["version"], 2);

    // Events pagination on A (2 events: v2 ended, v1 created)
    let (st, ev1) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.events",
        Some(&json!({ "id": id_a, "siteId": "s", "limit": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "ev1={ev1}");
    assert_eq!(ev1["result"]["data"]["items"][0]["kind"], "ended");
    assert_eq!(ev1["result"]["data"]["nextCursor"], 2);

    let (st, ev2) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.events",
        Some(&json!({ "id": id_a, "siteId": "s", "limit": 1, "beforeVersion": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ev2["result"]["data"]["items"][0]["kind"], "created");
    assert!(ev2["result"]["data"]["nextCursor"].is_null());

    // Replace B effective 2026-05-01
    let mut replacement_b = sample_profile("worker-b", "s", "2026-05-01");
    replacement_b["arlRiskClass"] = json!(3);
    let (st, rep_b) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.replace",
        &json!({
            "id": id_b,
            "siteId": "s",
            "expectedVersion": 1,
            "profile": replacement_b,
            "reason": "Updating ARL risk class after role transfer"
        }),
        "prof-replace-b",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rep_b={rep_b}");
    let rep_b_id = rep_b["result"]["data"]["id"].as_str().unwrap();
    assert_ne!(rep_b_id, id_b);
    let (st, fetched_rep) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.get",
        Some(&json!({ "id": rep_b_id, "siteId": "s" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched_rep["result"]["data"]["predecessorId"], id_b);
    assert_eq!(fetched_rep["result"]["data"]["arlRiskClass"], 3);

    // Void C
    let (st, void_c) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.void",
        &json!({
            "id": id_c,
            "siteId": "s",
            "expectedVersion": 1,
            "reason": "Voiding profile created for wrong employee"
        }),
        "prof-void-c",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "void_c={void_c}");
    assert_eq!(void_c["result"]["data"]["version"], 2);

    // Default list excludes voided; includeVoided=true includes it
    let (st, list_no_void) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.list",
        Some(&json!({ "userId": "worker-c" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        list_no_void["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let (st, list_with_void) = call_query(
        &app,
        &admin,
        "workforce.payroll.profiles.list",
        Some(&json!({ "userId": "worker-c", "includeVoided": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        list_with_void["result"]["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn payroll_periods_runs_attendance_adjustment_and_close_end_to_end() {
    let shop = Shop::new(
        "INSERT INTO employment_contracts (
            id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            time_zone, currency_code, pay_basis, pay_amount, version,
            created_by_user_id, updated_by_user_id, created_at, updated_at
         ) VALUES
            ('contract-a', 't', 'worker-a', 's', 'Operator', '2026-01-01', NULL,
             'America/Bogota', 'COP', 'monthly', 2000000, 1, 'admin', 'admin',
             '2026-08-01T12:00:00.000Z', '2026-08-01T12:00:00.000Z'),
            ('contract-b', 't', 'worker-b', 's', 'Cashier', '2026-01-01', NULL,
             'America/Bogota', 'COP', 'hourly', 10000, 1, 'admin', 'admin',
             '2026-08-01T12:00:00.000Z', '2026-08-01T12:00:00.000Z');
         INSERT INTO employee_shifts (
            id, tenant_id, user_id, site_id, clocked_in_at, clocked_out_at,
            created_at, updated_at
         ) VALUES (
            'shift-b-1', 't', 'worker-b', 's',
            '2026-08-10T13:00:00.000Z', '2026-08-10T22:00:00.000Z',
            '2026-08-10T13:00:00.000Z', '2026-08-10T22:00:00.000Z'
         );
         INSERT INTO employee_shift_breaks (
            id, tenant_id, employee_shift_id, user_id, started_at, ended_at,
            started_by_user_id, ended_by_user_id, created_at, updated_at
         ) VALUES (
            'break-b-1', 't', 'shift-b-1', 'worker-b',
            '2026-08-10T17:00:00.000Z', '2026-08-10T18:00:00.000Z',
            'worker-b', 'worker-b',
            '2026-08-10T17:00:00.000Z', '2026-08-10T18:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;

    // Create profiles for worker-a (monthly) and worker-b (hourly)
    for (uid, seed) in [("worker-a", "e2e-prof-a"), ("worker-b", "e2e-prof-b")] {
        let (st, body) = call_mutation(
            &app,
            &admin,
            "workforce.payroll.profiles.create",
            &json!({
                "profile": sample_profile(uid, "s", "2026-01-01"),
                "reason": "Reviewed payroll profile for August run"
            }),
            seed,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "prof={body}");
    }

    // Period policy guard: 2028-01-01 -> PAYROLL_POLICY_UNAVAILABLE with missingDate
    let (st, pol_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.create",
        &json!({
            "countryCode": "CO",
            "frequency": "monthly",
            "fromDate": "2028-01-01",
            "untilDate": "2028-02-01",
            "payDate": "2028-02-05",
            "currencyCode": "COP",
            "reason": "Reviewed unsupported 2028 payroll period"
        }),
        "period-2028",
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED, "pol_err={pol_err}");
    assert_eq!(
        pol_err["error"]["data"]["errorCode"],
        "PAYROLL_POLICY_UNAVAILABLE"
    );
    assert_eq!(
        pol_err["error"]["data"]["errorDetails"]["missingDate"],
        "2028-01-01"
    );

    // Create valid August 2026 period
    let (st, period) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.create",
        &json!({
            "countryCode": "CO",
            "frequency": "monthly",
            "fromDate": "2026-08-01",
            "untilDate": "2026-09-01",
            "payDate": "2026-09-05",
            "currencyCode": "COP",
            "reason": "Reviewed August 2026 payroll period"
        }),
        "period-aug",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "period={period}");
    let period_id = period["result"]["data"]["id"].as_str().unwrap().to_string();

    // Overlapping period rejected
    let (st, ov) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.create",
        &json!({
            "countryCode": "CO",
            "frequency": "biweekly",
            "fromDate": "2026-08-15",
            "untilDate": "2026-08-31",
            "payDate": "2026-09-01",
            "currencyCode": "COP",
            "reason": "Overlapping biweekly payroll period"
        }),
        "period-ov",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(ov["error"]["data"]["errorCode"], "PAYROLL_PERIOD_OVERLAP");

    // List and get period
    let (st, plist) = call_query(
        &app,
        &admin,
        "workforce.payroll.periods.list",
        Some(&json!({ "status": "open" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        plist["result"]["data"]["items"].as_array().unwrap().len(),
        1
    );

    let (st, pget) = call_query(
        &app,
        &admin,
        "workforce.payroll.periods.get",
        Some(&json!({ "id": period_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pget["result"]["data"]["fromDate"], "2026-08-01");

    // Closing period before approved regular run -> PAYROLL_PREREQUISITES_INCOMPLETE
    let (st, close_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.close",
        &json!({
            "id": period_id,
            "expectedVersion": 1,
            "reason": "Attempting premature period close"
        }),
        "period-close-early",
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        close_err["error"]["data"]["errorCode"],
        "PAYROLL_PREREQUISITES_INCOMPLETE"
    );

    // Create regular run
    let (st, run) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.create",
        &json!({
            "periodId": period_id,
            "kind": "regular",
            "originalRunId": null,
            "reason": "Created regular August payroll run"
        }),
        "run-reg-1",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "run={run}");
    let run_id = run["result"]["data"]["id"].as_str().unwrap().to_string();

    // Duplicate regular run -> PAYROLL_REGULAR_RUN_EXISTS
    let (st, dup) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.create",
        &json!({
            "periodId": period_id,
            "kind": "regular",
            "originalRunId": null,
            "reason": "Duplicate regular run attempt"
        }),
        "run-reg-dup",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        dup["error"]["data"]["errorCode"],
        "PAYROLL_REGULAR_RUN_EXISTS"
    );

    // Preparation resolves monthly worker-a and hourly worker-b (9h shift - 1h break = 28800s)
    let (st, prep) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "prep={prep}");
    let prep_data = &prep["result"]["data"];
    assert_eq!(prep_data["ready"], true);
    let authority_token = prep_data["authorityToken"].as_str().unwrap().to_string();
    assert_eq!(prep_data["employees"][0]["userId"], "worker-a");
    assert_eq!(prep_data["employees"][0]["payBasis"], "monthly");
    assert_eq!(prep_data["employees"][1]["userId"], "worker-b");
    assert_eq!(prep_data["employees"][1]["payBasis"], "hourly");
    assert_eq!(prep_data["employees"][1]["derivedWorkedSeconds"], 28_800);

    // Omitting an employee -> PAYROLL_EMPLOYEE_SET_CHANGED
    let (st, set_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": run_id,
            "expectedVersion": 1,
            "authorityToken": authority_token,
            "policyAcknowledged": true,
            "employees": [sample_settlement("worker-a")],
            "reason": "Attempt to omit hourly employee from regular run"
        }),
        "run-recalc-omit",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(
        set_err["error"]["data"]["errorCode"],
        "PAYROLL_EMPLOYEE_SET_CHANGED"
    );

    // Recalculate both employees completely
    let mut emp_b = sample_settlement("worker-b");
    emp_b["payrollDays"] = Value::Null;
    emp_b["ordinaryWorkedSeconds"] = json!(28_800);
    emp_b["contributionBaseAmount"] = json!(80_000);

    let (st, calc) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": run_id,
            "expectedVersion": 1,
            "authorityToken": authority_token,
            "policyAcknowledged": true,
            "employees": [sample_settlement("worker-a"), emp_b],
            "reason": "Calculated reviewed payroll evidence for August"
        }),
        "run-recalc-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "calc={calc}");
    assert_eq!(calc["result"]["data"]["currentRevision"], 1);
    assert_eq!(calc["result"]["data"]["version"], 2);

    // runs.list & runs.get & runs.revision pagination
    let (st, rlist) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.list",
        Some(&json!({ "periodId": period_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        rlist["result"]["data"]["items"].as_array().unwrap().len(),
        1
    );

    let (st, rget) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.get",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        rget["result"]["data"]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(rget["result"]["data"]["revisions"][0]["status"], "complete");
    assert_eq!(
        rget["result"]["data"]["revisions"][0]["grossAmount"],
        2_080_000
    );
    assert_eq!(
        rget["result"]["data"]["events"].as_array().unwrap().len(),
        2
    );

    let (st, rev1) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.revision",
        Some(&json!({ "runId": run_id, "revision": 1, "limit": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rev1={rev1}");
    assert_eq!(
        rev1["result"]["data"]["employees"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(rev1["result"]["data"]["employees"][0]["userId"], "worker-a");
    let rev_cursor = &rev1["result"]["data"]["nextCursor"];
    assert!(!rev_cursor.is_null());

    let (st, rev2) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.revision",
        Some(&json!({ "runId": run_id, "revision": 1, "limit": 1, "cursor": rev_cursor })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev2["result"]["data"]["employees"][0]["userId"], "worker-b");
    assert!(rev2["result"]["data"]["nextCursor"].is_null());
    let b_sources: Vec<&str> = rev2["result"]["data"]["employees"][0]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["kind"].as_str().unwrap())
        .collect();
    assert!(b_sources.contains(&"attendance"));
    assert!(b_sources.contains(&"payroll_profile"));
    assert!(b_sources.contains(&"employment_contract"));
    assert!(b_sources.contains(&"policy"));

    // Review then approve regular run
    let (st, reviewed) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.review",
        &json!({
            "runId": run_id,
            "expectedVersion": 2,
            "expectedRevision": 1,
            "reason": "Reviewed complete August payroll revision"
        }),
        "run-review-1",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reviewed={reviewed}");
    assert_eq!(reviewed["result"]["data"]["status"], "reviewed");
    assert_eq!(reviewed["result"]["data"]["version"], 3);

    let (st, approved) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.approve",
        &json!({
            "runId": run_id,
            "expectedVersion": 3,
            "expectedRevision": 1,
            "reason": "Approved reviewed August payroll revision"
        }),
        "run-approve-1",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "approved={approved}");
    assert_eq!(approved["result"]["data"]["status"], "approved");
    assert_eq!(approved["result"]["data"]["approvedRevision"], 1);
    assert_eq!(approved["result"]["data"]["version"], 4);

    // Create adjustment run referencing approved regular run
    let (st, adj_run) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.create",
        &json!({
            "periodId": period_id,
            "kind": "adjustment",
            "originalRunId": run_id,
            "reason": "Adjustment run for retroactive August bonus"
        }),
        "run-adj-create",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "adj_run={adj_run}");
    let adj_id = adj_run["result"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, adj_prep) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": adj_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "adj_prep={adj_prep}");
    assert_eq!(adj_prep["result"]["data"]["kind"], "adjustment");
    assert_eq!(adj_prep["result"]["data"]["ready"], true);
    let adj_token = adj_prep["result"]["data"]["authorityToken"]
        .as_str()
        .unwrap()
        .to_string();

    // Recalculate adjustment with zero base + manual bonus
    let mut adj_emp = sample_settlement("worker-a");
    adj_emp["payrollDays"] = json!(0);
    adj_emp["contributionBaseAmount"] = json!(0);
    adj_emp["manualConcepts"] = json!([{
        "category": "earning",
        "code": "retro_bonus",
        "label": "Retroactive bonus",
        "amount": 150_000,
        "reason": "Approved retroactive bonus for August shift coverage"
    }]);
    let (st, adj_calc) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": adj_id,
            "expectedVersion": 1,
            "authorityToken": adj_token,
            "policyAcknowledged": true,
            "employees": [adj_emp],
            "reason": "Calculated retroactive bonus adjustment"
        }),
        "run-adj-recalc",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "adj_calc={adj_calc}");
    assert_eq!(adj_calc["result"]["data"]["currentRevision"], 1);

    // Review & approve adjustment run
    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.review",
        &json!({
            "runId": adj_id,
            "expectedVersion": 2,
            "expectedRevision": 1,
            "reason": "Reviewed retroactive bonus adjustment"
        }),
        "run-adj-review",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.approve",
        &json!({
            "runId": adj_id,
            "expectedVersion": 3,
            "expectedRevision": 1,
            "reason": "Approved retroactive bonus adjustment"
        }),
        "run-adj-approve",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Close period now succeeds
    let (st, closed) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.close",
        &json!({
            "id": period_id,
            "expectedVersion": 1,
            "reason": "All August regular and adjustment runs approved"
        }),
        "period-close-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "closed={closed}");
    assert_eq!(closed["result"]["data"]["status"], "closed");
    assert_eq!(closed["result"]["data"]["version"], 2);
}

#[tokio::test]
async fn payroll_paired_terminal_blocked_on_multi_site_tenant() {
    let shop = Shop::new(
        "INSERT INTO sites (id, tenant_id, company_id, name, is_active)
         VALUES ('s2', 't', 'co', 'Second Branch', 1);",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;

    // Pair the admin device as a hub_client terminal to site 's'
    {
        let conn = shop.open_db();
        conn.execute(
            "UPDATE devices SET authority_role = 'hub_client', paired_site_id = 's' WHERE id = ?1",
            [&admin.device_id],
        )
        .unwrap();
    }

    let (st, body) = call_query(&app, &admin, "workforce.payroll.policy.status", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "body={body}");
    assert_eq!(
        body["error"]["data"]["errorCode"],
        "DEVICE_PAIRED_SITE_MISMATCH"
    );
}

#[tokio::test]
async fn payroll_2027_provisional_override_and_review_authority_guards() {
    let shop = Shop::new(
        "INSERT INTO employment_contracts (
            id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            time_zone, currency_code, pay_basis, pay_amount, version,
            created_by_user_id, updated_by_user_id, created_at, updated_at
         ) VALUES (
            'contract-2027', 't', 'worker-a', 's', 'Operator', '2026-01-01', NULL,
            'America/Bogota', 'COP', 'monthly', 2000000, 1, 'admin', 'admin',
            '2026-08-01T12:00:00.000Z', '2026-08-01T12:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;

    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({
            "profile": sample_profile("worker-a", "s", "2026-01-01"),
            "reason": "Reviewed profile for 2027 provisional test"
        }),
        "p2027-prof",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Mid-year split period across 2027-07-01 succeeds
    let (st, period) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.create",
        &json!({
            "countryCode": "CO",
            "frequency": "biweekly",
            "fromDate": "2027-06-25",
            "untilDate": "2027-07-10",
            "payDate": "2027-07-12",
            "currencyCode": "COP",
            "reason": "Split period crossing July 2027 rest-day transition"
        }),
        "p2027-period",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "period={period}");
    let period_id = period["result"]["data"]["id"].as_str().unwrap().to_string();

    let (st, run) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.create",
        &json!({
            "periodId": period_id,
            "kind": "regular",
            "originalRunId": null,
            "reason": "Regular run for 2027 provisional period"
        }),
        "p2027-run",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let run_id = run["result"]["data"]["id"].as_str().unwrap().to_string();

    // Without 2027 override, recalculation produces blocked revision with annual_parameters_unconfirmed
    let (st, prep1) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tok1 = prep1["result"]["data"]["authorityToken"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, calc1) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": run_id,
            "expectedVersion": 1,
            "authorityToken": tok1,
            "policyAcknowledged": true,
            "employees": [sample_settlement("worker-a")],
            "reason": "Attempt calculation while 2027 decree is provisional"
        }),
        "p2027-calc1",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "calc1={calc1}");

    // Blocked revision cannot be reviewed
    let (st, rev_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.review",
        &json!({
            "runId": run_id,
            "expectedVersion": 2,
            "expectedRevision": 1,
            "reason": "Attempt review on blocked provisional revision"
        }),
        "p2027-rev-fail",
    )
    .await;
    assert_eq!(st, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        rev_err["error"]["data"]["errorCode"],
        "PAYROLL_PREREQUISITES_INCOMPLETE"
    );

    // Confirm 2027 annual override -> recalc produces complete revision with 2 policy sources
    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &json!({
            "year": 2027,
            "minimumMonthlyWage": 1_900_000,
            "transportAssistance": 270_000,
            "note": "Decreto SMMLV 2027 oficial v1"
        }),
        "p2027-override1",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, prep2) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tok2 = prep2["result"]["data"]["authorityToken"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, calc2) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": run_id,
            "expectedVersion": 2,
            "authorityToken": tok2,
            "policyAcknowledged": true,
            "employees": [sample_settlement("worker-a")],
            "reason": "Recalculate after confirming 2027 SMMLV override"
        }),
        "p2027-calc2",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "calc2={calc2}");
    assert_eq!(calc2["result"]["data"]["currentRevision"], 2);

    // Verify both 2027 policy tranches were frozen as separate policy sources
    let (st, rev_detail) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.revision",
        Some(&json!({ "runId": run_id, "revision": 2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let policy_sources: Vec<&str> = rev_detail["result"]["data"]["employees"][0]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "policy")
        .map(|s| s["sourceId"].as_str().unwrap())
        .collect();
    assert_eq!(
        policy_sources,
        vec![
            "co-prepayroll-2027-h1-provisional-v1-confirmed",
            "co-prepayroll-2027-h2-provisional-v1-confirmed",
        ]
    );

    // Mutate 2027 override after calculation -> review rejects with PAYROLL_AUTHORITY_CHANGED
    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &json!({
            "year": 2027,
            "minimumMonthlyWage": 1_950_000,
            "transportAssistance": 275_000,
            "note": "Decreto SMMLV 2027 oficial v2"
        }),
        "p2027-override2",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, auth_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.review",
        &json!({
            "runId": run_id,
            "expectedVersion": 3,
            "expectedRevision": 2,
            "reason": "Review stale revision after override change"
        }),
        "p2027-rev-stale",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "auth_err={auth_err}");
    assert_eq!(
        auth_err["error"]["data"]["errorCode"],
        "PAYROLL_AUTHORITY_CHANGED"
    );

    // Recalculate with new override, review succeeds, then override mutation blocked with PAYROLL_STATE_INVALID
    let (st, prep3) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tok3 = prep3["result"]["data"]["authorityToken"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.recalculate",
        &json!({
            "runId": run_id,
            "expectedVersion": 3,
            "authorityToken": tok3,
            "policyAcknowledged": true,
            "employees": [sample_settlement("worker-a")],
            "reason": "Recalculate with revised 2027 SMMLV override"
        }),
        "p2027-calc3",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.review",
        &json!({
            "runId": run_id,
            "expectedVersion": 4,
            "expectedRevision": 3,
            "reason": "Review current 2027 payroll revision"
        }),
        "p2027-rev-ok",
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, deadlock_err) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.policy.setAnnualOverride",
        &json!({
            "year": 2027,
            "minimumMonthlyWage": 1_960_000,
            "transportAssistance": 280_000,
            "note": "Attempted override while regular run is reviewed"
        }),
        "p2027-override3",
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "deadlock_err={deadlock_err}");
    assert_eq!(
        deadlock_err["error"]["data"]["errorCode"],
        "PAYROLL_STATE_INVALID"
    );
}

#[tokio::test]
async fn payroll_runs_list_rejects_non_utc_offset_cursor() {
    let shop = Shop::new("");
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;

    for bad_ts in ["2026-08-01T12:00:00+05:00", "2026-08-01 12:00:00Z"] {
        let (st, body) = call_query(
            &app,
            &admin,
            "workforce.payroll.runs.list",
            Some(&json!({ "cursor": { "createdAt": bad_ts, "id": "run-1" } })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_ts}: {body}");
    }
}

#[tokio::test]
async fn payroll_preparation_fails_closed_on_malformed_correction_breaks_json() {
    let shop = Shop::new(
        "INSERT INTO employment_contracts (
            id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            time_zone, currency_code, pay_basis, pay_amount, version,
            created_by_user_id, updated_by_user_id, created_at, updated_at
         ) VALUES (
            'contract-b', 't', 'worker-b', 's', 'Cashier', '2026-01-01', NULL,
            'America/Bogota', 'COP', 'hourly', 10000, 1, 'admin', 'admin',
            '2026-08-01T12:00:00.000Z', '2026-08-01T12:00:00.000Z'
         );
         INSERT INTO employee_shifts (
            id, tenant_id, user_id, site_id, clocked_in_at, clocked_out_at,
            created_at, updated_at
         ) VALUES (
            'shift-b-1', 't', 'worker-b', 's',
            '2026-08-10T13:00:00.000Z', '2026-08-10T22:00:00.000Z',
            '2026-08-10T13:00:00.000Z', '2026-08-10T22:00:00.000Z'
         );
         DROP TRIGGER employee_shift_corrections_breaks_insert;
         INSERT INTO employee_shift_corrections (
            id, tenant_id, employee_shift_id, version, clocked_in_at, clocked_out_at,
            breaks_json, reason, created_by_user_id, created_at
         ) VALUES (
            'corr-bad', 't', 'shift-b-1', 1,
            '2026-08-10T13:00:00.000Z', '2026-08-10T22:00:00.000Z',
            '[{\"startedAt\":\"2026-08-10T17:00:00.000Z\",\"endedAt\":123}]',
            'bad json shape', 'admin', '2026-08-10T23:00:00.000Z'
         );",
    );
    let app = shop.router();
    let admin = login_with_device(&app, "admin@t.co").await;
    let (st, prof) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.profiles.create",
        &json!({
            "profile": sample_profile("worker-b", "s", "2026-01-01"),
            "reason": "Seed profile for malformed breaks test"
        }),
        "corr-bad-prof",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prof}");
    let (st, period) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.periods.create",
        &json!({
            "countryCode": "CO",
            "frequency": "biweekly",
            "fromDate": "2026-08-01",
            "untilDate": "2026-08-16",
            "payDate": "2026-08-16",
            "currencyCode": "COP",
            "reason": "test period"
        }),
        "corr-bad-period",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{period}");
    let period_id = period["result"]["data"]["id"].as_str().unwrap().to_string();
    let (st, run) = call_mutation(
        &app,
        &admin,
        "workforce.payroll.runs.create",
        &json!({
            "periodId": period_id,
            "kind": "regular",
            "reason": "test payroll run"
        }),
        "corr-bad-run",
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{run}");
    let run_id = run["result"]["data"]["id"].as_str().unwrap().to_string();
    let (st, prep) = call_query(
        &app,
        &admin,
        "workforce.payroll.runs.preparation",
        Some(&json!({ "runId": run_id })),
    )
    .await;
    assert_ne!(
        st,
        StatusCode::OK,
        "malformed breaks_json must fail closed: {prep}"
    );
}
