//! Queries over the merged graph: the generated code in the index joined with the meaning layer
//! committed under `.arch/`, answered as bounded slices so that nothing loads a whole
//! repository (decision log O9a).
//!
//! # What there is
//!
//! - [`Query::level1`]: Levels 0 and 1. The actors, external systems, infrastructure and edges
//!   of `system.json`, and one box per container with the files, types and callables it claims
//!   through its `paths` globs, plus an Unassigned box for code no container claims.
//! - [`Query::flow`]: one flow's steps in order, each end looked up: generated code (with its
//!   path and container), a `system.json` entry, or missing. A missing end that a ticket plans
//!   to add is still missing, and names the ticket (decision log 29). The annotations of the
//!   step ends come once, by node id, in [`FlowSlice::annotations`].
//! - [`Query::ticket`]: one ticket record's planned nodes and flows, each marked as existing,
//!   planned or missing.
//! - [`Query::search`]: the index's text search (decision log O9g), each hit with its
//!   container; the hits' annotations come once, by node id, in [`SearchResults::annotations`].
//!
//! Not here yet: group screens, type members, paging through what folds into "N more", lines
//! between boxes, change counts and inferred build units.
//!
//! # One snapshot per call
//!
//! Each call answers from one read transaction on one list, and its meaning comes from the
//! commit that list was indexed from, so code and meaning always describe the same tree. A
//! working-tree list's meaning is read from disk by the first call after the list is indexed,
//! and kept with the [`QueryCache`] until it is indexed again. Every answer
//! carries its [`Snapshot`]. If the list is replaced while a call runs, the call starts again,
//! up to three times ([`QueryError::Changing`]). Index errors pass through unchanged: on
//! [`IndexError::Rebuilt`], index the sources again, as the index docs say.
//!
//! # Containers and claims
//!
//! A container's `paths` are gitignore-style globs, as [`PathFilter`](crate::git_reader::PathFilter) reads them: `**` crosses
//! folders, and a pattern without a `/` matches a file name at any depth. A file belongs to the
//! first container, in `system.json` order, that claims it; a later container that claims it
//! too is reported. A container with no `paths` claims nothing. A pattern that cannot be read
//! makes its container claim nothing, and so does one longer than [`MAX_PATTERN_BYTES`]. At
//! most [`MAX_PATTERNS`] patterns count, in file order. A container whose id is longer than
//! [`MAX_CONTAINER_ID_BYTES`] claims nothing, and its patterns are not read or counted.
//!
//! # Bounds
//!
//! At most [`MAX_BOXES`] container boxes; the smallest past that fold into one [`More`], in an
//! order no shade can change: largest first (types plus callables), then label, then id. Lists
//! that come from committed files (steps, plan entries, `system.json` entries) stop at
//! [`MAX_ITEMS`], problems at [`MAX_PROBLEMS`], the tickets named on one flow end at
//! [`MAX_PLANNED_BY`], each with its total. An annotation is carried once per answer, however
//! many step ends or hits are its node. One snapshot reads at most [`MAX_MEANING_FILES`] meaning
//! files and about [`MAX_MEANING_BYTES`] of them (their paths count too). A flow end or search
//! hit looks at up to 16 paths that hold its node, in path order, taken from the first 16
//! stored files that hold it, so a node held at more paths than that may have containers its
//! `also_in` leaves out.
//!
//! Text in an answer (ids, labels, annotations, problem messages) comes from the repository as
//! written; a presenter escapes it.
//!
//! [`IndexError::Rebuilt`]: crate::index::IndexError::Rebuilt

mod claims;
mod meaning;
mod views;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Serialize;

use crate::git_reader::{ReaderHandle, Source};
use crate::index::{Index, IndexError, list_name};
use crate::schema::{Annotation, FlowType, Infra, SystemEdge, SystemEntry};

use claims::Claims;
use meaning::Meaning;

/// The id of the box for code no container claims.
pub const UNASSIGNED: &str = "unassigned";

/// The most container boxes on Level 1 (decision log 29).
pub const MAX_BOXES: usize = 30;

/// The most items returned from a list that comes from committed files.
pub const MAX_ITEMS: usize = 500;

/// The most problems returned.
pub const MAX_PROBLEMS: usize = 100;

/// The most tickets named on one flow step end.
pub const MAX_PLANNED_BY: usize = 16;

/// The most `paths` patterns that count, across all containers.
pub const MAX_PATTERNS: usize = 256;

/// The longest `paths` pattern that counts, in bytes.
pub const MAX_PATTERN_BYTES: usize = 1024;

/// The longest container id that claims code, in bytes. Every flow end, planned node and search
/// hit in a container carries its id, so a longer one claims nothing.
pub const MAX_CONTAINER_ID_BYTES: usize = 256;

/// The most meaning files read for one snapshot.
pub const MAX_MEANING_FILES: usize = 5_000;

/// The most meaning text read for one snapshot, in bytes; the last file read may go past it.
pub const MAX_MEANING_BYTES: usize = 16 << 20;

/// How many times a call starts again when its list is replaced under it.
const ATTEMPTS: usize = 3;

/// Which index generation and list an answer comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct Snapshot {
    /// The index generation. A version means something only within one generation.
    pub generation: u64,
    /// The list's name, such as `refs/heads/main`.
    pub list: String,
    /// The list's version.
    pub version: i64,
    /// The commit the list was indexed from; `None` for the working tree.
    pub commit: Option<String>,
}

/// A list cut at a bound: the first items, and how many there were.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct Capped<T> {
    /// The first items, at most the bound.
    pub items: Vec<T>,
    /// How many there were in all.
    pub total: u64,
}

impl<T> Default for Capped<T> {
    fn default() -> Self {
        Capped {
            items: Vec::new(),
            total: 0,
        }
    }
}

impl<T> Capped<T> {
    fn new() -> Self {
        Self::default()
    }

    fn of(all: impl IntoIterator<Item = T>, bound: usize) -> Self {
        let mut out = Capped::new();
        for item in all {
            out.push(item, bound);
        }
        out
    }

    fn push(&mut self, item: T, bound: usize) {
        self.push_with(bound, || item);
    }

    /// Counts one more item, and makes it only if it is kept.
    fn push_with(&mut self, bound: usize, item: impl FnOnce() -> T) {
        self.total += 1;
        if self.items.len() < bound {
            self.items.push(item());
        }
    }
}

/// Something in the meaning layer that could not be used as written. The query still answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Problem {
    /// A meaning file that could not be read or parsed, or a ticket record whose id is not its
    /// file name. Its content is left out.
    File {
        /// The file, repository-relative.
        path: String,
        /// What was wrong.
        message: String,
    },
    /// A container pattern that cannot be read (the container claims nothing), or one that
    /// names a single path.
    Glob {
        /// The container's id.
        container: String,
        /// The pattern as written.
        pattern: String,
        /// What was wrong, and how to write it.
        message: String,
    },
    /// A container whose id is longer than [`MAX_CONTAINER_ID_BYTES`]. It claims nothing.
    LongContainerId {
        /// The first 100 characters of the id.
        container: String,
        /// The longest id that claims code, in bytes.
        limit: u64,
    },
    /// More patterns than [`MAX_PATTERNS`]; the rest were left out.
    TooManyPatterns {
        /// The most that count.
        limit: u64,
        /// How many were left out.
        ignored: u64,
    },
    /// More meaning files, or more meaning text, than one snapshot reads
    /// ([`MAX_MEANING_FILES`], [`MAX_MEANING_BYTES`]); the rest were left out, last in reading
    /// order (`system.json`, flow files, module files, ticket records). Listed first, so the cap
    /// on problems never hides it.
    TooManyFiles {
        /// The most files read.
        limit_files: u64,
        /// The most bytes read.
        limit_bytes: u64,
        /// How many files were left out.
        ignored: u64,
    },
    /// A file that a later container claims too. It stays with the first.
    ClaimedTwice {
        /// The file, repository-relative.
        path: String,
        /// The container it belongs to.
        container: String,
        /// The later container that claims it too.
        also: String,
    },
    /// Two module files annotate the same node. The first, in path order, is used.
    DuplicateAnnotation {
        /// The node id.
        id: String,
        /// The module file used.
        kept: String,
        /// The module file left out.
        ignored: String,
    },
    /// Two flows share an id. Flow files under `.arch/flows/` come first, then module files,
    /// each in path order; the first is used.
    DuplicateFlow {
        /// The flow id.
        id: String,
        /// The file of the flow used.
        kept: String,
        /// The file of the flow left out.
        ignored: String,
    },
}

/// One container on Level 1, or the Unassigned box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct ContainerBox {
    /// The container's id, or [`UNASSIGNED`].
    pub id: String,
    /// Its label.
    pub label: String,
    /// What it is, as `system.json` says.
    pub kind: Option<String>,
    /// Whether this is the box for code no container claims.
    pub unassigned: bool,
    /// Files it claims.
    pub files: u64,
    /// Types in those files.
    pub types: u64,
    /// Callables in those files.
    pub callables: u64,
}

/// The boxes folded past the cap, with their totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct More {
    /// How many boxes folded.
    pub boxes: u64,
    /// Their files.
    pub files: u64,
    /// Their types.
    pub types: u64,
    /// Their callables.
    pub callables: u64,
}

/// Levels 0 and 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct Level1 {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// Level 0: people and roles.
    pub actors: Capped<SystemEntry>,
    /// Level 0: third-party systems.
    pub external: Capped<SystemEntry>,
    /// Databases, caches, queues and the like.
    pub infra: Capped<Infra>,
    /// The relations `system.json` declares.
    pub edges: Capped<SystemEdge>,
    /// The container boxes, largest first, at most [`MAX_BOXES`].
    pub containers: Vec<ContainerBox>,
    /// What folded past the cap.
    pub more: Option<More>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// What a flow end or a planned node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NodeStatus {
    /// Generated code in the list.
    Exists,
    /// An actor, external system, container or piece of infrastructure in `system.json`.
    System,
    /// Not in the list, and a ticket plans to add it (ticket queries only; a flow step to it
    /// is missing).
    Planned,
    /// Not there.
    Missing,
}

/// One end of a flow step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct StepEnd {
    /// The node id.
    pub id: String,
    /// What it is.
    pub status: NodeStatus,
    /// For generated code, the first in path order of the paths looked up for it (see the
    /// module's Bounds): for a node in more than 16 stored files, which paths those are depends
    /// on the order the files were stored in.
    pub path: Option<String>,
    /// The container of that path; `None` when no container claims it.
    pub container: Option<String>,
    /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
    pub also_in: Vec<String>,
    /// Tickets that plan to add it, sorted; at most [`MAX_PLANNED_BY`].
    pub planned_by: Capped<String>,
}

/// One step of a flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct FlowStep {
    /// Where it starts.
    pub from: StepEnd,
    /// Where it goes.
    pub to: StepEnd,
    /// What passes between them.
    pub label: Option<String>,
}

/// One flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct FlowSlice {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The flow id.
    pub id: String,
    /// Which of the six flow types.
    pub flow_type: FlowType,
    /// Its label.
    pub label: Option<String>,
    /// The file that declares it.
    pub file: String,
    /// The steps in order, at most [`MAX_ITEMS`].
    pub steps: Capped<FlowStep>,
    /// The annotations of the step ends shown, by node id; a node with none is left out.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// Which list of a ticket's plan an entry is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// `add`.
    Add,
    /// `modify`.
    Modify,
    /// `remove`.
    Remove,
}

/// One node of a ticket's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct PlannedNode {
    /// The node id.
    pub id: String,
    /// Which list it is in.
    pub change: Change,
    /// Exists, Planned (to add and not there) or Missing.
    pub status: NodeStatus,
    /// The first in path order of the paths looked up for it; as for [`StepEnd::path`], for a
    /// node in more than 16 stored files it depends on the order the files were stored in.
    pub path: Option<String>,
    /// The container of that path.
    pub container: Option<String>,
}

/// One flow of a ticket's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct PlannedFlow {
    /// The flow id.
    pub id: String,
    /// Which list it is in.
    pub change: Change,
    /// Whether a flow with this id exists.
    pub exists: bool,
}

/// One ticket's nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct TicketNodes {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The ticket key.
    pub id: String,
    /// Its title.
    pub title: String,
    /// The tracker's status, as copied into the record.
    pub status: Option<String>,
    /// The plan's nodes: add, then modify, then remove, each as written; at most
    /// [`MAX_ITEMS`].
    pub nodes: Capped<PlannedNode>,
    /// The plan's flows, in the same order; at most [`MAX_ITEMS`].
    pub flows: Capped<PlannedFlow>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// A type or something that can be called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NodeKind {
    /// A class, interface, struct and the like.
    Type,
    /// A method, constructor or function.
    Callable,
}

/// One search hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct Hit {
    /// The node id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// Type or callable.
    pub kind: NodeKind,
    /// The first path, in path order, that holds the stored file the hit was found in.
    pub path: String,
    /// The container of that path; `None` when no container claims it.
    pub container: Option<String>,
    /// Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
    pub also_in: Vec<String>,
}

/// What a search found: at most 50 hits, sorted by id (decision log O9g).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[non_exhaustive]
pub struct SearchResults {
    /// Where the answer comes from.
    pub snapshot: Snapshot,
    /// The hits.
    pub hits: Vec<Hit>,
    /// The annotations of the hits, by node id; a node with none is left out.
    pub annotations: BTreeMap<String, Annotation>,
    /// What could not be used as written.
    pub problems: Capped<Problem>,
}

/// Why a query gave no answer.
#[derive(Debug)]
#[non_exhaustive]
pub enum QueryError {
    /// The source's list has not been indexed.
    NotIndexed {
        /// The list's name.
        list: String,
    },
    /// No flow has this id.
    NoSuchFlow {
        /// The id asked for.
        id: String,
    },
    /// No ticket record has this key.
    NoSuchTicket {
        /// The key asked for.
        key: String,
    },
    /// The list was replaced every time the call started; try again once indexing settles.
    Changing {
        /// The list's name.
        list: String,
    },
    /// The index failed; see [`IndexError`] for what to do.
    Index(IndexError),
    /// Reading the meaning files from git failed.
    Git(crate::git_reader::Error),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::NotIndexed { list } => write!(f, "{list} has not been indexed"),
            QueryError::NoSuchFlow { id } => write!(f, "no flow has the id {id:?}"),
            QueryError::NoSuchTicket { key } => write!(f, "no ticket record has the key {key:?}"),
            QueryError::Changing { list } => write!(
                f,
                "{list} was replaced {ATTEMPTS} times during the query; try again"
            ),
            QueryError::Index(e) => write!(f, "{e}"),
            QueryError::Git(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueryError::Index(e) => Some(e),
            QueryError::Git(e) => Some(e),
            _ => None,
        }
    }
}

impl From<IndexError> for QueryError {
    fn from(e: IndexError) -> Self {
        QueryError::Index(e)
    }
}

impl From<crate::git_reader::Error> for QueryError {
    fn from(e: crate::git_reader::Error) -> Self {
        QueryError::Git(e)
    }
}

/// What meaning is cached under: the commit it was read from, or, for a working tree, the
/// list's generation and version.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MeaningKey {
    Commit(String),
    Worktree {
        list: String,
        generation: u64,
        version: i64,
    },
}

/// What claims are cached under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClaimsKey {
    generation: u64,
    list: String,
    version: i64,
    meaning: MeaningKey,
}

/// The most meaning snapshots and claims kept.
const CACHED: usize = 4;

/// The most meaning text kept across cached snapshots, in bytes; the newest is kept whatever
/// its size.
const CACHED_MEANING_BYTES: usize = 16 << 20;

/// Meaning and claims kept between calls, for one repository. Keep one for as long as the
/// index is open; it holds at most four snapshots of each.
#[derive(Debug, Default)]
pub struct QueryCache {
    meaning: Vec<(MeaningKey, Arc<Meaning>)>,
    claims: Vec<(ClaimsKey, Arc<Claims>)>,
}

impl QueryCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn meaning(&mut self, key: &MeaningKey) -> Option<Arc<Meaning>> {
        let at = self.meaning.iter().position(|(k, _)| k == key)?;
        let entry = self.meaning.remove(at);
        let found = Arc::clone(&entry.1);
        self.meaning.push(entry);
        Some(found)
    }

    fn keep_meaning(&mut self, key: MeaningKey, meaning: Arc<Meaning>) {
        self.meaning.retain(|(k, _)| *k != key);
        self.meaning.push((key, meaning));
        while self.meaning.len() > CACHED
            || (self.meaning.len() > 1
                && self.meaning.iter().map(|(_, m)| m.bytes).sum::<usize>() > CACHED_MEANING_BYTES)
        {
            self.meaning.remove(0);
        }
    }

    fn claims(&mut self, key: &ClaimsKey) -> Option<Arc<Claims>> {
        let at = self.claims.iter().position(|(k, _)| k == key)?;
        let entry = self.claims.remove(at);
        let found = Arc::clone(&entry.1);
        self.claims.push(entry);
        Some(found)
    }

    fn keep_claims(&mut self, key: ClaimsKey, claims: Arc<Claims>) {
        self.claims.retain(|(k, _)| *k != key);
        self.claims.push((key, claims));
        while self.claims.len() > CACHED {
            self.claims.remove(0);
        }
    }
}

/// Queries over one repository's index and meaning. Make one per request; keep the
/// [`QueryCache`] between them.
pub struct Query<'a> {
    index: &'a mut Index,
    handle: &'a ReaderHandle,
    cache: &'a mut QueryCache,
}

impl fmt::Debug for Query<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query").field("index", &self.index).finish()
    }
}

/// What a call reads under: the list, its state and the meaning that goes with it.
struct Prepared {
    list: String,
    generation: u64,
    state: crate::index::lists::ListState,
    meaning_key: MeaningKey,
    meaning: Arc<Meaning>,
}

impl Prepared {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            generation: self.generation,
            list: self.list.clone(),
            version: self.state.version,
            commit: self.state.commit.clone(),
        }
    }
}

impl<'a> Query<'a> {
    /// A query over `index`, reading meaning files through `handle` (the same repository).
    pub fn new(index: &'a mut Index, handle: &'a ReaderHandle, cache: &'a mut QueryCache) -> Self {
        Query {
            index,
            handle,
            cache,
        }
    }

    /// Levels 0 and 1 for `source` (see the [module docs](self)).
    pub fn level1(&mut self, source: &Source) -> Result<Level1, QueryError> {
        self.answer(source, |q, p| views::level1(q, p))
    }

    /// The flow with id `id` at `source`.
    pub fn flow(&mut self, source: &Source, id: &str) -> Result<FlowSlice, QueryError> {
        self.answer(source, |q, p| views::flow(q, p, id))
    }

    /// The nodes and flows of the ticket record with key `key` at `source`.
    pub fn ticket(&mut self, source: &Source, key: &str) -> Result<TicketNodes, QueryError> {
        self.answer(source, |q, p| views::ticket(q, p, key))
    }

    /// Text search in `source`'s list, as [`Index::search`] does it, with containers and
    /// annotations.
    pub fn search(&mut self, source: &Source, text: &str) -> Result<SearchResults, QueryError> {
        self.answer(source, |q, p| views::search(q, p, text))
    }

    /// Prepares the list and its meaning, then runs `view`, starting again when the list was
    /// replaced in between (`view` returns `None`).
    fn answer<T>(
        &mut self,
        source: &Source,
        view: impl Fn(&mut Self, &Prepared) -> Result<Option<T>, QueryError>,
    ) -> Result<T, QueryError> {
        let list = list_name(self.handle, source)?;
        for _ in 0..ATTEMPTS {
            let prepared = self.prepare(&list)?;
            if let Some(out) = view(self, &prepared)?
                && self.index.generation() == prepared.generation
            {
                return Ok(out);
            }
        }
        Err(QueryError::Changing { list })
    }

    fn prepare(&mut self, list: &str) -> Result<Prepared, QueryError> {
        let state = self
            .index
            .read(|conn, _| crate::index::lists::state(conn, list))?
            .ok_or_else(|| QueryError::NotIndexed {
                list: list.to_owned(),
            })?;
        let generation = self.index.generation();
        let (meaning_key, source) = match &state.commit {
            Some(hex) => {
                let commit = hex.parse().map_err(|_| {
                    QueryError::Index(IndexError::Damaged {
                        message: format!("list {list:?} names a commit that is not one: {hex:?}"),
                    })
                })?;
                (MeaningKey::Commit(hex.clone()), Source::Commit(commit))
            }
            None => (
                MeaningKey::Worktree {
                    list: list.to_owned(),
                    generation,
                    version: state.version,
                },
                Source::Worktree,
            ),
        };
        let meaning = match self.cache.meaning(&meaning_key) {
            Some(m) => m,
            None => {
                let m = Arc::new(Meaning::load(self.handle, &source)?);
                self.cache.keep_meaning(meaning_key.clone(), Arc::clone(&m));
                m
            }
        };
        Ok(Prepared {
            list: list.to_owned(),
            generation,
            state,
            meaning_key,
            meaning,
        })
    }

    /// The claims for `p`, from the cache or worked out from the list's summary in the
    /// transaction `conn` belongs to.
    fn cached_claims(&mut self, p: &Prepared) -> (ClaimsKey, Option<Arc<Claims>>) {
        let key = ClaimsKey {
            generation: p.generation,
            list: p.list.clone(),
            version: p.state.version,
            meaning: p.meaning_key.clone(),
        };
        let found = self.cache.claims(&key);
        (key, found)
    }
}

/// The container ids (or [`UNASSIGNED`]) of `paths` other than the first's, each once, in
/// path order.
fn also_in(meaning: &Meaning, paths: &[String]) -> Vec<String> {
    let first = paths.first().map(|p| meaning.container_of(p));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for path in paths.iter().skip(1) {
        let container = meaning.container_of(path);
        if Some(container) == first {
            continue;
        }
        let id = container.unwrap_or(UNASSIGNED).to_owned();
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

#[cfg(test)]
mod tests;
