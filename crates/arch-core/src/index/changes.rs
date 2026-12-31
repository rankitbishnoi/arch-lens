//! What a comparison of two lists reads: the paths whose content differs, one stored file with
//! what flags it, and whether a list holds an id or an extension. Each runs inside one read
//! transaction its caller opens and ends.

use std::cmp::Ordering;
use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::extract::extension;
use crate::git_reader::BlobId;

use super::query::{Checked, NEXT_HOLDER, StoredTree, blob_at, stored_tree};
use super::store::{Counts, load, summary_checksum};
use super::{IndexError, StoredOutcome, lists};

/// A path whose content differs between two lists, and which of them hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListChange {
    pub(crate) path: String,
    pub(crate) base: bool,
    pub(crate) compare: bool,
}

/// The git blob id stored file `blob_id` was read from, checked against its summary checksum.
fn blob_hash(conn: &Connection, blob_id: i64) -> Result<Vec<u8>, IndexError> {
    let damaged = |what: &str| IndexError::Damaged {
        message: format!("stored file {blob_id}{what}"),
    };
    // The hash, and whether the checksum over it and the summary columns matches.
    let row: Option<(Vec<u8>, bool)> = conn
        .prepare_cached(
            "SELECT hash, types, callables, namespace, sck FROM blobs WHERE blob_id = ?1",
        )?
        .query_row([blob_id], |r| {
            let hash: Vec<u8> = r.get(0)?;
            let namespace: Option<String> = r.get(3)?;
            let counts = Counts {
                types: r.get(1)?,
                callables: r.get(2)?,
                namespace: namespace.as_deref(),
            };
            let matches = summary_checksum(&hash, counts) == r.get::<_, i64>(4)?;
            Ok((hash, matches))
        })
        .optional()
        .map_err(super::typed)?;
    match row {
        None => Err(damaged(", which a list points at, is missing")),
        Some((_, false)) => Err(damaged(": the summary checksum does not match")),
        Some((hash, true)) => Ok(hash),
    }
}

/// Passes each path whose content differs between lists `base` and `compare` to `each`, in path
/// order, until `each` returns `false`. Content is told apart by git blob id, not by the stored
/// file's row, which also changes with the pack's version.
pub(crate) fn changed_paths(
    conn: &Connection,
    base: &str,
    compare: &str,
    each: &mut dyn FnMut(ListChange) -> bool,
) -> Result<(), IndexError> {
    const ROWS: &str = "SELECT path, blob_id FROM ref_files WHERE ref_id = ?1 ORDER BY path";
    let (Some(base), Some(compare)) = (lists::find(conn, base)?, lists::find(conn, compare)?)
    else {
        return Ok(());
    };
    // Two statements: the cache would hand out one, and both are read at once.
    let (mut old, mut new) = (conn.prepare(ROWS)?, conn.prepare(ROWS)?);
    let (mut old, mut new) = (old.query([base])?, new.query([compare])?);
    fn next(rows: &mut rusqlite::Rows<'_>) -> Result<Option<(String, i64)>, IndexError> {
        match rows.next()? {
            None => Ok(None),
            Some(r) => Ok(Some((
                r.get(0).map_err(super::typed)?,
                r.get(1).map_err(super::typed)?,
            ))),
        }
    }
    let (mut b, mut c) = (next(&mut old)?, next(&mut new)?);
    loop {
        let order = match (&b, &c) {
            (None, None) => return Ok(()),
            (Some(b), Some(c)) => b.0.as_bytes().cmp(c.0.as_bytes()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
        };
        let from_base = match order {
            Ordering::Greater => None,
            _ => std::mem::replace(&mut b, next(&mut old)?),
        };
        let from_compare = match order {
            Ordering::Less => None,
            _ => std::mem::replace(&mut c, next(&mut new)?),
        };
        if let (Some((_, x)), Some((_, y))) = (&from_base, &from_compare)
            && (x == y || blob_hash(conn, *x)? == blob_hash(conn, *y)?)
        {
            continue;
        }
        let (in_base, in_compare) = (from_base.is_some(), from_compare.is_some());
        let Some((path, _)) = from_compare.or(from_base) else {
            return Ok(());
        };
        let change = ListChange {
            path,
            base: in_base,
            compare: in_compare,
        };
        if !each(change) {
            return Ok(());
        }
    }
}

/// The git blob id of the content list `list` holds at `path`; `None` when it holds none.
pub(crate) fn listed_id(
    conn: &Connection,
    list: &str,
    path: &str,
) -> Result<Option<BlobId>, IndexError> {
    let Some(stored) = blob_at(conn, list, path)? else {
        return Ok(None);
    };
    let id = BlobId::from_bytes(&blob_hash(conn, stored)?);
    id.map(Some).ok_or_else(|| IndexError::Damaged {
        message: format!("stored file {stored} has a hash that is no blob id"),
    })
}

/// The stored file list `list` holds at `path`, whole and checked; `None` when it holds none.
pub(crate) fn listed_file(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    path: &str,
) -> Result<Option<StoredTree>, IndexError> {
    blob_at(conn, list, path)?
        .map(|blob_id| stored_tree(conn, checked, blob_id))
        .transpose()
}

/// Why nothing, or not everything, in a stored file is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotFullyRead {
    /// Its pack could not extract anything.
    Failed,
    /// It has a problem.
    Flagged,
}

/// Whether stored file `blob_id`, loaded whole and checked, was not fully read, and roughly the
/// bytes that took.
pub(crate) fn not_fully_read(
    conn: &Connection,
    checked: &mut Checked,
    blob_id: i64,
) -> Result<(Option<NotFullyRead>, usize), IndexError> {
    #[cfg(test)]
    super::query::counters::LOADS.with(|n| n.set(n.get() + 1));
    let loaded = load(conn, blob_id, checked)?.ok_or_else(|| IndexError::Damaged {
        message: format!("a list points at stored file {blob_id}, which is missing"),
    })?;
    let why = match &loaded.outcome {
        StoredOutcome::Failed(_) => Some(NotFullyRead::Failed),
        StoredOutcome::Extracted(x) => (!x.problems.is_empty()).then_some(NotFullyRead::Flagged),
    };
    Ok((why, loaded.bytes))
}

/// For each of `ids`, whether list `list` holds a definition with that id at any path. Reads
/// the id index and the one row it leads to, never a whole stored file.
pub(crate) fn held_ids(
    conn: &Connection,
    list: &str,
    ids: &[&str],
) -> Result<Vec<bool>, IndexError> {
    #[cfg(test)]
    super::query::counters::ID_LOOKUPS.with(|n| n.set(n.get() + ids.len()));
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(vec![false; ids.len()]);
    };
    let mut next = conn.prepare_cached(NEXT_HOLDER)?;
    let mut row = conn.prepare_cached("SELECT id FROM defs WHERE k = ?1")?;
    ids.iter()
        .map(|&id| {
            let Some(k) = next
                .query_row(params![id, 0i64, ref_id], |r| r.get::<_, i64>(0))
                .optional()
                .map_err(super::typed)?
            else {
                return Ok(false);
            };
            let stored: Option<String> = row
                .query_row([k], |r| r.get(0))
                .optional()
                .map_err(super::typed)?;
            if stored.as_deref() != Some(id) {
                return Err(IndexError::Damaged {
                    message: format!(
                        "the index found definition {k} under {id:?}, which it does not have"
                    ),
                });
            }
            Ok(true)
        })
        .collect()
}

/// Which of the extensions `wanted` a file in any of `names` has. Walks the lists' paths, and
/// stops once every one is found.
pub(crate) fn held_extensions(
    conn: &Connection,
    names: &[&str],
    wanted: &HashSet<&str>,
) -> Result<HashSet<String>, IndexError> {
    let mut found: HashSet<String> = HashSet::new();
    for name in names {
        let Some(ref_id) = lists::find(conn, name)? else {
            continue;
        };
        let mut stmt = conn.prepare_cached("SELECT path FROM ref_files WHERE ref_id = ?1")?;
        let mut rows = stmt.query([ref_id])?;
        while found.len() < wanted.len()
            && let Some(r) = rows.next()?
        {
            let path = r.get_ref(0)?.as_str().map_err(|_| IndexError::Damaged {
                message: "a list holds a path that is not text".to_owned(),
            })?;
            if let Some(e) = extension(path)
                && wanted.contains(e)
                && !found.contains(e)
            {
                found.insert(e.to_owned());
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{Definition, DefinitionKind, FileExtraction, Visibility};
    use crate::index::store::{self, BlobKey, PackKeys};

    /// Two lists, `base` and `compare`, that hold `a.toy` with the same content stored by two
    /// pack versions, and `b.toy` with other content.
    fn listed(name: &str) -> (std::path::PathBuf, Connection) {
        let dir =
            std::env::temp_dir().join(format!("arch-core-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        let store = |hash: u8, pack_version, id: &str| {
            let mut x = FileExtraction::new();
            x.definitions.push(Definition::new(
                id,
                DefinitionKind::Type,
                "type",
                id,
                0..1,
                "",
                Visibility::Public,
            ));
            let key = BlobKey {
                hash: &[hash; 20],
                pack: "toy",
                pack_version,
                format_version: 1,
            };
            store::insert(&conn, key, Ok(&x), &PackKeys::default()).unwrap()
        };
        let rows = [
            (1, "a.toy", store(1, 1, "t:A")),
            (2, "a.toy", store(1, 2, "t:A")),
            (1, "b.toy", store(2, 1, "t:B")),
            (2, "b.toy", store(3, 2, "t:C")),
        ];
        for (ref_id, name) in [(1, "base"), (2, "compare")] {
            conn.execute(
                "INSERT INTO refs(ref_id, name, indexed_at, version) VALUES(?1, ?2, 0, 1)",
                params![ref_id, name],
            )
            .unwrap();
        }
        for (ref_id, path, blob_id) in rows {
            conn.execute(
                "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(?1, ?2, ?3)",
                params![ref_id, path, blob_id],
            )
            .unwrap();
        }
        (dir, conn)
    }

    fn paths(conn: &Connection) -> Result<Vec<String>, IndexError> {
        let mut out = Vec::new();
        changed_paths(conn, "base", "compare", &mut |c| {
            assert!(c.base && c.compare);
            out.push(c.path);
            true
        })?;
        Ok(out)
    }

    /// A stored blob id that was changed on disk would hide a changed file, or invent one.
    #[test]
    fn a_changed_blob_id_is_damage() {
        let (dir, conn) = listed("hash");
        assert_eq!(paths(&conn).unwrap(), ["b.toy"]);
        conn.execute(
            "UPDATE blobs SET hash = ?1 WHERE hash = ?2",
            params![[2u8; 20], [3u8; 20]],
        )
        .unwrap();
        let got = paths(&conn);
        assert!(
            matches!(&got, Err(IndexError::Damaged { message }) if message.contains("summary checksum")),
            "{got:?}"
        );
        conn.execute("DELETE FROM blobs WHERE hash = ?1", params![[1u8; 20]])
            .unwrap();
        let got = paths(&conn);
        assert!(
            matches!(&got, Err(IndexError::Damaged { message }) if message.contains("is missing")),
            "{got:?}"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn held_ids_and_extensions_are_the_lists_own() {
        let (dir, conn) = listed("held");
        let ids = ["t:B", "t:C", "t:A", "t:none"];
        assert_eq!(
            held_ids(&conn, "base", &ids).unwrap(),
            [true, false, true, false]
        );
        assert_eq!(
            held_ids(&conn, "compare", &ids).unwrap(),
            [false, true, true, false]
        );
        let wanted = HashSet::from(["toy", "md"]);
        let held = held_extensions(&conn, &["base", "compare"], &wanted).unwrap();
        assert_eq!(held, HashSet::from(["toy".to_owned()]));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
