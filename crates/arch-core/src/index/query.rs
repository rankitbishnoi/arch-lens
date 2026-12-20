//! Queries: a stored file, symbols by id or label, children, and text search. Each runs inside
//! one read transaction its caller opens and ends.

use std::collections::HashMap;
use std::str::FromStr as _;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::extract::{Definition, FileExtraction};
use crate::git_reader::BlobId;

use super::schema::POSITION_BITS;
use super::store::{self, Checked, Loaded};
use super::{Found, IndexError, SearchHit, StoredFile, StoredOutcome, lists, tokens};

/// The most search hits returned (decision log O9g).
pub(crate) const SEARCH_LIMIT: i64 = 50;

/// The most search text read, in bytes, and the most words searched for; the rest is ignored.
pub(crate) const SEARCH_TEXT_BYTES: usize = 256;
pub(crate) const SEARCH_WORDS: usize = 16;

// The SQL in this module and in `lists` writes the key split as `>> 24` and `<< 24`.
const _: () = assert!(POSITION_BITS == 24);

/// Blobs loaded during one query, each loaded (and checked) once.
struct Blobs<'c> {
    conn: &'c Connection,
    checked: &'c mut Checked,
    loaded: HashMap<i64, Loaded>,
}

impl<'c> Blobs<'c> {
    fn new(conn: &'c Connection, checked: &'c mut Checked) -> Self {
        Self {
            conn,
            checked,
            loaded: HashMap::new(),
        }
    }

    fn get(&mut self, blob_id: i64) -> Result<&Loaded, IndexError> {
        if !self.loaded.contains_key(&blob_id) {
            let loaded = store::load(self.conn, blob_id, self.checked)?.ok_or_else(|| {
                IndexError::Damaged {
                    message: format!("a list points at stored file {blob_id}, which is missing"),
                }
            })?;
            self.loaded.insert(blob_id, loaded);
        }
        Ok(&self.loaded[&blob_id])
    }

    /// The definition at key `k`.
    fn definition(&mut self, k: i64) -> Result<Definition, IndexError> {
        let blob_id = k >> POSITION_BITS;
        let position = (k & ((1 << POSITION_BITS) - 1)) as usize;
        match &self.get(blob_id)?.outcome {
            StoredOutcome::Extracted(x) => x.definitions.get(position).cloned(),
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
fn keys_where(
    conn: &Connection,
    column: &str,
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
fn check_key(
    blobs: &mut Blobs<'_>,
    keys: &[i64],
    wanted: &str,
    of: impl Fn(&Definition) -> &str,
) -> Result<(), IndexError> {
    for &k in keys {
        let definition = blobs.definition(k)?;
        if of(&definition) != wanted {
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
    let loaded = Blobs::new(conn, checked).get(blob_id)?.clone();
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
