//! File lists: which blob each path of a ref, commit or working tree holds.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::git_reader::{ReaderHandle, Source};

use super::call_names::CallNames;
use super::encode::Bad;
use super::parallel::FILES_PER_COMMIT;
use super::schema::POSITION_BITS;
use super::store::{
    BLOB_BYTES, LINK_BYTES, NAME_BYTES, OVERFLOW_AT, OVERFLOW_BYTES, ROW_BYTES, TEXT_FACTOR,
};
use super::wal::Wal;
use super::{IndexError, Reporter};

/// The name the file list of `source` is stored under:
///
/// - a ref, given by any name the reader accepts for it (`main`, `origin/main`, `v1.0`), by its
///   full name, such as `refs/heads/main`; `HEAD` on a branch by that branch's full name;
/// - a commit id, a detached `HEAD`, and [`Source::Commit`] as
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

/// Name prefixes of lists that are being written or deleted. Real names start `refs/`,
/// `commit:` or `worktree:`, so these never clash with one, and no caller ever sees them.
const STAGING: &str = "staging:";
const RETIRED: &str = "retired:";

// The SQL here matches the prefixes as `substr(name, 1, 8)`.
const _: () = assert!(STAGING.len() == 8 && RETIRED.len() == 8);

fn hidden(name: &str) -> bool {
    name.starts_with(STAGING) || name.starts_with(RETIRED)
}

/// The id of list `name`, if it is stored. Lists being written or deleted are not found.
pub(crate) fn find(conn: &Connection, name: &str) -> Result<Option<i64>, IndexError> {
    if hidden(name) {
        return Ok(None);
    }
    conn.prepare_cached("SELECT ref_id FROM refs WHERE name = ?1")?
        .query_row([name], |r| r.get(0))
        .optional()
        .map_err(super::typed)
}

/// Every stored list's name, sorted, leaving out lists being written or deleted.
pub(crate) fn names(conn: &Connection) -> Result<Vec<String>, IndexError> {
    let mut stmt = conn.prepare_cached(
        "SELECT name FROM refs
         WHERE substr(name, 1, 8) NOT IN ('staging:', 'retired:') ORDER BY name",
    )?;
    let names = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    Ok(names)
}

/// The most a file list's commit may hold: a number of paths and their bytes. A path is stored
/// twice (the row and the blob index), and a long one on overflow pages, so the count alone does
/// not bound a commit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Batch {
    pub(crate) paths: usize,
    pub(crate) bytes: u64,
}

/// `items` cut into runs of at most `batch.paths` items and `batch.bytes` bytes of path (by
/// `len`), each at least one item.
fn runs<T>(items: &[T], len: impl Fn(&T) -> u64, batch: Batch) -> Vec<&[T]> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < items.len() {
        let mut end = start + 1;
        let mut bytes = len(&items[start]);
        while end < items.len() && end - start < batch.paths.max(1) {
            let next = len(&items[end]);
            if bytes + next > batch.bytes {
                break;
            }
            bytes += next;
            end += 1;
        }
        out.push(&items[start..end]);
        start = end;
    }
    out
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The next list version: one more than any this generation has given out, so a list that is
/// replaced, however soon after, never shows the same version twice. Versions restart in a new
/// generation; whoever keys a cache on one keys it on the generation too. The counter is checked
/// against the versions lists hold, so a counter lost or set back never hands out one again.
fn next_version(tx: &Connection) -> Result<i64, IndexError> {
    let last: Option<String> = tx
        .prepare_cached("SELECT value FROM meta WHERE key = 'list_version'")?
        .query_row([], |r| r.get(0))
        .optional()
        .map_err(super::typed)?;
    let last = match last {
        None => 0,
        Some(v) => {
            v.parse::<i64>()
                .ok()
                .filter(|&n| n >= 0)
                .ok_or_else(|| IndexError::Damaged {
                    message: "the last list version is not a number of zero or more".to_owned(),
                })?
        }
    };
    let held: i64 = tx
        .prepare_cached("SELECT coalesce(max(version), 0) FROM refs")?
        .query_row([], |r| r.get(0))
        .map_err(super::typed)?;
    let next = last
        .max(held)
        .checked_add(1)
        .ok_or_else(|| IndexError::Damaged {
            message: "the last list version is the largest there is".to_owned(),
        })?;
    tx.prepare_cached(
        "INSERT INTO meta(key, value) VALUES('list_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )?
    .execute([next.to_string()])?;
    Ok(next)
}

/// What identifies the content of a stored list: its version and the commit it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListState {
    /// A commit's list gets a new version each time its files or its commit change, a
    /// working-tree list on every run. Versions restart in a new generation.
    pub(crate) version: i64,
    /// The commit, in hex; `None` for a working-tree list.
    pub(crate) commit: Option<String>,
}

/// The state of list `name`, or `None` when the list is not stored.
pub(crate) fn state(conn: &Connection, name: &str) -> Result<Option<ListState>, IndexError> {
    let Some(ref_id) = find(conn, name)? else {
        return Ok(None);
    };
    let (version, commit) = conn
        .prepare_cached("SELECT version, commit_hex FROM refs WHERE ref_id = ?1")?
        .query_row([ref_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(super::typed)?;
    Ok(Some(ListState { version, commit }))
}

/// The rows of list `ref_id`, sorted by path.
pub(crate) fn rows(conn: &Connection, ref_id: i64) -> Result<Vec<(String, i64)>, IndexError> {
    let rows = conn
        .prepare_cached("SELECT path, blob_id FROM ref_files WHERE ref_id = ?1 ORDER BY path")?
        .query_map([ref_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    Ok(rows)
}

/// The rows of list `ref_id` at `path` and under it, sorted by path.
pub(crate) fn rows_at(
    conn: &Connection,
    ref_id: i64,
    path: &str,
) -> Result<Vec<(String, i64)>, IndexError> {
    // Everything under a folder starts with its path and `/`, and `0` is the character after.
    let rows = conn
        .prepare_cached(
            "SELECT path, blob_id FROM ref_files WHERE ref_id = ?1 AND path = ?2
             UNION ALL
             SELECT path, blob_id FROM ref_files WHERE ref_id = ?1 AND path > ?3 AND path < ?4",
        )?
        .query_map(
            params![ref_id, path, format!("{path}/"), format!("{path}0")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    Ok(rows)
}

/// One step of a merge between the stored rows and the new ones.
pub(crate) enum Change<'a> {
    Delete(&'a str),
    Upsert(&'a str, i64),
}

/// The changes that turn `old` into `new`, both sorted by path.
fn changes<'a>(old: &'a [(String, i64)], new: &'a [(String, i64)]) -> Vec<Change<'a>> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        let order = match (old.get(i), new.get(j)) {
            (Some(o), Some(n)) => o.0.as_bytes().cmp(n.0.as_bytes()),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, _) => std::cmp::Ordering::Greater,
        };
        match order {
            std::cmp::Ordering::Less => {
                out.push(Change::Delete(&old[i].0));
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(Change::Upsert(&new[j].0, new[j].1));
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                if old[i].1 != new[j].1 {
                    out.push(Change::Upsert(&new[j].0, new[j].1));
                }
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// Fails when list `ref_id` points at a stored file that is missing: a run that lost a race
/// would otherwise leave a path pointing at nothing.
pub(crate) fn check_complete(conn: &Connection, ref_id: i64, name: &str) -> Result<(), IndexError> {
    let missing: i64 = conn
        .prepare_cached(
            "SELECT count(*) FROM ref_files f WHERE f.ref_id = ?1
             AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.blob_id = f.blob_id)",
        )?
        .query_row([ref_id], |r| r.get(0))?;
    if missing != 0 {
        return Err(super::invariant(format!(
            "list {name:?} points at {missing} stored files that are missing"
        )));
    }
    Ok(())
}

/// Whether `changed` fits in one commit.
fn fits(changed: &[Change<'_>], batch: Batch) -> bool {
    let bytes = changed.iter().map(|c| match *c {
        Change::Delete(path) | Change::Upsert(path, _) => path.len() as u64,
    });
    changed.len() <= batch.paths && bytes.sum::<u64>() <= batch.bytes
}

/// Makes `changed` to the rows of list `name`, whose row in `refs` is there, and returns its id.
fn write_changes(tx: &Connection, name: &str, changed: &[Change<'_>]) -> Result<i64, IndexError> {
    let ref_id = find(tx, name)?.ok_or_else(|| {
        super::invariant(format!("list {name:?} was written but cannot be found"))
    })?;
    let mut delete = tx.prepare_cached("DELETE FROM ref_files WHERE ref_id = ?1 AND path = ?2")?;
    let mut upsert = tx.prepare_cached(
        "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(?1, ?2, ?3)
         ON CONFLICT(ref_id, path) DO UPDATE SET blob_id = excluded.blob_id",
    )?;
    for change in changed {
        match *change {
            Change::Delete(path) => delete.execute(params![ref_id, path])?,
            Change::Upsert(path, blob) => upsert.execute(params![ref_id, path, blob])?,
        };
    }
    Ok(ref_id)
}

/// Makes `changed` (each path once) to the stored working-tree list `name`, reading only the
/// rows that change. The list gets a new version also when nothing changed, as in [`replace`],
/// which writes the whole list when the change does not fit in one `batch`.
pub(crate) fn change(
    conn: &mut Connection,
    wal: &mut Wal,
    name: &str,
    changed: &[Change<'_>],
    batch: Batch,
) -> Result<(), IndexError> {
    if fits(changed, batch) {
        return wal.step(conn, |tx| {
            let version = next_version(tx)?;
            tx.prepare_cached("UPDATE refs SET indexed_at = ?2, version = ?3 WHERE name = ?1")?
                .execute(params![name, now(), version])?;
            write_changes(tx, name, changed)?;
            let mut stored = tx.prepare_cached("SELECT 1 FROM blobs WHERE blob_id = ?1")?;
            for change in changed {
                if let Change::Upsert(path, blob) = change
                    && !stored.exists([blob])?
                {
                    return Err(super::invariant(format!(
                        "list {name:?} would point {path:?} at a stored file that is missing"
                    )));
                }
            }
            Ok(())
        });
    }
    let ref_id = find(conn, name)?
        .ok_or_else(|| super::invariant(format!("list {name:?} is not stored")))?;
    let mut entries: BTreeMap<String, i64> = rows(conn, ref_id)?.into_iter().collect();
    for change in changed {
        match *change {
            Change::Delete(path) => entries.remove(path),
            Change::Upsert(path, blob) => entries.insert(path.to_owned(), blob),
        };
    }
    let entries: Vec<_> = entries.into_iter().collect();
    replace(conn, wal, name, None, &entries, batch)
}

/// Replaces list `name` with `entries` (sorted by path, each path once). A change that fits in
/// one `batch` is written in place in one commit. A larger one is written in commits of at most
/// a `batch` under a staging name and switched in with one small commit, so readers see the old
/// list or the new one, never a mix; the old list's rows are then deleted in batches.
pub(crate) fn replace(
    conn: &mut Connection,
    wal: &mut Wal,
    name: &str,
    commit: Option<&str>,
    entries: &[(String, i64)],
    batch: Batch,
) -> Result<(), IndexError> {
    let old_id = find(conn, name)?;
    let old = match old_id {
        Some(id) => rows(conn, id)?,
        None => Vec::new(),
    };
    let changed = changes(&old, entries);
    let old_commit: Option<String> = match old_id {
        Some(id) => conn
            .prepare_cached("SELECT commit_hex FROM refs WHERE ref_id = ?1")?
            .query_row([id], |r| r.get(0))
            .map_err(super::typed)?,
        None => None,
    };
    // A commit list whose files and commit are unchanged keeps its version. A working-tree list
    // (no commit) moves on every run: it holds only the files a pack claims, so an edit to
    // anything else in the tree, such as an `.arch` file, would not show in its files.
    let moved = commit.is_none()
        || old_id.is_none()
        || !changed.is_empty()
        || old_commit.as_deref() != commit;
    if fits(&changed, batch) {
        return wal.step(conn, |tx| {
            if moved {
                let version = next_version(tx)?;
                tx.prepare_cached(
                    "INSERT INTO refs(name, commit_hex, indexed_at, version) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(name) DO UPDATE SET commit_hex = excluded.commit_hex,
                                                     indexed_at = excluded.indexed_at,
                                                     version = excluded.version",
                )?
                .execute(params![name, commit, now(), version])?;
            } else {
                tx.prepare_cached("UPDATE refs SET indexed_at = ?2 WHERE name = ?1")?
                    .execute(params![name, now()])?;
            }
            let ref_id = write_changes(tx, name, &changed)?;
            check_complete(tx, ref_id, name)
        });
    }
    drop(changed);
    drop(old);

    let staging = wal.step(conn, |tx| {
        // Version 0 is never seen: the list is hidden until the switch gives it a real one.
        tx.prepare_cached(
            "INSERT INTO refs(name, commit_hex, indexed_at, version) VALUES(?1, ?2, ?3, 0)",
        )?
        .execute(params![format!("{STAGING}new"), commit, now()])?;
        let id = tx.last_insert_rowid();
        tx.prepare_cached("UPDATE refs SET name = ?1 WHERE ref_id = ?2")?
            .execute(params![format!("{STAGING}{id}"), id])?;
        Ok(id)
    })?;
    for chunk in runs(entries, |(path, _)| path.len() as u64, batch) {
        wal.step(conn, |tx| {
            // A crafted tree can name one path twice; keep the last, as the in-place write does.
            let mut insert = tx.prepare_cached(
                "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(?1, ?2, ?3)
                 ON CONFLICT(ref_id, path) DO UPDATE SET blob_id = excluded.blob_id",
            )?;
            for (path, blob) in chunk {
                insert.execute(params![staging, path, blob])?;
            }
            Ok(())
        })?;
    }
    wal.step(conn, |tx| {
        check_complete(tx, staging, name)?;
        if let Some(old) = old_id {
            tx.prepare_cached("UPDATE refs SET name = ?1 WHERE ref_id = ?2")?
                .execute(params![format!("{RETIRED}{old}"), old])?;
        }
        let version = next_version(tx)?;
        tx.prepare_cached(
            "UPDATE refs SET name = ?1, commit_hex = ?2, indexed_at = ?3, version = ?4
             WHERE ref_id = ?5",
        )?
        .execute(params![name, commit, now(), version, staging])?;
        Ok(())
    })?;
    if let Some(old) = old_id {
        delete_rows(conn, wal, old, batch)?;
    }
    Ok(())
}

/// Deletes list `ref_id`'s rows, at most a `batch` per commit, then the list itself.
fn delete_rows(
    conn: &mut Connection,
    wal: &mut Wal,
    ref_id: i64,
    batch: Batch,
) -> Result<(), IndexError> {
    let limit = i64::try_from(batch.paths.max(1)).unwrap_or(i64::MAX);
    loop {
        // Read the next paths whole before writing: no statement stays open across a commit.
        let next: Vec<String> = conn
            .prepare_cached("SELECT path FROM ref_files WHERE ref_id = ?1 ORDER BY path LIMIT ?2")?
            .query_map(params![ref_id, limit], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let Some(run) = runs(&next, |path| path.len() as u64, batch)
            .into_iter()
            .next()
        else {
            break;
        };
        let last = run.last().expect("a run has at least one path");
        wal.step(conn, |tx| {
            tx.prepare_cached("DELETE FROM ref_files WHERE ref_id = ?1 AND path <= ?2")?
                .execute(params![ref_id, last])?;
            Ok(())
        })?;
    }
    wal.step(conn, |tx| {
        tx.execute("DELETE FROM refs WHERE ref_id = ?1", [ref_id])?;
        Ok(())
    })
}

/// Removes list `name`: renamed out of sight in one small commit, then its rows deleted in
/// batches. Its stored files stay until [`delete_unused`] runs.
pub(crate) fn drop_list(
    conn: &mut Connection,
    wal: &mut Wal,
    name: &str,
    batch: Batch,
) -> Result<bool, IndexError> {
    let Some(ref_id) = find(conn, name)? else {
        return Ok(false);
    };
    wal.step(conn, |tx| {
        tx.prepare_cached("UPDATE refs SET name = ?1 WHERE ref_id = ?2")?
            .execute(params![format!("{RETIRED}{ref_id}"), ref_id])?;
        Ok(())
    })?;
    delete_rows(conn, wal, ref_id, batch)?;
    Ok(true)
}

/// Removes the lists whose ref no longer exists in the repository `handle` reads, or whose
/// working-tree folder is gone, one at a time. `commit:` lists stay until dropped.
pub(crate) fn drop_vanished(
    conn: &mut Connection,
    wal: &mut Wal,
    handle: &ReaderHandle,
    batch: Batch,
) -> Result<(), IndexError> {
    for name in names(conn)? {
        let gone = if name.starts_with("refs/") {
            handle.full_ref_name(&name).is_none()
        } else if let Some(folder) = name.strip_prefix("worktree:") {
            !Path::new(folder).is_dir()
        } else {
            false
        };
        if gone {
            drop_list(conn, wal, &name, batch)?;
        }
    }
    Ok(())
}

/// Deletes what a run that stopped left behind: lists that were being written or deleted.
pub(crate) fn clear_leftovers(
    conn: &mut Connection,
    wal: &mut Wal,
    batch: Batch,
) -> Result<(), IndexError> {
    let left: Vec<i64> = conn
        .prepare_cached(
            "SELECT ref_id FROM refs WHERE substr(name, 1, 8) IN ('staging:', 'retired:')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for ref_id in left {
        delete_rows(conn, wal, ref_id, batch)?;
    }
    Ok(())
}

/// Fills `temp.unused` with every stored file no list uses, or those `among` some, and its
/// weight: the WAL its rows were estimated to write
/// ([`wal_estimate`](super::store::wal_estimate)), from the stored bytes (SQL `length` counts
/// characters of text, so each column is read as a blob).
fn fill_unused(conn: &Connection, among: Option<&[i64]>) -> Result<(), IndexError> {
    let (num, den) = TEXT_FACTOR;
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS unused(blob_id INTEGER PRIMARY KEY, weight INTEGER NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS among(blob_id INTEGER PRIMARY KEY);
         DELETE FROM temp.unused;
         DELETE FROM temp.among;",
    )?;
    let blobs = match among {
        None => "blobs b",
        Some(among) => {
            let mut insert =
                conn.prepare_cached("INSERT OR IGNORE INTO temp.among(blob_id) VALUES(?1)")?;
            for id in among {
                insert.execute([id])?;
            }
            // CROSS JOIN: SQLite then reads the few, not every stored file.
            "temp.among a CROSS JOIN blobs b ON b.blob_id = a.blob_id"
        }
    };
    conn.execute(
        &format!("INSERT INTO temp.unused
         SELECT b.blob_id, ?1 + length(b.extras) + length(b.call_names) / ?7 * (?8 + ?7) + coalesce(length(CAST(b.namespace AS BLOB)), 0)
              + ?9 + coalesce((SELECT length(l.types) + length(l.imports) + length(l.packages)
                               FROM links l WHERE l.blob_id = b.blob_id), 0) + coalesce((
             SELECT sum((length(CAST(d.id AS BLOB)) + length(CAST(d.label AS BLOB)) + length(CAST(d.signature AS BLOB))
                         + length(CAST(d.pack_kind AS BLOB)) + length(CAST(d.visibility_text AS BLOB))
                         + length(d.supertypes)) * ?2 / ?3 + ?4
                        + CASE WHEN length(CAST(d.id AS BLOB)) >= ?5 THEN ?6 + length(CAST(d.id AS BLOB)) ELSE 0 END
                        + CASE WHEN length(CAST(d.label AS BLOB)) >= ?5 THEN ?6 + length(CAST(d.label AS BLOB)) ELSE 0 END)
             FROM defs d WHERE d.k >= (b.blob_id << 24) AND d.k < ((b.blob_id + 1) << 24)), 0)
         FROM {blobs}
         WHERE NOT EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id = b.blob_id)"),
        params![
            BLOB_BYTES as i64,
            num as i64,
            den as i64,
            ROW_BYTES as i64,
            OVERFLOW_AT as i64,
            OVERFLOW_BYTES as i64,
            CallNames::ENTRY as i64,
            NAME_BYTES as i64,
            LINK_BYTES as i64
        ],
    )?;
    Ok(())
}

/// Deletes every stored file that no list uses, or only those `among` some, with its definitions,
/// their text-search rows, the names it calls and what it imports, in commits of at most `commit_bytes` of
/// estimated WAL or 256 files, in blob-id order;
/// a file heavier than the cap goes alone. Returns how many were deleted.
pub(crate) fn delete_unused(
    conn: &mut Connection,
    wal: &mut Wal,
    commit_bytes: u64,
    among: Option<&[i64]>,
    reporter: &mut Reporter<'_>,
) -> Result<usize, IndexError> {
    fill_unused(conn, among)?;
    let mut deleted = 0;
    let mut after = -1i64;
    loop {
        // Read the next batch whole before writing: no statement stays open across a commit.
        let next: Vec<(i64, i64)> = conn
            .prepare_cached(
                "SELECT blob_id, weight FROM temp.unused WHERE blob_id > ?1
                 ORDER BY blob_id LIMIT ?2",
            )?
            .query_map(params![after, FILES_PER_COMMIT as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        let Some(&(first, first_weight)) = next.first() else {
            break;
        };
        let mut ids = vec![first];
        let mut weight = u64::try_from(first_weight).unwrap_or(0);
        for &(id, w) in &next[1..] {
            let w = u64::try_from(w).unwrap_or(0);
            if weight + w > commit_bytes {
                break;
            }
            weight += w;
            ids.push(id);
        }
        wal.step(conn, |tx| {
            let mut fts = tx.prepare_cached(
                "DELETE FROM fts WHERE rowid IN (SELECT k FROM defs WHERE k >= ?1 AND k < ?2)",
            )?;
            let mut defs = tx.prepare_cached("DELETE FROM defs WHERE k >= ?1 AND k < ?2")?;
            let mut list = tx.prepare_cached("SELECT call_names FROM blobs WHERE blob_id = ?1")?;
            let mut name =
                tx.prepare_cached("DELETE FROM call_names WHERE h = ?1 AND blob_id = ?2")?;
            let mut links = tx.prepare_cached("DELETE FROM links WHERE blob_id = ?1")?;
            let mut blob = tx.prepare_cached("DELETE FROM blobs WHERE blob_id = ?1")?;
            for &id in &ids {
                let (low, high) = (id << POSITION_BITS, (id + 1) << POSITION_BITS);
                fts.execute(params![low, high])?;
                defs.execute(params![low, high])?;
                // The list says which rows are the file's; the table is not sorted by file.
                let names: Vec<u8> = list.query_row([id], |r| r.get(0)).map_err(super::typed)?;
                let names = CallNames::decode(&names).map_err(|Bad(what)| IndexError::Damaged {
                    message: format!("stored file {id}: {what}"),
                })?;
                for h in names.rows() {
                    name.execute(params![h, id])?;
                }
                links.execute([id])?;
                blob.execute([id])?;
            }
            Ok(())
        })?;
        after = *ids.last().expect("at least one");
        deleted += ids.len();
        reporter.now.done = deleted;
        reporter.now.busy_checkpoints = wal.stats.busy_checkpoints;
        reporter.tick();
    }
    conn.execute("DELETE FROM temp.unused", [])?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{
        Definition, DefinitionKind, FORMAT_VERSION, FileExtraction, PackError, Visibility,
    };
    use crate::index::links::{ImportKeys, tests::imports};
    use crate::index::store::{self, BlobKey, PackKeys};

    #[test]
    fn delete_weight_counts_bytes_as_the_insert_estimate_does() {
        let dir =
            std::env::temp_dir().join(format!("arch-core-index-weight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        // 600 characters, 1,800 bytes: over the overflow size in bytes, not in characters.
        let wide = "日".repeat(600);
        // The namespace is stored twice (extras and its column), and both sides count it twice:
        // long enough that counting it once on either side would be noticed.
        let mut x = FileExtraction::new().with_namespace("n".repeat(200));
        x.definitions.push(Definition::new(
            format!("t:{wide}"),
            DefinitionKind::Type,
            "type",
            wide.clone(),
            0..9,
            "class",
            Visibility::Public,
        ));
        let hash = [3u8; 20];
        let key = BlobKey {
            hash: &hash,
            pack: "toy",
            pack_version: 1,
            format_version: FORMAT_VERSION,
        };
        let names: Vec<u8> = (1..=300i64).flat_map(i64::to_le_bytes).collect();
        let keys = PackKeys {
            names: CallNames::decode(&names).unwrap(),
            imports: imports(500),
        };
        store::insert(&conn, key, Ok(&x), &keys).unwrap();
        fill_unused(&conn, None).unwrap();
        let weight: i64 = conn
            .query_row("SELECT weight FROM temp.unused", [], |r| r.get(0))
            .unwrap();
        let estimate = store::wal_estimate(Ok(&x), &keys) as i64;
        // Each name counts as a page and its hash, each import as its hash.
        let mut without = keys.clone();
        without.names = CallNames::default();
        let no_names = store::wal_estimate(Ok(&x), &without) as i64;
        assert_eq!(estimate - no_names, 300 * (4096 + 8));
        without.imports = ImportKeys::default();
        let neither = store::wal_estimate(Ok(&x), &without) as i64;
        assert_eq!(no_names - neither, 500 * 8);
        // The stored extras are a few bytes the estimate does not count.
        assert!(
            (weight - estimate).abs() <= 64,
            "delete weight {weight}, insert estimate {estimate}"
        );
        let weigh = |hash: u8, outcome: Result<&FileExtraction, &PackError>| {
            let hash = [hash; 20];
            let key = BlobKey { hash: &hash, ..key };
            let keys = PackKeys::default();
            let id = store::insert(&conn, key, outcome, &keys).unwrap();
            fill_unused(&conn, Some(&[id])).unwrap();
            let weight: i64 = conn
                .query_row("SELECT weight FROM temp.unused", [], |r| r.get(0))
                .unwrap();
            (weight, store::wal_estimate(outcome, &keys) as i64)
        };
        // A file its pack failed on has the same two rows.
        let (weight, estimate) = weigh(4, Err(&PackError::new("boom")));
        assert!((weight - estimate).abs() <= 64, "{weight}, {estimate}");
        // A type adds its key to what a callable takes.
        let many = |kind| {
            let mut x = FileExtraction::new();
            for n in 0..100 {
                let id = format!("t:{n}");
                let d = Definition::new(id, kind, "k", "L", 0..1, "s", Visibility::Public);
                x.definitions.push(d);
            }
            x
        };
        let types = weigh(5, Ok(&many(DefinitionKind::Type)));
        let callables = weigh(6, Ok(&many(DefinitionKind::Callable)));
        assert_eq!(
            (types.0 - callables.0, types.1 - callables.1),
            (1_200, 1_200)
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
