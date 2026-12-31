//! Copy of the database made before it is upgraded, in the place and with the names of
//! `packages/server/src/db/pre-migration-backup.ts`, so either app lists and restores it.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rand::RngCore;
use rusqlite::{Connection, OpenFlags};

use crate::{DatabaseConfig, DbError, now_iso_utc};

const DIR_NAME: &str = "pre-migration";
const FILE_PREFIX: &str = "puntovivo-pre-migration-";
const MAX_COPIES: usize = 3;
const MIN_FREE_BYTES: u64 = 16 * 1024 * 1024;

struct Copy {
    path: PathBuf,
    name: String,
    size: u64,
    modified: SystemTime,
    applied: Option<usize>,
}

fn dir_of(db_path: &str) -> PathBuf {
    Path::new(db_path)
        .parent()
        .unwrap_or(Path::new(""))
        .join(DIR_NAME)
}

/// Completed copies, the most advanced first. A link is not a copy.
fn list(dir: &Path) -> Vec<Copy> {
    let mut copies: Vec<Copy> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let rest = name.strip_prefix(FILE_PREFIX)?.strip_suffix(".db")?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            (meta.is_file() && meta.len() > 0).then(|| Copy {
                path: entry.path(),
                applied: rest
                    .strip_prefix('m')
                    .and_then(|rest| rest.split_once("-v")?.0.parse().ok()),
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                name: name.clone(),
            })
        })
        .collect();
    copies.sort_by(|a, b| {
        let key = |copy: &Copy| (copy.applied, copy.modified);
        key(b).cmp(&key(a)).then_with(|| b.name.cmp(&a.name))
    });
    copies
}

fn open_copy(path: &Path, key: Option<&str>) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if let Some(key) = key {
        conn.pragma_update(None, "key", format!("x'{key}'"))?;
    }
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
    Ok(conn)
}

/// The newest copy that this version can use and this installation can open.
pub(crate) fn latest_compatible(config: &DatabaseConfig, bundled: usize) -> Option<PathBuf> {
    list(&dir_of(&config.db_path))
        .into_iter()
        .filter(|copy| copy.applied.is_none_or(|applied| applied <= bundled))
        .map(|copy| copy.path)
        .find(|path| open_copy(path, config.encryption_key.as_deref()).is_ok())
}

/// Copies the database next to itself, checks the copy and drops the oldest ones.
pub(crate) fn create(
    conn: &Connection,
    config: &DatabaseConfig,
    applied: usize,
    app_version: &str,
) -> Result<PathBuf, DbError> {
    let failed = |detail: String| DbError::PreMigrationBackup(detail);
    let key = config.encryption_key.as_deref();
    let dir = dir_of(&config.db_path);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(&dir)
        .map_err(|e| failed(format!("{}: {e}", dir.display())))?;
    remove_interrupted(&dir);

    // One that does not open may belong to another key, so it never counts as replaceable.
    let prunable: Vec<Copy> = list(&dir)
        .into_iter()
        .filter(|copy| open_copy(&copy.path, key).is_ok())
        .skip(MAX_COPIES - 1)
        .collect();
    assert_free_space(config, &dir, prunable.iter().map(|copy| copy.size).sum())?;

    let version: String = app_version
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '_',
        })
        .take(32)
        .collect();
    let version = if version.is_empty() {
        "unknown"
    } else {
        &version
    };
    let stamp = now_iso_utc().replace([':', '.'], "-");
    let nonce = rand::rngs::OsRng.next_u32();
    let path = dir.join(format!(
        "{FILE_PREFIX}m{applied}-v{version}-{stamp}-{nonce:08x}.db"
    ));
    let tmp = path.with_extension("db.tmp");
    if let Err(detail) = write_copy(conn, key, applied, &tmp)
        .and_then(|()| fs::rename(&tmp, &path).map_err(|e| e.to_string()))
    {
        let _ = fs::remove_file(&tmp);
        return Err(failed(format!("{}: {detail}", path.display())));
    }
    for copy in prunable {
        let _ = fs::remove_file(copy.path);
    }
    Ok(path)
}

fn write_copy(
    conn: &Connection,
    key: Option<&str>,
    applied: usize,
    tmp: &Path,
) -> Result<(), String> {
    let text = |e: rusqlite::Error| e.to_string();
    let target = tmp.to_str().ok_or("the path is not valid text")?;
    conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |_| Ok(()))
        .map_err(text)?;
    conn.execute("VACUUM INTO ?1", [target]).map_err(text)?;
    #[cfg(unix)]
    let _ = fs::set_permissions(tmp, std::os::unix::fs::PermissionsExt::from_mode(0o600));

    let copy = open_copy(tmp, key).map_err(text)?;
    let state: String = copy
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(text)?;
    let recorded: usize = copy
        .query_row("SELECT count(*) FROM __drizzle_migrations", [], |r| {
            r.get(0)
        })
        .map_err(text)?;
    if state != "ok" || recorded != applied {
        return Err(format!("the copy did not pass its check: {state}"));
    }
    drop(copy);
    // Windows flushes only through a handle that can write.
    File::options()
        .read(true)
        .write(true)
        .open(tmp)
        .and_then(|file| file.sync_all())
        .map_err(|e| e.to_string())
}

fn remove_interrupted(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(FILE_PREFIX)
            && name.ends_with(".tmp")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Room for the copy now and for the migration afterwards.
fn assert_free_space(config: &DatabaseConfig, dir: &Path, reclaimable: u64) -> Result<(), DbError> {
    let size_of = |path: &str| fs::metadata(path).map_or(0, |meta| meta.len());
    let size = size_of(&config.db_path) + size_of(&format!("{}-wal", config.db_path));
    let needed = size
        .max((size * 2).saturating_sub(reclaimable))
        .max(MIN_FREE_BYTES);
    // Some file systems do not say; the copy itself fails there when it does not fit.
    match fs4::available_space(dir) {
        Ok(free) if free < needed => Err(DbError::InsufficientDiskSpace {
            needed_mb: needed.div_ceil(1024 * 1024),
            free_mb: free / (1024 * 1024),
        }),
        _ => Ok(()),
    }
}
