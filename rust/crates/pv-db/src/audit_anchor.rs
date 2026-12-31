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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// The folder of the state, and what Electron before 1.16 left there. That version cannot read
/// the new format, so the file changes only once the database is upgraded.
#[derive(Debug, Clone)]
pub struct AuditState {
    dir: PathBuf,
    legacy: Option<Legacy>,
}

#[derive(Debug, Clone)]
struct Legacy {
    sealed: Vec<u8>,
    root: Root,
}

impl AuditState {
    /// Changes nothing. `open` undoes `safeStorage`, and is not called for the new format.
    pub fn read(
        dir: &Path,
        open: impl FnOnce(&[u8]) -> Result<String, String>,
    ) -> Result<Self, String> {
        let legacy = match fs::read(dir.join(STATE_FILE)) {
            Ok(sealed) if sealed.starts_with(MAGIC) => None,
            Ok(sealed) => {
                let root = parse_root(open(&sealed)?.as_bytes()).map_err(|err| err.to_string())?;
                Some(Legacy { sealed, root })
            }
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err.to_string()),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            legacy,
        })
    }
}

pub struct AuditAnchorStore {
    legacy: Option<Legacy>,
    path: PathBuf,
    key: [u8; 32],
    database: DatabaseConfig,
    sync_commits: fn(&Path) -> std::io::Result<()>,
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
            legacy: None,
            path: dir.join(STATE_FILE),
            key: hmac(&extracted, &[b"puntovivo:audit-anchor-state:v1", &[1]]),
            database: database.clone(),
            sync_commits,
        })
    }

    pub fn open(state: &AuditState, secret: &str, db: &DatabaseConfig) -> Result<Self, DbError> {
        let mut store = Self::new(&state.dir, secret, db)?;
        store.legacy = state.legacy.clone();
        Ok(store)
    }

    /// Whether the secret of this store opens the state, or there is none to open yet.
    pub(crate) fn opens(&self) -> Result<bool, DbError> {
        match fs::read(&self.path) {
            Ok(sealed) if sealed.starts_with(MAGIC) => Ok(self.unseal(&sealed).is_ok()),
            Ok(_) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(true),
            Err(err) => Err(err.into()),
        }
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
        match &self.legacy {
            Some(legacy) if legacy.sealed == sealed => Ok(legacy.root.clone()),
            // The old app wrote again before this one had the database.
            Some(_) if !sealed.starts_with(MAGIC) => Err(DbError::InUse),
            _ => self.unseal(&sealed),
        }
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Root, DbError> {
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
        parse_root(&plain)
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
                && (self.sync_commits)(Path::new(&self.database.db_path)).is_ok()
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

    /// Refuses a rewound database, and changes nothing.
    pub fn check(&self, tx: &Transaction<'_>) -> Result<(), DbError> {
        self.confirmed(tx).map(|_| ())
    }

    /// Confirms the committed head of every tenant, or refuses a rewound database.
    pub fn settle(&self, tx: &Transaction<'_>) -> Result<(), DbError> {
        let (root, is_changed) = self.confirmed(tx)?;
        if is_changed || self.legacy.is_some() {
            (self.sync_commits)(Path::new(&self.database.db_path))?;
            self.write(&root)?;
        }
        Ok(())
    }

    /// The state with every committed head confirmed, and whether that changes it.
    fn confirmed(&self, tx: &Transaction<'_>) -> Result<(Root, bool), DbError> {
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
        Ok((root, is_changed))
    }
}

fn parse_root(plain: &[u8]) -> Result<Root, DbError> {
    let invalid = || DbError::AuditAnchor("the state file is not valid");
    let mut root: Root = serde_json::from_slice(plain).map_err(|_| invalid())?;
    if root.version != 1 {
        return Err(invalid());
    }
    for tenant in root.tenants.values_mut() {
        let is_ordered = tenant
            .pending
            .iter()
            .zip(tenant.confirmed.counter + 1..)
            .all(|(point, counter)| point.counter == counter);
        if !matches!(tenant.version, 1 | 2) || !is_ordered {
            return Err(invalid());
        }
        // Electron reads a version 1 list as damaged.
        tenant.version = 2;
    }
    Ok(root)
}

/// Commits stay in the WAL until a checkpoint syncs them, so a power loss could undo one that
/// this state already confirmed. Nothing is locked on that file, so closing it is safe.
fn sync_commits(db_path: &Path) -> std::io::Result<()> {
    let mut wal = db_path.as_os_str().to_owned();
    wal.push("-wal");
    match File::options().write(true).open(wal) {
        Ok(file) => file.sync_all(),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{
        AuditAnchorKey, WriteAuditLogArgs, check_heads, confirm_heads, verify_audit_chain,
        write_audit_log_in_tx,
    };
    use crate::{open_connection, schema};
    use rusqlite::Connection;

    const SECRET: &str = "abababababababababababababababababababababababababababababababab";

    struct Shop {
        dir: PathBuf,
        config: DatabaseConfig,
    }

    impl Drop for Shop {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn sibling(db_path: &Path, suffix: &str) -> PathBuf {
        let mut path = db_path.as_os_str().to_owned();
        path.push(suffix);
        path.into()
    }

    /// Copies what a real sync would leave on the disk.
    fn copy_to_disk(db_path: &Path) -> std::io::Result<()> {
        for suffix in ["", "-wal"] {
            fs::copy(
                sibling(db_path, suffix),
                sibling(db_path, &format!("{suffix}.disk")),
            )?;
        }
        Ok(())
    }

    impl Shop {
        fn new() -> (Self, Connection) {
            let dir = std::env::temp_dir().join(format!("pv-anchor-{}", crate::nanoid_21()));
            fs::create_dir(&dir).unwrap();
            let config = DatabaseConfig::new(dir.join("local.db").to_str().unwrap());
            let shop = Self { dir, config };
            let mut conn = open_connection(&shop.config).unwrap();
            schema::create_if_empty(&mut conn).unwrap();
            schema::seed_catalogs(&mut conn).unwrap();
            conn.execute_batch(
                "INSERT INTO tenants (id, name, slug) VALUES ('t', 'T', 't');
                 INSERT INTO users (id, tenant_id, email, name, password_hash, role)
                   VALUES ('u', 't', 'u@t.co', 'U', 'x', 'admin');",
            )
            .unwrap();
            (shop, conn)
        }

        fn path(&self) -> &Path {
            Path::new(&self.config.db_path)
        }

        fn key(&self) -> AuditAnchorKey {
            let mut store = AuditAnchorStore::new(&self.dir, SECRET, &self.config).unwrap();
            store.sync_commits = copy_to_disk;
            AuditAnchorKey::from_source(SECRET).with_store(store)
        }

        /// Puts back what `suffix` kept, as a power loss or a restored copy would.
        fn put_back(&self, suffix: &str) -> Connection {
            let _ = fs::remove_file(sibling(self.path(), "-shm"));
            for file in ["", "-wal"] {
                let kept = sibling(self.path(), &format!("{file}{suffix}"));
                fs::copy(kept, sibling(self.path(), file)).unwrap();
            }
            open_connection(&self.config).unwrap()
        }
    }

    fn sell(conn: &mut Connection, key: &AuditAnchorKey) {
        let row = WriteAuditLogArgs {
            tenant_id: "t",
            actor_id: "u",
            action: "sale.void",
            resource_type: "sale",
            resource_id: "sale",
            before: None,
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        };
        let tx = conn.transaction().unwrap();
        write_audit_log_in_tx(&tx, Some(key), &row).unwrap();
        tx.commit().unwrap();
    }

    #[test]
    fn commits_lost_with_the_power_are_not_a_rewound_database() {
        for sales in [1, 5, 63, 64, 65, 130] {
            let (shop, mut conn) = Shop::new();
            let key = shop.key();
            sell(&mut conn, &key);
            confirm_heads(&mut conn, Some(&key)).unwrap();
            for _ in 0..sales {
                sell(&mut conn, &key);
            }
            // Every commit after the last sync is lost.
            drop(conn);
            let mut conn = shop.put_back(".disk");
            confirm_heads(&mut conn, Some(&key)).unwrap_or_else(|err| panic!("{sales}: {err}"));
            sell(&mut conn, &key);
            assert!(verify_audit_chain(&conn, Some(&key), "t").unwrap().valid);
        }
    }

    #[test]
    fn a_copy_older_than_the_last_confirmation_is_refused() {
        let (shop, mut conn) = Shop::new();
        let key = shop.key();
        sell(&mut conn, &key);
        for suffix in ["", "-wal"] {
            let old = sibling(shop.path(), &format!("{suffix}.old"));
            fs::copy(sibling(shop.path(), suffix), old).unwrap();
        }
        // One movement is enough once the app closes.
        sell(&mut conn, &key);
        confirm_heads(&mut conn, Some(&key)).unwrap();
        drop(conn);
        let mut conn = shop.put_back(".old");
        assert!(matches!(
            confirm_heads(&mut conn, Some(&key)),
            Err(DbError::AuditAnchor(_))
        ));
    }

    #[test]
    fn the_state_of_an_old_electron_is_converted_once() {
        let (shop, mut conn) = Shop::new();
        sell(&mut conn, &shop.key());
        let head = head_of(&conn, "t").unwrap().unwrap();
        let point = |p: &AnchorPoint| {
            format!(
                r#"{{"counter":{},"headHash":"{}"}}"#,
                p.counter, p.head_hash
            )
        };
        let genesis = r#"{"counter":0,"headHash":"genesis"}"#;
        // Version 1 of a business kept one point or none.
        let legacy = format!(
            r#"{{"version":1,"tenants":{{
                "t":{{"version":1,"confirmed":{genesis},"pending":{}}},
                "gone":{{"version":1,"confirmed":{genesis},"pending":null}}}}}}"#,
            point(&head)
        );
        let path = shop.dir.join(STATE_FILE);
        fs::write(&path, b"v10sealed").unwrap();
        for failed in [Err("no permission".to_string()), Ok("{}".to_string())] {
            assert!(AuditState::read(&shop.dir, |_| failed.clone()).is_err());
        }
        // What a crash in the middle leaves.
        fs::write(shop.dir.join(format!("{STATE_FILE}.tmp")), b"half").unwrap();
        let state = AuditState::read(&shop.dir, |sealed| {
            assert_eq!(sealed, b"v10sealed");
            Ok(legacy.clone())
        })
        .unwrap();
        let store = AuditAnchorStore::open(&state, SECRET, &shop.config).unwrap();
        let key = AuditAnchorKey::from_source(SECRET).with_store(store);
        check_heads(&conn.transaction().unwrap(), Some(&key)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v10sealed");

        // The old app wrote again in the meantime.
        fs::write(&path, b"v10newer").unwrap();
        let refused = confirm_heads(&mut conn, Some(&key));
        assert!(matches!(refused, Err(DbError::InUse)));
        assert_eq!(fs::read(&path).unwrap(), b"v10newer");

        fs::write(&path, b"v10sealed").unwrap();
        confirm_heads(&mut conn, Some(&key)).unwrap();
        let reopened = AuditAnchorStore::new(&shop.dir, SECRET, &shop.config).unwrap();
        let root = reopened.read().unwrap();
        assert!(root.tenants.values().all(|tenant| tenant.version == 2));
        assert_eq!(root.tenants["t"].confirmed, head);
        AuditState::read(&shop.dir, |_| panic!("already converted")).unwrap();
        sell(&mut conn, &key);
        assert!(verify_audit_chain(&conn, Some(&key), "t").unwrap().valid);
    }
}
