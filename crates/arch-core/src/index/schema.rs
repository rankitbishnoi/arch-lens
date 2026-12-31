//! The tables, the connection settings, and creating or checking them when a file is opened.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use super::IndexError;
use super::location::SCHEMA_VERSION;

/// How long a statement waits for another connection's write lock.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Page cache for a connection that answers queries, in KiB (negative in `cache_size`).
pub(crate) const QUERY_CACHE_KIB: i64 = 8 * 1024;

/// Page cache while indexing, in KiB.
pub(crate) const INDEXING_CACHE_KIB: i64 = 32 * 1024;

/// Bits of a definition's key that hold its position in the file: `k = blob_id << 24 | position`.
pub(crate) const POSITION_BITS: u32 = 24;

/// The most definitions one file may store. A file with more is stored as a pack failure.
pub(crate) const MAX_DEFINITIONS: usize = 1 << POSITION_BITS;

/// In `blobs`, what a summary of a list reads comes before `extras`: SQLite reads past a long column
/// to reach what follows it.
const TABLES: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE blobs(
    blob_id INTEGER PRIMARY KEY AUTOINCREMENT,
    hash BLOB NOT NULL,
    pack TEXT NOT NULL,
    pack_version INTEGER NOT NULL,
    format_version INTEGER NOT NULL,
    def_count INTEGER NOT NULL,
    types INTEGER NOT NULL,
    callables INTEGER NOT NULL,
    namespace TEXT,
    sck INTEGER NOT NULL,
    ck INTEGER NOT NULL,
    extras BLOB NOT NULL,
    call_names BLOB NOT NULL,
    UNIQUE(hash, pack, pack_version, format_version)
);
CREATE TABLE defs(
    k INTEGER PRIMARY KEY,
    id TEXT NOT NULL,
    kind INTEGER NOT NULL,
    pack_kind TEXT NOT NULL,
    label TEXT NOT NULL,
    parent_ord INTEGER,
    start INTEGER NOT NULL,
    end INTEGER NOT NULL,
    signature TEXT NOT NULL,
    visibility INTEGER NOT NULL,
    visibility_text TEXT NOT NULL,
    body_hash TEXT,
    supertypes BLOB NOT NULL,
    generated_members INTEGER NOT NULL
);
CREATE TABLE call_names(
    h INTEGER NOT NULL,
    blob_id INTEGER NOT NULL,
    PRIMARY KEY(h, blob_id)
) WITHOUT ROWID;
CREATE TABLE links(
    blob_id INTEGER PRIMARY KEY,
    types BLOB NOT NULL,
    imports BLOB NOT NULL,
    packages BLOB NOT NULL,
    not_told INTEGER NOT NULL,
    lck INTEGER NOT NULL
);
CREATE INDEX defs_id ON defs(id);
CREATE INDEX defs_label ON defs(label);
CREATE TABLE refs(
    ref_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    commit_hex TEXT,
    indexed_at INTEGER NOT NULL,
    version INTEGER NOT NULL
);
CREATE TABLE ref_files(
    ref_id INTEGER NOT NULL,
    path TEXT NOT NULL,
    blob_id INTEGER NOT NULL,
    PRIMARY KEY(ref_id, path)
) WITHOUT ROWID;
CREATE INDEX ref_blob ON ref_files(blob_id, ref_id);
CREATE VIRTUAL TABLE fts USING fts5(tokens, content='', contentless_delete=1, prefix='2 3');
";

/// Opens the database file at `path`, never through a symbolic link, with the settings every
/// connection uses. Only with `create` set (a new generation, before the pointer names it) is
/// the file created, and the tables in it. Otherwise a missing file, or one with no tables, is
/// [`IndexError::Damaged`]: a generation is only ever named once its tables are on disk.
pub(crate) fn open(path: &Path, create: bool) -> Result<Connection, IndexError> {
    if !create
        && let Err(e) = std::fs::symlink_metadata(path)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return Err(IndexError::Damaged {
            message: format!("the pointer names {}, which is missing", path.display()),
        });
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let conn = Connection::open_with_flags(path, flags)?;
    // The file is the user's own cache; still, run nothing a damaged schema could hold.
    conn.pragma_update(None, "trusted_schema", false)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Switching a new file to WAL needs it to itself, and SQLite answers "busy" at once rather
    // than through the busy timeout when another connection is opening it too.
    let started = std::time::Instant::now();
    let mode: String = loop {
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0)) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => break other?,
        }
    };
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(IndexError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::other(format!(
                "SQLite would not switch the file to WAL mode (it stayed in {mode} mode); \
                 the index needs a local disk"
            )),
        });
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "mmap_size", 0)?;
    set_cache_kib(&conn, QUERY_CACHE_KIB)?;
    if create {
        ensure_tables(&conn, path)?;
    } else {
        match schema_version(&conn)? {
            Some(version) => {
                check_version(&version, path)?;
                check_columns(&conn, path)?;
            }
            None => {
                let tables: i64 =
                    conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
                return Err(IndexError::Damaged {
                    message: if tables == 0 {
                        format!("{} has no tables", path.display())
                    } else {
                        format!("{} has tables but no schema version", path.display())
                    },
                });
            }
        }
    }
    Ok(conn)
}

pub(crate) fn set_cache_kib(conn: &Connection, kib: i64) -> Result<(), IndexError> {
    conn.pragma_update(None, "cache_size", -kib)?;
    Ok(())
}

/// Checks the schema version, creating the tables in a file that has none.
fn ensure_tables(conn: &Connection, path: &Path) -> Result<(), IndexError> {
    if let Some(version) = schema_version(conn)? {
        return check_version(&version, path);
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // Another process may have created them while this one waited for the lock.
    if let Some(version) = schema_version(&tx)? {
        return check_version(&version, path);
    }
    let tables: i64 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    if tables != 0 {
        return Err(IndexError::Damaged {
            message: format!("{} has tables but no schema version", path.display()),
        });
    }
    tx.execute_batch(TABLES)?;
    tx.execute(
        "INSERT INTO meta(key, value) VALUES('schema', ?1)",
        [SCHEMA_VERSION.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// Fails with damage when a file that says it holds this version lacks a column this version
/// or an earlier one added: a file written under the version's name by other code. Otherwise every query on it
/// would fail with "no such column", which is reported, never rebuilt.
fn check_columns(conn: &Connection, path: &Path) -> Result<(), IndexError> {
    for probe in [
        "SELECT types, callables, namespace, sck FROM blobs LIMIT 0",
        "SELECT version FROM refs LIMIT 0",
        "SELECT generated_members FROM defs LIMIT 0",
        "SELECT call_names FROM blobs LIMIT 0",
        "SELECT h, blob_id FROM call_names LIMIT 0",
        "SELECT blob_id, types, imports, packages, not_told, lck FROM links LIMIT 0",
    ] {
        match conn.prepare(probe) {
            Ok(_) => {}
            // "No such column" or "no such table"; anything else is sorted as every other
            // SQLite error is, so a busy or out-of-memory open is not rebuilt.
            Err(
                rusqlite::Error::SqliteFailure(e, _)
                | rusqlite::Error::SqlInputError { error: e, .. },
            ) if i32::from(e.extended_code) & 0xff == 1 => {
                return Err(IndexError::Damaged {
                    message: format!(
                        "{} says schema version {SCHEMA_VERSION} but lacks its columns",
                        path.display()
                    ),
                });
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn schema_version(conn: &Connection) -> Result<Option<String>, IndexError> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'meta')",
        [],
        |r| r.get(0),
    )?;
    if !has_meta {
        return Ok(None);
    }
    let version = conn
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get::<_, String>(0)
        })
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(Some(String::new())),
            e => Err(e),
        })
        .map_err(super::typed)?;
    Ok(version)
}

fn check_version(version: &str, path: &Path) -> Result<(), IndexError> {
    if version == SCHEMA_VERSION.to_string() {
        Ok(())
    } else {
        Err(IndexError::Damaged {
            message: format!(
                "{} says schema version {version:?}, expected {SCHEMA_VERSION}",
                path.display()
            ),
        })
    }
}
