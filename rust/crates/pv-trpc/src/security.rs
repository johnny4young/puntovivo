//! Cryptographic primitives compatible with Fastify's auth and CSRF layer:
//! - HS256 JWTs matching `@fastify/jwt`
//! - Argon2id (64 MiB, t=3, p=4) PHC strings matching Node `argon2`
//! - Session-bound HMAC-SHA256 CSRF tokens matching `security/csrf.ts`

use std::sync::OnceLock;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm as JwtAlg, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, SemaphorePermit};

type HmacSha256 = Hmac<Sha256>;

pub const REFRESH_COOKIE_NAME: &str = "puntovivo_refresh";
pub const CSRF_COOKIE_NAME: &str = "puntovivo_csrf";
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";

pub const ACCESS_TOKEN_TTL_SECS: i64 = 15 * 60;
pub const REFRESH_TOKEN_TTL_SECS: i64 = 7 * 24 * 60 * 60;

const SESSION_CSRF_KEY_CONTEXT: &str = "puntovivo/csrf/session/v1";
const LEGACY_CSRF_KEY_CONTEXT: &str = "puntovivo/csrf/legacy-upgrade/v1";

const ARGON2_MEMORY_KIB: u32 = 65_536;
const ARGON2_TIME_COST: u32 = 3;
const ARGON2_PARALLELISM: u32 = 4;

const DUMMY_PLAINTEXT: &str = "puntovivo:timing-equalizer:dummy:do-not-use-as-password";
const DUMMY_STAFF_PIN: &str = "000000";
static DUMMY_HASH: OnceLock<String> = OnceLock::new();
static DUMMY_STAFF_PIN_HASH: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthTokenPayload {
    pub user_id: String,
    pub tenant_id: String,
    pub email: String,
    pub role: String,
    pub session_version: i64,
    pub token_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_session_expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone)]
pub struct SessionCsrfIdentity<'a> {
    pub family_id: &'a str,
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub session_version: i64,
}

fn pinned_argon2() -> Argon2<'static> {
    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_TIME_COST,
        ARGON2_PARALLELISM,
        None,
    )
    .expect("pinned argon2 params are valid");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Bounds concurrent Argon2id work: each hash takes 64 MiB and a till can have 4 GB.
pub(crate) const MAX_ARGON2_JOBS: usize = 4;
static ARGON2_SLOTS: Semaphore = Semaphore::const_new(MAX_ARGON2_JOBS);
pub(crate) type Argon2Slot = SemaphorePermit<'static>;

pub(crate) async fn argon2_slot() -> Argon2Slot {
    ARGON2_SLOTS.acquire().await.expect("never closed")
}

/// Hash a password while already holding an `Argon2Slot` permit.
pub(crate) fn hash_password_with_slot(
    _slot: &Argon2Slot,
    plaintext: &str,
) -> Result<String, String> {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|e| e.to_string())?;
    pinned_argon2()
        .hash_password(plaintext.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Never call it while holding a slot: four such callers would wait for each other.
pub fn hash_password_blocking(plaintext: &str) -> Result<String, String> {
    let slot = futures_executor::block_on(argon2_slot());
    hash_password_with_slot(&slot, plaintext)
}

pub(crate) fn verify_password_blocking(
    _slot: &Argon2Slot,
    stored_hash: &str,
    plaintext: &str,
) -> bool {
    let Ok(parsed) = PasswordHash::new(stored_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(plaintext.as_bytes(), &parsed)
        .is_ok()
}

pub fn needs_rehash(stored_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(stored_hash) else {
        return true;
    };
    if parsed.algorithm.as_str() != "argon2id" {
        return true;
    }
    let m = parsed.params.get_decimal("m");
    let t = parsed.params.get_decimal("t");
    let p = parsed.params.get_decimal("p");
    m != Some(ARGON2_MEMORY_KIB) || t != Some(ARGON2_TIME_COST) || p != Some(ARGON2_PARALLELISM)
}

/// Returns the cached dummy Argon2id hash used to equalize login timing on
/// unknown emails. Safe to call from `spawn_blocking`.
pub fn dummy_password_hash_blocking() -> &'static str {
    DUMMY_HASH.get_or_init(|| {
        hash_password_blocking(DUMMY_PLAINTEXT).expect("dummy argon2 hash succeeds")
    })
}

pub fn is_valid_staff_pin(pin: &str) -> bool {
    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Domain-separated plaintext hashed for a staff PIN.
pub fn staff_pin_credential(pin: &str) -> String {
    format!("puntovivo:staff-pin:v1:{pin}")
}

/// Returns the cached dummy Argon2id hash used to equalize staff PIN timing on
/// ineligible or unenrolled approvers. Safe to call from `spawn_blocking`.
pub fn dummy_staff_pin_hash_blocking() -> &'static str {
    DUMMY_STAFF_PIN_HASH.get_or_init(|| {
        hash_password_blocking(&staff_pin_credential(DUMMY_STAFF_PIN))
            .expect("dummy staff pin hash succeeds")
    })
}

pub fn sign_jwt(secret: &str, payload: &AuthTokenPayload) -> Result<String, String> {
    jsonwebtoken::encode(
        &Header::new(JwtAlg::HS256),
        payload,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| e.to_string())
}

pub fn verify_jwt(secret: &str, token: &str) -> Option<AuthTokenPayload> {
    let mut validation = Validation::new(JwtAlg::HS256);
    validation.validate_exp = true;
    validation.leeway = 0;
    jsonwebtoken::decode::<AuthTokenPayload>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .ok()
    .map(|data| data.claims)
}

fn derive_csrf_key(jwt_secret: &str, context: &str) -> [u8; 32] {
    let mut mac =
        HmacSha256::new_from_slice(jwt_secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(context.as_bytes());
    mac.finalize().into_bytes().into()
}

/// Exact match of `createSessionCsrfToken` in `packages/server/src/security/csrf.ts`.
pub fn create_session_csrf_token(jwt_secret: &str, identity: &SessionCsrfIdentity<'_>) -> String {
    let key = derive_csrf_key(jwt_secret, SESSION_CSRF_KEY_CONTEXT);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts 32-byte key");
    let sv = identity.session_version.to_string();
    for value in [
        identity.family_id,
        identity.tenant_id,
        identity.user_id,
        sv.as_str(),
    ] {
        mac.update(value.len().to_string().as_bytes());
        mac.update(b":");
        mac.update(value.as_bytes());
    }
    let digest = mac.finalize().into_bytes();
    format!("v1.{}", URL_SAFE_NO_PAD.encode(digest))
}

pub fn create_legacy_session_csrf_token(jwt_secret: &str, verified_refresh_token: &str) -> String {
    let key = derive_csrf_key(jwt_secret, LEGACY_CSRF_KEY_CONTEXT);
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts 32-byte key");
    mac.update(verified_refresh_token.as_bytes());
    let digest = mac.finalize().into_bytes();
    format!("v1.{}", URL_SAFE_NO_PAD.encode(digest))
}

pub fn is_valid_csrf_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_session_csrf_token(token: &str) -> bool {
    token.strip_prefix("v1.").is_some_and(is_valid_csrf_token)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn csrf_tokens_match_expected(
    expected: &str,
    cookie_token: Option<&str>,
    header_token: Option<&str>,
) -> bool {
    let (Some(cookie), Some(header)) = (cookie_token, header_token) else {
        return false;
    };
    if !is_session_csrf_token(cookie) || !is_session_csrf_token(header) {
        return false;
    }
    ct_eq(cookie, expected) && ct_eq(header, expected)
}

pub fn generate_pre_auth_csrf_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Parses a `Cookie` request header into `(name, value)` pairs.
pub fn parse_cookie_header(header: &str, name: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

pub fn format_refresh_set_cookie(token: &str, secure: bool) -> String {
    let mut s = format!(
        "{REFRESH_COOKIE_NAME}={token}; Max-Age={REFRESH_TOKEN_TTL_SECS}; Path=/; HttpOnly; SameSite=Strict"
    );
    if secure {
        s.push_str("; Secure");
    }
    s
}

pub fn format_clear_refresh_cookie(secure: bool) -> String {
    let mut s = format!(
        "{REFRESH_COOKIE_NAME}=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; SameSite=Strict"
    );
    if secure {
        s.push_str("; Secure");
    }
    s
}

pub fn format_csrf_set_cookie(token: &str, secure: bool) -> String {
    let mut s = format!("{CSRF_COOKIE_NAME}={token}; Path=/; SameSite=Lax");
    if secure {
        s.push_str("; Secure");
    }
    s
}

pub fn format_clear_csrf_cookie(secure: bool) -> String {
    let mut s = format!(
        "{CSRF_COOKIE_NAME}=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax"
    );
    if secure {
        s.push_str("; Secure");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_csrf_matches_ts_format() {
        let tok = create_session_csrf_token(
            "test-secret",
            &SessionCsrfIdentity {
                family_id: "fam_1",
                tenant_id: "ten_1",
                user_id: "usr_1",
                session_version: 2,
            },
        );
        assert!(is_session_csrf_token(&tok));
        assert!(csrf_tokens_match_expected(&tok, Some(&tok), Some(&tok)));
        assert!(!csrf_tokens_match_expected(
            &tok,
            Some(&tok),
            Some("v1.wrong")
        ));
    }

    #[test]
    fn argon2id_pinned_hash_verifies_and_reports_no_rehash() {
        let hash = hash_password_blocking("s3cr3t-pass").expect("hash");
        assert!(hash.starts_with("$argon2id$v=19$m=65536,t=3,p=4$"));
        let slot = futures_executor::block_on(argon2_slot());
        assert!(verify_password_blocking(&slot, &hash, "s3cr3t-pass"));
        assert!(!verify_password_blocking(&slot, &hash, "wrong"));
        assert!(!needs_rehash(&hash));
    }

    #[test]
    fn jwt_roundtrip() {
        let now = chrono::Utc::now().timestamp();
        let payload = AuthTokenPayload {
            user_id: "u1".into(),
            tenant_id: "t1".into(),
            email: "a@b.c".into(),
            role: "admin".into(),
            session_version: 1,
            token_type: "access".into(),
            auth_method: None,
            auth_session_expires_at: None,
            family_id: Some("f1".into()),
            jti: None,
            iat: now,
            exp: now + 900,
        };
        let token = sign_jwt("my-secret", &payload).unwrap();
        let decoded = verify_jwt("my-secret", &token).expect("valid");
        assert_eq!(decoded.user_id, "u1");
        assert_eq!(decoded.family_id.as_deref(), Some("f1"));
        assert!(verify_jwt("other-secret", &token).is_none());
    }
}
