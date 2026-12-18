//! File lists: which blob each path of a ref, commit or working tree holds.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::git_reader::{ReaderHandle, Source};

use super::IndexError;

/// The name the file list of `source` is stored under:
///
/// - a ref, given by any name git accepts for it (`main`, `origin/main`, `v1.0`), by its full
///   name, such as `refs/heads/main`; `HEAD` on a branch by that branch's full name;
/// - any other revision (a hex id, `HEAD~1`, a detached `HEAD`) and [`Source::Commit`] as
///   `commit:<hex>`, the commit it resolves to now;
/// - [`Source::Worktree`] as `worktree:<folder>`, the canonical working-tree folder, so each
///   linked worktree has its own list.
pub fn list_name(handle: &ReaderHandle, source: &Source) -> Result<String, IndexError> {
    Ok(match source {
        Source::Worktree => match handle.path().to_str() {
            Some(folder) => format!("worktree:{folder}"),
            // A lossy name would never match the folder again, and the list would be dropped
            // on every run.
            None => {
                return Err(IndexError::Io {
                    path: handle.path().to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the working tree's path is not UTF-8, so it cannot name a file list",
                    ),
                });
            }
        },
        Source::Commit(c) => format!("commit:{c}"),
        Source::Ref(spec) => match handle.full_ref_name(spec) {
            Some(name) => name,
            None => format!("commit:{}", handle.resolve(spec)?),
        },
    })
}

/// The id of list `name`, if it is stored.
pub(crate) fn find(conn: &Connection, name: &str) -> Result<Option<i64>, IndexError> {
    Ok(conn
        .prepare_cached("SELECT ref_id FROM refs WHERE name = ?1")?
        .query_row([name], |r| r.get(0))
        .optional()?)
}

/// Every stored list's name, sorted.
pub(crate) fn names(conn: &Connection) -> Result<Vec<String>, IndexError> {
    let mut stmt = conn.prepare_cached("SELECT name FROM refs ORDER BY name")?;
    let names = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(names)
}

/// Replaces list `name` with `entries` (sorted by path, each path once), writing only the paths
/// that changed.
pub(crate) fn replace(
    conn: &Connection,
    name: &str,
    commit: Option<&str>,
    entries: &[(String, i64)],
) -> Result<(), IndexError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    conn.prepare_cached(
        "INSERT INTO refs(name, commit_hex, indexed_at) VALUES(?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET commit_hex = excluded.commit_hex,
                                         indexed_at = excluded.indexed_at",
    )?
    .execute(params![name, commit, now])?;
    let ref_id = find(conn, name)?.ok_or_else(|| IndexError::Damaged {
        message: format!("list {name:?} was written but cannot be found"),
    })?;
    let old: Vec<(String, i64)> = conn
        .prepare_cached("SELECT path, blob_id FROM ref_files WHERE ref_id = ?1 ORDER BY path")?
        .query_map([ref_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;

    let mut delete =
        conn.prepare_cached("DELETE FROM ref_files WHERE ref_id = ?1 AND path = ?2")?;
    let mut upsert = conn.prepare_cached(
        "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(?1, ?2, ?3)
         ON CONFLICT(ref_id, path) DO UPDATE SET blob_id = excluded.blob_id",
    )?;
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < entries.len() {
        let order = match (old.get(i), entries.get(j)) {
            (Some(o), Some(n)) => o.0.as_bytes().cmp(n.0.as_bytes()),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, _) => std::cmp::Ordering::Greater,
        };
        match order {
            std::cmp::Ordering::Less => {
                delete.execute(params![ref_id, old[i].0])?;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                upsert.execute(params![ref_id, entries[j].0, entries[j].1])?;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                if old[i].1 != entries[j].1 {
                    upsert.execute(params![ref_id, entries[j].0, entries[j].1])?;
                }
                i += 1;
                j += 1;
            }
        }
    }
    // Every blob the list points at must exist: a run that lost a race would otherwise leave a
    // path pointing at nothing.
    let missing: i64 = conn
        .prepare_cached(
            "SELECT count(*) FROM ref_files f WHERE f.ref_id = ?1
             AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.blob_id = f.blob_id)",
        )?
        .query_row([ref_id], |r| r.get(0))?;
    if missing != 0 {
        return Err(IndexError::Damaged {
            message: format!("list {name:?} points at {missing} stored files that are missing"),
        });
    }
    Ok(())
}

/// Removes list `name`. Its blobs stay until [`delete_unused`] runs.
pub(crate) fn drop_list(conn: &Connection, name: &str) -> Result<bool, IndexError> {
    let Some(ref_id) = find(conn, name)? else {
        return Ok(false);
    };
    conn.execute("DELETE FROM ref_files WHERE ref_id = ?1", [ref_id])?;
    conn.execute("DELETE FROM refs WHERE ref_id = ?1", [ref_id])?;
    Ok(true)
}

/// Removes the lists whose ref no longer exists in the repository `handle` reads, or whose
/// working-tree folder is gone. `commit:` lists stay until dropped.
pub(crate) fn drop_vanished(conn: &Connection, handle: &ReaderHandle) -> Result<(), IndexError> {
    for name in names(conn)? {
        let gone = if name.starts_with("refs/") {
            handle.full_ref_name(&name).is_none()
        } else if let Some(folder) = name.strip_prefix("worktree:") {
            !Path::new(folder).is_dir()
        } else {
            false
        };
        if gone {
            drop_list(conn, &name)?;
        }
    }
    Ok(())
}

/// Deletes every stored file that no list uses, with its definitions and their text-search
/// rows. Unbatched: one transaction, whatever the size.
pub(crate) fn delete_unused(conn: &Connection) -> Result<(), IndexError> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS unused(blob_id INTEGER PRIMARY KEY);
         DELETE FROM temp.unused;
         INSERT INTO temp.unused
             SELECT blob_id FROM blobs b
             WHERE NOT EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id = b.blob_id);
         DELETE FROM fts WHERE rowid IN (
             SELECT d.k FROM temp.unused u JOIN defs d
             ON d.k >= (u.blob_id << 24) AND d.k < ((u.blob_id + 1) << 24));
         DELETE FROM defs WHERE k IN (
             SELECT d.k FROM temp.unused u JOIN defs d
             ON d.k >= (u.blob_id << 24) AND d.k < ((u.blob_id + 1) << 24));
         DELETE FROM blobs WHERE blob_id IN (SELECT blob_id FROM temp.unused);
         DELETE FROM temp.unused;",
    )?;
    Ok(())
}
