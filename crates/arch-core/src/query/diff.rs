//! [`Query::diff`]: what differs between two lists. The answer's types, which files to compare,
//! and the marks on everything around a change. Comparing definitions is in [`nodes`], and telling
//! a renamed one in [`pair`].
//!
//! It runs in three phases, so that no git or disk work happens inside a read transaction and no
//! transaction covers the whole diff: find the changed paths; look up, in git or on disk, the
//! ones a list does not hold; then compare files in batches, each batch its own transaction that
//! first checks neither list has moved.

pub(super) mod level1;
mod meaning;
mod nodes;
mod pair;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use rusqlite::Connection;
use schemars::JsonSchema;
use serde::Serialize;

use crate::extract::extension;
use crate::git_reader::{FileChange, PathFilter, ReaderHandle, Source};
use crate::index::IndexError;
use crate::index::changes::{changed_paths, held_extensions};

use super::meaning::Meaning;
use super::views::{problems, unchanged};
use super::{
    Capped, MAX_PROBLEMS, NodeKind, Pair, Prepared, Problem, Query, QueryError, Snapshots,
    UNASSIGNED,
};

pub use level1::BoxChanges;
use meaning::Marks;
pub use meaning::{
    AnnotationDiff, AnnotationField, DeclaredChange, DeclaredCounts, DeclaredGap, FlowDiff,
    FlowField, StepChange, StepCounts, StepDiff, StepSide, SystemDiff, SystemField, SystemRef,
};
use nodes::{Annotated, ComparedFile, Lookup};

/// The most bytes one [`Diff`] may take while it is worked out. Past it the diff is refused with
/// [`QueryError::DiffTooLarge`]; its lists are never cut short.
pub const MAX_DIFF_BYTES: usize = 64 << 20;

/// The most bytes of stored files one [`Diff`] may read. One file can be at any number of paths,
/// and is read for each, so a small repository can ask for a very great deal of reading; past
/// this the diff is refused with [`QueryError::DiffTooLarge`]. Every definition of a repository
/// of a million, on both sides, is well under it. Reading that much took 10 to 17 s of CPU time
/// in a release build on a laptop. The annotations compared for renamed definitions count too.
pub const MAX_DIFF_READ_BYTES: usize = 2 << 30;

/// The files compared in one read transaction.
const BATCH_FILES: usize = 64;

/// The ids looked up in one read transaction.
const BATCH_IDS: usize = 1024;

/// The most files that are on disk but not in the working tree's list to look up in one walk. Past
/// it the working tree has moved on since it was indexed, and the rest count as not indexed.
const MAX_DISK_LOOKUPS: usize = 100;

/// What changed in one definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NodeChange {
    /// Only in the list asked about.
    Added,
    /// In both, with another signature, body or annotation (bookkeeping aside). It may have moved
    /// to another path too. When only the annotation is known to differ because the code cannot
    /// be compared, [`NodeDiff::reason`] says why.
    Modified,
    /// Only in the base list.
    Removed,
    /// In both, at another path or under another id. Under the same id, nothing in it changed;
    /// under another one, [`NodeDiff::linked_by`] says why the two are taken for one, and
    /// [`NodeDiff::fields`] what changed besides the name.
    Renamed,
    /// It cannot be said what happened to it; [`NodeDiff::reason`] says why.
    NotComparable,
}

/// What differs in a definition: see [`NodeDiff::fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ChangedField {
    /// The signature.
    Signature,
    /// The body, comments and formatting aside.
    Body,
    /// Its annotation, by more than bookkeeping. [`Diff::annotations`] says which parts.
    Meaning,
}

/// What links the two ids of a renamed definition, besides the code they share. Of several that
/// hold, the first in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RenameLink {
    /// The same definition is around both, or one that was itself renamed or moved.
    Parent,
    /// The same file holds both.
    File,
    /// Two types with members in common. Under one name, at least one member is the same; under
    /// two, each has the same members as the other and most of them are the same.
    Members,
    /// Only the name: a callable that went from one place that is still there to another that
    /// was there before, or a type with no members. The weakest link.
    Name,
}

/// Why a file, or a definition in it, cannot be fully compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NotComparable {
    /// The pack failed on the file, so nothing in it is known.
    PackFailed,
    /// The file is in git or on disk but not in the list: it could not be read, it was over the
    /// size limit, or nothing that was indexed claimed it.
    NotIndexed,
    /// The file has a problem, such as a syntax error, that may have cost it definitions or put
    /// them under other ids.
    Flagged,
    /// The two sides were stored by different packs, pack versions or extraction formats, which
    /// may hash or name the same code differently. Indexing the older side again clears it.
    PackVersion,
    /// The definition's file is gone, and a new file with the same file name or namespace cannot
    /// be fully read, so the definition may be in that one. On definitions only.
    MayHaveMoved,
}

/// Whether a changed file was added, modified or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FileStatus {
    /// Only on the side asked about.
    Added,
    /// On both sides, with other content.
    Modified,
    /// Only on the base side.
    Removed,
}

/// Something in a file its pack, or core, could not handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileProblem {
    /// The 0-based line, when there is one.
    pub line: Option<u32>,
    /// What went wrong.
    pub message: String,
}

/// Why one side of a changed file could not be fully compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileGap {
    /// The reasons, each once.
    pub reasons: Vec<NotComparable>,
    /// The file's problems, or its pack's error; at most [`MAX_PROBLEMS`].
    pub problems: Capped<FileProblem>,
}

/// One changed file that a list holds, or that a pack would claim. Listed even when none of its
/// definitions differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileDiff {
    /// The file, repository-relative.
    pub path: String,
    /// What happened to it.
    pub change: FileStatus,
    /// Why its base side could not be fully compared, if so.
    pub base: Option<FileGap>,
    /// Why the side asked about could not be fully compared, if so.
    pub compare: Option<FileGap>,
}

/// A definition on one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NodeSide {
    /// The node id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// Type or callable.
    pub kind: NodeKind,
    /// What the language pack calls it.
    pub pack_kind: String,
    /// The file it is in, repository-relative.
    pub path: String,
    /// The lines it spans: 0-based, half-open.
    pub lines: Range<u32>,
    /// The container that claims the file on this side; `None` when none does.
    pub container: Option<String>,
}

/// One definition that differs, or that could not be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NodeDiff {
    /// What happened to it.
    pub change: NodeChange,
    /// The definition in the base list.
    pub base: Option<NodeSide>,
    /// The definition in the list asked about.
    pub compare: Option<NodeSide>,
    /// What differs, for [`NodeChange::Modified`], and for a [`NodeChange::Renamed`] definition
    /// under another id. There, a signature that differs only by the definition's own new name
    /// does not count, when each has its name in it once. One that names itself again, or a
    /// renamed type around it (`Order copy()`), does: that may be more than the name. So does a
    /// parameter type that the id gives in full and that is another one now, by an import, say.
    /// A [`NodeChange::NotComparable`] one can have [`ChangedField::Meaning`] here: that much is
    /// known.
    pub fields: Vec<ChangedField>,
    /// For a definition that has another id on each side: what says that it is one definition.
    /// `None` for every other.
    pub linked_by: Option<RenameLink>,
    /// Why its code cannot be compared, for [`NodeChange::NotComparable`], and for a
    /// [`NodeChange::Modified`] one of which only the annotation is known to differ.
    pub reason: Option<NotComparable>,
    /// For a definition on one side only: whether the other list still holds its id, at another
    /// path. Then this copy went (or came), not the last (or first) one. `false` does not prove
    /// the id gone when a file on that side is not comparable: it may hold the id unseen.
    pub still_held: bool,
}

/// How many definitions changed, by [`NodeChange`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ChangeCounts {
    /// Added.
    pub added: u64,
    /// Modified.
    pub modified: u64,
    /// Removed.
    pub removed: u64,
    /// Renamed or moved. Under another id, the body or signature may have changed too, which
    /// `modified` does not count: see [`NodeDiff::fields`].
    pub renamed: u64,
    /// Not comparable.
    pub not_comparable: u64,
}

impl ChangeCounts {
    fn count(&mut self, change: NodeChange) {
        match change {
            NodeChange::Added => self.added += 1,
            NodeChange::Modified => self.modified += 1,
            NodeChange::Removed => self.removed += 1,
            NodeChange::Renamed => self.renamed += 1,
            NodeChange::NotComparable => self.not_comparable += 1,
        }
    }

    fn add(&mut self, other: &ChangeCounts) {
        self.added += other.added;
        self.modified += other.modified;
        self.removed += other.removed;
        self.renamed += other.renamed;
        self.not_comparable += other.not_comparable;
    }

    fn take_off(&mut self, other: &ChangeCounts) {
        self.added -= other.added;
        self.modified -= other.modified;
        self.removed -= other.removed;
        self.renamed -= other.renamed;
        self.not_comparable -= other.not_comparable;
    }

    /// Whether anything is known to have changed: what cannot be compared does not count.
    fn any_change(&self) -> bool {
        self.added + self.modified + self.removed + self.renamed > 0
    }
}

/// How much changed, in all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffSummary {
    /// Definitions.
    pub nodes: ChangeCounts,
    /// The files in [`Diff::files`]. More than none, with nothing in `nodes`, means that no
    /// difference was found in a definition, not that the change is harmless: it may be an import,
    /// say.
    pub files: FileCounts,
    /// The annotations in [`Diff::annotations`]. One that marks a definition as changed counts
    /// in `nodes` too.
    pub annotations: DeclaredCounts,
    /// The flows in [`Diff::flows`].
    pub flows: DeclaredCounts,
    /// The steps of those flows. A new flow's steps are all added.
    pub flow_steps: StepCounts,
    /// The entries of `system.json` in [`Diff::system`].
    pub system: DeclaredCounts,
}

/// How many files changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileCounts {
    /// Added.
    pub added: u64,
    /// Modified.
    pub modified: u64,
    /// Removed.
    pub removed: u64,
    /// How many of all these could not be fully compared.
    pub not_comparable: u64,
}

impl FileCounts {
    /// The counts of one file.
    fn of(f: &FileDiff) -> Self {
        let mut out = FileCounts::default();
        match f.change {
            FileStatus::Added => out.added = 1,
            FileStatus::Modified => out.modified = 1,
            FileStatus::Removed => out.removed = 1,
        }
        out.not_comparable = u64::from(f.base.is_some() || f.compare.is_some());
        out
    }

    fn add(&mut self, other: &FileCounts) {
        self.added += other.added;
        self.modified += other.modified;
        self.removed += other.removed;
        self.not_comparable += other.not_comparable;
    }

    fn any_change(&self) -> bool {
        self.added + self.modified + self.removed > 0
    }
}

/// Something that holds a changed definition or file, addressed as its own screen is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "parent",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum ParentRef {
    /// The whole system: Level 0.
    System,
    /// A container, or [`UNASSIGNED`].
    Container {
        /// The container's id.
        id: String,
    },
    /// A directory. Every one on the way to a changed file is here, so whichever a group screen
    /// folds into one box is found.
    Group {
        /// The id of the container that claims the changed files, or [`UNASSIGNED`].
        container: String,
        /// The directory, repository-relative; `""` for the root.
        dir: String,
    },
    /// An enclosing definition.
    Node {
        /// Its node id.
        id: String,
        /// Type or callable.
        kind: NodeKind,
        /// The file it is in.
        path: String,
    },
}

/// What changed somewhere under one parent. A definition's own change is not counted in itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ParentDiff {
    /// Which parent.
    pub at: ParentRef,
    /// The changed definitions under it, at any depth. One that moved counts under its old
    /// parents and its new ones, once in each.
    pub counts: ChangeCounts,
    /// The changed files under it, at any depth, those that show no changed definition included:
    /// an import may have changed, or the file could not be read. For a definition, the one file
    /// it is in. A file that another container claims on each side counts in both.
    pub files: FileCounts,
    /// Whether anything under it is known to have changed. For the system, a container or a
    /// directory, a changed file is enough, and for the system so is a changed entry of
    /// `system.json`. For a definition, only a definition under it is: those that cannot be
    /// compared are counted, but do not set this.
    pub contains_changes: bool,
}

/// What differs between two lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Diff {
    /// Where the answer comes from.
    pub snapshots: Snapshots,
    /// How much changed.
    pub summary: DiffSummary,
    /// Every changed file that a list holds, in path order; between two commits, also those that
    /// neither holds but a pack would claim.
    pub files: Vec<FileDiff>,
    /// Every definition that changed or cannot be compared, by path (the one in the list asked
    /// about, when it is there), then id.
    pub nodes: Vec<NodeDiff>,
    /// Everything that holds one of `files` or `nodes`: the system, containers, directories,
    /// then definitions.
    pub parents: Vec<ParentDiff>,
    /// Every annotation that differs or cannot be compared, by id. One that differs only in
    /// bookkeeping is here and marks nothing.
    pub annotations: Vec<AnnotationDiff>,
    /// Every flow that differs or cannot be compared, by id. A flow is in no box, so it marks no
    /// parent.
    pub flows: Vec<FlowDiff>,
    /// Every entry of `system.json` that differs or cannot be compared: actors, external systems,
    /// containers, infrastructure, then relations. A change marks the system.
    pub system: Vec<SystemDiff>,
    /// Changed files that no pack claims, such as a README: neither list holds them, nor any
    /// file with their extension. `None` when one side is the working tree, whose list does not
    /// say.
    pub other_files: Option<u64>,
    /// Changed paths left out because they are not UTF-8. `None` when one side is the working
    /// tree.
    pub skipped_paths: Option<u64>,
    /// Changed symbolic links and submodules, which are never read: a link to a source file that
    /// now leads elsewhere is only counted here. `None` when one side is the working tree.
    pub changed_links: Option<u64>,
    /// What could not be used as written on the side asked about, and the warning about the working
    /// tree, whichever side that is.
    pub problems: Capped<Problem>,
    /// The same for the base side: what says which file is behind a [`DeclaredGap`] there.
    pub base_problems: Capped<Problem>,
}

/// The sides of a comparison, as indices.
const COMPARE: usize = 0;
const BASE: usize = 1;

/// The side that is not `side`.
fn other(side: usize) -> usize {
    1 - side
}

/// A path whose content differs, and on which sides there is a file at it, whether or not the
/// side's list holds it.
#[derive(Debug)]
struct ChangedPath {
    path: String,
    exists: [bool; 2],
}

/// The most bytes a diff may take: [`MAX_DIFF_BYTES`], or less in tests.
fn diff_budget() -> usize {
    #[cfg(test)]
    if let Some(bytes) = tests::BUDGET.with(std::cell::Cell::get) {
        return bytes;
    }
    MAX_DIFF_BYTES
}

/// The most bytes of stored files a diff may read: [`MAX_DIFF_READ_BYTES`], or less in tests.
fn read_budget() -> usize {
    #[cfg(test)]
    if let Some(bytes) = tests::READ_BUDGET.with(std::cell::Cell::get) {
        return bytes;
    }
    MAX_DIFF_READ_BYTES
}

/// Counts what a diff takes and reads while it is worked out. A copy goes into each transaction,
/// which may run twice, and comes back with its result.
#[derive(Debug, Clone, Copy)]
struct Budget {
    used: usize,
    limit: usize,
    read: usize,
    read_limit: usize,
}

/// A diff past one of its budgets: which, in bytes.
#[derive(Debug)]
struct TooLarge(usize);

impl Budget {
    fn new() -> Self {
        Budget {
            used: 0,
            limit: diff_budget(),
            read: 0,
            read_limit: read_budget(),
        }
    }

    fn spend(&mut self, bytes: usize) -> Result<(), TooLarge> {
        self.used = self.used.saturating_add(bytes);
        #[cfg(test)]
        tests::LAST_SPEND.with(|n| n.set(self.used));
        if self.used > self.limit {
            Err(TooLarge(self.limit))
        } else {
            Ok(())
        }
    }

    fn has_read(&mut self, bytes: usize) -> Result<(), TooLarge> {
        self.read = self.read.saturating_add(bytes);
        #[cfg(test)]
        tests::LAST_READ.with(|n| n.set(self.read));
        if self.read > self.read_limit {
            Err(TooLarge(self.read_limit))
        } else {
            Ok(())
        }
    }
}

impl From<TooLarge> for QueryError {
    fn from(TooLarge(limit): TooLarge) -> Self {
        QueryError::DiffTooLarge {
            limit: limit as u64,
        }
    }
}

/// What a transaction gives back: its answer with the budget it left, the budget passed, or
/// `None` when a list has moved.
type Read<T> = Option<Result<(T, Budget), TooLarge>>;

/// The two lists, by side.
#[derive(Clone, Copy)]
struct Sides<'p>([&'p Prepared; 2]);

impl<'p> Sides<'p> {
    fn list(&self, side: usize) -> &'p str {
        &self.0[side].list
    }

    fn meaning(&self, side: usize) -> &'p Meaning {
        &self.0[side].meaning
    }

    fn unchanged(&self, conn: &Connection) -> Result<bool, IndexError> {
        Ok(unchanged(conn, self.0[COMPARE])? && unchanged(conn, self.0[BASE])?)
    }

    /// The commit side `side`'s list was indexed from; `None` for the working tree.
    fn commit(&self, side: usize) -> Result<Option<Source>, QueryError> {
        match &self.0[side].state.commit {
            None => Ok(None),
            Some(hex) => match hex.parse() {
                Ok(commit) => Ok(Some(Source::Commit(commit))),
                Err(_) => Err(QueryError::Index(IndexError::Damaged {
                    message: format!(
                        "list {:?} names a commit that is not one: {hex:?}",
                        self.list(side)
                    ),
                })),
            },
        }
    }
}

/// The changed paths, and what git said about them that the lists cannot.
struct Changed {
    paths: Vec<ChangedPath>,
    skipped: Option<u64>,
    links: Option<u64>,
    /// Whether one side is the working tree.
    worktree: bool,
}

/// The diff of `pair`, whose base list is there. `None` when a list moved while it ran.
pub(super) fn diff(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Diff>, QueryError> {
    let base = pair.base.as_ref().unwrap_or(&pair.compare);
    let sides = Sides([&pair.compare, base]);
    let mut budget = Budget::new();
    let Some(changed) = find_changed(q, sides, &mut budget)? else {
        return Ok(None);
    };

    let mut files: Vec<ComparedFile> = Vec::new();
    for batch in changed.paths.chunks(BATCH_FILES) {
        let read = q.index.read(|conn, checked| {
            if !sides.unchanged(conn)? {
                return Ok(None);
            }
            nodes::compare_files(conn, checked, sides, batch, budget).map(Some)
        })?;
        let Some(read) = read else {
            return Ok(None);
        };
        let (compared, left) = read?;
        budget = left;
        files.extend(compared);
        #[cfg(test)]
        tests::after_batch();
    }

    let Some(others) = drop_unclaimed(q, sides, &mut files)? else {
        return Ok(None);
    };
    let mut settled = nodes::settle(&files);
    for side in [COMPARE, BASE] {
        if !look_up_held(q, sides, side, &files, &mut settled.lookups[side])? {
            return Ok(None);
        }
    }
    pair::pair_renamed(&files, &mut settled);
    let mut declared = meaning::compare(sides, &files, &settled, &mut budget)?;
    if !meaning::find_nodes(q, sides, &mut declared.annotations)? {
        return Ok(None);
    }
    let marks = Marks::of(&declared.annotations);
    let Some(annotated) = meaning::find_unchanged(q, sides, &files, &settled, &marks, &mut budget)?
    else {
        return Ok(None);
    };
    let places = Places::of(&files, &annotated, sides);
    let mut marked = nodes::finish(files, settled, annotated, &marks, &places, &mut budget)?;
    let (annotations, flows, flow_steps, system) = declared.counts();
    if system.any_change() {
        mark_system(&mut marked.parents);
    }

    let mut all_problems = problems(sides.meaning(COMPARE), None);
    if changed.worktree
        && !marked.files.is_empty()
        && let Some(problem) = worktree_problem(q.handle)?
    {
        // First, so the cap on problems never hides it.
        all_problems.total += 1;
        all_problems.items.insert(0, problem);
        all_problems.items.truncate(MAX_PROBLEMS);
    }
    Ok(Some(Diff {
        snapshots: Snapshots {
            compare: pair.compare.snapshot(),
            base: Some(base.snapshot()),
        },
        summary: DiffSummary {
            nodes: marked.total,
            files: marked.total_files,
            annotations,
            flows,
            flow_steps,
            system,
        },
        files: marked.files,
        nodes: marked.nodes,
        parents: marked.parents,
        annotations: declared.annotations,
        flows: declared.flows,
        system: declared.system,
        other_files: (!changed.worktree).then_some(others),
        skipped_paths: changed.skipped,
        changed_links: changed.links,
        problems: all_problems,
        base_problems: problems(sides.meaning(BASE), None),
    }))
}

/// Phases one and two: every path whose content differs, and on which sides there is a file.
fn find_changed(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    budget: &mut Budget,
) -> Result<Option<Changed>, QueryError> {
    let cost = |path: &str| std::mem::size_of::<ChangedPath>() + path.len();
    if let (Some(compare), Some(base)) = (sides.commit(COMPARE)?, sides.commit(BASE)?) {
        // The commits the lists were indexed from, not what the refs lead to by now.
        let list = q
            .handle
            .changed_files(&base, &compare, &PathFilter::all())?;
        let mut paths: Vec<ChangedPath> = Vec::new();
        for change in &list.changes {
            budget.spend(cost(change.path()))?;
            let exists = match change {
                FileChange::Added(_) => [true, false],
                FileChange::Deleted(_) => [false, true],
                FileChange::Modified { .. } => [true, true],
            };
            // They are in path order. A crafted tree can name one path twice: it is one file.
            match paths.last_mut() {
                Some(ChangedPath { path, exists: last }) if path == change.path() => {
                    *last = [last[0] || exists[0], last[1] || exists[1]];
                }
                _ => paths.push(ChangedPath {
                    path: change.path().to_owned(),
                    exists,
                }),
            }
        }
        return Ok(Some(Changed {
            paths,
            skipped: Some(list.skipped as u64),
            links: list.links.map(|n| n as u64),
            worktree: false,
        }));
    }

    // With the working tree, the two stored lists: the blob ids were worked out when it was
    // indexed, so no file is read again.
    let found = q
        .index
        .read(|conn, _| -> Result<Read<Vec<ChangedPath>>, IndexError> {
            if !sides.unchanged(conn)? {
                return Ok(None);
            }
            let mut budget = *budget;
            let mut paths = Vec::new();
            let mut over = None;
            changed_paths(conn, sides.list(BASE), sides.list(COMPARE), &mut |change| {
                over = budget.spend(cost(&change.path)).err();
                if over.is_none() {
                    paths.push(ChangedPath {
                        path: change.path,
                        exists: [change.compare, change.base],
                    });
                }
                over.is_none()
            })?;
            Ok(Some(match over {
                Some(over) => Err(over),
                None => Ok((paths, budget)),
            }))
        })?;
    let Some(found) = found else {
        return Ok(None);
    };
    let (mut paths, left) = found?;
    *budget = left;
    for side in [COMPARE, BASE] {
        look_up_missing(q.handle, sides, side, &mut paths)?;
    }
    Ok(Some(Changed {
        paths,
        skipped: None,
        links: None,
        worktree: true,
    }))
}

/// For each path side `side`'s list does not hold: whether there is a file there all the same.
/// One that cannot be looked up counts as there, so that nothing is called deleted on a guess.
fn look_up_missing(
    handle: &ReaderHandle,
    sides: Sides<'_>,
    side: usize,
    paths: &mut [ChangedPath],
) -> Result<(), QueryError> {
    let missing: Vec<usize> = (0..paths.len())
        .filter(|&i| !paths[i].exists[side])
        .collect();
    if let Some(Source::Commit(commit)) = sides.commit(side)? {
        let wanted: Vec<&str> = missing.iter().map(|&i| paths[i].path.as_str()).collect();
        let held = handle.tree_holds(commit, &wanted);
        for (&i, held) in missing.iter().zip(held) {
            paths[i].exists[side] = held.unwrap_or(true);
        }
        return Ok(());
    }
    let mut on_disk = handle.on_disk()?;
    let mut there = Vec::new();
    for i in missing {
        let found = on_disk.has(&paths[i].path);
        paths[i].exists[side] = found.is_err() || matches!(found, Ok(true));
        if matches!(found, Ok(true)) && there.len() < MAX_DISK_LOOKUPS {
            there.push(i);
        }
    }
    // Ignored files and those in nested repositories are not part of the listing.
    let wanted: Vec<&str> = there.iter().map(|&i| paths[i].path.as_str()).collect();
    let listed = handle.worktree_lists(&wanted);
    for (i, listed) in there.into_iter().zip(listed) {
        paths[i].exists[side] = listed != Some(false);
    }
    Ok(())
}

/// Drops the files neither list holds, except those whose extension an indexed file has: those a
/// pack would claim, but they could not be read. Returns how many went.
fn drop_unclaimed(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    files: &mut Vec<ComparedFile>,
) -> Result<Option<u64>, QueryError> {
    let wanted: HashSet<&str> = files
        .iter()
        .filter(|f| !f.is_listed())
        .filter_map(|f| extension(&f.path))
        .collect();
    let claimed = if wanted.is_empty() {
        HashSet::new()
    } else {
        let found = q.index.read(|conn, _| {
            if !sides.unchanged(conn)? {
                return Ok(None);
            }
            held_extensions(conn, &[sides.list(COMPARE), sides.list(BASE)], &wanted).map(Some)
        })?;
        let Some(found) = found else {
            return Ok(None);
        };
        found
    };
    let before = files.len();
    files.retain(|f| f.is_listed() || extension(&f.path).is_some_and(|e| claimed.contains(e)));
    Ok(Some((before - files.len()) as u64))
}

/// Fills in, for each definition only the other side has, whether `side`'s list holds its id
/// somewhere else. Each id is looked up once, however many files have it. Returns `false` when a
/// list has moved.
fn look_up_held(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    side: usize,
    files: &[ComparedFile],
    lookups: &mut [Lookup],
) -> Result<bool, QueryError> {
    let from = other(side);
    let mut ids: Vec<&str> = lookups.iter().map(|l| l.id(files, from)).collect();
    ids.sort_unstable();
    ids.dedup();
    let Some(held_there) = meaning::held_in(q, sides, side, &ids)? else {
        return Ok(false);
    };
    for lookup in lookups {
        lookup.held = held_there.contains(lookup.id(files, from));
    }
    Ok(true)
}

/// Marks the system as holding a change: one of `system.json`'s entries. They are Level 0 and 1
/// themselves, so nothing between them and the system is marked.
fn mark_system(parents: &mut Vec<ParentDiff>) {
    match parents.first_mut() {
        Some(p) if p.at == ParentRef::System => p.contains_changes = true,
        _ => parents.insert(
            0,
            ParentDiff {
                at: ParentRef::System,
                counts: ChangeCounts::default(),
                files: FileCounts::default(),
                contains_changes: true,
            },
        ),
    }
}

/// The container of each file, by side: of the changed files, then of those only marked for an
/// annotation.
struct Places<'p>(Vec<[Option<&'p str>; 2]>);

impl<'p> Places<'p> {
    fn of(files: &[ComparedFile], annotated: &[Annotated], sides: Sides<'p>) -> Self {
        let paths = files.iter().map(|f| f.path.as_str());
        Places(
            paths
                .chain(annotated.iter().map(|a| a.path.as_str()))
                .map(|path| [COMPARE, BASE].map(|side| sides.meaning(side).container_of(path)))
                .collect(),
        )
    }
}

/// Why the working tree's files may differ from a commit's without anyone having edited them.
fn worktree_problem(handle: &ReaderHandle) -> Result<Option<Problem>, QueryError> {
    // An attributes file too large to read may well set one.
    let filters = match handle.worktree_filters_active() {
        Ok(active) => active,
        Err(crate::git_reader::Error::TooLarge { .. }) => true,
        Err(e) => return Err(e.into()),
    };
    let sparse = handle.worktree_is_sparse()?;
    Ok((filters || sparse).then_some(Problem::WorktreeNotAsCommitted { filters, sparse }))
}

/// A container (`None`: unassigned) and a directory in it.
type Dir<'a> = (Option<&'a str>, &'a str);

/// The directory `path` is in, `""` for the root.
fn dir_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// `dir` and every directory above it, the root last.
fn up_from(dir: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dir), |d| (!d.is_empty()).then(|| dir_of(d)))
}

/// The nearest directory that holds both `a` and `b`, either of which it may be.
fn shared_dir<'a>(a: &'a str, b: &str) -> &'a str {
    up_from(a).find(|d| is_above(d, b)).unwrap_or("")
}

/// Whether `dir` is `under` or above it.
fn is_above(dir: &str, under: &str) -> bool {
    under
        .strip_prefix(dir)
        .is_some_and(|rest| dir.is_empty() || rest.is_empty() || rest.starts_with('/'))
}

/// The changes under one place: its definitions and its files.
#[derive(Debug, Clone, Copy, Default)]
struct Under {
    nodes: ChangeCounts,
    files: FileCounts,
}

impl Under {
    fn add(&mut self, other: &Under) {
        self.nodes.add(&other.nodes);
        self.files.add(&other.files);
    }
}

/// Counts changes under directories, containers and the system. Changes are gathered by the one
/// or two directories they are in first, so a deep path is walked once per directory, not once
/// per definition.
#[derive(Default)]
struct Tally<'a> {
    total: Under,
    by_dirs: HashMap<(Dir<'a>, Option<Dir<'a>>), Under>,
}

impl<'a> Tally<'a> {
    /// Counts one change in `places`: where it is on each side it is on.
    fn count(&mut self, change: NodeChange, places: [Option<Dir<'a>>; 2]) {
        self.total.nodes.count(change);
        if let Some(under) = self.at(places) {
            under.nodes.count(change);
        }
    }

    /// Counts one file in `places`: where it is on each side it is on.
    fn count_file(&mut self, file: &FileCounts, places: [Option<Dir<'a>>; 2]) {
        self.total.files.add(file);
        if let Some(under) = self.at(places) {
            under.files.add(file);
        }
    }

    fn at(&mut self, places: [Option<Dir<'a>>; 2]) -> Option<&mut Under> {
        let at = match places {
            [Some(a), Some(b)] if a != b => (a, Some(b)),
            [Some(a), _] | [None, Some(a)] => (a, None),
            [None, None] => return None,
        };
        Some(self.by_dirs.entry(at).or_default())
    }

    /// The marks on the system, each container and each directory, in that order.
    fn parents(&self, budget: &mut Budget) -> Result<Vec<ParentDiff>, TooLarge> {
        let size = std::mem::size_of::<ParentDiff>();
        let mut containers: HashMap<Option<&str>, Under> = HashMap::new();
        // By length first, so the longest left is never above another one left. With each
        // directory's changes, the ones to take off again: a move is counted from both its
        // places, and so twice from the nearest directory that holds both. A file is at one path,
        // so it is never one of those.
        let mut left: BTreeMap<(usize, Dir<'_>), (Under, ChangeCounts)> = BTreeMap::new();
        for (&((container, dir), second), counts) in &self.by_dirs {
            containers.entry(container).or_default().add(counts);
            left.entry((dir.len(), (container, dir)))
                .or_default()
                .0
                .add(counts);
            let Some((to, to_dir)) = second else {
                continue;
            };
            left.entry((to_dir.len(), (to, to_dir)))
                .or_default()
                .0
                .add(counts);
            if to == container {
                let both = shared_dir(dir, to_dir);
                left.entry((both.len(), (to, both)))
                    .or_default()
                    .1
                    .add(&counts.nodes);
            } else {
                containers.entry(to).or_default().add(counts);
            }
        }
        // Each directory once: its total is complete when it comes, and goes to the one above.
        let mut dirs: Vec<(Dir<'_>, Under)> = Vec::new();
        while let Some(((_, (container, dir)), (mut counts, twice))) = left.pop_last() {
            budget.spend(size + container.map_or(0, str::len) + dir.len())?;
            counts.nodes.take_off(&twice);
            if !dir.is_empty() {
                let above = dir_of(dir);
                left.entry((above.len(), (container, above)))
                    .or_default()
                    .0
                    .add(&counts);
            }
            dirs.push(((container, dir), counts));
        }
        let mut out = Vec::new();
        let mut push = |at: ParentRef, under: Under| {
            out.push(ParentDiff {
                at,
                contains_changes: under.nodes.any_change() || under.files.any_change(),
                counts: under.nodes,
                files: under.files,
            })
        };
        let name = |container: Option<&str>| container.unwrap_or(UNASSIGNED).to_owned();
        if !containers.is_empty() {
            budget.spend(size)?;
            push(ParentRef::System, self.total);
        }
        let mut containers: Vec<_> = containers.into_iter().collect();
        containers.sort_unstable_by_key(|&(c, _)| c.unwrap_or(UNASSIGNED));
        for (container, counts) in containers {
            budget.spend(size + container.map_or(0, str::len))?;
            let id = name(container);
            push(ParentRef::Container { id }, counts);
        }
        dirs.sort_unstable_by_key(|&((c, d), _)| (c.unwrap_or(UNASSIGNED), d));
        for ((container, dir), counts) in dirs {
            push(
                ParentRef::Group {
                    container: name(container),
                    dir: dir.to_owned(),
                },
                counts,
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// A smaller diff budget for this thread's tests.
        pub(crate) static BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
        /// A smaller reading budget for this thread's tests, and what the last diff had read.
        pub(crate) static READ_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
        pub(crate) static LAST_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// What the last diff's budget had counted when it stopped.
        pub(crate) static LAST_SPEND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// How many ids were looked up to mark what is around changes whose parents differ from
        /// side to side, and how many names of renamed definitions a word was held against.
        pub(crate) static IDS_COUNTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(crate) static NAMES_TRIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// How many bytes of ids and signatures were read to set names aside in them.
        pub(crate) static TEXT_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Run after each batch of files, outside any transaction.
        pub(crate) static AFTER_BATCH: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn count_id() {
        IDS_COUNTED.with(|n| n.set(n.get() + 1));
    }

    pub(super) fn count_name() {
        NAMES_TRIED.with(|n| n.set(n.get() + 1));
    }

    pub(super) fn count_text(text: &str) {
        TEXT_READ.with(|n| n.set(n.get() + text.len()));
    }

    pub(super) fn after_batch() {
        AFTER_BATCH.with(|f| {
            if let Some(f) = f.borrow_mut().as_mut() {
                f();
            }
        });
    }

    #[test]
    fn directories_above() {
        assert_eq!(up_from("a/b").collect::<Vec<_>>(), ["a/b", "a", ""]);
        assert_eq!(up_from("").collect::<Vec<_>>(), [""]);
        assert!(is_above("", "a/b") && is_above("a", "a/b") && is_above("a/b", "a/b"));
        assert_eq!(shared_dir("a/b/c", "a/bc"), "a");
        assert_eq!(shared_dir("a/b", "a/b/c"), "a/b");
        assert_eq!(shared_dir("a", "b"), "");
        assert!(!is_above("a/b", "a") && !is_above("a", "ab") && !is_above("a", ""));
    }
}
