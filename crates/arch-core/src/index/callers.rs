//! The callers of a definition: the files of a list that call something with its label, found in
//! the `call_names` table and searched a page at a time with the join of [`super::calls`].

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use rusqlite::{CachedStatement, Connection, params};

use crate::extract::{CallSite, DefinitionKind, FileExtraction, PackRegistry};

use super::call_names::{ANY, PerText, hash};
use super::calls::{JoinLimits, Joined, ListSymbols, call_text, pack_of};
use super::query::{FIRST_PATHS, keys_where};
use super::schema::POSITION_BITS;
use super::store::{self, Checked};
use super::{
    Caller, Callers, CallersAfter, CallingFile, FilesCalling, IndexError, StoredOutcome, lists,
};

/// The limits on one page of callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageLimits {
    /// Files of the list searched.
    pub(crate) files: usize,
    /// Rows read for the names looked up, those of files in other lists included. The files
    /// left after the page are counted over at most as many more.
    pub(crate) rows: usize,
    /// Callers returned. The page ends after the file that reaches it.
    pub(crate) callers: usize,
    /// Memory the callers returned hold, by the index's estimate. The page ends after the file
    /// that reaches it.
    pub(crate) bytes: u64,
}

impl Default for PageLimits {
    fn default() -> Self {
        PageLimits {
            files: 1_000,
            rows: 20_000,
            callers: 10_000,
            bytes: 16 << 20,
        }
    }
}

/// Rows read at a time for one name.
const CHUNK: usize = 512;

/// The rows of one name, in stored-file order.
struct Head {
    h: i64,
    /// Rows read and not yet used, last first.
    read: Vec<i64>,
    /// The last row read.
    after: i64,
    ended: bool,
}

/// The stored files with a row for any of some names, in id order, each once. They are read as
/// they are stored: whether the list holds a file is asked for each, so a row of another list
/// is counted too.
struct Rows<'c> {
    next: CachedStatement<'c>,
    holds: CachedStatement<'c>,
    ref_id: i64,
    heads: Vec<Head>,
    /// Rows used so far.
    used: usize,
    /// The names that the last file returned has a row for.
    names: Vec<i64>,
}

impl<'c> Rows<'c> {
    /// The rows after stored file `after` for each hash of `names`, and for the files that
    /// stand under every name.
    fn new(
        conn: &'c Connection,
        ref_id: i64,
        names: &[i64],
        after: i64,
    ) -> Result<Self, IndexError> {
        let mut names = names.to_vec();
        names.push(ANY);
        names.sort_unstable();
        names.dedup();
        let head = |h| Head {
            h,
            read: Vec::new(),
            after,
            ended: false,
        };
        Ok(Rows {
            next: conn.prepare_cached(
                "SELECT blob_id FROM call_names WHERE h = ?1 AND blob_id > ?2
                 ORDER BY blob_id LIMIT ?3",
            )?,
            holds: conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM ref_files WHERE blob_id = ?1 AND ref_id = ?2)",
            )?,
            ref_id,
            heads: names.into_iter().map(head).collect(),
            used: 0,
            names: Vec::new(),
        })
    }

    /// The next stored file, or `None` after the last.
    fn next(&mut self) -> Result<Option<i64>, IndexError> {
        let mut first: Option<i64> = None;
        for head in &mut self.heads {
            if head.read.is_empty() && !head.ended {
                head.read = self
                    .next
                    .query_map(params![head.h, head.after, CHUNK as i64], |r| r.get(0))?
                    .collect::<Result<_, _>>()
                    .map_err(super::typed)?;
                // A damaged table can give them out of order, and pages would repeat files without an
                // end. One out of place just where a read starts is skipped, like a missing row.
                let ids = std::iter::once(&head.after).chain(&head.read);
                if !ids.is_sorted_by(|a, b| a < b) {
                    return Err(IndexError::Damaged {
                        message: format!(
                            "the rows of called name {:016x} are not in order",
                            head.h
                        ),
                    });
                }
                head.ended = head.read.len() < CHUNK;
                head.after = head.read.last().copied().unwrap_or(head.after);
                head.read.reverse();
            }
            if let Some(&blob_id) = head.read.last() {
                first = Some(first.map_or(blob_id, |f| f.min(blob_id)));
            }
        }
        let Some(blob_id) = first else {
            return Ok(None);
        };
        self.names.clear();
        for head in &mut self.heads {
            if head.read.last() == Some(&blob_id) {
                head.read.pop();
                self.names.push(head.h);
                self.used += 1;
            }
        }
        Ok(Some(blob_id))
    }

    /// Whether the list holds stored file `blob_id`.
    fn holds(&mut self, blob_id: i64) -> Result<bool, IndexError> {
        Ok(self
            .holds
            .query_row(params![blob_id, self.ref_id], |r| r.get(0))?)
    }
}

/// How many files of the list have a row for `names` after stored file `after`, and whether
/// there can be more: it stops after `limit` rows.
fn count_after(
    conn: &Connection,
    ref_id: i64,
    names: &[i64],
    after: i64,
    limit: usize,
) -> Result<(usize, bool), IndexError> {
    let mut rows = Rows::new(conn, ref_id, names, after)?;
    let mut files = 0;
    while rows.used < limit {
        let Some(blob_id) = rows.next()? else {
            return Ok((files, false));
        };
        files += usize::from(rows.holds(blob_id)?);
    }
    Ok((files, rows.next()?.is_some()))
}

/// Where a page starts, and what is known of the rest.
struct Start {
    row: i64,
    left: Option<usize>,
}

/// What a page is of: `list` at one version in one generation, and what is looked for in it.
#[derive(Clone, Copy)]
struct Asked {
    ref_id: i64,
    generation: u64,
    version: i64,
    what: u64,
}

impl Asked {
    fn new(
        conn: &Connection,
        generation: u64,
        list: &str,
        kind: &str,
        wanted: &str,
    ) -> Result<Option<Self>, IndexError> {
        let (Some(ref_id), Some(state)) = (lists::find(conn, list)?, lists::state(conn, list)?)
        else {
            return Ok(None);
        };
        // The length keeps a list name with a space in it apart from what follows.
        let commit = state.commit.as_deref().unwrap_or_default();
        let what = format!("{kind} {commit} {} {list} {wanted}", list.len());
        Ok(Some(Asked {
            ref_id,
            generation,
            version: state.version,
            what: xxhash_rust::xxh3::xxh3_64(what.as_bytes()),
        }))
    }

    /// Where to go on, or `None` when `after` is from another question or an older list.
    fn start(self, after: Option<&CallersAfter>) -> Option<Start> {
        let Some(after) = after else {
            return Some(Start {
                row: -1,
                left: None,
            });
        };
        let same = after.generation == self.generation
            && after.version == self.version
            && after.what == self.what;
        same.then_some(Start {
            row: after.row,
            left: after.left,
        })
    }

    /// What is left after `row`, once the page that started at `start` has searched `searched`
    /// files: how many files, whether there can be more, and where the next page starts.
    fn rest(
        self,
        conn: &Connection,
        names: &[i64],
        start: &Start,
        searched: usize,
        row: i64,
        limit: usize,
    ) -> Result<(usize, bool, Option<CallersAfter>), IndexError> {
        // The list has not changed since the last page counted, so there is no need to again.
        let (left, more) = match start.left {
            Some(left) => (left.saturating_sub(searched), false),
            None => count_after(conn, self.ref_id, names, row, limit)?,
        };
        let next = (left > 0 || more).then_some(CallersAfter {
            generation: self.generation,
            version: self.version,
            what: self.what,
            row,
            left: (!more).then_some(left),
        });
        Ok((left, more, next))
    }
}

/// The first path of list `ref_id` that holds stored file `blob_id`, and whether more do.
fn path_of(
    conn: &Connection,
    ref_id: i64,
    blob_id: i64,
) -> Result<Option<(String, bool)>, IndexError> {
    let paths: Vec<String> = conn
        .prepare_cached(FIRST_PATHS)?
        .query_map(params![blob_id, ref_id, 2], |r| r.get(0))?
        .collect::<Result<_, _>>()
        .map_err(super::typed)?;
    let more = paths.len() > 1;
    Ok(paths.into_iter().next().map(|path| (path, more)))
}

pub(crate) fn files_calling(
    conn: &Connection,
    pages: PageLimits,
    generation: u64,
    list: &str,
    label: &str,
    after: Option<&CallersAfter>,
) -> Result<Option<FilesCalling>, IndexError> {
    let Some(asked) = Asked::new(conn, generation, list, "label", label)? else {
        return Ok(None);
    };
    let ref_id = asked.ref_id;
    let mut out = FilesCalling::default();
    let Some(start) = asked.start(after) else {
        out.list_changed = true;
        return Ok(Some(out));
    };
    let names = [hash(label)];
    let mut rows = Rows::new(conn, ref_id, &names, start.row)?;
    let mut last = start.row;
    let mut ended = false;
    while out.files.len() < pages.files && rows.used < pages.rows {
        let Some(blob_id) = rows.next()? else {
            ended = true;
            break;
        };
        last = blob_id;
        if let Some((path, more_paths)) = path_of(conn, ref_id, blob_id)? {
            out.files.push(CallingFile { path, more_paths });
        }
    }
    if !ended {
        let searched = out.files.len();
        (out.files_left, out.files_left_or_more, out.next) =
            asked.rest(conn, &names, &start, searched, last, pages.rows)?;
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Some(out))
}

/// What the definitions with one id are.
enum Declared {
    /// The list has none.
    Nowhere,
    /// Their labels, each once. Empty when none of them is a callable.
    Labels(Vec<String>),
    /// More than one search takes.
    TooMany,
}

/// The labels of the callables with id `id` in list `ref_id`. The files that declare it are
/// held one at a time; past the first, reading more than `held_bytes` of them is too many.
fn declared(
    conn: &Connection,
    checked: &mut Checked,
    ref_id: i64,
    id: &str,
    limits: JoinLimits,
) -> Result<Declared, IndexError> {
    let wanted = i64::try_from(limits.per_lookup)
        .unwrap_or(i64::MAX)
        .saturating_add(1);
    let keys = keys_where(conn, "id", ref_id, id, wanted)?;
    if keys.is_empty() {
        return Ok(Declared::Nowhere);
    }
    if keys.len() > limits.per_lookup {
        return Ok(Declared::TooMany);
    }
    let mut labels: Vec<String> = Vec::new();
    let mut read = 0u64;
    let mut at = 0;
    while let Some(blob_id) = keys.get(at).map(|k| k >> POSITION_BITS) {
        if read > limits.held_bytes {
            return Ok(Declared::TooMany);
        }
        let loaded = store::load(conn, blob_id, checked)?.ok_or_else(|| IndexError::Damaged {
            message: format!("a list points at stored file {blob_id}, which is missing"),
        })?;
        read = read.saturating_add(loaded.bytes as u64);
        while let Some(k) = keys.get(at).filter(|&k| k >> POSITION_BITS == blob_id) {
            let position = (k & ((1 << POSITION_BITS) - 1)) as usize;
            let d = match &loaded.outcome {
                StoredOutcome::Extracted(x) => x.definitions.get(position),
                StoredOutcome::Failed(_) => None,
            };
            let d = d
                .filter(|d| d.id == id)
                .ok_or_else(|| IndexError::Damaged {
                    message: format!(
                        "the index found definition {k} under {id:?}, which it does not have"
                    ),
                })?;
            if d.kind == DefinitionKind::Callable && !labels.contains(&d.label) {
                labels.push(d.label.clone());
            }
            at += 1;
        }
    }
    Ok(Declared::Labels(labels))
}

/// Text read to find which of a file's calls to join, and to set up its linker.
fn setup_bytes(file: &FileExtraction) -> usize {
    let definitions = file.definitions.iter().map(|d| {
        // A `super(..)` call reads the first supertype's name.
        let above = d.supertypes.first().map_or(0, |t| t.name.len());
        d.id.len() + d.label.len() + d.parent.as_ref().map_or(0, String::len) + above + 64
    });
    let imports = file.imports.iter().map(|i| i.target.len() + 64);
    let calls = file.calls.iter().map(|c| call_text(c) + 64);
    definitions.chain(imports).chain(calls).sum()
}

/// What searching one file came to.
enum Searched {
    /// The callers found in the file, and whether every call was joined.
    File(Joined, bool),
    /// The limits the page's files share ran out before its end: search it again on a new page.
    PageFull,
}

/// What is looked for.
struct Wanted<'a> {
    id: Rc<str>,
    labels: HashSet<&'a str>,
}

/// Joins the calls of stored file `blob_id` that can reach what is `wanted`. The `first` file of
/// a page has the limits to itself, and is not counted, as in [`super::calls::call_edges`].
fn search(
    symbols: &mut ListSymbols<'_>,
    registry: &PackRegistry,
    wanted: &Wanted<'_>,
    blob_id: i64,
    names: &[i64],
    first: bool,
) -> Result<Searched, IndexError> {
    if first {
        symbols.joined(blob_id);
    } else if symbols.load(blob_id).is_err() {
        return symbols.error.take().map_or(Ok(Searched::PageFull), Err);
    }
    let loaded = symbols.blobs.shared(blob_id)?;
    if let Some(h) = names.iter().find(|&&h| !loaded.names.has(h)) {
        return Err(IndexError::Damaged {
            message: format!(
                "the index found stored file {blob_id} under called name {h:016x}, which it does not have"
            ),
        });
    }
    let nothing = Searched::File(Joined::default(), false);
    let StoredOutcome::Extracted(file) = &loaded.outcome else {
        return Ok(nothing);
    };
    let Some(pack) = pack_of(registry, &loaded.pack, loaded.pack_version) else {
        return Ok(nothing);
    };
    if symbols.work(setup_bytes(file)).is_err() {
        return Ok(if first { nothing } else { Searched::PageFull });
    }
    let labels = pack.call_labels(file);
    let calls: Vec<&CallSite> = if labels.len() == file.calls.len() {
        let mut looked_for = PerText::new();
        let mut calls = Vec::new();
        for (call, label) in file.calls.iter().zip(&labels) {
            if let Some(label) = label.as_deref()
                && looked_for.get(label, |l| wanted.labels.contains(l))
            {
                calls.push(call);
            }
        }
        calls
    } else {
        file.calls.iter().collect()
    };
    drop(labels);
    let Some(mut linker) = pack.call_linker(file) else {
        return Ok(nothing);
    };
    let mut found = Joined::default();
    let whole = found.join(
        file,
        blob_id,
        &calls,
        Some(&wanted.id),
        &mut *linker,
        symbols,
    )?;
    // A lookup that found too much, or a stop of the linker's own, is this file's alone.
    if !symbols.resume() && !first {
        return Ok(Searched::PageFull);
    }
    Ok(Searched::File(found, whole))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn callers(
    conn: &Connection,
    checked: &mut Checked,
    registry: &PackRegistry,
    limits: JoinLimits,
    pages: PageLimits,
    generation: u64,
    list: &str,
    id: &str,
    after: Option<&CallersAfter>,
) -> Result<Option<Callers>, IndexError> {
    let Some(asked) = Asked::new(conn, generation, list, "id", id)? else {
        return Ok(None);
    };
    let ref_id = asked.ref_id;
    let mut out = Callers::default();
    let Some(start) = asked.start(after) else {
        out.list_changed = true;
        return Ok(Some(out));
    };
    let labels = match declared(conn, checked, ref_id, id, limits)? {
        Declared::Nowhere => return Ok(None),
        Declared::TooMany => {
            out.too_many_declarations = true;
            return Ok(Some(out));
        }
        Declared::Labels(labels) if labels.is_empty() => {
            out.not_callable = true;
            return Ok(Some(out));
        }
        Declared::Labels(labels) => labels,
    };
    let names: Vec<i64> = labels.iter().map(|l| hash(l)).collect();
    let wanted = Wanted {
        id: Rc::from(id),
        labels: labels.iter().map(String::as_str).collect(),
    };
    let mut symbols = ListSymbols::new(conn, checked, ref_id, limits);
    let mut rows = Rows::new(conn, ref_id, &names, start.row)?;
    let mut last = start.row;
    let mut bytes = 0u64;
    let mut callers = 0;
    let mut ended = false;
    // The callers of each file that has any.
    let mut by_file: Vec<(Arc<str>, Vec<Caller>)> = Vec::new();
    while out.files_searched < pages.files
        && rows.used < pages.rows
        && callers < pages.callers
        && bytes < pages.bytes
        // The first file can use up what the page has for all of them.
        && symbols.resume()
    {
        let Some(blob_id) = rows.next()? else {
            ended = true;
            break;
        };
        if rows.holds(blob_id)? {
            let first = out.files_searched == 0;
            match search(&mut symbols, registry, &wanted, blob_id, &rows.names, first)? {
                Searched::PageFull => break,
                Searched::File(found, whole) => {
                    out.files_searched += 1;
                    out.files_cut += usize::from(!whole);
                    if !found.is_empty()
                        && let Some((path, more_paths)) = path_of(conn, ref_id, blob_id)?
                        && let StoredOutcome::Extracted(file) =
                            &symbols.blobs.shared(blob_id)?.outcome
                    {
                        // One path for all the callers in a file: it can be a long one.
                        let path: Arc<str> = path.into();
                        bytes = bytes.saturating_add(found.bytes() + path.len() as u64);
                        let mut found = found.into_callers(&path, more_paths, file);
                        found.sort_by(|a, b| a.from.cmp(&b.from));
                        callers += found.len();
                        by_file.push((path, found));
                    }
                }
            }
        }
        last = blob_id;
    }
    if !ended {
        let searched = out.files_searched;
        (out.files_left, out.files_left_or_more, out.next) =
            asked.rest(conn, &names, &start, searched, last, pages.rows)?;
    }
    // By file, so that a long path is not read again for each two callers in it.
    by_file.sort_by(|a, b| a.0.cmp(&b.0));
    out.callers = by_file.into_iter().flat_map(|(_, found)| found).collect();
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limits_are_the_decided_values() {
        assert_eq!(
            PageLimits::default(),
            PageLimits {
                files: 1_000,
                rows: 20_000,
                callers: 10_000,
                bytes: 16 << 20,
            }
        );
    }
}
