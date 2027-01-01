//! Owner web-push repository, VAPID key custody, and subscription sealing
//! mirroring `packages/server/src/trpc/routers/ownerPush.ts` and
//! `packages/server/src/services/push/{key-store,subscriptions,web-push}.ts`.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use ring::agreement;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{DbError, nanoid_21, now_iso_utc};

pub const MAX_PUSH_SUBSCRIPTIONS_PER_USER: usize = 10;
const VAPID_SETTING_KEY: &str = "web_push_vapid";
const VAPID_AAD: &str = "puntovivo:web-push:vapid:v1";

#[derive(Debug, Error)]
pub enum OwnerPushError {
    #[error("Push is not available")]
    KeyUnavailable,
    #[error("Invalid push subscription keys")]
    InvalidKeys,
    #[error("Push endpoint belongs to another browser")]
    EndpointTaken,
    #[error("Push subscription owner not found")]
    OwnerNotFound,
    #[error("Web push cryptographic operation failed")]
    Crypto,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for OwnerPushError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushSubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

#[derive(Debug, Clone)]
pub struct VapidKeys {
    pub public_key: String,
    pub private_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredVapid {
    public_key: String,
    sealed_private_key: String,
}

fn derive_wrapping_key(source: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"puntovivo:web-push:v1\0");
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn seal_with_aad(
    wrapping_key: &[u8; 32],
    plain: &str,
    aad: &str,
) -> Result<String, OwnerPushError> {
    let cipher = Aes256Gcm::new_from_slice(wrapping_key).map_err(|_| OwnerPushError::Crypto)?;
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let mut ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: plain.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| OwnerPushError::Crypto)?;
    let tag_start = ciphertext.len().saturating_sub(16);
    let tag = ciphertext.split_off(tag_start);
    Ok(format!(
        "v1.{}.{}.{}",
        URL_SAFE_NO_PAD.encode(iv),
        URL_SAFE_NO_PAD.encode(tag),
        URL_SAFE_NO_PAD.encode(ciphertext),
    ))
}

fn open_with_aad(
    wrapping_key: &[u8; 32],
    sealed: &str,
    aad: &str,
) -> Result<String, OwnerPushError> {
    let parts: Vec<&str> = sealed.split('.').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return Err(OwnerPushError::Crypto);
    }
    let iv = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| OwnerPushError::Crypto)?;
    let tag = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| OwnerPushError::Crypto)?;
    let mut encrypted = URL_SAFE_NO_PAD
        .decode(parts[3])
        .map_err(|_| OwnerPushError::Crypto)?;
    if iv.len() != 12 || tag.len() != 16 {
        return Err(OwnerPushError::Crypto);
    }
    encrypted.extend_from_slice(&tag);
    let cipher = Aes256Gcm::new_from_slice(wrapping_key).map_err(|_| OwnerPushError::Crypto)?;
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: encrypted.as_slice(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| OwnerPushError::Crypto)?;
    String::from_utf8(plain).map_err(|_| OwnerPushError::Crypto)
}

fn subscription_aad(endpoint: &str) -> String {
    format!("puntovivo:web-push:subscription:v1\0{endpoint}")
}

/// Validates base64url characters (with optional `=` padding) and decoded byte length.
pub fn decode_base64url_exact(value: &str, expected_len: usize) -> Option<Vec<u8>> {
    if value.is_empty() {
        return None;
    }
    let trimmed = value.trim_end_matches('=');
    let pad_len = value.len() - trimmed.len();
    if pad_len > 2 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(trimmed).ok()?;
    (decoded.len() == expected_len).then_some(decoded)
}

/// Verifies an uncompressed P-256 public key (65 bytes, 0x04 prefix) lies on NIST P-256.
pub fn is_p256_public_key(value: &str) -> bool {
    let Some(point) = decode_base64url_exact(value, 65) else {
        return false;
    };
    if point[0] != 0x04 {
        return false;
    }
    // `ring::agreement::agree_ephemeral` validates that peer_public_key is a valid
    // uncompressed point on NIST P-256 (not identity, coordinates < p, satisfies curve eq).
    let rng = SystemRandom::new();
    let Ok(ephemeral) = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
    else {
        return false;
    };
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &point);
    agreement::agree_ephemeral(ephemeral, &peer, |_| ()).is_ok()
}

pub fn is_valid_subscription_keys(keys: &PushSubscriptionKeys) -> bool {
    is_p256_public_key(&keys.p256dh) && decode_base64url_exact(&keys.auth, 16).is_some()
}

/// Generates a fresh P-256 VAPID key pair matching `generateVapidKeys()` in `web-push.ts`.
pub fn generate_vapid_keys() -> Result<VapidKeys, OwnerPushError> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|_| OwnerPushError::Crypto)?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| OwnerPushError::Crypto)?;
    let pub_bytes = pair.public_key().as_ref();
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return Err(OwnerPushError::Crypto);
    }
    let private_scalar =
        extract_p256_private_scalar_from_pkcs8(pkcs8.as_ref()).ok_or(OwnerPushError::Crypto)?;
    Ok(VapidKeys {
        public_key: URL_SAFE_NO_PAD.encode(pub_bytes),
        private_key: URL_SAFE_NO_PAD.encode(private_scalar),
    })
}

/// Extracts the 32-byte raw P-256 scalar from ring's PKCS#8 v2 DER output.
/// Ring emits: SEQUENCE { INTEGER 0/1, AlgorithmIdentifier, OCTET STRING (ECPrivateKey {
///   INTEGER 1, OCTET STRING (32-byte scalar), ... }) }.
fn extract_p256_private_scalar_from_pkcs8(der: &[u8]) -> Option<[u8; 32]> {
    // Locate inner ECPrivateKey prefix: 0x02 0x01 0x01 0x04 0x20 <32 bytes>.
    let marker: [u8; 5] = [0x02, 0x01, 0x01, 0x04, 0x20];
    let pos = der.windows(marker.len()).position(|w| w == marker)?;
    let start = pos + marker.len();
    let slice = der.get(start..start + 32)?;
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(slice);
    Some(scalar)
}

fn read_vapid_keys_in_conn(conn: &Connection, wrapping_key: &[u8; 32]) -> Option<VapidKeys> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1 LIMIT 1",
            params![VAPID_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let raw = raw?;
    let stored: StoredVapid = serde_json::from_str(&raw).ok()?;
    let private_key = open_with_aad(wrapping_key, &stored.sealed_private_key, VAPID_AAD).ok()?;
    Some(VapidKeys {
        public_key: stored.public_key,
        private_key,
    })
}

fn create_vapid_keys_in_tx(
    tx: &Transaction<'_>,
    wrapping_key: &[u8; 32],
) -> Result<VapidKeys, OwnerPushError> {
    let replacing: Option<String> = tx
        .query_row(
            "SELECT key FROM app_settings WHERE key = ?1 LIMIT 1",
            params![VAPID_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if replacing.is_some() {
        tx.execute("DELETE FROM push_subscriptions", [])?;
    }
    let created = generate_vapid_keys()?;
    let stored = StoredVapid {
        public_key: created.public_key.clone(),
        sealed_private_key: seal_with_aad(wrapping_key, &created.private_key, VAPID_AAD)?,
    };
    let value_json = serde_json::to_string(&stored).map_err(|_| OwnerPushError::Crypto)?;
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO app_settings (key, value, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![VAPID_SETTING_KEY, value_json, now],
    )?;
    Ok(created)
}

pub fn get_vapid_public_key(
    conn: &mut Connection,
    encryption_key: Option<&str>,
) -> Result<Option<String>, OwnerPushError> {
    let Some(enc_key) = encryption_key else {
        return Ok(None);
    };
    let wrapping = derive_wrapping_key(enc_key);
    if let Some(keys) = read_vapid_keys_in_conn(conn, &wrapping) {
        return Ok(Some(keys.public_key));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;
    let keys = match read_vapid_keys_in_conn(&tx, &wrapping) {
        Some(existing) => existing,
        None => create_vapid_keys_in_tx(&tx, &wrapping)?,
    };
    tx.commit().map_err(DbError::from)?;
    Ok(Some(keys.public_key))
}

pub fn find_push_subscription_language(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    endpoint: &str,
) -> Result<Option<String>, OwnerPushError> {
    let lang: Option<String> = conn
        .query_row(
            "SELECT ps.language
             FROM push_subscriptions ps
             INNER JOIN users u
                ON u.id = ps.user_id AND u.session_version = ps.session_version
             WHERE ps.tenant_id = ?1 AND ps.user_id = ?2 AND ps.endpoint = ?3
             LIMIT 1",
            params![tenant_id, user_id, endpoint],
            |r| r.get(0),
        )
        .optional()?;
    Ok(lang)
}

pub fn save_push_subscription(
    conn: &mut Connection,
    encryption_key: Option<&str>,
    tenant_id: &str,
    user_id: &str,
    endpoint: &str,
    keys: &PushSubscriptionKeys,
    language: &str,
) -> Result<bool, OwnerPushError> {
    let Some(enc_key) = encryption_key else {
        return Err(OwnerPushError::KeyUnavailable);
    };
    let wrapping = derive_wrapping_key(enc_key);
    let plain_keys = serde_json::to_string(keys).map_err(|_| OwnerPushError::Crypto)?;
    let aad = subscription_aad(endpoint);
    let sealed_keys = seal_with_aad(&wrapping, &plain_keys, &aad)?;
    let now = now_iso_utc();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;

    let owner_session_version: Option<i64> = tx
        .query_row(
            "SELECT session_version FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![user_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(session_version) = owner_session_version else {
        return Err(OwnerPushError::OwnerNotFound);
    };

    let existing: Option<(String, String, String, i64)> = tx
        .query_row(
            "SELECT tenant_id, user_id, sealed_keys, session_version
             FROM push_subscriptions
             WHERE endpoint = ?1
             LIMIT 1",
            params![endpoint],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    if let Some((ref ex_tenant, ref ex_user, ref ex_sealed, _)) = existing
        && (ex_tenant != tenant_id || ex_user != user_id)
    {
        let same = match open_with_aad(&wrapping, ex_sealed, &aad)
            .ok()
            .and_then(|s| serde_json::from_str::<PushSubscriptionKeys>(&s).ok())
        {
            Some(stored) => stored == *keys,
            // Sealed under an earlier database key: row can no longer be delivered.
            None => true,
        };
        if !same {
            return Err(OwnerPushError::EndpointTaken);
        }
    }

    tx.execute(
        "INSERT INTO push_subscriptions (
            id, tenant_id, user_id, endpoint, sealed_keys, language,
            session_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
         ON CONFLICT(endpoint) DO UPDATE SET
            tenant_id = excluded.tenant_id,
            user_id = excluded.user_id,
            sealed_keys = excluded.sealed_keys,
            language = excluded.language,
            session_version = excluded.session_version,
            updated_at = excluded.updated_at",
        params![
            nanoid_21(),
            tenant_id,
            user_id,
            endpoint,
            sealed_keys,
            language,
            session_version,
            now,
        ],
    )?;

    let mut owned_stmt = tx.prepare(
        "SELECT id FROM push_subscriptions
         WHERE tenant_id = ?1 AND user_id = ?2
         ORDER BY updated_at ASC, created_at ASC",
    )?;
    let owned_ids: Vec<String> = owned_stmt
        .query_map(params![tenant_id, user_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(owned_stmt);

    if owned_ids.len() > MAX_PUSH_SUBSCRIPTIONS_PER_USER {
        let excess_count = owned_ids.len() - MAX_PUSH_SUBSCRIPTIONS_PER_USER;
        for id in &owned_ids[..excess_count] {
            tx.execute("DELETE FROM push_subscriptions WHERE id = ?1", params![id])?;
        }
    }

    let added = match existing {
        None => true,
        Some((ex_tenant, ex_user, _, ex_ver)) => {
            ex_tenant != tenant_id || ex_user != user_id || ex_ver != session_version
        }
    };

    tx.commit().map_err(DbError::from)?;
    Ok(added)
}

pub fn remove_push_subscription(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    endpoint: &str,
) -> Result<(), OwnerPushError> {
    conn.execute(
        "DELETE FROM push_subscriptions
         WHERE tenant_id = ?1 AND user_id = ?2 AND endpoint = ?3",
        params![tenant_id, user_id, endpoint],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vapid_keys_generate_and_validate_on_p256() {
        let keys = generate_vapid_keys().expect("generate vapid");
        assert!(is_p256_public_key(&keys.public_key));
        assert!(decode_base64url_exact(&keys.private_key, 32).is_some());
        assert!(!is_p256_public_key("not-a-valid-key"));
        // 65 bytes of zeros is not a valid P-256 point
        let bad = URL_SAFE_NO_PAD.encode([0x04u8; 65]);
        assert!(!is_p256_public_key(&bad));
    }
}
