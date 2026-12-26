//! Queries: a stored file, symbols by id or label, children, and text search. Each runs inside
//! one read transaction its caller opens and ends.

use std::collections::HashMap;
use std::rc::Rc;
use std::str::FromStr as _;

use rusqlite::{Connection, OptionalExtension as _, Statement, params};

use crate::extract::{Definition, DefinitionKind, FileExtraction, PackError, Problem};
use crate::git_reader::BlobId;

use super::schema::POSITION_BITS;
use super::store::{self, Loaded};

/// Which stored files a connection has checked, for callers that read through this module.
pub(crate) use super::store::Checked;
use super::{Found, IndexError, SearchHit, StoredFile, StoredOutcome, lists, tokens};

/// The most search hits returned (decision log O9g).
pub(crate) const SEARCH_LIMIT: i64 = 50;

/// The most search text read, in bytes, and the most words searched for; the rest is ignored.
pub(crate) const SEARCH_TEXT_BYTES: usize = 256;
pub(crate) const SEARCH_WORDS: usize = 16;

// The SQL in this module and in `lists` writes the key split as `>> 24` and `<< 24`.
const _: () = assert!(POSITION_BITS == 24);

/// The most stored files kept decoded during one query; past it they are dropped and loaded
/// again when needed, so a query over many files holds only a few at a time.
const LOADED_CAP: usize = 64;

/// Blobs loaded during one query, each loaded (and checked) once while it is kept.
pub(crate) struct Blobs<'c> {
    conn: &'c Connection,
    checked: &'c mut Checked,
    loaded: HashMap<i64, Rc<Loaded>>,
    /// The most kept, or `None` when the caller bounds what it loads.
    cap: Option<usize>,
}

impl<'c> Blobs<'c> {
    pub(crate) fn new(conn: &'c Connection, checked: &'c mut Checked) -> Self {
        Self {
            conn,
            checked,
            loaded: HashMap::new(),
            cap: Some(LOADED_CAP),
        }
    }

    /// Keeps every file it loads: for a caller that counts what it loads against its own limit,
    /// each file once.
    pub(crate) fn uncapped(conn: &'c Connection, checked: &'c mut Checked) -> Self {
        Self {
            cap: None,
            ..Self::new(conn, checked)
        }
    }

    pub(crate) fn get(&mut self, blob_id: i64) -> Result<&Loaded, IndexError> {
        if !self.loaded.contains_key(&blob_id) {
            if self.cap.is_some_and(|cap| self.loaded.len() >= cap) {
                self.loaded.clear();
            }
            #[cfg(test)]
            counters::LOADS.with(|n| n.set(n.get() + 1));
            let loaded = store::load(self.conn, blob_id, self.checked)?.ok_or_else(|| {
                IndexError::Damaged {
                    message: format!("a list points at stored file {blob_id}, which is missing"),
                }
            })?;
            self.loaded.insert(blob_id, Rc::new(loaded));
        }
        Ok(&self.loaded[&blob_id])
    }

    /// Stored file `blob_id`, shared rather than copied.
    pub(crate) fn shared(&mut self, blob_id: i64) -> Result<Rc<Loaded>, IndexError> {
        self.get(blob_id)?;
        Ok(self.loaded[&blob_id].clone())
    }

    /// The definition at key `k`.
    pub(crate) fn definition(&mut self, k: i64) -> Result<Definition, IndexError> {
        self.borrow(k).cloned()
    }

    /// The definition at key `k`, borrowed.
    pub(crate) fn borrow(&mut self, k: i64) -> Result<&Definition, IndexError> {
        let blob_id = k >> POSITION_BITS;
        let position = (k & ((1 << POSITION_BITS) - 1)) as usize;
        match &self.get(blob_id)?.outcome {
            StoredOutcome::Extracted(x) => x.definitions.get(position),
            StoredOutcome::Failed(_) => None,
        }
        .ok_or_else(|| IndexError::Damaged {
            message: format!("definition {k} is not in its stored file"),
        })
    }
}

/// The paths of list `ref_id` that hold blob `blob_id`, sorted.
fn paths_of(conn: &Connection, ref_id: i64, blob_id: i64) -> Result<Vec<String>, IndexError> {
    let mut stmt = conn.prepare_cached(
        "SELECT path FROM ref_files WHERE ref_id = ?1 AND blob_id = ?2 ORDER BY path",
    )?;
    let paths = stmt
        .query_map(params![ref_id, blob_id], |r| r.get(0))?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    Ok(paths)
}

/// Keys of the definitions in list `ref_id` whose `column` equals `value`, in key order.
pub(crate) fn keys_where(
    conn: &Connection,
    column: &'static str,
    ref_id: i64,
    value: &str,
    limit: i64,
) -> Result<Vec<i64>, IndexError> {
    let sql = format!(
        "SELECT d.k FROM defs d WHERE d.{column} = ?1
         AND EXISTS (SELECT 1 FROM ref_files f WHERE f.ref_id = ?2 AND f.blob_id = (d.k >> 24))
         ORDER BY d.k LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let keys = stmt
        .query_map(params![value, ref_id, limit], |r| r.get(0))?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    Ok(keys)
}

/// Fails with damage when a definition found through the id or label index does not have the
/// id or label looked up: the index's key disagrees with the checked row it points at.
pub(crate) fn check_key(
    blobs: &mut Blobs<'_>,
    keys: &[i64],
    wanted: &str,
    of: impl Fn(&Definition) -> &str,
) -> Result<(), IndexError> {
    for &k in keys {
        if of(blobs.borrow(k)?) != wanted {
            return Err(IndexError::Damaged {
                message: format!(
                    "the index found definition {k} under {wanted:?}, which it does not have"
                ),
            });
        }
    }
    Ok(())
}

/// One [`Found`] per path holding each definition, sorted by path then id.
fn found(
    conn: &Connection,
    blobs: &mut Blobs<'_>,
    ref_id: i64,
    keys: &[i64],
) -> Result<Vec<Found>, IndexError> {
    let mut out = Vec::new();
    for &k in keys {
        let definition = blobs.definition(k)?;
        for path in paths_of(conn, ref_id, k >> POSITION_BITS)? {
            out.push(Found {
                path,
                definition: definition.clone(),
            });
        }
    }
    out.sort_by(|a, b| {
        (a.path.as_str(), a.definition.id.as_str())
            .cmp(&(b.path.as_str(), b.definition.id.as_str()))
    });
    Ok(out)
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

pub(crate) fn file(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    path: &str,
) -> Result<Option<StoredFile>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(None);
    };
    let blob_id: Option<i64> = conn
        .prepare_cached("SELECT blob_id FROM ref_files WHERE ref_id = ?1 AND path = ?2")?
        .query_row(params![ref_id, path], |r| r.get(0))
        .optional()
        .map_err(super::typed)?;
    let Some(blob_id) = blob_id else {
        return Ok(None);
    };
    let loaded = Loaded::clone(Blobs::new(conn, checked).get(blob_id)?);
    let hex: String = loaded.hash.iter().map(|b| format!("{b:02x}")).collect();
    let blob = BlobId::from_str(&hex).map_err(|_| IndexError::Damaged {
        message: format!("stored file {blob_id} has a hash that is not a blob id"),
    })?;
    Ok(Some(StoredFile {
        path: path.to_owned(),
        blob,
        pack: loaded.pack,
        pack_version: loaded.pack_version,
        outcome: loaded.outcome,
    }))
}

pub(crate) fn symbol_by_id(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    id: &str,
    limit: usize,
) -> Result<Vec<Found>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(Vec::new());
    };
    let keys = keys_where(conn, "id", ref_id, id, sql_limit(limit))?;
    let mut blobs = Blobs::new(conn, checked);
    check_key(&mut blobs, &keys, id, |d| &d.id)?;
    found(conn, &mut blobs, ref_id, &keys)
}

/// The first definition with id `?1` at key `?2` or later, in a stored file that list `?3`
/// holds. Driven from the id index, so an id the list does not hold costs one index probe.
pub(super) const NEXT_HOLDER: &str = "SELECT d.k FROM defs d WHERE d.id = ?1 AND d.k >= ?2
     AND EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id = (d.k >> 24) AND f.ref_id = ?3)
     ORDER BY d.k LIMIT 1";

/// The first `?3` paths of list `?2` that hold stored file `?1`, in path order, read from the
/// `ref_blob` index (which ends in the path) without sorting.
pub(super) const FIRST_PATHS: &str =
    "SELECT path FROM ref_files WHERE blob_id = ?1 AND ref_id = ?2 ORDER BY path LIMIT ?3";

/// Up to `limit` paths of list `ref_id` that hold a definition with id `id`, in path order, each
/// with the definition's key: from each of the first `limit` stored files that hold the id.
/// `next` and `first` are [`NEXT_HOLDER`] and [`FIRST_PATHS`]. The keys are not checked.
fn holders(
    next: &mut Statement<'_>,
    first: &mut Statement<'_>,
    ref_id: i64,
    id: &str,
    limit: usize,
) -> Result<Vec<(String, i64)>, IndexError> {
    let mut rows: Vec<(String, i64)> = Vec::new();
    let mut from = 0i64;
    for _ in 0..limit {
        let Some(k) = next
            .query_row(params![id, from, ref_id], |r| r.get::<_, i64>(0))
            .optional()
            .map_err(super::typed)?
        else {
            break;
        };
        let blob_id = k >> POSITION_BITS;
        let paths = first
            .query_map(params![blob_id, ref_id, sql_limit(limit)], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()
            .map_err(super::typed)?;
        rows.extend(paths.into_iter().map(|p| (p, k)));
        match (blob_id + 1).checked_mul(1 << POSITION_BITS) {
            Some(after) if after > from => from = after,
            _ => break,
        }
    }
    rows.sort_unstable();
    rows.truncate(limit);
    Ok(rows)
}

/// Passes up to `limit` paths that hold each of `ids` in list `list` to `each`, with the id's
/// position in `ids`, until `each` returns `false`: the paths [`paths_by_id`] gives, but without
/// loading a stored file, so the caller has to check that the file there has the id.
pub(crate) fn unchecked_paths(
    conn: &Connection,
    list: &str,
    ids: &[&str],
    limit: usize,
    each: &mut dyn FnMut(usize, String) -> bool,
) -> Result<(), IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(());
    };
    let mut next = conn.prepare_cached(NEXT_HOLDER)?;
    let mut first = conn.prepare_cached(FIRST_PATHS)?;
    for (i, id) in ids.iter().enumerate() {
        for (path, _) in holders(&mut next, &mut first, ref_id, id, limit)? {
            if !each(i, path) {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// For each of `ids`, up to `limit` paths of list `list` that hold a definition with that id, in
/// path order; an id the list does not hold maps to no paths. The paths come from the first
/// `limit` stored files that hold the id, in store order, so for an id in more files than that
/// they are not always the first in the whole list. A stored file is loaded (and checked) only
/// for the paths returned, and at most once per call: the keys of all ids are checked together,
/// in key order.
pub(crate) fn paths_by_id(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    ids: &[&str],
    limit: usize,
) -> Result<HashMap<String, Vec<String>>, IndexError> {
    let mut out: HashMap<String, Vec<String>> = HashMap::with_capacity(ids.len());
    let Some(ref_id) = lists::find(conn, list)? else {
        for &id in ids {
            out.entry(id.to_owned()).or_default();
        }
        return Ok(out);
    };
    let mut next = conn.prepare_cached(NEXT_HOLDER)?;
    let mut first = conn.prepare_cached(FIRST_PATHS)?;
    // (key, id) for every path returned, checked once all ids are looked up.
    let mut to_check: Vec<(i64, &str)> = Vec::new();
    for &id in ids {
        if out.contains_key(id) {
            continue;
        }
        let rows = holders(&mut next, &mut first, ref_id, id, limit)?;
        to_check.extend(rows.iter().map(|&(_, k)| (k, id)));
        out.insert(id.to_owned(), rows.into_iter().map(|(p, _)| p).collect());
    }
    // In key order, so each stored file is loaded once however the ids share files: a key's
    // stored file is its high bits, so its keys are next to each other.
    to_check.sort_unstable();
    to_check.dedup();
    let mut blobs = Blobs::new(conn, checked);
    for (k, id) in to_check {
        check_key(&mut blobs, &[k], id, |d| &d.id)?;
    }
    Ok(out)
}

pub(crate) fn symbol_by_label(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    label: &str,
    limit: usize,
) -> Result<Vec<Found>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(Vec::new());
    };
    let keys = keys_where(conn, "label", ref_id, label, sql_limit(limit))?;
    let mut blobs = Blobs::new(conn, checked);
    check_key(&mut blobs, &keys, label, |d| &d.label)?;
    found(conn, &mut blobs, ref_id, &keys)
}

pub(crate) fn children(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    id: &str,
    limit: usize,
) -> Result<Vec<Found>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(Vec::new());
    };
    let parents = keys_where(conn, "id", ref_id, id, sql_limit(limit))?;
    let mut blobs = Blobs::new(conn, checked);
    check_key(&mut blobs, &parents, id, |d| &d.id)?;
    let mut keys = Vec::new();
    for k in parents {
        if keys.len() >= limit {
            break;
        }
        let blob_id = k >> POSITION_BITS;
        let parent_id = blobs.definition(k)?.id;
        // A parent is stored as its position; the loaded definitions carry its id again.
        let FileExtraction { definitions, .. } = match &blobs.get(blob_id)?.outcome {
            StoredOutcome::Extracted(x) => x,
            StoredOutcome::Failed(_) => continue,
        };
        for (i, d) in definitions.iter().enumerate() {
            if keys.len() >= limit {
                break;
            }
            if d.parent.as_deref() == Some(parent_id.as_str()) {
                keys.push((blob_id << POSITION_BITS) | i as i64);
            }
        }
    }
    found(conn, &mut blobs, ref_id, &keys)
}

/// The stored file list `list` holds at `path`, if it holds one there.
pub(crate) fn blob_at(
    conn: &Connection,
    list: &str,
    path: &str,
) -> Result<Option<i64>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(None);
    };
    conn.prepare_cached("SELECT blob_id FROM ref_files WHERE ref_id = ?1 AND path = ?2")?
        .query_row(params![ref_id, path], |r| r.get(0))
        .optional()
        .map_err(super::typed)
}

/// One definition row of a stored file, read without the file's checksum.
struct NarrowRow {
    kind: DefinitionKind,
    parent: Option<u32>,
    /// Read for top-level definitions only.
    id: Option<String>,
    label: Option<String>,
}

/// The definition rows of stored file `blob_id`, read from the `defs` table alone (`k`,
/// `kind`, `parent_ord`, and the id and label of top-level definitions), with the structural
/// checks [`store::load`] makes: keys consecutive from the file's first, each parent an earlier
/// definition, each kind known. The counts must be the file's summary counts, `types` and
/// `callables`, which the caller read under the summary checksum. Anything else is
/// [`IndexError::Damaged`]. The rows are not covered by the main checksum unless the file is
/// loaded whole.
fn narrow_rows(
    conn: &Connection,
    blob_id: i64,
    types: u32,
    callables: u32,
) -> Result<Vec<NarrowRow>, IndexError> {
    let damaged = |what: &str| IndexError::Damaged {
        message: format!("stored file {blob_id}: {what}"),
    };
    let low = blob_id << POSITION_BITS;
    let mut stmt = conn.prepare_cached(
        "SELECT k, kind, parent_ord,
                CASE WHEN parent_ord IS NULL THEN id END,
                CASE WHEN parent_ord IS NULL THEN label END
         FROM defs WHERE k >= ?1 AND k < ?2 ORDER BY k",
    )?;
    let expected = u64::from(types) + u64::from(callables);
    let mut out: Vec<NarrowRow> = Vec::new();
    let (mut seen_types, mut seen_callables) = (0u32, 0u32);
    let mut rows = stmt.query(params![low, low + (1 << POSITION_BITS)])?;
    while let Some(r) = rows.next()? {
        let ord = out.len();
        if ord as u64 >= expected {
            return Err(damaged("more definition rows than its summary counts"));
        }
        let k: i64 = r.get(0).map_err(super::typed)?;
        if k != low + ord as i64 {
            return Err(damaged("definition keys are not consecutive"));
        }
        let kind = match r.get::<_, i64>(1).map_err(super::typed)? {
            0 => {
                seen_types += 1;
                DefinitionKind::Type
            }
            1 => {
                seen_callables += 1;
                DefinitionKind::Callable
            }
            _ => return Err(damaged("unknown definition kind")),
        };
        let parent = match r.get::<_, Option<i64>>(2).map_err(super::typed)? {
            None => None,
            Some(p) if (0..ord as i64).contains(&p) => Some(p as u32),
            Some(_) => return Err(damaged("a parent is not an earlier definition")),
        };
        let (id, label) = if parent.is_none() {
            (
                Some(r.get::<_, String>(3).map_err(super::typed)?),
                Some(r.get::<_, String>(4).map_err(super::typed)?),
            )
        } else {
            (None, None)
        };
        out.push(NarrowRow {
            kind,
            parent,
            id,
            label,
        });
    }
    if (seen_types, seen_callables) != (types, callables) {
        return Err(damaged(
            "its definition rows do not match its summary counts",
        ));
    }
    Ok(out)
}

/// Types and callables in each definition's subtree, itself included, from each row's parent
/// (which always comes before it).
fn subtree_counts(kinds_and_parents: &[(DefinitionKind, Option<u32>)]) -> Vec<(u32, u32)> {
    let mut counts: Vec<(u32, u32)> = kinds_and_parents
        .iter()
        .map(|(kind, _)| match kind {
            DefinitionKind::Type => (1, 0),
            DefinitionKind::Callable => (0, 1),
        })
        .collect();
    for i in (0..counts.len()).rev() {
        if let Some(p) = kinds_and_parents[i].1 {
            let (t, c) = counts[i];
            counts[p as usize].0 += t;
            counts[p as usize].1 += c;
        }
    }
    counts
}

/// A top-level definition of a stored file (one with no parent), read without the file's
/// checksum: what a group screen orders its boxes by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TopDefinition {
    /// Its position in the file.
    pub(crate) ord: u32,
    pub(crate) kind: DefinitionKind,
    pub(crate) id: String,
    pub(crate) label: String,
    /// Types in it and under it.
    pub(crate) types: u32,
    /// Callables in it and under it.
    pub(crate) callables: u32,
}

/// The top-level definitions of stored file `blob_id`, in file order, with what is under each,
/// from one range read of its rows (see [`narrow_rows`] for what is checked). `types` and
/// `callables` are the file's summary counts. Meant for ordering only: the files whose
/// definitions are shown are read with [`file_tree`], which is checked.
pub(crate) fn top_definitions(
    conn: &Connection,
    blob_id: i64,
    types: u32,
    callables: u32,
) -> Result<Vec<TopDefinition>, IndexError> {
    #[cfg(test)]
    counters::NARROW_READS.with(|n| n.set(n.get() + 1));
    let rows = narrow_rows(conn, blob_id, types, callables)?;
    let shape: Vec<_> = rows.iter().map(|r| (r.kind, r.parent)).collect();
    let counts = subtree_counts(&shape);
    Ok(rows
        .into_iter()
        .enumerate()
        .filter(|(_, r)| r.parent.is_none())
        .map(|(ord, r)| TopDefinition {
            ord: ord as u32,
            kind: r.kind,
            id: r.id.unwrap_or_default(),
            label: r.label.unwrap_or_default(),
            types: counts[ord].0,
            callables: counts[ord].1,
        })
        .collect())
}

/// A stored file's definitions, checked, with each one's parent as a position and what is
/// under it.
#[derive(Debug, Clone, Default)]
pub(crate) struct FileTree {
    pub(crate) definitions: Vec<Definition>,
    /// The position of each definition's parent.
    pub(crate) parents: Vec<Option<u32>>,
    /// Types and callables in each definition's subtree, itself included.
    pub(crate) counts: Vec<(u32, u32)>,
}

/// Which pack, at which version, and which extraction format a stored file came from. Hashes and
/// ids of two files compare only when both have the same one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) pack: String,
    pub(crate) pack_version: u32,
    pub(crate) format_version: u32,
}

/// A stored file whole: its definitions, and what says how far they can be trusted.
#[derive(Debug, Clone)]
pub(crate) struct StoredTree {
    pub(crate) tree: FileTree,
    pub(crate) stamp: Stamp,
    pub(crate) namespace: Option<String>,
    /// What the pack or core could not handle; any flags the file.
    pub(crate) problems: Vec<Problem>,
    /// The pack's error, when it could not extract anything.
    pub(crate) failed: Option<PackError>,
    /// Roughly the bytes read for it (see [`Loaded::bytes`]).
    pub(crate) bytes: usize,
}

/// The definitions of stored file `blob_id` (see [`stored_tree`]).
pub(crate) fn file_tree(
    conn: &Connection,
    checked: &mut Checked,
    blob_id: i64,
) -> Result<FileTree, IndexError> {
    Ok(stored_tree(conn, checked, blob_id)?.tree)
}

/// Stored file `blob_id`, loaded whole and checked as [`store::load`] checks it, with each
/// definition's parent position read from its rows in the same transaction (the loaded
/// definitions name their parent by id, which may repeat in a file). The rows are those the
/// load read, so the two agree unless SQLite answers the same range two ways; that is checked
/// all the same, and a disagreement is [`IndexError::Damaged`]. A file whose pack failed has no
/// definitions.
pub(crate) fn stored_tree(
    conn: &Connection,
    checked: &mut Checked,
    blob_id: i64,
) -> Result<StoredTree, IndexError> {
    #[cfg(test)]
    counters::TREE_LOADS.with(|n| n.set(n.get() + 1));
    let loaded = store::load(conn, blob_id, checked)?.ok_or_else(|| IndexError::Damaged {
        message: format!("a list points at stored file {blob_id}, which is missing"),
    })?;
    let stamp = Stamp {
        pack: loaded.pack,
        pack_version: loaded.pack_version,
        format_version: loaded.format_version,
    };
    let (definitions, namespace, problems) = match loaded.outcome {
        StoredOutcome::Extracted(x) => (x.definitions, x.namespace, x.problems),
        StoredOutcome::Failed(error) => {
            return Ok(StoredTree {
                tree: FileTree::default(),
                stamp,
                namespace: None,
                problems: Vec::new(),
                failed: Some(error),
                bytes: loaded.bytes,
            });
        }
    };
    let types = definitions
        .iter()
        .filter(|d| d.kind == DefinitionKind::Type)
        .count() as u32;
    let callables = definitions.len() as u32 - types;
    let rows = narrow_rows(conn, blob_id, types, callables)?;
    let mut parents = Vec::with_capacity(rows.len());
    for (i, (row, d)) in rows.iter().zip(&definitions).enumerate() {
        let parent_id = row.parent.map(|p| definitions[p as usize].id.as_str());
        if row.kind != d.kind || parent_id != d.parent.as_deref() {
            return Err(IndexError::Damaged {
                message: format!(
                    "stored file {blob_id}: definition {i}'s row does not match the checked file"
                ),
            });
        }
        parents.push(row.parent);
    }
    let shape: Vec<_> = definitions
        .iter()
        .zip(&parents)
        .map(|(d, p)| (d.kind, *p))
        .collect();
    let counts = subtree_counts(&shape);
    Ok(StoredTree {
        tree: FileTree {
            definitions,
            parents,
            counts,
        },
        stamp,
        namespace,
        problems,
        failed: None,
        bytes: loaded.bytes,
    })
}

pub(crate) fn search(
    conn: &Connection,
    checked: &mut Checked,
    list: &str,
    text: &str,
) -> Result<Vec<SearchHit>, IndexError> {
    let Some(ref_id) = lists::find(conn, list)? else {
        return Ok(Vec::new());
    };
    let mut end = text.len().min(SEARCH_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut words = Vec::new();
    tokens::words(&text[..end], &mut words);
    words.truncate(SEARCH_WORDS);
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT rowid FROM fts WHERE fts MATCH ?1
         AND EXISTS (SELECT 1 FROM ref_files f WHERE f.ref_id = ?2 AND f.blob_id = (fts.rowid >> 24))
         ORDER BY rowid LIMIT ?3",
    )?;
    let keys: Vec<i64> = stmt
        .query_map(
            params![tokens::match_expression(&words), ref_id, SEARCH_LIMIT],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    let mut blobs = Blobs::new(conn, checked);
    let mut hits = Vec::with_capacity(keys.len());
    for k in keys {
        let d = blobs.definition(k)?;
        // The text-search table is not checked by the checksum: a hit counts only when the
        // checked definition really has the words.
        if !tokens::matches(&words, &tokens::definition_words(&d.id, &d.label)) {
            continue;
        }
        let Some(path) = paths_of(conn, ref_id, k >> POSITION_BITS)?
            .into_iter()
            .next()
        else {
            continue;
        };
        hits.push(SearchHit {
            path,
            id: d.id,
            label: d.label,
            kind: d.kind,
        });
    }
    hits.sort_by(|a, b| (a.id.as_str(), a.path.as_str()).cmp(&(b.id.as_str(), b.path.as_str())));
    Ok(hits)
}

/// Read counters for the query layer's tests.
#[cfg(test)]
pub(crate) mod counters {
    thread_local! {
        /// Narrow reads of one stored file's rows for ordering ([`super::top_definitions`]) on
        /// this thread.
        pub(crate) static NARROW_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Stored files loaded by [`super::Blobs::get`] on this thread.
        pub(crate) static LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Stored files loaded whole by [`super::stored_tree`] on this thread.
        pub(crate) static TREE_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Ids looked up by [`held_ids`](crate::index::changes::held_ids) on this thread.
        pub(crate) static ID_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}

#[cfg(test)]
mod tests {
    use super::counters::LOADS;
    use super::*;
    use crate::index::call_names::CallNames;

    /// The plan's steps for `sql`, one `detail` line each.
    fn plan(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let n = stmt.parameter_count();
        let args: Vec<i64> = vec![1; n];
        stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The lookups behind a flow end or search hit start from the id and stop early: no step
    /// walks a whole table or index, and none sorts.
    #[test]
    fn paths_by_id_is_driven_from_the_id() {
        let dir = std::env::temp_dir().join(format!("arch-core-index-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();

        let next = plan(&conn, NEXT_HOLDER);
        assert!(
            next[0].starts_with("SEARCH d USING COVERING INDEX defs_id (id=? AND rowid>?)"),
            "{next:#?}"
        );
        assert!(
            next[1..].iter().any(|s| s.starts_with("SEARCH f")
                && s.ends_with("USING COVERING INDEX ref_blob (blob_id=? AND ref_id=?)")),
            "{next:#?}"
        );
        let first = plan(&conn, FIRST_PATHS);
        assert_eq!(
            first,
            ["SEARCH ref_files USING COVERING INDEX ref_blob (blob_id=? AND ref_id=?)"]
        );
        for step in next.iter().chain(&first) {
            assert!(!step.starts_with("SCAN"), "{step}");
            assert!(!step.contains("TEMP B-TREE"), "{step}");
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A stored file of a type with a nested type and two callables, listed as `a.toy`.
    fn narrow_fixture(name: &str) -> (std::path::PathBuf, Connection, i64) {
        use crate::extract::{FORMAT_VERSION, Visibility};
        use crate::index::store::BlobKey;
        let dir =
            std::env::temp_dir().join(format!("arch-core-narrow-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        let def = |id: &str, kind, parent: Option<&str>| {
            let d = Definition::new(id, kind, "k", id, 0..1, "", Visibility::Public);
            match parent {
                Some(p) => d.with_parent(p),
                None => d,
            }
        };
        let mut x = FileExtraction::new();
        x.definitions.push(def("t:A", DefinitionKind::Type, None));
        x.definitions
            .push(def("t:A$In", DefinitionKind::Type, Some("t:A")));
        x.definitions
            .push(def("t:A$In#m", DefinitionKind::Callable, Some("t:A$In")));
        x.definitions
            .push(def("t:f", DefinitionKind::Callable, None));
        let key = BlobKey {
            hash: &[7; 20],
            pack: "toy",
            pack_version: 1,
            format_version: FORMAT_VERSION,
        };
        let blob_id = store::insert(&conn, key, Ok(&x), &CallNames::default()).unwrap();
        (dir, conn, blob_id)
    }

    /// The narrow read sizes each top-level definition from its rows, and checks them against
    /// the summary counts and their own structure, with no checksum to lean on.
    #[test]
    fn top_definitions_size_and_check_the_rows() {
        let (dir, conn, blob) = narrow_fixture("ok");
        let tops = top_definitions(&conn, blob, 2, 2).unwrap();
        let got: Vec<(&str, u32, u32)> = tops
            .iter()
            .map(|t| (t.id.as_str(), t.types, t.callables))
            .collect();
        assert_eq!(got, [("t:A", 2, 1), ("t:f", 0, 1)]);
        assert_eq!((tops[1].ord, tops[1].kind), (3, DefinitionKind::Callable));
        // Counts that are not the summary's.
        assert!(matches!(
            top_definitions(&conn, blob, 1, 3),
            Err(IndexError::Damaged { .. })
        ));
        // A kind changed in the rows alone.
        conn.execute("UPDATE defs SET kind = 0 WHERE id = 't:f'", [])
            .unwrap();
        let got = top_definitions(&conn, blob, 2, 2);
        assert!(
            matches!(&got, Err(IndexError::Damaged { message }) if message.contains("summary counts")),
            "{got:?}"
        );
        conn.execute("UPDATE defs SET kind = 1 WHERE id = 't:f'", [])
            .unwrap();
        // A parent at or after its child.
        for bad in [2, 5] {
            conn.execute(
                "UPDATE defs SET parent_ord = ?1 WHERE id = 't:A$In#m'",
                [bad],
            )
            .unwrap();
            let got = top_definitions(&conn, blob, 2, 2);
            assert!(
                matches!(&got, Err(IndexError::Damaged { message }) if message.contains("earlier definition")),
                "{bad}: {got:?}"
            );
        }
        conn.execute("UPDATE defs SET parent_ord = 1 WHERE id = 't:A$In#m'", [])
            .unwrap();
        // A gap in the keys.
        conn.execute("UPDATE defs SET k = k + 1 WHERE id = 't:f'", [])
            .unwrap();
        let got = top_definitions(&conn, blob, 2, 2);
        assert!(
            matches!(&got, Err(IndexError::Damaged { message }) if message.contains("consecutive")),
            "{got:?}"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The checked file's parents come from its rows, and a row whose parent disagrees with
    /// the loaded definitions is damage.
    #[test]
    fn file_tree_counts_what_is_under_each_definition() {
        let (dir, conn, blob) = narrow_fixture("tree");
        let mut checked = Checked::default();
        let t = file_tree(&conn, &mut checked, blob).unwrap();
        assert_eq!(t.parents, [None, Some(0), Some(1), None]);
        assert_eq!(t.counts, [(2, 1), (1, 1), (0, 1), (0, 1)]);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A query that touches many stored files keeps only a few of them decoded at a time.
    #[test]
    fn a_query_keeps_at_most_64_stored_files_decoded() {
        use crate::extract::{FORMAT_VERSION, FileExtraction};
        use crate::index::store::BlobKey;

        let dir =
            std::env::temp_dir().join(format!("arch-core-index-loaded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        let x = FileExtraction::new();
        let ids: Vec<i64> = (0..100u8)
            .map(|i| {
                let hash = [i; 20];
                let key = BlobKey {
                    hash: &hash,
                    pack: "toy",
                    pack_version: 1,
                    format_version: FORMAT_VERSION,
                };
                store::insert(&conn, key, Ok(&x), &CallNames::default()).unwrap()
            })
            .collect();
        let mut checked = Checked::default();
        let mut blobs = Blobs::new(&conn, &mut checked);
        for &id in &ids {
            blobs.get(id).unwrap();
            assert!(blobs.loaded.len() <= LOADED_CAP);
        }
        assert_eq!(LOADED_CAP, 64);
        // The last one asked for is kept.
        assert!(blobs.loaded.contains_key(ids.last().unwrap()));
        drop(blobs);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Ids whose stored files take turns through more than the decoded-file cap still load each
    /// stored file once per call.
    #[test]
    fn paths_by_id_loads_each_stored_file_once() {
        use crate::extract::{
            Definition, DefinitionKind, FORMAT_VERSION, FileExtraction, Visibility,
        };
        use crate::index::store::BlobKey;

        const FILES: usize = 80;
        const IDS: usize = 50;
        const PER_ID: usize = 16;
        let dir = std::env::temp_dir().join(format!("arch-core-index-once-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        // Id i is held by files 16i .. 16i+15 (mod 80): ids in a row never share a file, so
        // five ids in a row touch all 80, more than the cache keeps.
        let holds =
            |file: usize, id: usize| (file + FILES - (PER_ID * id) % FILES) % FILES < PER_ID;
        conn.execute(
            "INSERT INTO refs(ref_id, name, indexed_at, version) VALUES(1, 'refs/heads/main', 0, 1)",
            [],
        )
        .unwrap();
        for file in 0..FILES {
            let mut x = FileExtraction::new();
            for id in (0..IDS).filter(|&id| holds(file, id)) {
                x.definitions.push(Definition::new(
                    format!("t:{id}"),
                    DefinitionKind::Type,
                    "type",
                    format!("T{id}"),
                    0..1,
                    "class",
                    Visibility::Public,
                ));
            }
            let hash = [file as u8; 20];
            let key = BlobKey {
                hash: &hash,
                pack: "toy",
                pack_version: 1,
                format_version: FORMAT_VERSION,
            };
            let blob_id = store::insert(&conn, key, Ok(&x), &CallNames::default()).unwrap();
            conn.execute(
                "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(1, ?1, ?2)",
                params![format!("f{file:02}.toy"), blob_id],
            )
            .unwrap();
        }
        let names: Vec<String> = (0..IDS).map(|id| format!("t:{id}")).collect();
        let ids: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut checked = Checked::default();
        LOADS.with(|n| n.set(0));
        let out = paths_by_id(&conn, &mut checked, "refs/heads/main", &ids, PER_ID).unwrap();
        let loads = LOADS.with(std::cell::Cell::get);
        assert!(loads <= FILES, "{loads} loads for {FILES} stored files");
        for id in 0..IDS {
            let want: Vec<String> = (0..FILES)
                .filter(|&f| holds(f, id))
                .map(|f| format!("f{f:02}.toy"))
                .collect();
            assert_eq!(out[&names[id]], want, "t:{id}");
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
