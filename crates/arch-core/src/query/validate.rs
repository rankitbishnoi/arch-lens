//! [`Query::validate`]: what in the `.arch` files does not hold. The answer's types, which ids are
//! missing, their new ids from a base list, and the lists within their bounds. Which missing ids
//! may be in a file that could not be read is in [`doubt`].

pub(super) mod doubt;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Serialize;

use super::diff::{self, Diff, NotComparable, RenameLink};
use super::meaning::{Meaning, SYSTEM_FILE};
use super::views::{end_status, held_in};
use super::{
    Capped, EndStatus, MAX_PLANNED_BY, MAX_PROBLEMS, Pair, Problem, Query, QueryError, Snapshots,
};
use doubt::{Doubts, Unsure};

/// The most findings of each kind a [`Validation`] lists.
pub const MAX_FINDINGS: usize = 5_000;

/// The most bytes the lists of a [`Validation`] take. Every finding counts, listed or not.
pub const MAX_VALIDATION_BYTES: usize = 16 << 20;

/// The most bytes of stored files read to tell whether a missing id may be in one that could not be
/// fully read. Past it, an id that a file not looked at may hold is in doubt
/// ([`DoubtReason::NotChecked`]).
pub const MAX_VALIDATION_READ_BYTES: usize = 1 << 30;

/// The most source files in [`Validation::unread_sources`].
pub const MAX_UNREAD_SOURCES: usize = 100;

/// The most new ids given for one missing id.
pub(super) const MAX_RENAMED_TO: usize = 16;

/// An `.arch` file that cannot be used: it does not match its schema, or cannot be read. Only its
/// first error is here, so mending that one can show the next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FileError {
    /// The file, repository-relative.
    pub path: String,
    /// Where in the file, as a JSON Pointer (RFC 6901); empty for the top level. `None` when the
    /// file could not be read or is not UTF-8 text.
    pub pointer: Option<String>,
    /// The field at fault, when there is one.
    pub field: Option<String>,
    /// The line, from 1, when known.
    pub line: Option<u64>,
    /// The column on it, when known.
    pub column: Option<u64>,
    /// What is wrong.
    pub message: String,
}

impl FileError {
    /// Its text, in bytes.
    pub(super) fn bytes(&self) -> usize {
        let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
        self.path.len() + text(&self.pointer) + text(&self.field) + self.message.len()
    }
}

/// A flow step with an end that is not there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BrokenStep {
    /// The file that declares the flow.
    pub file: String,
    /// The flow id.
    pub flow: String,
    /// The step's position in the flow, from 0.
    pub position: u64,
    /// The id it starts at, when that is missing.
    pub from: Option<String>,
    /// The id it goes to, when that is missing.
    pub to: Option<String>,
}

/// An annotation about a node that is not there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OrphanedAnnotation {
    /// The module file it is in.
    pub file: String,
    /// The node id.
    pub id: String,
}

/// A definition that a missing one was renamed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RenamedTo {
    /// The new node id.
    pub id: String,
    /// The file it is in.
    pub path: String,
    /// What says that the two are one definition.
    pub linked_by: RenameLink,
}

/// Why a missing definition may be there all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DoubtReason {
    /// `system.json` cannot be used, and may declare the id.
    SystemFile,
    /// The pack failed on a file that may hold it.
    PackFailed,
    /// A file that may hold it is in the source and not in the list: it could not be read, it was
    /// over the size limit, or it was left out of indexing.
    NotIndexed,
    /// A file that may hold it has a problem, such as a syntax error.
    Flagged,
    /// The file that held it in the base list was stored by another pack version there, which may
    /// give the same code another id.
    PackVersion,
    /// The file that held it in the base list is gone, and a new one with the same name or
    /// namespace cannot be fully read.
    MayHaveMoved,
    /// A file that may hold it was not looked at, because [`MAX_VALIDATION_READ_BYTES`] was spent.
    NotChecked,
}

impl From<NotComparable> for DoubtReason {
    fn from(reason: NotComparable) -> Self {
        match reason {
            NotComparable::PackFailed => DoubtReason::PackFailed,
            NotComparable::NotIndexed => DoubtReason::NotIndexed,
            NotComparable::Flagged => DoubtReason::Flagged,
            NotComparable::PackVersion => DoubtReason::PackVersion,
            NotComparable::MayHaveMoved => DoubtReason::MayHaveMoved,
        }
    }
}

/// Why it cannot be said that a missing id is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Doubt {
    /// Why. When several hold, the first found: `system.json`, then what the diff with the base
    /// says, then the file whose name is in the id, then one that shares its namespace.
    pub reason: DoubtReason,
    /// The file behind it. For a doubt that comes from the diff, the file that held the definition
    /// in the base list.
    pub path: String,
}

/// What is known of an id that a finding names and nothing has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct MissingNode {
    /// What it was renamed to since the base list: one entry for each place it went to, at most
    /// 16. Empty without a base, or when the base does not hold the id either.
    pub renamed_to: Capped<RenamedTo>,
    /// Why it may be there all the same; `None` when nothing says so.
    pub doubt: Option<Doubt>,
    /// Tickets that plan to add it, sorted; at most [`MAX_PLANNED_BY`]. It is missing all the same.
    pub planned_by: Capped<String>,
}

/// Whether new ids were looked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum Renames {
    /// Nothing is missing.
    NotNeeded,
    /// No base list was given.
    NoBase,
    /// The two lists were compared.
    Compared,
    /// The diff was refused, or git could not read it, so no new id is known.
    NotCompared {
        /// Why, as [`Query::diff`] would say it.
        message: String,
    },
}

/// A source file whose definitions are not all known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct UnreadSource {
    /// The file, repository-relative.
    pub path: String,
    /// Why: [`NotComparable::NotIndexed`], [`NotComparable::PackFailed`] or
    /// [`NotComparable::Flagged`].
    pub reason: NotComparable,
}

/// How much was found, whatever the lists were cut to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ValidationSummary {
    /// `.arch` files that cannot be used.
    pub files: u64,
    /// Broken steps.
    pub steps: u64,
    /// Those of them that may not be: every missing end is in doubt.
    pub steps_in_doubt: u64,
    /// Orphaned annotations.
    pub annotations: u64,
    /// Those of them whose id is in doubt.
    pub annotations_in_doubt: u64,
}

/// What in the `.arch` files does not hold. It says nothing of what should block: that is for the
/// caller, who decides on [`Validation::summary`], never on the length of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Validation {
    /// Where the answer comes from.
    pub snapshots: Snapshots,
    /// The exact counts.
    pub summary: ValidationSummary,
    /// Whether everything was looked at and every finding is listed. `false` when a list of
    /// findings or `unread_sources` was cut ([`MAX_FINDINGS`], [`MAX_UNREAD_SOURCES`],
    /// [`MAX_VALIDATION_BYTES`]) or `left_out`,
    /// `unchecked_flows`, `unchecked_sources` or `skipped_paths` is not 0.
    pub complete: bool,
    /// The `.arch` files that cannot be used, by path. What they declare is not checked.
    pub files: Vec<FileError>,
    /// The broken steps, by file, flow and position.
    pub steps: Vec<BrokenStep>,
    /// The orphaned annotations, by file and id.
    pub annotations: Vec<OrphanedAnnotation>,
    /// Every id the listed steps and annotations name as missing.
    pub missing: BTreeMap<String, MissingNode>,
    /// Whether new ids were looked for.
    pub renames: Renames,
    /// When anything is missing: every source file that was not fully read, by path, at most
    /// [`MAX_UNREAD_SOURCES`]. A missing id that carries no doubt may still be in one of these.
    pub unread_sources: Capped<UnreadSource>,
    /// Source files not looked at for that because [`MAX_VALIDATION_READ_BYTES`] was spent.
    pub unchecked_sources: u64,
    /// Files never read because their path is not UTF-8 or longer than 4,096 bytes: any of them may
    /// be source or an `.arch` file.
    pub skipped_paths: u64,
    /// `.arch` files past what one snapshot reads, so not checked ([`Problem::TooManyFiles`]).
    pub left_out: u64,
    /// Flows not checked because an earlier one has their id ([`Problem::DuplicateFlow`]).
    pub unchecked_flows: u64,
    /// What else could not be used as written. A file in `files` is not repeated here.
    pub problems: Capped<Problem>,
}

/// The most findings listed of each kind: [`MAX_FINDINGS`], or less in tests.
pub(super) fn max_findings() -> usize {
    #[cfg(test)]
    if let Some(n) = super::tests::FINDINGS.with(std::cell::Cell::get) {
        return n;
    }
    MAX_FINDINGS
}

/// The most bytes listed: [`MAX_VALIDATION_BYTES`], or less in tests.
pub(super) fn max_bytes() -> usize {
    #[cfg(test)]
    if let Some(n) = super::tests::VALIDATION_BYTES.with(std::cell::Cell::get) {
        return n;
    }
    MAX_VALIDATION_BYTES
}

/// The ids that steps and annotations name and nothing has.
pub(super) struct Missing<'m> {
    /// Each once, sorted.
    pub(super) ids: Vec<&'m str>,
    at: HashMap<&'m str, usize>,
}

impl<'m> Missing<'m> {
    /// Looks up every id the meaning at `pair`'s list names. `None` when the list has moved.
    pub(super) fn find(q: &mut Query<'_>, pair: &'m Pair) -> Result<Option<Self>, QueryError> {
        let meaning = &*pair.compare.meaning;
        let steps = meaning.flows.values().flat_map(|(_, flow)| &flow.steps);
        let mut ids: Vec<&str> = steps
            .flat_map(|s| [s.from.as_str(), s.to.as_str()])
            .chain(meaning.annotations.keys().map(String::as_str))
            .filter(|id| !meaning.system_ids.contains(*id))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let Some(held) = held_in(q, &pair.compare, &ids)? else {
            return Ok(None);
        };
        ids.retain(|id| end_status(meaning, id, held.contains(id)) == EndStatus::Missing);
        let at = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        Ok(Some(Missing { ids, at }))
    }
}

/// The new ids of one missing id, and why it may still be there, as a diff says it.
#[derive(Default)]
struct Told<'d> {
    renamed_to: Vec<(&'d str, &'d str, RenameLink)>,
    doubt: Option<(NotComparable, &'d str)>,
}

/// What `diff` says of the ids in `missing`.
fn told<'d>(missing: &Missing<'_>, diff: &'d Diff) -> HashMap<usize, Told<'d>> {
    let mut out: HashMap<usize, Told<'d>> = HashMap::new();
    for node in &diff.nodes {
        let Some(base) = &node.base else { continue };
        let Some(&at) = missing.at.get(base.id.as_str()) else {
            continue;
        };
        match (&node.compare, node.linked_by, node.reason) {
            (Some(new), Some(link), _) => {
                let to = (new.id.as_str(), new.path.as_str(), link);
                out.entry(at).or_default().renamed_to.push(to);
            }
            (None, _, Some(reason)) => {
                let doubt = &mut out.entry(at).or_default().doubt;
                doubt.get_or_insert((reason, &base.path));
            }
            _ => {}
        }
    }
    for told in out.values_mut() {
        told.renamed_to
            .sort_unstable_by_key(|&(id, path, _)| (id, path));
    }
    out
}

/// The report on `pair`'s list. `None` when a list moved while it ran.
pub(super) fn validate(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Validation>, QueryError> {
    let Some(missing) = Missing::find(q, pair)? else {
        return Ok(None);
    };
    if missing.ids.is_empty() {
        let doubts = Doubts::default();
        return report(q, pair, &missing, Compared::NotNeeded, &doubts).map(Some);
    }
    let Some(compared) = Compared::of(q, pair)? else {
        return Ok(None);
    };
    let Some(doubts) = Doubts::find(q, pair, &missing.ids)? else {
        return Ok(None);
    };
    report(q, pair, &missing, compared.as_ref(), &doubts).map(Some)
}

/// Whether the two lists were compared, with their diff.
#[derive(Debug, Clone, Copy)]
pub(super) enum Compared<D> {
    /// Nothing needs it.
    NotNeeded,
    /// There is no base list.
    NoBase,
    /// They were.
    Diff(D),
}

/// A diff, or why it was refused or could not be read.
type Outcome = Result<Diff, String>;

impl Compared<Outcome> {
    /// Compares `pair`'s two lists. `None` when one moved.
    pub(super) fn of(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Self>, QueryError> {
        if pair.base.is_none() {
            return Ok(Some(Compared::NoBase));
        }
        Ok(match diff::diff(q, pair) {
            Ok(Some(diff)) => Some(Compared::Diff(Ok(diff))),
            Ok(None) => None,
            Err(e @ (QueryError::DiffTooLarge { .. } | QueryError::Git(_))) => {
                Some(Compared::Diff(Err(e.to_string())))
            }
            Err(e) => return Err(e),
        })
    }

    pub(super) fn as_ref(&self) -> Compared<&Outcome> {
        match self {
            Compared::NotNeeded => Compared::NotNeeded,
            Compared::NoBase => Compared::NoBase,
            Compared::Diff(diff) => Compared::Diff(diff),
        }
    }
}

/// The report, given what is missing, what comparing the two lists gave, and what the files that
/// were not fully read leave open: a caller that needs them too works them out once. The first of
/// `doubts` are those of the missing ids; any others are the caller's own.
pub(super) fn report(
    q: &Query<'_>,
    pair: &Pair,
    missing: &Missing<'_>,
    compared: Compared<&Outcome>,
    doubts: &Doubts,
) -> Result<Validation, QueryError> {
    let meaning = &*pair.compare.meaning;
    let (renames, diff) = match compared {
        _ if missing.ids.is_empty() => (Renames::NotNeeded, None),
        Compared::NotNeeded => (Renames::NotNeeded, None),
        Compared::NoBase => (Renames::NoBase, None),
        Compared::Diff(Ok(diff)) => (Renames::Compared, Some(diff)),
        Compared::Diff(Err(message)) => (
            Renames::NotCompared {
                message: message.clone(),
            },
            None,
        ),
    };
    let mut sparse = None;
    // Files that were not fully read matter only when something is missing.
    let none = Doubts::default();
    let doubts = if missing.ids.is_empty() {
        &none
    } else {
        // A sparse checkout leaves files out on purpose, so what they define reads as gone.
        if pair.compare.state.commit.is_none() && q.handle.worktree_is_sparse()? {
            sparse = Some(Problem::WorktreeNotAsCommitted {
                filters: false,
                sparse: true,
            });
        }
        doubts
    };
    let told = diff.map(|d| told(missing, d)).unwrap_or_default();
    let system_broken = meaning.unusable(SYSTEM_FILE).is_some();
    let system_file: Arc<str> = SYSTEM_FILE.into();
    let unsure: Vec<Option<Unsure>> = (0..missing.ids.len())
        .map(|at| {
            if system_broken {
                return Some((DoubtReason::SystemFile, Arc::clone(&system_file)));
            }
            match told.get(&at).and_then(|t| t.doubt) {
                Some((reason, path)) => Some((reason.into(), path.into())),
                None => doubts.of[at].clone(),
            }
        })
        .collect();

    let mut lists = Lists {
        meaning,
        missing,
        told: &told,
        unsure: &unsure,
        left: max_bytes(),
        nodes: BTreeMap::new(),
    };
    let mut summary = ValidationSummary::default();
    // Before all findings, so that they never hide it.
    let sparse = sparse.filter(|_| lists.take(std::mem::size_of::<Problem>()));
    let (files, all_files) = lists.files(&mut summary);
    let (steps, all_steps) = lists.steps(&mut summary);
    let (annotations, all_annotations) = lists.annotations(&mut summary);
    let unread_sources = lists.capped(
        doubts.unread.iter(),
        doubts.unread.len() as u64,
        MAX_UNREAD_SOURCES,
        |f| f.path.len(),
        |f| UnreadSource {
            path: f.path.clone(),
            reason: f.reason,
        },
    );
    let others = &meaning.other_problems;
    let mut problems = lists.capped(
        others.items.iter(),
        others.total,
        MAX_PROBLEMS,
        |p| p.bytes(),
        |p| (**p).clone(),
    );
    if let Some(sparse) = sparse {
        problems.push_first(sparse, MAX_PROBLEMS);
    }
    let (left_out, unchecked_flows) = (meaning.files_left_out, meaning.flows_left_out);
    let skipped_paths = meaning.skipped_paths;
    Ok(Validation {
        snapshots: Snapshots {
            compare: pair.compare.snapshot(),
            base: pair.base.as_ref().map(|b| b.snapshot()),
        },
        summary,
        complete: all_files
            && all_steps
            && all_annotations
            && left_out == 0
            && unchecked_flows == 0
            && unread_sources.items.len() as u64 == unread_sources.total
            && doubts.unchecked == 0
            && skipped_paths == 0,
        files,
        steps,
        annotations,
        missing: lists.nodes,
        renames,
        unread_sources,
        unchecked_sources: doubts.unchecked,
        skipped_paths,
        left_out,
        unchecked_flows,
        problems,
    })
}

/// Makes the lists within their bounds. Each counts everything, and stops listing at the first
/// finding that does not fit.
struct Lists<'r> {
    meaning: &'r Meaning,
    missing: &'r Missing<'r>,
    told: &'r HashMap<usize, Told<'r>>,
    unsure: &'r [Option<Unsure>],
    /// The bytes that may still be listed.
    left: usize,
    nodes: BTreeMap<String, MissingNode>,
}

impl Lists<'_> {
    /// Takes `bytes` from what is left, if they fit.
    fn take(&mut self, bytes: usize) -> bool {
        let fits = bytes <= self.left;
        if fits {
            self.left -= bytes;
        }
        fits
    }

    /// The first of `all` that fit, at most `bound` of them, made by `make`; `total` is how many there
    /// are, and `text` the text one holds, in bytes.
    fn capped<S, T>(
        &mut self,
        all: impl Iterator<Item = S>,
        total: u64,
        bound: usize,
        text: impl Fn(&S) -> usize,
        make: impl Fn(S) -> T,
    ) -> Capped<T> {
        let mut out = Capped::new();
        for item in all.take(bound) {
            if !self.take(std::mem::size_of::<T>() + text(&item)) {
                break;
            }
            out.items.push(make(item));
        }
        out.total = total;
        out
    }

    /// Makes room for a finding of `bytes` that names the missing ids at `ids`, and lists those ids
    /// that are not listed yet: all of it, or nothing.
    fn admit(&mut self, bytes: usize, ids: [Option<usize>; 2]) -> bool {
        let second = ids[1].filter(|_| ids[1] != ids[0]);
        let new: Vec<usize> = [ids[0], second]
            .into_iter()
            .flatten()
            .filter(|&at| !self.nodes.contains_key(self.missing.ids[at]))
            .collect();
        let entries: usize = new.iter().map(|&at| self.node_bytes(at)).sum();
        if !self.take(bytes + entries) {
            return false;
        }
        for at in new {
            let node = self.node(at);
            self.nodes.insert(self.missing.ids[at].to_owned(), node);
        }
        true
    }

    fn planned_by(&self, at: usize) -> &[Arc<str>] {
        let planned = self.meaning.planned.get(self.missing.ids[at]);
        planned.map_or(&[], Vec::as_slice)
    }

    fn renamed_to(&self, at: usize) -> &[(&str, &str, RenameLink)] {
        self.told.get(&at).map_or(&[], |t| &t.renamed_to)
    }

    /// What [`Self::node`] makes, in bytes, without making it.
    fn node_bytes(&self, at: usize) -> usize {
        let string = std::mem::size_of::<String>();
        let renamed = self.renamed_to(at).iter().take(MAX_RENAMED_TO);
        let planned = self.planned_by(at).iter().take(MAX_PLANNED_BY);
        string
            + self.missing.ids[at].len()
            + std::mem::size_of::<MissingNode>()
            + self.unsure[at].as_ref().map_or(0, |(_, path)| path.len())
            + renamed
                .map(|(id, path, _)| std::mem::size_of::<RenamedTo>() + id.len() + path.len())
                .sum::<usize>()
            + planned.map(|t| string + t.len()).sum::<usize>()
    }

    fn node(&self, at: usize) -> MissingNode {
        let renamed = self.renamed_to(at).iter();
        let renamed = renamed.map(|&(id, path, linked_by)| (id, path, linked_by));
        let mut renamed_to = Capped::new();
        for (id, path, linked_by) in renamed {
            renamed_to.push_with(MAX_RENAMED_TO, || RenamedTo {
                id: id.to_owned(),
                path: path.to_owned(),
                linked_by,
            });
        }
        let mut planned_by = Capped::new();
        for ticket in self.planned_by(at) {
            planned_by.push_with(MAX_PLANNED_BY, || ticket.to_string());
        }
        MissingNode {
            renamed_to,
            doubt: self.unsure[at].as_ref().map(|(reason, path)| Doubt {
                reason: *reason,
                path: path.to_string(),
            }),
            planned_by,
        }
    }

    /// Every file that declares an annotation or a flow, with its place in path order: findings are
    /// put in order by that, so that a long path is compared once for each file and not for each
    /// finding.
    fn places(&self) -> HashMap<*const u8, usize> {
        let flows = self.meaning.flows.values().map(|(file, _)| file);
        let files = flows.chain(self.meaning.annotations.values().map(|(file, _)| file));
        // One file's findings share one copy of its path.
        let files: HashMap<*const u8, &str> = files.map(|f| (f.as_ptr(), &**f)).collect();
        let mut files: Vec<(*const u8, &str)> = files.into_iter().collect();
        files.sort_unstable_by_key(|&(_, path)| path);
        files
            .into_iter()
            .enumerate()
            .map(|(place, (file, _))| (file, place))
            .collect()
    }

    /// The files that cannot be used, and whether all are listed. They take at most half of what may
    /// be listed, so that very many broken files never hide every step.
    fn files(&mut self, summary: &mut ValidationSummary) -> (Vec<FileError>, bool) {
        let mut errors: Vec<&FileError> = self.meaning.file_errors.iter().collect();
        errors.sort_unstable_by_key(|e| &e.path);
        summary.files = errors.len() as u64;
        let mut out = Vec::new();
        let kept = self.left / 2;
        for error in &errors {
            let bytes = std::mem::size_of::<FileError>() + error.bytes();
            if out.len() >= max_findings() || bytes + kept > self.left || !self.take(bytes) {
                break;
            }
            out.push((*error).clone());
        }
        let all = out.len() == errors.len();
        (out, all)
    }

    /// The broken steps, and whether all are listed.
    fn steps(&mut self, summary: &mut ValidationSummary) -> (Vec<BrokenStep>, bool) {
        let places = self.places();
        let mut flows: Vec<_> = self.meaning.flows.values().collect();
        flows.sort_unstable_by_key(|(file, flow)| (places[&file.as_ptr()], &flow.id));
        let mut out = Vec::new();
        let mut all = true;
        for (file, flow) in flows {
            for (position, step) in flow.steps.iter().enumerate() {
                let ends = [&step.from, &step.to];
                let ids = ends.map(|id| self.missing.at.get(id.as_str()).copied());
                if ids == [None, None] {
                    continue;
                }
                summary.steps += 1;
                let sure = ids.iter().flatten().any(|&at| self.unsure[at].is_none());
                summary.steps_in_doubt += u64::from(!sure);
                let text = ends.iter().zip(ids).filter(|(_, at)| at.is_some());
                let bytes = std::mem::size_of::<BrokenStep>()
                    + file.len()
                    + flow.id.len()
                    + text.map(|(id, _)| id.len()).sum::<usize>();
                all = all && out.len() < max_findings() && self.admit(bytes, ids);
                if !all {
                    continue;
                }
                let end = |n: usize| ids[n].map(|_| ends[n].clone());
                out.push(BrokenStep {
                    file: file.to_string(),
                    flow: flow.id.clone(),
                    position: position as u64,
                    from: end(0),
                    to: end(1),
                });
            }
        }
        (out, all)
    }

    /// The orphaned annotations, and whether all are listed.
    fn annotations(&mut self, summary: &mut ValidationSummary) -> (Vec<OrphanedAnnotation>, bool) {
        let places = self.places();
        let mut orphans: Vec<(usize, usize, &str)> = Vec::new();
        for (id, (file, _)) in &self.meaning.annotations {
            if let Some(&at) = self.missing.at.get(id.as_str()) {
                orphans.push((places[&file.as_ptr()], at, file));
            }
        }
        // The missing ids are sorted, so their positions sort as they do.
        orphans.sort_unstable_by_key(|&(place, at, _)| (place, at));
        let mut out = Vec::new();
        let mut all = true;
        for (_, at, file) in orphans {
            summary.annotations += 1;
            summary.annotations_in_doubt += u64::from(self.unsure[at].is_some());
            let id = self.missing.ids[at];
            let bytes = std::mem::size_of::<OrphanedAnnotation>() + file.len() + id.len();
            all = all && out.len() < max_findings() && self.admit(bytes, [Some(at), None]);
            if all {
                out.push(OrphanedAnnotation {
                    file: file.to_owned(),
                    id: id.to_owned(),
                });
            }
        }
        (out, all)
    }
}
