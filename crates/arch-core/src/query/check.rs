//! [`Query::check`]: a ticket's plan held against what changed since the base. The answer's types,
//! which plan a check uses, and the lists within their bounds. What a check is measured against is
//! in [`inputs`], what became of each planned id in [`plan`], what changed that no plan names in
//! [`changes`], and whose lines were edited in [`lines`].

mod changes;
mod inputs;
mod lines;
mod plan;

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::Serialize;

use crate::git_reader::Source;
use crate::schema::{TicketKind, TicketRecord};
use crate::tickets::TICKETS_DIR;

use super::diff::{
    self, ChangedField, DeclaredChange, DeclaredGap, Diff, FileStatus, NodeChange, NodeDiff,
    NodeSide, NotComparable, SystemRef,
};
use super::meaning::{Meaning, SYSTEM_FILE};
use super::validate::doubt::Doubts;
use super::validate::{
    self, Compared, DoubtReason, Missing, RenamedTo, UnreadSource, Validation, max_bytes,
    max_findings,
};
use super::views::held_in;
use super::{Capped, Change, Pair, Problem, Query, QueryError};
use changes::FileFound;
pub use inputs::{
    BaseCommit, BranchFrom, CheckInputs, DefaultBranch, KeyFrom, KeyPatternUsed, TicketKeyInput,
    check_inputs,
};
use lines::Lines;
use plan::{Entries, Hidden, Judge, Planned, Verdict};

/// Whether the two sides were compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum Comparison {
    /// They were.
    Compared,
    /// The base is the commit the source was indexed from, so nothing can differ: the branch is
    /// merged, or it is its own default branch ([`CheckInputs::default_branch`] says which was used).
    SameCommit,
    /// There is no base. Nothing is known of what changed, and every plan entry is unsure.
    NoBase {
        /// Why.
        message: String,
    },
    /// The diff was refused, or git could not read it. As for `no_base`.
    NotCompared {
        /// Why, as [`Query::diff`] would say it.
        message: String,
    },
}

/// Whether there is a plan to check against. Without one, every change counts as not planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TicketState {
    /// There is.
    Planned,
    /// No key was given, and the branch name holds none.
    NoKey,
    /// No record is named for the key. One whose id is not its file name does not count: it is in
    /// [`Check::misnamed`].
    NotFound,
    /// The record has no plan, or a plan that names nothing.
    NoPlan,
    /// The record is an epic, which holds no plan.
    Epic,
    /// The record cannot be used: its error is in [`Validation::files`].
    Unusable,
    /// There is no such record among those read, and some were not read
    /// ([`Problem::TooManyFiles`]).
    NotRead,
}

/// Whether the changed lines were compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LineCheck {
    /// In every file that both sides have.
    Compared,
    /// Not in all of them: [`Check::not_by_line`] has the others.
    Partly,
    /// In none, because the two sides were not compared.
    NotCompared,
}

/// Why the lines of a changed file were not compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LineGap {
    /// The check had too little left of what it may spend on all files together.
    WorkLimit,
    /// This file alone would take too much work ([`LineChanges::WholeFile`]).
    ///
    /// [`LineChanges::WholeFile`]: crate::git_reader::LineChanges::WholeFile
    TooCostly,
    /// One side is binary.
    Binary,
    /// The file in the working tree is not the one that was indexed, or cannot be read. Index it again.
    ChangedOnDisk,
    /// Git could not read one side.
    Unreadable,
    /// A list does not hold it, though there is a file.
    NotIndexed,
}

/// Which part of a plan an entry is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanPart {
    /// `nodes`: a definition or an entry of `system.json`.
    Node,
    /// `flows`.
    Flow,
}

/// What became of a plan entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanOutcome {
    /// It was not done.
    NotBuilt,
    /// It cannot be said; [`PlanEntry::unsure`] says why.
    Unsure,
    /// Something was done to it, and not what was planned: one to modify was renamed, say.
    BuiltAnotherWay,
    /// It was done.
    Built,
}

/// What happened to a planned id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Happened {
    /// It is new.
    Added,
    /// It changed, by more than its annotation. For a definition, [`PlanEntry::places`] says what.
    Modified,
    /// Only its annotation changed.
    Annotated,
    /// It is in another file, and the same.
    Moved,
    /// It is the same, and something declared under it changed, if only its annotation.
    ContainsChanges,
    /// The diff finds it the same, and lines of it, or of something in it, were edited: a comment, or
    /// the layout. This is weaker than all of the above.
    Touched,
    /// It was there, and one more copy of it came.
    CopyAdded,
    /// One of its copies went, and it is still there.
    CopyRemoved,
    /// It has another id: [`PlanEntry::renamed`] has both.
    Renamed,
    /// It is gone.
    Removed,
    /// It is there on both sides, and no difference was found.
    Unchanged,
    /// Neither side has it. For one to modify or remove, the id may be mistyped.
    NotThere,
}

/// Why something cannot be said for certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UnsureReason {
    /// There is no base to compare with.
    NoBase,
    /// The two sides were not compared.
    NotCompared,
    /// Its file changed and the changed lines were not compared: a comment in it may have changed.
    LinesNotCompared,
    /// It is the same, and the only edits on its lines are also on those of a definition that changed:
    /// a brace that moved, say, or a comment next to it.
    SharedLines,
    /// It is the same, and the only edits on its lines also changed how lines end, or may have: one over
    /// lines that end in different ways counts too, such as the last two of a file with no final newline.
    LineEndings,
    /// The working tree is a sparse checkout, so a file that is not there may not be deleted.
    SparseCheckout,
    /// One list has the id, the other has not, and no changed file says why: the two may have been
    /// indexed by different pack versions.
    IndexMismatch,
    /// It is the same, and something declared under it cannot be compared.
    MembersNotComparable,
    /// A second flow with an id that is taken was left out, and it may be this one's.
    DuplicateFlow,
    /// The `.arch` file that declares it on one side cannot be used on the other.
    MeaningUnreadable,
    /// The `.arch` file that declares it on one side was not read on the other, past the limits.
    MeaningLeftOut,
    /// An `.arch` file that may declare it cannot be used.
    MeaningMayHaveMoved,
    /// As [`DoubtReason::SystemFile`].
    SystemFile,
    /// As [`DoubtReason::PackFailed`].
    PackFailed,
    /// As [`DoubtReason::NotIndexed`].
    NotIndexed,
    /// As [`DoubtReason::Flagged`].
    Flagged,
    /// As [`DoubtReason::PackVersion`].
    PackVersion,
    /// As [`DoubtReason::MayHaveMoved`].
    MayHaveMoved,
    /// As [`DoubtReason::NotChecked`].
    NotChecked,
}

impl From<DoubtReason> for UnsureReason {
    fn from(reason: DoubtReason) -> Self {
        match reason {
            DoubtReason::SystemFile => UnsureReason::SystemFile,
            DoubtReason::PackFailed => UnsureReason::PackFailed,
            DoubtReason::NotIndexed => UnsureReason::NotIndexed,
            DoubtReason::Flagged => UnsureReason::Flagged,
            DoubtReason::PackVersion => UnsureReason::PackVersion,
            DoubtReason::MayHaveMoved => UnsureReason::MayHaveMoved,
            DoubtReason::NotChecked => UnsureReason::NotChecked,
        }
    }
}

impl From<NotComparable> for UnsureReason {
    fn from(reason: NotComparable) -> Self {
        DoubtReason::from(reason).into()
    }
}

impl From<DeclaredGap> for UnsureReason {
    fn from(gap: DeclaredGap) -> Self {
        match gap {
            DeclaredGap::Unreadable => UnsureReason::MeaningUnreadable,
            DeclaredGap::LeftOut => UnsureReason::MeaningLeftOut,
            DeclaredGap::MayHaveMoved => UnsureReason::MeaningMayHaveMoved,
        }
    }
}

/// Why something cannot be said for certain, and the file behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Unsure {
    /// Why.
    pub reason: UnsureReason,
    /// The file it is about, when one is known.
    pub path: Option<String>,
}

/// The same, before it is written out.
type Why<'d> = (UnsureReason, Option<&'d str>);

impl Unsure {
    fn of((reason, path): Why<'_>) -> Self {
        Unsure {
            reason,
            path: path.map(str::to_owned),
        }
    }
}

/// One renamed definition, by both its ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlanRename {
    /// Its id at the base.
    pub base_id: String,
    /// Its id now, its file, and what says that the two are one definition.
    pub to: RenamedTo,
}

/// One place where a planned definition changed, or cannot be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlanPlace {
    /// The file it is in, or was.
    pub path: String,
    /// What happened to it there.
    pub change: NodeChange,
    /// What differs there. It may be only the annotation.
    pub fields: Vec<ChangedField>,
}

/// One entry of the ticket's plan, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlanEntry {
    /// The id as planned.
    pub id: String,
    /// Which part of the plan it is in.
    pub part: PlanPart,
    /// What was planned.
    pub planned: Change,
    /// What became of it.
    pub outcome: PlanOutcome,
    /// What happened to the id; `None` when that is not known.
    pub happened: Option<Happened>,
    /// Where the definition changed, by path: more than one when several files declare the id. At
    /// most 16. Empty for a flow, an entry of `system.json`, and one that was only touched.
    pub places: Capped<PlanPlace>,
    /// When it was renamed, or is the new name of something renamed: both ids, once for each place,
    /// at most 16.
    pub renamed: Capped<PlanRename>,
    /// Why nothing certain can be said, for [`PlanOutcome::Unsure`].
    pub unsure: Option<Unsure>,
}

/// Something that changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "what",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum Changed {
    /// A definition.
    Node {
        /// What happened to it, as [`Query::diff`] says it.
        node: Box<NodeDiff>,
        /// Whether it is inside a definition that the plan names and that was added, removed or
        /// renamed. It is listed all the same, since nobody planned it by name.
        under_planned: bool,
    },
    /// A definition that the diff finds the same and whose lines were edited, by a comment, say.
    Touched {
        /// The definition, on the side asked about.
        node: Box<NodeSide>,
    },
    /// A flow.
    Flow {
        /// Its id.
        id: String,
        /// What happened to it.
        change: DeclaredChange,
        /// The file that declares it, or did.
        file: Option<String>,
    },
    /// An entry of `system.json`.
    System {
        /// Which one.
        at: SystemRef,
        /// What happened to it.
        change: DeclaredChange,
        /// Whether it is a relation and the plan names one of its ends. A relation has no id, so no
        /// plan can name it.
        under_planned: bool,
    },
    /// An annotation on an id that neither list holds, such as a container's, or one that cannot be
    /// compared. Any other changed annotation is a change to its definition.
    Annotation {
        /// The id it is about.
        id: String,
        /// What happened to it.
        change: DeclaredChange,
        /// The file it is in, or was.
        file: Option<String>,
    },
}

/// A change the plan does not name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Unplanned {
    /// The change.
    pub changed: Changed,
    /// Why it may be no change at all, if so.
    pub unsure: Option<Unsure>,
}

/// A changed file whose lines were not compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NotByLine {
    /// The file, repository-relative.
    pub path: String,
    /// Why.
    pub reason: LineGap,
}

/// A changed source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CheckedFile {
    /// The file, repository-relative.
    pub path: String,
    /// What happened to it.
    pub change: FileStatus,
    /// Why what is said of it is not certain, if so.
    pub unsure: Option<Unsure>,
}

/// A ticket record whose key is not its file name. It is never used as that ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MisnamedRecord {
    /// The file, repository-relative.
    pub path: String,
    /// The first 100 characters of the key in it.
    pub key: String,
}

/// How much was found, whatever the lists were cut to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CheckSummary {
    /// Plan entries that were built.
    pub built: u64,
    /// Those of them that were only touched ([`Happened::Touched`]).
    pub built_touched: u64,
    /// Those built another way than planned.
    pub built_another_way: u64,
    /// Those not built.
    pub not_built: u64,
    /// Those of which it cannot be said.
    pub unsure: u64,
    /// Changes the plan does not name, those in doubt and those only touched included.
    pub unplanned: u64,
    /// Those of them that were only touched ([`Changed::Touched`]).
    pub unplanned_touched: u64,
    /// Those of them that may be no change.
    pub unplanned_in_doubt: u64,
    /// Changed source files that show no changed definition or could not be fully compared.
    pub files: u64,
    /// Those of them that could not be fully compared.
    pub files_in_doubt: u64,
    /// Changed files whose lines were not compared.
    pub not_by_line: u64,
    /// Files with new code that no container claims. 0 when that is not known
    /// ([`Check::unassigned`] is then `None`).
    pub unassigned: u64,
    /// Those of them whose code may not be new.
    pub unassigned_in_doubt: u64,
    /// Source files that are not in the list and may have changed.
    pub not_indexed: u64,
    /// Misnamed ticket records.
    pub misnamed: u64,
}

/// A ticket's plan held against what changed, with the validation report. It says nothing of what
/// should block: a caller decides on [`Check::summary`], [`Check::comparison`], [`Check::ticket`],
/// [`Check::lines`], [`Check::skipped_paths`], [`Check::changed_links`], [`Check::worktree`],
/// [`CheckInputs::config_problem`] and [`Validation::summary`], never on the length of a
/// list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Check {
    /// What it was measured against.
    pub inputs: CheckInputs,
    /// Whether the two sides were compared.
    pub comparison: Comparison,
    /// Whether there is a plan.
    pub ticket: TicketState,
    /// Whether the changed lines were compared, which only tells what was touched.
    pub lines: LineCheck,
    /// The exact counts.
    pub summary: CheckSummary,
    /// Whether everything was compared, read and listed, as far as a check can tell: it does not cover
    /// what "Checks" in the [module docs](crate::query) says that it cannot tell. `false` when `comparison` says that nothing
    /// was; when anything is unsure, in doubt or not indexed; when a list was cut; when an `.arch`
    /// file on either side cannot be used or was not read; when the working tree may differ from a
    /// commit's on its own (`worktree`); when the list was indexed from another commit than
    /// [`CheckInputs::head`]; when a path is not UTF-8 or too long; when a
    /// symbolic link changed; when [`Validation::complete`] is `false`; and when the lines of some file
    /// were not compared.
    pub complete: bool,
    /// The plan's entries, each once: those not built first, then unsure, built another way and
    /// built.
    pub plan: Capped<PlanEntry>,
    /// Built, not planned: every change whose id, either one for a rename, is nowhere in the plan, and
    /// every copy of a planned id that came besides the one to add, or went and was not to be removed. A
    /// type that only contains
    /// changes is not here. After those that are certain come those in doubt, and then the definitions
    /// that were only touched, as many as still fit. Among those is a copy of a planned id when another
    /// copy of it was added or changed.
    pub unplanned: Capped<Unplanned>,
    /// Changed source files that show no changed definition, such as one with only a new import, and
    /// all that could not be fully compared: such a file may hold more than the definitions shown.
    pub files: Capped<CheckedFile>,
    /// Changed files whose lines were not compared, and why. What changed in one is in the other lists
    /// all the same, except which definitions were only touched.
    pub not_by_line: Capped<NotByLine>,
    /// Unassigned code: files that are new or have a new definition, and that no container claims.
    /// `None` when that is not known, because there is no diff or `system.json` cannot be used.
    pub unassigned: Option<Capped<CheckedFile>>,
    /// Source files that are not in the list, such as one too large to index, unless the base is
    /// known to hold the same.
    pub not_indexed: Capped<String>,
    /// When a planned id is on neither side: every source file that was not fully read, by path. An id
    /// that is said not to be there may still be in one of these, as for
    /// [`Validation::unread_sources`].
    pub unread_sources: Capped<UnreadSource>,
    /// Source files not looked at for that because
    /// [`MAX_VALIDATION_READ_BYTES`](super::MAX_VALIDATION_READ_BYTES) was spent.
    pub unchecked_sources: u64,
    /// Ticket records whose key is not their file name.
    pub misnamed: Capped<MisnamedRecord>,
    /// Changed files that no pack claims, as [`Diff::other_files`].
    pub other_files: Option<u64>,
    /// Changed symbolic links and submodules, which are never read, as [`Diff::changed_links`].
    pub changed_links: Option<u64>,
    /// Paths left out because they are not UTF-8 or longer than 4,096 bytes: changed ones between two
    /// commits; without such a comparison, all those of both sides, so one on both counts twice.
    pub skipped_paths: u64,
    /// With the working tree, why its files may differ from a commit's with nobody having edited
    /// them ([`Problem::WorktreeNotAsCommitted`]).
    pub worktree: Option<Problem>,
    /// What [`Query::validate`] says of the same two sides.
    pub validation: Validation,
}

/// Whether there is a plan for `key`, and the record that holds it.
fn ticket<'m>(meaning: &'m Meaning, key: Option<&str>) -> (TicketState, Option<&'m TicketRecord>) {
    let Some(key) = key else {
        return (TicketState::NoKey, None);
    };
    let Some(record) = meaning.tickets.get(key) else {
        let path = format!("{TICKETS_DIR}/{key}.json");
        let state = if meaning.file_errors.iter().any(|e| e.path == path) {
            TicketState::Unusable
        } else if meaning.files_left_out > 0 {
            TicketState::NotRead
        } else {
            TicketState::NotFound
        };
        return (state, None);
    };
    if record.kind == TicketKind::Epic {
        return (TicketState::Epic, None);
    }
    // A plan that names nothing would otherwise be one that any change meets.
    match Planned::of(Some(record)).is_empty() {
        true => (TicketState::NoPlan, None),
        false => (TicketState::Planned, Some(record)),
    }
}

/// The source's files that a pack would claim and its list lacks.
fn unlisted(doubts: &Doubts) -> impl Iterator<Item = &str> {
    let unread = doubts.unread.iter();
    let unlisted = unread.filter(|f| f.reason == NotComparable::NotIndexed);
    unlisted.map(|f| f.path.as_str())
}

/// Those of them that are new or changed and that the diff does not have. Between two commits git
/// names every changed file, so there are none; the working tree's list says nothing of a file that
/// it lacks.
fn unseen<'a>(
    q: &Query<'_>,
    pair: &Pair,
    doubts: &'a Doubts,
    diff: &Diff,
) -> Result<Vec<FileFound<'a>>, QueryError> {
    let Some(base) = pair.base.as_ref() else {
        return Ok(Vec::new());
    };
    let changed: HashSet<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    let paths: Vec<&str> = unlisted(doubts).filter(|p| !changed.contains(p)).collect();
    let (None, Source::Commit(commit)) = (&pair.compare.state.commit, base.source()?) else {
        return Ok(Vec::new());
    };
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let same = q.handle.same_as_commit(commit, &paths)?;
    let found = paths.into_iter().zip(same).filter_map(|(path, same)| {
        let change = match same {
            Some(true) => return None,
            Some(false) => FileStatus::Modified,
            None => FileStatus::Added,
        };
        let why = Some((UnsureReason::NotIndexed, None));
        Some(FileFound { path, change, why })
    });
    Ok(found.collect())
}

/// Makes the lists within their bounds. Each counts everything, and stops at the first that does not
/// fit.
struct Room {
    left: usize,
    /// Whether everything was listed.
    all: bool,
}

impl Room {
    fn list<S, T>(
        &mut self,
        all: Vec<S>,
        text: impl Fn(&S) -> usize,
        make: impl Fn(S) -> T,
    ) -> Capped<T> {
        let mut out = Capped::new();
        let total = all.len() as u64;
        self.append(&mut out, all, total, text, make);
        out
    }

    /// Lists `more` after what `out` has, of which there are `total`.
    fn append<S, T>(
        &mut self,
        out: &mut Capped<T>,
        more: Vec<S>,
        total: u64,
        text: impl Fn(&S) -> usize,
        make: impl Fn(S) -> T,
    ) {
        let whole = out.items.len() as u64 == out.total;
        let most = max_findings() - out.items.len();
        for item in more.into_iter().take(if whole { most } else { 0 }) {
            let bytes = std::mem::size_of::<T>() + text(&item);
            if bytes > self.left {
                break;
            }
            self.left -= bytes;
            out.items.push(make(item));
        }
        out.total += total;
        self.all &= out.items.len() as u64 == out.total;
    }

    fn files(&mut self, all: Vec<FileFound<'_>>) -> Capped<CheckedFile> {
        let make = |f: FileFound<'_>| CheckedFile {
            path: f.path.to_owned(),
            change: f.change,
            unsure: f.why.map(Unsure::of),
        };
        self.list(all, |f| f.path.len(), make)
    }
}

/// How many of `all` are in doubt.
fn in_doubt<T>(all: &[T], doubt: impl Fn(&T) -> bool) -> u64 {
    all.iter().filter(|x| doubt(x)).count() as u64
}

/// The check of `pair`, whose base list is there when `inputs` found a base. `None` when a list moved
/// while it ran.
pub(super) fn check(
    q: &mut Query<'_>,
    pair: &Pair,
    inputs: &CheckInputs,
) -> Result<Option<Check>, QueryError> {
    let source = &pair.compare;
    let meaning = &*source.meaning;
    let base_meaning = pair.base.as_ref().map(|b| &*b.meaning);
    let key = inputs.key.as_ref().map(|k| k.key.as_str());
    let (state, record) = ticket(meaning, key);
    let planned = Planned::of(record);

    let Some(missing) = Missing::find(q, pair)? else {
        return Ok(None);
    };
    let Some(compared) = Compared::of(q, pair)? else {
        return Ok(None);
    };
    let (comparison, diff) = match (&compared, &inputs.base) {
        (Compared::Diff(Ok(diff)), BaseCommit::Found { commit })
            if source.state.commit.as_ref() == Some(commit) =>
        {
            (Comparison::SameCommit, Some(diff))
        }
        (Compared::Diff(Ok(diff)), _) => (Comparison::Compared, Some(diff)),
        (Compared::Diff(Err(message)), _) => {
            let message = message.clone();
            (Comparison::NotCompared { message }, None)
        }
        (_, base) => {
            let message = match base {
                BaseCommit::Missing { message } => message.clone(),
                BaseCommit::Found { commit } => format!("{commit} was not compared"),
            };
            (Comparison::NoBase { message }, None)
        }
    };

    // Which list holds each planned id. An id that neither has is looked for in the files that were
    // not fully read, together with the missing ones: each search goes through all of those files.
    let ids = planned.node_ids();
    let mut held = [HashSet::new(), HashSet::new()];
    if diff.is_some() {
        for (held, side) in held.iter_mut().zip([pair.base.as_ref(), Some(source)]) {
            let Some(side) = side else { continue };
            let Some(found) = held_in(q, side, &ids)? else {
                return Ok(None);
            };
            *held = found;
        }
    }
    let sides = [base_meaning.unwrap_or(meaning), meaning];
    let entries = Entries::of(&planned, sides, &held);
    let absent: Vec<&str> = match diff {
        None => Vec::new(),
        Some(_) => ids
            .iter()
            .copied()
            .filter(|id| !held.iter().any(|h| h.contains(id)))
            .filter(|id| !entries.has(id))
            .collect(),
    };
    let asked: Vec<&str> = missing.ids.iter().chain(&absent).copied().collect();
    let Some(doubts) = Doubts::find(q, pair, &asked)? else {
        return Ok(None);
    };
    let validation = validate::report(q, pair, &missing, compared.as_ref(), &doubts)?;

    let is_worktree = source.state.commit.is_none();
    let worktree = match is_worktree {
        true => diff::worktree_problem(q.handle)?,
        false => None,
    };
    let is_sparse = |p: &Problem| matches!(p, Problem::WorktreeNotAsCommitted { sparse: true, .. });
    let sparse = worktree.as_ref().is_some_and(is_sparse);

    let unseen = match diff {
        Some(diff) => unseen(q, pair, &doubts, diff)?,
        None => Vec::new(),
    };
    let lines = match diff {
        Some(diff) => lines::compare(q, pair, diff, &planned)?,
        None => Some(Lines::default()),
    };
    let Some(mut lines) = lines else {
        return Ok(None);
    };
    for file in unseen.iter().filter(|f| f.change == FileStatus::Modified) {
        lines.left_out.insert(file.path, LineGap::NotIndexed);
    }
    let hidden = Hidden {
        sparse,
        unseen: unseen.first().map(|f| f.path),
    };
    let mut summary = CheckSummary::default();
    let verdicts = match diff {
        None => {
            let reason = match comparison {
                Comparison::NoBase { .. } => UnsureReason::NoBase,
                _ => UnsureReason::NotCompared,
            };
            planned.each(|_| Verdict::unsure(reason, None))
        }
        Some(diff) => {
            let found = absent.iter().zip(&doubts.of[missing.ids.len()..]);
            let doubted = found.filter_map(|(&id, doubt)| {
                let (reason, path) = doubt.as_ref()?;
                Some((id, ((*reason).into(), Some(&**path))))
            });
            let judge = Judge::new(
                q, source, diff, &planned, &entries, &held, sides, hidden, &lines, doubted,
            )?;
            let Some(judge) = judge else {
                return Ok(None);
            };
            planned.each(|entry| judge.verdict(entry))
        }
    };
    for (_, verdict) in &verdicts {
        *match verdict.outcome {
            PlanOutcome::NotBuilt => &mut summary.not_built,
            PlanOutcome::Unsure => &mut summary.unsure,
            PlanOutcome::BuiltAnotherWay => &mut summary.built_another_way,
            PlanOutcome::Built => &mut summary.built,
        } += 1;
        let is_built = verdict.outcome == PlanOutcome::Built;
        let only_touched = verdict.happened == Some(Happened::Touched);
        summary.built_touched += u64::from(is_built && only_touched);
    }
    let mut room = Room {
        left: max_bytes(),
        all: true,
    };
    let whole = verdicts.iter().all(|(_, v)| v.is_whole());
    let plan = room.list(verdicts, |(at, v)| v.bytes(at), |(at, v)| v.entry(at));

    let found = diff.map_or(Vec::new(), |d| {
        changes::unplanned(d, &planned, &entries, sparse)
    });
    summary.unplanned = found.len() as u64;
    summary.unplanned_in_doubt = in_doubt(&found, |(_, why)| why.is_some());
    let mut unplanned = room.list(
        found,
        |(found, why)| found.bytes() + why.and_then(|(_, path)| path).map_or(0, str::len),
        |(found, why)| Unplanned {
            changed: found.make(),
            unsure: why.map(Unsure::of),
        },
    );
    let mut found = diff.map_or(Vec::new(), |d| changes::quiet_files(d, sparse));
    found.extend(unseen.iter().copied());
    found.sort_by_key(|f| f.path);
    summary.files = found.len() as u64;
    summary.files_in_doubt = in_doubt(&found, |f| f.why.is_some());
    let files = room.files(found);
    let found: Vec<_> = lines.left_out.iter().collect();
    summary.not_by_line = found.len() as u64;
    let not_by_line = room.list(
        found,
        |(path, _)| path.len(),
        |(&path, &reason)| NotByLine {
            path: path.to_owned(),
            reason,
        },
    );
    let claims_known = meaning.unusable(SYSTEM_FILE).is_none();
    let found = diff
        .filter(|_| claims_known)
        .map(|d| changes::unassigned(d, &unseen, meaning));
    let unassigned = found.map(|found| {
        summary.unassigned = found.len() as u64;
        summary.unassigned_in_doubt = in_doubt(&found, |f| f.why.is_some());
        room.files(found)
    });
    // Without a diff nothing says which of them changed, so all of them are listed.
    let changed: Option<HashSet<&str>> = diff.map(|d| {
        let in_diff = d.files.iter().map(|f| f.path.as_str());
        in_diff.chain(unseen.iter().map(|f| f.path)).collect()
    });
    let may_have_changed = |p: &&str| changed.as_ref().is_none_or(|c| c.contains(p));
    let found: Vec<&str> = unlisted(&doubts).filter(may_have_changed).collect();
    summary.not_indexed = found.len() as u64;
    let not_indexed = room.list(found, |path| path.len(), str::to_owned);
    let (found, unchecked_sources) = match absent.is_empty() {
        true => (Vec::new(), 0),
        false => (doubts.unread.iter().collect(), doubts.unchecked),
    };
    let unread_sources = room.list(
        found,
        |f| f.path.len(),
        |f| UnreadSource {
            path: f.path.clone(),
            reason: f.reason,
        },
    );
    let found: Vec<_> = meaning.misnamed.iter().collect();
    summary.misnamed = found.len() as u64;
    let misnamed = room.list(
        found,
        |r| r.path.len() + r.key.len(),
        |r| MisnamedRecord {
            path: r.path.clone(),
            key: r.key.clone(),
        },
    );

    // Last of all, so that no number of edited comments takes the room of anything else.
    summary.unplanned += lines.touched_total;
    summary.unplanned_touched = lines.touched_total;
    room.append(
        &mut unplanned,
        lines.touched,
        lines.touched_total,
        |node| changes::side_bytes(node) + std::mem::size_of::<NodeSide>(),
        |node| Unplanned {
            changed: Changed::Touched {
                node: Box::new(node),
            },
            unsure: None,
        },
    );
    let line_check = match diff {
        None => LineCheck::NotCompared,
        Some(_) if summary.not_by_line == 0 => LineCheck::Compared,
        Some(_) => LineCheck::Partly,
    };

    let skipped_paths = diff
        .and_then(|d| d.skipped_paths)
        .unwrap_or_else(|| meaning.skipped_paths + base_meaning.map_or(0, |m| m.skipped_paths));
    let meaning_whole = sides
        .iter()
        .all(|m| m.file_errors.is_empty() && m.files_left_out == 0 && m.flows_left_out == 0);
    let changed_links = diff.and_then(|d| d.changed_links);
    let doubtful = summary.unsure
        + summary.unplanned_in_doubt
        + summary.files_in_doubt
        + summary.unassigned_in_doubt
        + validation.summary.steps_in_doubt
        + validation.summary.annotations_in_doubt;
    let complete = room.all
        && whole
        && line_check == LineCheck::Compared
        && unassigned.is_some()
        && doubtful == 0
        && skipped_paths == 0
        && unchecked_sources == 0
        && changed_links.unwrap_or(0) == 0
        && meaning_whole
        && inputs.config_problem.is_none()
        && worktree.is_none()
        && (is_worktree || inputs.head == source.state.commit)
        && validation.complete;
    Ok(Some(Check {
        inputs: inputs.clone(),
        comparison,
        ticket: state,
        lines: line_check,
        summary,
        complete,
        plan,
        unplanned,
        files,
        not_by_line,
        unassigned,
        not_indexed,
        unread_sources,
        unchecked_sources,
        misnamed,
        other_files: diff.and_then(|d| d.other_files),
        changed_links,
        skipped_paths,
        worktree,
        validation,
    }))
}
