//! Call edges: one file's call sites joined to the definitions of its list, by the pack that
//! extracted the file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::extract::{
    CallLabel, CallLinker, CallSite, Definition, FileExtraction, LanguagePack, PackRegistry, Stop,
    Symbol, Symbols,
};

use super::call_names::CallNames;
use super::query::{Blobs, check_key, keys_where};
use super::schema::POSITION_BITS;
use super::store::Checked;
use super::{CallEdge, CallEdges, Caller, IndexError, StoredOutcome, lists};

/// The limits on one file's join ([`Index::call_edges`](super::Index::call_edges)), and on those
/// of one page of callers together ([`Index::callers`](super::Index::callers)).
///
/// Not bounded: SQLite's own work to find a key. Ids and labels of megabytes, which only a
/// crafted index file holds, are read whole at each step of the search, so each lookup can take
/// milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JoinLimits {
    /// Lookups sent to the index.
    pub(crate) lookups: usize,
    /// Lookups answered, those answered from what was already looked up included.
    pub(crate) answers: usize,
    /// Definitions one lookup by id, or by parent and label, may find; more stops the join.
    pub(crate) per_lookup: usize,
    /// Memory held for the lookups, by the index's estimate: the other stored files loaded,
    /// and the lookups' answers and keys. The joined file itself is held once and is not
    /// counted: the pack's own limits bound a file it extracted, and nothing one crafted in the
    /// index.
    pub(crate) held_bytes: u64,
    /// Memory held for the edges found, by the same estimate.
    pub(crate) edge_bytes: u64,
    /// Text the join works through, repeats included: the calls joined and the targets named,
    /// lookup keys, definitions handed to the linker, and what the linker spends itself.
    pub(crate) work_bytes: u64,
    /// Definition text read through, once per stored file, to index its members.
    pub(crate) scanned_bytes: u64,
}

impl Default for JoinLimits {
    fn default() -> Self {
        JoinLimits {
            lookups: 20_000,
            answers: 2_000_000,
            per_lookup: 64,
            held_bytes: 64 << 20,
            // Sized from the Java pack's 200,000 calls per file: an edge for each, with ids of
            // a few hundred bytes, fits.
            edge_bytes: 256 << 20,
            work_bytes: 1 << 30,
            scanned_bytes: 1 << 30,
        }
    }
}

/// An answer, with what it holds in memory.
#[derive(Clone)]
struct Answer {
    keys: Rc<[i64]>,
    symbols: Rc<[Symbol]>,
    bytes: u64,
}

/// A stored file's members, by (parent id, label): its definitions' positions. Built once per
/// file, the first time a lookup by parent and label reads it.
type Members = HashMap<(String, String), Vec<usize>>;

/// What one entry of [`Members`] holds besides its text: 72 bytes in a table that can be under
/// half full, and briefly held twice while it grows, and three small allocations.
const MEMBER_ENTRY_BYTES: u64 = 320;

/// What one more position in an entry holds, in a vector that doubles as it grows.
const MEMBER_POSITION_BYTES: u64 = 24;

/// What one edge holds besides its two ids, and its first line.
const EDGE_BYTES: u64 = 256;

/// What the first line under an edge's other label holds.
const FIRST_LINE_BYTES: u64 = 64;

/// What one more line under a label holds.
const LINE_BYTES: u64 = 16;

/// The list's definitions, looked up within one read transaction and within the limits.
pub(super) struct ListSymbols<'c> {
    conn: &'c Connection,
    pub(super) blobs: Blobs<'c>,
    ref_id: i64,
    limits: JoinLimits,
    lookups: usize,
    answers: usize,
    loaded: HashSet<i64>,
    members: HashMap<i64, Members>,
    held_bytes: u64,
    work_bytes: u64,
    scanned_bytes: u64,
    truncated: bool,
    stopped: bool,
    /// Whether the stop is for one lookup that found too much, which the next file need not
    /// make, rather than for a limit all lookups share.
    one_lookup: bool,
    pub(super) error: Option<IndexError>,
    by_id: HashMap<String, Answer>,
    children: HashMap<(String, String), Answer>,
    by_label: HashMap<(String, usize), Answer>,
}

impl<'c> ListSymbols<'c> {
    pub(super) fn new(
        conn: &'c Connection,
        checked: &'c mut Checked,
        ref_id: i64,
        limits: JoinLimits,
    ) -> Self {
        Self {
            conn,
            blobs: Blobs::uncapped(conn, checked),
            ref_id,
            limits,
            lookups: 0,
            answers: 0,
            loaded: HashSet::new(),
            members: HashMap::new(),
            held_bytes: 0,
            work_bytes: 0,
            scanned_bytes: 0,
            truncated: false,
            stopped: false,
            one_lookup: false,
            error: None,
            by_id: HashMap::new(),
            children: HashMap::new(),
            by_label: HashMap::new(),
        }
    }

    /// Ends every later lookup: with an error to return, or for a limit, which sets
    /// `truncated`.
    fn stop(&mut self, error: Option<IndexError>) -> Stop {
        self.stopped = true;
        match error {
            Some(e) => {
                if self.error.is_none() {
                    self.error = Some(e);
                }
            }
            None => self.truncated = true,
        }
        Stop
    }

    /// Ends the join of this file: one lookup found more definitions than a lookup may.
    fn stop_wide(&mut self) -> Stop {
        self.one_lookup = true;
        self.stop(None)
    }

    /// Goes on to another file after [`stop_wide`](Self::stop_wide). Returns whether it can:
    /// after any other stop, the limits are spent.
    pub(super) fn resume(&mut self) -> bool {
        if self.stopped && self.one_lookup && self.error.is_none() {
            self.stopped = false;
            self.truncated = false;
            self.one_lookup = false;
        }
        !self.stopped
    }

    /// Counts one lookup that goes to the index.
    fn begin(&mut self) -> Result<(), Stop> {
        if self.stopped {
            return Err(Stop);
        }
        self.lookups += 1;
        if self.lookups > self.limits.lookups {
            return Err(self.stop(None));
        }
        Ok(())
    }

    /// Counts `bytes` more held for the lookups.
    fn hold(&mut self, bytes: u64) -> Result<(), Stop> {
        self.held_bytes = self.held_bytes.saturating_add(bytes);
        if self.held_bytes > self.limits.held_bytes {
            return Err(self.stop(None));
        }
        Ok(())
    }

    /// Counts `len` bytes of text about to be worked through. A lookup's key is counted before
    /// it is looked for, so even a lookup that finds nothing costs what its key does.
    pub(super) fn work(&mut self, len: usize) -> Result<(), Stop> {
        if self.stopped {
            return Err(Stop);
        }
        self.work_bytes = self.work_bytes.saturating_add(len as u64);
        if self.work_bytes > self.limits.work_bytes {
            return Err(self.stop(None));
        }
        Ok(())
    }

    /// Hands an answer to the pack, counting it, whether it was looked up now or before.
    fn hand(&mut self, answer: &Answer) -> Result<Rc<[Symbol]>, Stop> {
        if self.stopped {
            return Err(Stop);
        }
        self.answers += 1;
        self.work_bytes = self.work_bytes.saturating_add(answer.bytes);
        if self.answers > self.limits.answers || self.work_bytes > self.limits.work_bytes {
            return Err(self.stop(None));
        }
        Ok(answer.symbols.clone())
    }

    /// Notes the joined file as loaded, without counting it: its pack's limits bound it.
    pub(super) fn joined(&mut self, blob_id: i64) {
        self.loaded.insert(blob_id);
    }

    /// Loads stored file `blob_id`, counting it the first time.
    pub(super) fn load(&mut self, blob_id: i64) -> Result<(), Stop> {
        if self.loaded.contains(&blob_id) {
            return Ok(());
        }
        let bytes = match self.blobs.get(blob_id) {
            Ok(loaded) => {
                let outcome = match &loaded.outcome {
                    StoredOutcome::Extracted(x) => memory(x),
                    StoredOutcome::Failed(e) => e.message.len() as u64 + 64,
                };
                let names = loaded.names.rows().len() * CallNames::ENTRY;
                outcome + (loaded.hash.len() + loaded.pack.len() + names) as u64
            }
            Err(e) => return Err(self.stop(Some(e))),
        };
        self.loaded.insert(blob_id);
        self.hold(bytes)
    }

    /// The members of stored file `blob_id`, which is loaded, indexed by (parent id, label) on
    /// first use. Each definition is counted before it is read and each entry before it is
    /// added, so a stop comes before the memory is taken.
    fn members_of(&mut self, blob_id: i64) -> Result<(), Stop> {
        if self.members.contains_key(&blob_id) {
            return Ok(());
        }
        let loaded = match self.blobs.shared(blob_id) {
            Ok(loaded) => loaded,
            Err(e) => return Err(self.stop(Some(e))),
        };
        let mut members = Members::new();
        if let StoredOutcome::Extracted(x) = &loaded.outcome {
            for (i, d) in x.definitions.iter().enumerate() {
                let text = d.parent.as_ref().map_or(0, |p| p.len() + d.label.len()) as u64;
                self.scan(text + 64)?;
                let Some(parent) = &d.parent else { continue };
                let key = (parent.clone(), d.label.clone());
                match members.get_mut(&key) {
                    Some(positions) => {
                        self.hold(MEMBER_POSITION_BYTES)?;
                        positions.push(i);
                    }
                    None => {
                        self.hold(text + MEMBER_ENTRY_BYTES)?;
                        members.insert(key, vec![i]);
                    }
                }
            }
        }
        self.members.insert(blob_id, members);
        Ok(())
    }

    /// Counts `bytes` of definition text about to be read through.
    fn scan(&mut self, bytes: u64) -> Result<(), Stop> {
        self.scanned_bytes = self.scanned_bytes.saturating_add(bytes);
        if self.scanned_bytes > self.limits.scanned_bytes {
            return Err(self.stop(None));
        }
        Ok(())
    }

    /// The keys of definitions whose `column` is `value`, checked. More than `limit` stops the
    /// join, unless `cut` allows returning the first `limit`.
    fn keys(
        &mut self,
        column: &'static str,
        value: &str,
        limit: usize,
        cut: bool,
    ) -> Result<Vec<i64>, Stop> {
        let wanted = i64::try_from(limit).unwrap_or(i64::MAX).saturating_add(1);
        let mut keys = match keys_where(self.conn, column, self.ref_id, value, wanted) {
            Ok(keys) => keys,
            Err(e) => return Err(self.stop(Some(e))),
        };
        if keys.len() > limit {
            if !cut {
                return Err(self.stop_wide());
            }
            keys.truncate(limit);
        }
        for &k in &keys {
            self.load(k >> POSITION_BITS)?;
        }
        let checked = if column == "id" {
            check_key(&mut self.blobs, &keys, value, |d| &d.id)
        } else {
            check_key(&mut self.blobs, &keys, value, |d| &d.label)
        };
        if let Err(e) = checked {
            return Err(self.stop(Some(e)));
        }
        Ok(keys)
    }

    /// The answer for `keys`, sorted by id then namespace, and counted as held with its key
    /// text. Each symbol is counted before it is copied.
    fn answer(&mut self, keys: Vec<i64>, key_text: usize) -> Result<Answer, Stop> {
        self.hold(key_text as u64 + 8 * keys.len() as u64 + 128)?;
        let mut symbols = Vec::with_capacity(keys.len());
        let mut bytes = 0u64;
        for &k in &keys {
            let size = match self.symbol_bytes(k) {
                Ok(size) => size,
                Err(e) => return Err(self.stop(Some(e))),
            };
            self.hold(size)?;
            bytes = bytes.saturating_add(size);
            match self.symbol(k) {
                Ok(symbol) => symbols.push(symbol),
                Err(e) => return Err(self.stop(Some(e))),
            }
        }
        symbols.sort_by(|a, b| {
            (a.definition.id.as_str(), a.namespace.as_deref())
                .cmp(&(b.definition.id.as_str(), b.namespace.as_deref()))
        });
        Ok(Answer {
            keys: keys.into(),
            symbols: symbols.into(),
            bytes,
        })
    }

    /// Roughly what the symbol for the definition at key `k` holds in memory.
    fn symbol_bytes(&mut self, k: i64) -> Result<u64, IndexError> {
        let namespace = match &self.blobs.get(k >> POSITION_BITS)?.outcome {
            StoredOutcome::Extracted(x) => x.namespace.as_ref().map_or(0, String::len),
            StoredOutcome::Failed(_) => 0,
        };
        Ok(definition_bytes(self.blobs.borrow(k)?) + namespace as u64)
    }

    /// The symbol for the definition at key `k`, whose file is loaded.
    fn symbol(&mut self, k: i64) -> Result<Symbol, IndexError> {
        let blob_id = k >> POSITION_BITS;
        let definition = self.blobs.definition(k)?;
        let (namespace, flagged) = match &self.blobs.get(blob_id)?.outcome {
            StoredOutcome::Extracted(x) => (x.namespace.clone(), x.is_flagged()),
            StoredOutcome::Failed(_) => (None, true),
        };
        Ok(Symbol {
            definition,
            namespace,
            flagged,
        })
    }

    /// The answer for id `id`, looked up once.
    fn id_answer(&mut self, id: &str) -> Result<Answer, Stop> {
        if self.stopped {
            return Err(Stop);
        }
        if let Some(found) = self.by_id.get(id) {
            return Ok(found.clone());
        }
        self.begin()?;
        let keys = self.keys("id", id, self.limits.per_lookup, false)?;
        let answer = self.answer(keys, id.len())?;
        self.by_id.insert(id.to_owned(), answer.clone());
        Ok(answer)
    }
}

/// Roughly what a definition holds in memory.
fn definition_bytes(d: &Definition) -> u64 {
    let supertypes: usize = d.supertypes.iter().map(|t| t.name.len() + 40).sum();
    (d.id.len()
        + d.label.len()
        + d.pack_kind.len()
        + d.signature.len()
        + d.visibility_text.len()
        + d.parent.as_ref().map_or(0, String::len)
        + supertypes
        + 200) as u64
}

/// The text of one call site.
pub(super) fn call_text(c: &CallSite) -> usize {
    c.name.len()
        + c.receiver.as_ref().map_or(0, String::len)
        + c.receiver_type.as_ref().map_or(0, |t| t.name.len())
        + c.arguments
            .iter()
            .flatten()
            .map(|t| t.name.len())
            .sum::<usize>()
}

/// Roughly what a decoded extraction holds in memory.
fn memory(x: &FileExtraction) -> u64 {
    let mut bytes = 128u64 + x.namespace.as_ref().map_or(0, String::len) as u64;
    bytes += x.definitions.iter().map(definition_bytes).sum::<u64>();
    for i in &x.imports {
        bytes += (i.target.len() + i.binds.as_ref().map_or(0, String::len) + 64) as u64;
    }
    for c in &x.calls {
        bytes += (call_text(c) + 32 * c.arguments.len() + 128) as u64;
    }
    for p in &x.problems {
        bytes += p.message.len() as u64 + 48;
    }
    bytes
}

impl Symbols for ListSymbols<'_> {
    fn by_id(&mut self, id: &str) -> Result<Rc<[Symbol]>, Stop> {
        self.work(id.len())?;
        let answer = self.id_answer(id)?;
        self.hand(&answer)
    }

    fn children(&mut self, parent: &str, label: &str) -> Result<Rc<[Symbol]>, Stop> {
        self.work(parent.len().saturating_add(label.len()))?;
        let key = (parent.to_owned(), label.to_owned());
        if let Some(found) = self.children.get(&key).cloned() {
            return self.hand(&found);
        }
        let parents = self.id_answer(parent)?.keys;
        self.begin()?;
        // Each stored file is read through once, however many of the parent's keys it holds.
        let mut files: Vec<i64> = parents.iter().map(|p| p >> POSITION_BITS).collect();
        files.sort_unstable();
        files.dedup();
        let mut keys = Vec::new();
        let wanted = (parent.to_owned(), label.to_owned());
        for blob_id in files {
            // The key is hashed again for each file.
            self.work(parent.len().saturating_add(label.len()))?;
            self.members_of(blob_id)?;
            if let Some(found) = self.members.get(&blob_id).and_then(|m| m.get(&wanted)) {
                keys.extend(found.iter().map(|&i| (blob_id << POSITION_BITS) | i as i64));
            }
            if keys.len() > self.limits.per_lookup {
                return Err(self.stop_wide());
            }
        }
        let answer = self.answer(keys, parent.len() + label.len())?;
        self.children.insert(key, answer.clone());
        self.hand(&answer)
    }

    fn by_label(&mut self, label: &str, limit: usize) -> Result<Rc<[Symbol]>, Stop> {
        self.work(label.len())?;
        let limit = limit.min(self.limits.per_lookup);
        let key = (label.to_owned(), limit);
        if let Some(found) = self.by_label.get(&key).cloned() {
            return self.hand(&found);
        }
        self.begin()?;
        let keys = self.keys("label", label, limit, true)?;
        let answer = self.answer(keys, label.len())?;
        self.by_label.insert(key, answer.clone());
        self.hand(&answer)
    }

    fn spend(&mut self, bytes: usize) -> Result<(), Stop> {
        self.work(bytes)
    }
}

/// The pack that stored a file, at the version that stored it.
pub(super) fn pack_of<'r>(
    registry: &'r PackRegistry,
    name: &str,
    version: u32,
) -> Option<&'r dyn LanguagePack> {
    registry
        .packs()
        .find(|p| p.name() == name && p.version() == version)
}

/// The lines of the calls from one definition to another, by label.
#[derive(Default)]
struct Lines {
    resolved: BTreeSet<u32>,
    guessed: BTreeSet<u32>,
}

impl Lines {
    /// The label of the edge, its resolved lines and its guessed ones.
    fn sorted(self) -> (CallLabel, Vec<u32>, Vec<u32>) {
        let label = if self.resolved.is_empty() {
            CallLabel::Guessed
        } else {
            CallLabel::Resolved
        };
        (
            label,
            self.resolved.into_iter().collect(),
            self.guessed.into_iter().collect(),
        )
    }

    /// Adds a call on `line`; returns the bytes it holds.
    fn add(&mut self, label: CallLabel, line: u32) -> u64 {
        let lines = match label {
            CallLabel::Resolved => &mut self.resolved,
            CallLabel::Guessed => &mut self.guessed,
        };
        let first = lines.is_empty();
        match (lines.insert(line), first) {
            (false, _) => 0,
            (true, true) => FIRST_LINE_BYTES,
            (true, false) => LINE_BYTES,
        }
    }
}

pub(crate) fn call_edges(
    conn: &Connection,
    checked: &mut Checked,
    registry: &PackRegistry,
    limits: JoinLimits,
    list: &str,
    path: &str,
) -> Result<Option<CallEdges>, IndexError> {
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
    let mut symbols = ListSymbols::new(conn, checked, ref_id, limits);
    // Held once, shared with the lookups.
    let loaded = symbols.blobs.shared(blob_id)?;
    let mut edges = CallEdges::default();
    let StoredOutcome::Extracted(file) = &loaded.outcome else {
        edges.unlinked = true;
        return Ok(Some(edges));
    };
    let Some(pack) = pack_of(registry, &loaded.pack, loaded.pack_version) else {
        edges.unlinked = true;
        return Ok(Some(edges));
    };
    let Some(mut linker) = pack.call_linker(file) else {
        edges.unlinked = true;
        return Ok(Some(edges));
    };
    symbols.joined(blob_id);
    let mut found = Joined::default();
    let whole = found.join(
        file,
        blob_id,
        &file.calls.iter().collect::<Vec<_>>(),
        None,
        &mut *linker,
        &mut symbols,
    )?;
    edges.truncated = !whole;
    edges.edges = found.into_edges(file);
    Ok(Some(edges))
}

/// The edges found for the calls of one file joined so far.
#[derive(Default)]
pub(super) struct Joined {
    found: BTreeMap<(u32, Rc<str>), Lines>,
    bytes: u64,
}

impl Joined {
    /// Joins `calls`, which are calls of `file`, and adds their edges, or with `only` just those
    /// to that id. Returns whether every call was joined: a limit, or a stop the linker made
    /// itself, ends the join with the edges found so far.
    pub(super) fn join(
        &mut self,
        file: &FileExtraction,
        blob_id: i64,
        calls: &[&CallSite],
        only: Option<&Rc<str>>,
        linker: &mut dyn CallLinker,
        symbols: &mut ListSymbols<'_>,
    ) -> Result<bool, IndexError> {
        for call in calls {
            let Some(caller) = call.caller else {
                continue;
            };
            let Some(from) = file.definitions.get(caller as usize) else {
                return Err(IndexError::Damaged {
                    message: format!(
                        "a call in stored file {blob_id} names definition {caller}, which it does not have"
                    ),
                });
            };
            // The pack's limits bound a file it extracted, not one crafted in the index, so the
            // calls themselves count too. An unknown argument counts, though it has no text.
            let size = call_text(call) + call.arguments.len() + 64;
            let Ok(targets) = symbols.work(size).and_then(|()| linker.link(call, symbols)) else {
                return symbols.error.take().map_or(Ok(false), Err);
            };
            for target in targets {
                if symbols.work(target.id.len()).is_err() {
                    return symbols.error.take().map_or(Ok(false), Err);
                }
                // With one target its id is held once.
                let (to, held) = match only {
                    Some(only) if **only != *target.id => continue,
                    Some(only) => (only.clone(), 0),
                    None => (Rc::from(target.id.as_str()), target.id.len()),
                };
                let new = (held + from.id.len()) as u64 + EDGE_BYTES;
                let mut added = 0;
                let lines = self.found.entry((caller, to)).or_insert_with(|| {
                    added = new;
                    Lines::default()
                });
                added += lines.add(target.label, call.line);
                self.bytes = self.bytes.saturating_add(added);
                if self.bytes > symbols.limits.edge_bytes {
                    return symbols.error.take().map_or(Ok(false), Err);
                }
            }
        }
        // A linker that swallowed a stop still did not see the whole list.
        symbols.error.take().map_or(Ok(!symbols.stopped), Err)
    }

    /// What the edges hold in memory, by the index's estimate.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The definitions with a call, each with its label and lines, for a join with `only`.
    pub(super) fn into_callers(
        self,
        path: &Arc<str>,
        more_paths: bool,
        file: &FileExtraction,
    ) -> Vec<Caller> {
        self.found
            .into_iter()
            .filter_map(|((caller, _), lines)| {
                let from = file.definitions.get(caller as usize)?.id.clone();
                let (label, resolved_lines, guessed_lines) = lines.sorted();
                Some(Caller {
                    path: path.clone(),
                    more_paths,
                    from,
                    label,
                    resolved_lines,
                    guessed_lines,
                })
            })
            .collect()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.found.is_empty()
    }

    /// The edges, sorted by from then to. `file` is the file joined.
    pub(super) fn into_edges(self, file: &FileExtraction) -> Vec<CallEdge> {
        let mut out: Vec<CallEdge> = self
            .found
            .into_iter()
            .filter_map(|((caller, to), lines)| {
                let from = file.definitions.get(caller as usize)?.id.clone();
                let (label, resolved_lines, guessed_lines) = lines.sorted();
                Some(CallEdge {
                    from,
                    to: to.to_string(),
                    label,
                    resolved_lines,
                    guessed_lines,
                })
            })
            .collect();
        out.sort_by(|a, b| (a.from.as_str(), a.to.as_str()).cmp(&(b.from.as_str(), b.to.as_str())));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{DefinitionKind, FORMAT_VERSION, Visibility};
    use crate::index::query::counters::LOADS;
    use crate::index::store::{self, BlobKey, PackKeys};

    /// A database holding `files` in list 1, and the ids of their stored files.
    fn stored(name: &str, files: &[FileExtraction]) -> (std::path::PathBuf, Connection, Vec<i64>) {
        let dir = std::env::temp_dir().join(format!(
            "arch-core-index-calls-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        conn.execute(
            "INSERT INTO refs(ref_id, name, indexed_at, version) VALUES(1, 'refs/heads/main', 0, 1)",
            [],
        )
        .unwrap();
        let ids = files
            .iter()
            .enumerate()
            .map(|(i, x)| {
                let mut hash = [0u8; 20];
                hash[..8].copy_from_slice(&(i as u64).to_le_bytes());
                let key = BlobKey {
                    hash: &hash,
                    pack: "toy",
                    pack_version: 1,
                    format_version: FORMAT_VERSION,
                };
                let blob_id = store::insert(&conn, key, Ok(x), &PackKeys::default()).unwrap();
                conn.execute(
                    "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(1, ?1, ?2)",
                    params![format!("f{i:03}.toy"), blob_id],
                )
                .unwrap();
                blob_id
            })
            .collect();
        (dir, conn, ids)
    }

    /// A type `id` with `members` methods, each labelled `m<i>`.
    fn a_type(id: &str, members: usize) -> FileExtraction {
        let mut x = FileExtraction::new();
        x.definitions.push(Definition::new(
            id,
            DefinitionKind::Type,
            "type",
            "T",
            0..1,
            "T",
            Visibility::Public,
        ));
        for i in 0..members {
            x.definitions.push(
                Definition::new(
                    format!("{id}#m{i}"),
                    DefinitionKind::Callable,
                    "function",
                    format!("m{i}"),
                    0..1,
                    "m()",
                    Visibility::Public,
                )
                .with_parent(id),
            );
        }
        x
    }

    /// The other queries keep 64 stored files and read a dropped one again. The join counts a
    /// file when it is first loaded, so it must never load one twice.
    #[test]
    fn a_join_over_many_files_loads_each_once() {
        const FILES: usize = 100;
        let files: Vec<FileExtraction> = (0..FILES).map(|f| a_type(&format!("t:{f}"), 2)).collect();
        let (dir, conn, _) = stored("many", &files);
        let mut checked = Checked::default();
        let mut symbols = ListSymbols::new(&conn, &mut checked, 1, JoinLimits::default());
        LOADS.with(|n| n.set(0));
        for f in 0..FILES {
            assert_eq!(symbols.by_id(&format!("t:{f}")).unwrap().len(), 1);
        }
        for f in 0..FILES {
            assert_eq!(symbols.children(&format!("t:{f}"), "m1").unwrap().len(), 1);
        }
        assert_eq!(LOADS.with(std::cell::Cell::get), FILES);
        drop(symbols);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_member_index_stops_before_it_is_built() {
        const MEMBERS: usize = 1_000;
        let (dir, conn, ids) = stored("members", &[a_type("t:A", MEMBERS)]);
        let file = {
            let mut checked = Checked::default();
            let mut symbols = ListSymbols::new(&conn, &mut checked, 1, JoinLimits::default());
            symbols.load(ids[0]).unwrap();
            let file = symbols.held_bytes;
            symbols.members_of(ids[0]).unwrap();
            // Every member is an entry, charged at more than its text.
            assert!(symbols.held_bytes - file >= MEMBERS as u64 * MEMBER_ENTRY_BYTES);
            file
        };
        // Room for the file and ten entries: the index stops at the eleventh.
        let limits = JoinLimits {
            held_bytes: file + 10 * (MEMBER_ENTRY_BYTES + 10),
            ..JoinLimits::default()
        };
        let mut checked = Checked::default();
        let mut symbols = ListSymbols::new(&conn, &mut checked, 1, limits);
        symbols.load(ids[0]).unwrap();
        assert!(symbols.members_of(ids[0]).is_err());
        assert!(symbols.truncated && symbols.members.is_empty());
        assert!(symbols.held_bytes <= limits.held_bytes + MEMBER_ENTRY_BYTES + 10);
        // The definitions read are counted one at a time too: the type and eleven members.
        assert!(symbols.scanned_bytes < 13 * 80, "{}", symbols.scanned_bytes);
        drop(symbols);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn join_limits_are_the_decided_values() {
        assert_eq!(
            JoinLimits::default(),
            JoinLimits {
                lookups: 20_000,
                answers: 2_000_000,
                per_lookup: 64,
                held_bytes: 64 << 20,
                edge_bytes: 256 << 20,
                work_bytes: 1 << 30,
                scanned_bytes: 1 << 30,
            }
        );
    }

    /// Each limit stops the lookup that passes it, and every one after that.
    #[test]
    fn each_lookup_limit_stops_the_join() {
        let files = [a_type("t:A", 0), a_type("t:B", 0)];
        let (dir, conn, _) = stored("limits", &files);
        let whole = JoinLimits::default();
        let a_file = definition_bytes(&files[0].definitions[0]) + memory(&files[0]);
        for (what, limits, allowed) in [
            // Lookups that go to the index; `t:A` again would not.
            (
                "lookups",
                JoinLimits {
                    lookups: 1,
                    ..whole
                },
                1,
            ),
            // Answers, looked up or not.
            (
                "answers",
                JoinLimits {
                    answers: 3,
                    ..whole
                },
                3,
            ),
            // Room for one file and its definition, not two.
            (
                "held",
                JoinLimits {
                    held_bytes: a_file + 300,
                    ..whole
                },
                1,
            ),
            // Room for one stored file, but not for the definition copied out of it.
            (
                "copies",
                JoinLimits {
                    held_bytes: a_file - 20,
                    ..whole
                },
                0,
            ),
        ] {
            let mut checked = Checked::default();
            let mut symbols = ListSymbols::new(&conn, &mut checked, 1, limits);
            let ids = ["t:A", "t:B", "t:A", "t:B"];
            let answered = ids.iter().filter(|id| symbols.by_id(id).is_ok()).count();
            assert_eq!((answered, symbols.truncated), (allowed, true), "{what}");
            assert!(
                symbols.by_id("t:A").is_err(),
                "{what}: answers after a stop"
            );
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What a linker is told of a definition besides itself: its file's namespace, and whether
    /// that file is flagged.
    #[test]
    fn symbols_carry_their_file_and_come_in_order() {
        let mut flagged = a_type("t:A", 1).with_namespace("z");
        flagged.problems.push(crate::extract::Problem::new("half"));
        let clean = a_type("t:A", 1).with_namespace("a");
        let bare = a_type("t:A", 1);
        let (dir, conn, _) = stored("symbols", &[flagged, bare, clean]);
        let mut checked = Checked::default();
        let mut symbols = ListSymbols::new(&conn, &mut checked, 1, JoinLimits::default());
        for found in [
            symbols.by_id("t:A").unwrap(),
            symbols.children("t:A", "m0").unwrap(),
            symbols.by_label("m0", 10).unwrap(),
        ] {
            let files: Vec<(Option<&str>, bool)> = found
                .iter()
                .map(|s| (s.namespace.as_deref(), s.flagged))
                .collect();
            assert_eq!(
                files,
                [(None, false), (Some("a"), false), (Some("z"), true)]
            );
        }
        drop(symbols);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Text a stored row can hold that no pack writes, or that is read more than once, still
    /// counts.
    #[test]
    fn stored_hashes_and_keys_read_again_are_counted() {
        let files = [a_type("t:A", 1), a_type("t:A", 2)];
        let (dir, conn, ids) = stored("counted", &files);
        let mut checked = Checked::default();
        let mut symbols = ListSymbols::new(&conn, &mut checked, 1, JoinLimits::default());
        symbols.load(ids[0]).unwrap();
        // The 20 bytes of its hash and the pack's name.
        assert_eq!(symbols.held_bytes, memory(&files[0]) + 20 + 3);
        // `m1` is in the second file only. The key is hashed for each of the two files that
        // declare its parent, after once for the lookup itself.
        let key = "t:A".len() + "m1".len();
        let found = symbols.children("t:A", "m1").unwrap();
        assert_eq!(
            symbols.work_bytes,
            3 * key as u64 + definition_bytes(&found[0].definition)
        );
        drop(symbols);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
