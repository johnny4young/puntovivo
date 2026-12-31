//! The secrets of a desktop installation, kept in the system's secure store.
//!
//! An installation made with Electron keeps its own: they are read from the envelopes that
//! `apps/desktop/src/main/db-key-store.ts` writes, which are never changed.

mod electron;
mod system;

use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use rand::RngCore;
use thiserror::Error;

pub use electron::{open_with_key, open_with_password};
pub use system::SystemStore;

/// Each secret has a second name for the one of Electron, when the first name holds another that
/// may still open an old copy. No entry is ever replaced.
const DATABASE_KEYS: [&str; 2] = ["database-key", "electron-database-key"];
const ANCHOR_SECRETS: [&str; 2] = ["audit-anchor-key", "electron-audit-anchor-key"];
const DATABASE_ENVELOPE: &str = ".dbkey.enc";
const ANCHOR_ENVELOPE: &str = ".anchorkey.enc";
const ROTATION_ENVELOPE: &str = ".dbkey.enc.next";
/// What Electron leaves next to the database while it replaces it.
const UNFINISHED_SUFFIXES: [&str; 3] = [
    ".restore-transaction.json",
    ".pre-rotation.bak",
    ".pre-encryption.bak",
];

/// No message holds a secret, so all of them can be logged.
#[derive(Debug, Error)]
pub enum KeyError {
    #[error("the system's secure store is not available: {0}")]
    StoreUnavailable(String),
    #[error("the key that the previous version stored cannot be read: {0}")]
    PreviousKeyUnreadable(String),
    #[error("the database exists but its key is not in the system's secure store")]
    Missing,
    #[error("no stored secret signed the audit history of the database")]
    HistoryNotSigned,
    #[error("the audit state was sealed by a version before 1.16 and cannot be read: {detail}")]
    AuditStateUnreadable { detail: String, is_upgraded: bool },
    #[error("the stored key does not open the database")]
    Wrong,
    #[error("the previous version did not finish an operation on the database: {} exists", .0.display())]
    Unfinished(PathBuf),
    #[error("the database is in clear text")]
    ClearText,
    #[error("the database could not be checked: {0}")]
    Database(String),
}

/// Where secrets live. Tests replace it, so they never touch the real store.
pub trait SecretStore {
    fn read(&self, name: &str) -> Result<Option<String>, KeyError>;
    fn write(&self, name: &str, secret: &str) -> Result<(), KeyError>;
    /// Opens a value that Electron's `safeStorage` sealed for this user.
    fn open_electron(&self, sealed: &[u8]) -> Result<String, KeyError>;
}

/// What the secrets show of the data already there.
pub trait Database {
    fn opens_with(&self, key: &str) -> Result<bool, KeyError>;
    /// Whether `secret` signed the audit history. `key` is none while there is no database.
    fn is_signed_by(&self, key: Option<&str>, secret: &str) -> Result<bool, KeyError>;
}

pub struct Secrets {
    /// 64 hexadecimal characters.
    pub database_key: String,
    pub anchor_secret: String,
}

/// Finds the secrets of the installation whose database is `db_path`, or creates them for a new
/// one. They are in the store before this returns, so before the database exists.
pub fn resolve(
    db_path: &Path,
    store: &dyn SecretStore,
    database: &dyn Database,
) -> Result<Secrets, KeyError> {
    let dir = db_path.parent().unwrap_or(Path::new(""));
    assert_finished(dir, db_path)?;
    let envelope = |name: &str| read_envelope(&dir.join(name), store);

    if !has_data(db_path)? {
        let own = read_secret(store, DATABASE_KEYS[0])?;
        let source = if own.is_some() {
            Source::Own
        } else {
            Source::Envelope
        };
        let database_key = match own {
            Some(key) => key,
            None => {
                let key = envelope(DATABASE_ENVELOPE)?.unwrap_or_else(generate);
                save(store, DATABASE_KEYS[0], &key)?;
                key
            }
        };
        let is_signed = |secret: &str| database.is_signed_by(None, secret);
        return Ok(Secrets {
            database_key,
            anchor_secret: find_anchor_secret(store, source, is_signed, || {
                envelope(ANCHOR_ENVELOPE)
            })?,
        });
    }
    if is_clear_text(db_path)? {
        return Err(KeyError::ClearText);
    }

    let (database_key, source) =
        find_database_key(store, database, || envelope(DATABASE_ENVELOPE))?;
    let is_signed = |secret: &str| database.is_signed_by(Some(&database_key), secret);
    let anchor_secret = find_anchor_secret(store, source, is_signed, || envelope(ANCHOR_ENVELOPE))?;
    Ok(Secrets {
        database_key,
        anchor_secret,
    })
}

/// Where the key of the database was, which is where its audit secret is looked for first.
#[derive(Clone, Copy)]
enum Source {
    Own,
    Kept,
    Envelope,
}

fn find_database_key(
    store: &dyn SecretStore,
    database: &dyn Database,
    envelope: impl FnOnce() -> Result<Option<String>, KeyError>,
) -> Result<(String, Source), KeyError> {
    let mut failure = KeyError::Missing;
    for (name, source) in DATABASE_KEYS.into_iter().zip([Source::Own, Source::Kept]) {
        if let Some(key) = read_secret(store, name)? {
            if database.opens_with(&key)? {
                return Ok((key, source));
            }
            failure = KeyError::Wrong;
        }
    }
    let Some(key) = envelope()? else {
        return Err(failure);
    };
    if !database.opens_with(&key)? {
        return Err(KeyError::Wrong);
    }
    keep(store, DATABASE_KEYS, &key)?;
    Ok((key, Source::Envelope))
}

/// The secret that signed the history. The two apps may each have their own.
fn find_anchor_secret(
    store: &dyn SecretStore,
    source: Source,
    is_signed: impl Fn(&str) -> Result<bool, KeyError>,
    envelope: impl Fn() -> Result<Option<String>, KeyError>,
) -> Result<String, KeyError> {
    let [own, kept] = ANCHOR_SECRETS.map(Some);
    let order = match source {
        Source::Own => [own, kept, None],
        Source::Kept => [kept, None, own],
        Source::Envelope => [None, kept, own],
    };
    let mut has_any = false;
    for name in order {
        let secret = match name {
            Some(name) => read_secret(store, name)?,
            None => envelope()?,
        };
        let Some(secret) = secret else { continue };
        has_any = true;
        if is_signed(&secret)? {
            if name.is_none() {
                keep(store, ANCHOR_SECRETS, &secret)?;
            }
            return Ok(secret);
        }
    }
    // A new one is only for a history that has not started.
    let secret = generate();
    if has_any || !is_signed(&secret)? {
        return Err(KeyError::HistoryNotSigned);
    }
    save(store, ANCHOR_SECRETS[0], &secret)?;
    Ok(secret)
}

/// Keeps a secret of Electron under the first free name. With none free, its file still has it.
fn keep(store: &dyn SecretStore, names: [&str; 2], secret: &str) -> Result<(), KeyError> {
    for name in names {
        match read_secret(store, name)? {
            Some(kept) if kept == secret => return Ok(()),
            Some(_) => {}
            None => return save(store, name, secret),
        }
    }
    Ok(())
}

fn generate() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn is_secret(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_secret(store: &dyn SecretStore, name: &str) -> Result<Option<String>, KeyError> {
    let secret = store.read(name)?;
    match secret {
        Some(secret) if !is_secret(&secret) => Err(KeyError::StoreUnavailable(format!(
            "the entry {name} is damaged"
        ))),
        secret => Ok(secret),
    }
}

/// Reads the secret back, because data sealed with one that was not kept is lost.
fn save(store: &dyn SecretStore, name: &str, secret: &str) -> Result<(), KeyError> {
    store.write(name, secret)?;
    if read_secret(store, name)?.as_deref() == Some(secret) {
        Ok(())
    } else {
        Err(KeyError::StoreUnavailable(format!(
            "the entry {name} was not kept"
        )))
    }
}

fn read_envelope(path: &Path, store: &dyn SecretStore) -> Result<Option<String>, KeyError> {
    let sealed = match fs::read(path) {
        Ok(sealed) => sealed,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(KeyError::PreviousKeyUnreadable(err.to_string())),
    };
    let secret = store.open_electron(&sealed)?;
    if is_secret(&secret) {
        Ok(Some(secret))
    } else {
        Err(KeyError::PreviousKeyUnreadable(
            "it is not a key".to_string(),
        ))
    }
}

/// Only Electron knows how to finish what it left half done.
fn assert_finished(dir: &Path, db_path: &Path) -> Result<(), KeyError> {
    let next_to_database = UNFINISHED_SUFFIXES.iter().map(|suffix| {
        let mut path = db_path.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    });
    match next_to_database
        .chain([dir.join(ROTATION_ENVELOPE)])
        .find(|path| path.exists())
    {
        Some(path) => Err(KeyError::Unfinished(path)),
        None => Ok(()),
    }
}

fn has_data(db_path: &Path) -> Result<bool, KeyError> {
    let mut wal = db_path.as_os_str().to_owned();
    wal.push("-wal");
    for path in [db_path, Path::new(&wal)] {
        match fs::metadata(path) {
            Ok(meta) if meta.len() > 0 => return Ok(true),
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(KeyError::Database(err.to_string())),
        }
    }
    Ok(false)
}

fn is_clear_text(db_path: &Path) -> Result<bool, KeyError> {
    let mut header = Vec::new();
    File::open(db_path)
        .and_then(|file| file.take(16).read_to_end(&mut header))
        .map_err(|err| KeyError::Database(err.to_string()))?;
    Ok(header == b"SQLite format 3\0")
}
