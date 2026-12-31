//! Freshness state of the audit chain, kept outside the database so a rewound copy is noticed.
//!
//! Reads and writes the file of `apps/desktop/src/main/audit-anchor-store.ts`: without its
//! updates, Electron would refuse a database this process wrote to.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::{DatabaseConfig, DbError};

pub const STATE_FILE: &str = ".audit-anchor-state.enc";
pub const GENESIS: &str = "genesis";
const MAGIC: &[u8; 4] = b"PVA1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
/// How many reservations may pile up before the committed ones are dropped.
const PENDING_LIMIT: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorPoint {
    pub counter: i64,
    pub head_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TenantEnvelope {
    version: u8,
    confirmed: AnchorPoint,
    #[serde(deserialize_with = "pending_points")]
    pending: Vec<AnchorPoint>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Root {
    version: u8,
    tenants: BTreeMap<String, TenantEnvelope>,
}

/// Version 1 held one point or null.
fn pending_points<'de, D: serde::Deserializer<'de>>(raw: D) -> Result<Vec<AnchorPoint>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Pending {
        Many(Vec<AnchorPoint>),
        One(Option<AnchorPoint>),
    }
    Ok(match Pending::deserialize(raw)? {
        Pending::Many(points) => points,
        Pending::One(point) => point.into_iter().collect(),
    })
}

pub struct AuditAnchorStore {
    path: PathBuf,
    key: [u8; 32],
    database: DatabaseConfig,
}

impl fmt::Debug for AuditAnchorStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditAnchorStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

fn hmac(key: &[u8], message: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key");
    for part in message {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

impl AuditAnchorStore {
    /// `secret` is the hexadecimal anchor secret of this installation.
    pub fn new(dir: &Path, secret: &str, database: &DatabaseConfig) -> Result<Self, DbError> {
        let secret = hex::decode(secret).map_err(|_| DbError::AuditAnchor("invalid secret"))?;
        // HKDF-SHA256 with an empty salt; one block is the whole key.
        let extracted = hmac(&[0; 32], &[&secret]);
        Ok(Self {
            path: dir.join(STATE_FILE),
            key: hmac(&extracted, &[b"puntovivo:audit-anchor-state:v1", &[1]]),
            database: database.clone(),
        })
    }

    fn read(&self) -> Result<Root, DbError> {
        let sealed = match fs::read(&self.path) {
            Ok(sealed) => sealed,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(Root {
                    version: 1,
                    tenants: BTreeMap::new(),
                });
            }
            Err(err) => return Err(err.into()),
        };
        let unreadable = DbError::AuditAnchor("the state file cannot be read");
        let Some((nonce, tag, body)) = sealed.strip_prefix(MAGIC).and_then(|rest| {
            let (nonce, rest) = rest.split_at_checked(NONCE_LEN)?;
            let (tag, body) = rest.split_at_checked(TAG_LEN)?;
            Some((nonce, tag, body))
        }) else {
            return Err(unreadable);
        };
        let mut plain = body.to_vec();
        if Aes256Gcm::new(&self.key.into())
            .decrypt_in_place_detached(
                Nonce::from_slice(nonce),
                MAGIC,
                &mut plain,
                Tag::from_slice(tag),
            )
            .is_err()
        {
            return Err(unreadable);
        }
        let root: Root = serde_json::from_slice(&plain).map_err(|_| unreadable)?;
        let is_valid = root.version == 1
            && root.tenants.values().all(|tenant| {
                matches!(tenant.version, 1 | 2)
                    && tenant
                        .pending
                        .iter()
                        .zip(tenant.confirmed.counter + 1..)
                        .all(|(point, counter)| point.counter == counter)
            });
        if !is_valid {
            return Err(DbError::AuditAnchor("the state file is not valid"));
        }
        Ok(root)
    }

    fn write(&self, root: &Root) -> Result<(), DbError> {
        let mut body = serde_json::to_vec(root).expect("the state is plain JSON");
        let mut nonce = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let tag = Aes256Gcm::new(&self.key.into())
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), MAGIC, &mut body)
            .map_err(|_| DbError::AuditAnchor("the state file cannot be sealed"))?;
        let sealed = [MAGIC.as_slice(), &nonce, &tag, &body].concat();
        write_durably(&self.path, &sealed)?;
        Ok(())
    }

    /// Records `next` before the transaction that moves the head from `current` to it commits,
    /// so a crash on either side is told apart from a rewound database.
    pub fn reserve(
        &self,
        tenant_id: &str,
        current: &AnchorPoint,
        next: &AnchorPoint,
    ) -> Result<(), DbError> {
        let mut root = self.read()?;
        let tenant = accept(&mut root, tenant_id, current)?;
        tenant.pending.push(next.clone());
        if tenant.pending.len() % PENDING_LIMIT == 0 {
            // Another connection sees only what is committed, and the caller holds the write
            // lock, so nobody else can move that head.
            let conn = crate::open_connection(&self.database)?;
            if let Some(committed) = head_of(&conn, tenant_id)?
                && let Some(at) = tenant.pending.iter().position(|p| *p == committed)
            {
                tenant.pending.drain(..=at);
                tenant.confirmed = committed;
            }
        }
        self.write(&root)
    }

    /// Whether the state knows the head the database has.
    pub fn knows(&self, tenant_id: &str, head: &AnchorPoint) -> bool {
        self.read()
            .is_ok_and(|mut root| accept(&mut root, tenant_id, head).is_ok())
    }

    /// Confirms the committed head of every tenant, or refuses a rewound database.
    pub fn settle(&self, tx: &Transaction<'_>) -> Result<(), DbError> {
        let mut root = self.read()?;
        let mut heads =
            tx.prepare("SELECT tenant_id, anchor_counter, head_hash FROM audit_chain_heads")?;
        let heads = heads.query_map([], |r| {
            let head = AnchorPoint {
                counter: r.get(1)?,
                head_hash: r.get(2)?,
            };
            Ok((r.get::<_, String>(0)?, head))
        })?;
        let mut is_changed = false;
        for row in heads {
            let (tenant_id, head) = row?;
            let is_known = root.tenants.contains_key(&tenant_id);
            let tenant = accept(&mut root, &tenant_id, &head)?;
            is_changed |= !is_known || tenant.confirmed != head || !tenant.pending.is_empty();
            tenant.confirmed = head;
            tenant.pending.clear();
        }
        if is_changed {
            self.write(&root)?;
        }
        Ok(())
    }
}

/// The tenant's state once it matches `head`, without the reservations that never committed.
fn accept<'a>(
    root: &'a mut Root,
    tenant_id: &str,
    head: &AnchorPoint,
) -> Result<&'a mut TenantEnvelope, DbError> {
    if !root.tenants.contains_key(tenant_id) {
        // Only a chain that never advanced under an anchor may start without a state.
        if head.counter != 0 {
            return Err(DbError::AuditAnchor("the state of a business is missing"));
        }
        root.tenants.insert(
            tenant_id.to_string(),
            TenantEnvelope {
                version: 2,
                confirmed: head.clone(),
                pending: Vec::new(),
            },
        );
    }
    let tenant = root.tenants.get_mut(tenant_id).expect("just inserted");
    tenant.version = 2;
    if let Some(at) = tenant.pending.iter().position(|point| point == head) {
        tenant.pending.truncate(at + 1);
    } else if tenant.confirmed == *head {
        tenant.pending.clear();
    } else {
        return Err(DbError::AuditAnchor(
            "the database does not match the last recorded state",
        ));
    }
    Ok(tenant)
}

fn head_of(conn: &rusqlite::Connection, tenant_id: &str) -> Result<Option<AnchorPoint>, DbError> {
    Ok(conn
        .query_row(
            "SELECT anchor_counter, head_hash FROM audit_chain_heads WHERE tenant_id = ?1",
            [tenant_id],
            |r| {
                Ok(AnchorPoint {
                    counter: r.get(0)?,
                    head_hash: r.get(1)?,
                })
            },
        )
        .optional()?)
}

/// Replaces `path` so a crash leaves the old content or the new one, never a part of it.
fn write_durably(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}
