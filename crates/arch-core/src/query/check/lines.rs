//! Which definitions had lines edited that the diff finds the same, such as by a comment, within one
//! limit on the work of all files together.
//!
//! A line belongs to the innermost definition over it, or to several that share it. An edit counts for
//! those its lines belong to, on either side, and not for what is around them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use crate::git_reader::{
    FileEntry, Hunk, LineChanges, LineWork, Origin, ReaderHandle, line_changes_within,
};
use crate::index::changes::{listed_file, listed_id};
use crate::index::query::FileTree;

use super::super::diff::{Diff, FileStatus, NodeSide};
use super::super::meaning::Meaning;
use super::super::screens::node_kind;
use super::super::views::unchanged;
use super::super::{Pair, Query, QueryError};
use super::changes::{only_annotation, side_bytes};
use super::plan::Planned;
use super::{LineGap, UnsureReason, max_bytes, max_findings};

/// The most work the line diffs of one check may take together. Files are taken in path order, and
/// one that does not fit in what is left is left out.
///
/// The units are those of [`LineWork::Search`], and what everything else takes in them was measured
/// against it in a release build, where all of it is up to about 25 s.
const MAX_LINE_WORK: u64 = 8_000_000_000;

/// What each byte of either side takes: to read it.
const BYTE_WORK: u64 = 2;

/// What each line of either side takes: to number it, which is slowest when no two are alike.
const LINE_WORK: u64 = 25;

/// What each byte of a blank line of either side takes, and each carriage return and form feed
/// elsewhere. To choose a place for a hunk the library reads the lines around it many times over: a
/// blank one whole, and any other as far as its first visible character.
const BLANK_WORK: u64 = 20;

/// How many units of [`LineWork::Tidy`] take one.
const TIDY_PER_UNIT: u64 = 16;

/// The most bytes of stored files loaded to find whose lines changed. Going from each definition with
/// an edit to those around it counts too.
const MAX_LINE_READ_BYTES: usize = 1 << 30;

/// What one step from a definition to the one around it counts, in bytes loaded.
const STEP_BYTES: usize = 8;

/// What each file takes besides its bytes: finding two objects and their stored files.
const FILE_WORK: u64 = 75_000;

/// The files looked at together, with one read transaction before and one after their line diffs.
const BATCH_FILES: usize = 64;

/// [`MAX_LINE_WORK`], or less in tests.
fn max_line_work() -> u64 {
    #[cfg(test)]
    if let Some(n) = super::super::tests::LINE_WORK.with(std::cell::Cell::get) {
        return n as u64;
    }
    MAX_LINE_WORK
}

/// [`MAX_LINE_READ_BYTES`], or less in tests.
fn max_read() -> usize {
    #[cfg(test)]
    if let Some(n) = super::super::tests::LINE_READ.with(std::cell::Cell::get) {
        return n;
    }
    MAX_LINE_READ_BYTES
}

/// What changed lines say of a planned definition that the diff finds the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Evidence<'d> {
    /// Its lines, or those of something in it, were edited.
    Touched,
    /// They changed, and that may say nothing of it: why, and the file.
    Unsure(UnsureReason, &'d str),
}

/// What the changed lines of all files say.
#[derive(Debug, Default)]
pub(super) struct Lines<'d> {
    /// Of planned definitions, by id.
    pub(super) evidence: HashMap<&'d str, Evidence<'d>>,
    /// The changed files whose lines were not compared.
    pub(super) left_out: BTreeMap<&'d str, LineGap>,
    /// Definitions that no plan names whose lines were edited, by path: as many as may be listed.
    pub(super) touched: Vec<NodeSide>,
    /// How many of those there are.
    pub(super) touched_total: u64,
}

/// What is left to spend.
struct Work(u64);

impl Work {
    /// Takes `units`, unless they are more than what is left.
    fn take(&mut self, units: u64) -> bool {
        let left = self.0.checked_sub(units);
        self.0 = left.unwrap_or(self.0);
        left.is_some()
    }
}

/// One run of changed lines.
#[derive(Debug)]
struct Edit {
    lines: Hunk,
    /// Whether line endings changed in it, so that nothing says which of its lines were edited.
    endings: bool,
}

/// Whether the code of a definition changed, by its path and id at the source, for those that the diff
/// has. `false` when only its annotation is known to differ.
type Known<'d> = HashMap<&'d str, HashMap<&'d str, bool>>;

fn known(diff: &Diff) -> Known<'_> {
    let mut out: Known<'_> = HashMap::new();
    for node in &diff.nodes {
        if let Some(new) = &node.compare {
            let ids = out.entry(&new.path).or_default();
            *ids.entry(&new.id).or_default() |= !only_annotation(node);
        }
    }
    out
}

/// Compares the lines of every file of `diff` that both sides have. `None` when a list has moved.
pub(super) fn compare<'d>(
    q: &mut Query<'_>,
    pair: &Pair,
    diff: &'d Diff,
    planned: &Planned<'d>,
) -> Result<Option<Lines<'d>>, QueryError> {
    let mut out = Lines::default();
    let Some(base) = &pair.base else {
        return Ok(Some(out));
    };
    let sides = [&pair.compare, base];
    let sources = [sides[0].source()?, sides[1].source()?];
    let modified = diff.files.iter();
    let modified = modified.filter(|f| f.change == FileStatus::Modified);
    let modified: Vec<&str> = modified.map(|f| f.path.as_str()).collect();
    let known = known(diff);
    let changed: HashSet<&str> = known.values().flat_map(HashMap::keys).copied().collect();
    let mut work = Work(max_line_work());
    let mut left = Left {
        read: Some(max_read()),
        items: max_findings(),
        bytes: max_bytes(),
    };
    for batch in modified.chunks(BATCH_FILES) {
        if work.0 < FILE_WORK {
            out.left_out
                .extend(batch.iter().map(|&path| (path, LineGap::WorkLimit)));
            continue;
        }
        let ids = q.index.read(|conn, _| {
            if !unchanged(conn, sides[0])? || !unchanged(conn, sides[1])? {
                return Ok(None);
            }
            let ids = batch.iter().map(|path| {
                let [new, old] = sides.map(|s| listed_id(conn, &s.list, path));
                Ok([new?, old?])
            });
            ids.collect::<Result<Vec<_>, _>>().map(Some)
        })?;
        let Some(ids) = ids else {
            return Ok(None);
        };
        let mut edited: Vec<(&'d str, Vec<Edit>)> = Vec::new();
        for (&path, ids) in batch.iter().zip(ids) {
            let entry = |side: usize| FileEntry::listed(path, ids[side]?, &sources[side]);
            let (Some(new), Some(old)) = (entry(0), entry(1)) else {
                out.left_out.insert(path, LineGap::NotIndexed);
                continue;
            };
            match edits(q.handle, &mut work, &old, &new) {
                Ok(edits) => edited.push((path, edits)),
                Err(gap) => {
                    out.left_out.insert(path, gap);
                }
            }
        }
        let read = q.index.read(|conn, checked| {
            if !unchanged(conn, sides[0])? || !unchanged(conn, sides[1])? {
                return Ok(None);
            }
            let mut left = left;
            let mut found = Vec::with_capacity(edited.len());
            for (path, edits) in &edited {
                if left.read.is_none() {
                    found.push(None);
                    continue;
                }
                let new = listed_file(conn, checked, &sides[0].list, path)?;
                let old = listed_file(conn, checked, &sides[1].list, path)?;
                let bytes = [&new, &old].into_iter().flatten().map(|t| t.bytes);
                left.spend(bytes.sum());
                let trees = [new, old].map(|t| t.map_or_else(FileTree::default, |t| t.tree));
                let file = File {
                    path,
                    meaning: &sides[0].meaning,
                    known: known.get(path),
                    changed: &changed,
                    planned,
                };
                found.push(Some(file.marks(&trees, edits, &mut left)));
            }
            Ok(Some((found, left)))
        })?;
        let Some((found, now)) = read else {
            return Ok(None);
        };
        left = now;
        for ((path, _), marks) in edited.iter().zip(found) {
            let Some(marks) = marks else {
                out.left_out.insert(path, LineGap::WorkLimit);
                continue;
            };
            for (id, evidence) in marks.evidence {
                // One copy whose lines were edited is enough.
                let seen = out.evidence.entry(id).or_insert(evidence);
                if evidence == Evidence::Touched {
                    *seen = evidence;
                }
            }
            out.touched.extend(marks.touched);
            out.touched_total += marks.touched_total;
        }
    }
    Ok(Some(out))
}

/// The changed lines between `old` and `new`, or why they are not known. Each step is paid for before
/// it runs, and a line diff that a file may not take by itself is not paid for: a single refused file
/// would otherwise use up what all the others need. Reading is paid for even when the file then turns out
/// to be over the ceiling of the handle.
fn edits(
    handle: &ReaderHandle,
    work: &mut Work,
    old: &FileEntry,
    new: &FileEntry,
) -> Result<Vec<Edit>, LineGap> {
    if !work.take(FILE_WORK) {
        return Err(LineGap::WorkLimit);
    }
    let size = |entry: &FileEntry| handle.size_of(entry).ok_or_else(|| lost(entry));
    let (old_size, new_size) = (size(old)?, size(new)?);
    let bytes = old_size.saturating_add(new_size);
    if !work.take(bytes.saturating_mul(BYTE_WORK)) {
        return Err(LineGap::WorkLimit);
    }
    // No more than was paid for: the file on disk may have grown since, and crafted packs can hold two
    // contents under one id, so the size is looked up again right before each is read. That does not
    // cover content the handle still has from an earlier read, so its length is compared too.
    let read = |entry: &FileEntry, size| {
        let read = handle.read_at_most(entry, size).ok();
        let read = read.map(|(_, bytes)| bytes);
        read.filter(|bytes| bytes.len() as u64 <= size)
            .ok_or_else(|| lost(entry))
    };
    let (old, new) = (read(old, old_size)?, read(new, new_size)?);
    if !work.take(text_work(&old).saturating_add(text_work(&new))) {
        return Err(LineGap::WorkLimit);
    }
    let mut refused = LineGap::TooCostly;
    let changes = line_changes_within(&old, &new, |step| {
        if !step.is_within_limit() {
            return false;
        }
        let units = match step {
            LineWork::Search(units) => units,
            LineWork::Tidy(units) => units / TIDY_PER_UNIT,
        };
        let fits = work.take(units);
        if !fits {
            refused = LineGap::WorkLimit;
        }
        fits
    });
    match changes {
        LineChanges::Binary => Err(LineGap::Binary),
        LineChanges::WholeFile(_) => Err(refused),
        LineChanges::Text(hunks) => {
            let endings = Endings::of(&old, &new);
            let edit = |lines: Hunk| Edit {
                endings: endings.as_ref().is_some_and(|e| e.differ(&lines)),
                lines,
            };
            Ok(hunks.into_iter().map(edit).collect())
        }
    }
}

/// What the lines of `text` take, besides reading them.
fn text_work(text: &[u8]) -> u64 {
    let of_line = |line: &[u8]| {
        let count = |of: &[u8]| line.iter().filter(|b| of.contains(b)).count();
        let visible = line.iter().any(|b| !b" \t\r\x0c\n".contains(b));
        let blanks = if visible {
            count(b"\r\x0c")
        } else {
            line.len()
        };
        LINE_WORK + BLANK_WORK * blanks as u64
    };
    text.split_inclusive(|&b| b == b'\n').map(of_line).sum()
}

/// Why a listed file cannot be read.
fn lost(entry: &FileEntry) -> LineGap {
    match entry.origin() {
        Origin::Worktree => LineGap::ChangedOnDisk,
        Origin::Commit(_) => LineGap::Unreadable,
    }
}

/// How a line ends. The last one may have no ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    None,
    Lf,
    Crlf,
}

/// How each line ends: the old side's, then the new one's.
struct Endings([Vec<Ending>; 2]);

impl Endings {
    /// `None` when all lines of both sides end alike.
    fn of(old: &[u8], new: &[u8]) -> Option<Self> {
        let of = |text: &[u8]| -> Vec<Ending> {
            let lines = text.split_inclusive(|&b| b == b'\n');
            let ending = |line: &[u8]| match line {
                [.., b'\r', b'\n'] => Ending::Crlf,
                [.., b'\n'] => Ending::Lf,
                _ => Ending::None,
            };
            lines.map(ending).collect()
        };
        let sides = [of(old), of(new)];
        let mut all = sides.iter().flatten();
        let first = all.next()?;
        all.any(|e| e != first).then_some(Endings(sides))
    }

    /// Whether some old line of `hunk` ends in one way, and some new line of it in another.
    fn differ(&self, hunk: &Hunk) -> bool {
        let sides = [(&self.0[0], &hunk.before), (&self.0[1], &hunk.after)];
        let [old, new] = sides.map(|(lines, at)| {
            let lines = &lines[at.start as usize..at.end as usize];
            [Ending::None, Ending::Lf, Ending::Crlf].map(|e| lines.contains(&e))
        });
        (0..3).any(|i| old[i] && (0..3).any(|j| i != j && new[j]))
    }
}

/// What is left to read and to list. A copy goes into each transaction, which may run twice.
#[derive(Debug, Clone, Copy)]
struct Left {
    /// `None` once it is used up.
    read: Option<usize>,
    items: usize,
    bytes: usize,
}

impl Left {
    /// Counts `bytes` as loaded. The file they are for is still gone through.
    fn spend(&mut self, bytes: usize) {
        self.read = self.read.and_then(|n| n.checked_sub(bytes));
    }
}

/// What the changed lines of one file say.
#[derive(Debug, Default)]
struct Marks<'d> {
    evidence: Vec<(&'d str, Evidence<'d>)>,
    touched: Vec<NodeSide>,
    touched_total: u64,
}

/// One file, and what is needed to name what was edited in it.
struct File<'a, 'd> {
    path: &'d str,
    meaning: &'a Meaning,
    known: Option<&'a HashMap<&'d str, bool>>,
    /// The ids that the diff has in any file.
    changed: &'a HashSet<&'d str>,
    planned: &'a Planned<'d>,
}

impl<'d> File<'_, 'd> {
    /// `trees` are the source's, then the base's.
    fn marks(&self, trees: &[FileTree; 2], edits: &[Edit], left: &mut Left) -> Marks<'d> {
        let mut out = Marks::default();
        let [new, old] = trees;
        if edits.is_empty() || new.definitions.is_empty() {
            return out;
        }
        // Where the source's tree has each definition of either: a definition that both have is one.
        let by_id: HashMap<&str, usize> = new
            .definitions
            .iter()
            .enumerate()
            .map(|(at, d)| (d.id.as_str(), at))
            .collect();
        let old_at = |d: &crate::extract::Definition| by_id.get(d.id.as_str()).copied();
        let places: [Vec<Option<usize>>; 2] = [
            (0..new.definitions.len()).map(Some).collect(),
            old.definitions.iter().map(old_at).collect(),
        ];
        let known = |id: &str| self.known.and_then(|k| k.get(id)).copied();
        let hits = [
            owners(new, edits.iter().map(|e| &e.lines.after)),
            owners(old, edits.iter().map(|e| &e.lines.before)),
        ];
        let mut at = [0, 0];
        let mut steps = 0usize;
        // For each definition of the source, the last edit in something under it.
        let mut around = vec![usize::MAX; new.definitions.len()];
        let mut walked = trees.each_ref().map(|t| vec![usize::MAX; t.parents.len()]);
        let mut touched = vec![false; new.definitions.len()];
        let mut evidence: Vec<Option<Evidence<'d>>> = vec![None; new.definitions.len()];
        for (n, edit) in edits.iter().enumerate() {
            let mut changed = false;
            let mut same: Vec<usize> = Vec::new();
            let mut outside: Vec<usize> = Vec::new();
            for side in [0, 1] {
                while let Some(&(_, ord)) = hits[side].get(at[side]).filter(|h| h.0 == n) {
                    at[side] += 1;
                    match places[side][ord] {
                        Some(place) if known(&new.definitions[place].id) != Some(true) => {
                            same.push(place);
                        }
                        // The edit is explained by this one.
                        _ => changed = true,
                    }
                    let mut next = trees[side].parents[ord];
                    while let Some(p) = next {
                        steps += 1;
                        let p = p as usize;
                        if std::mem::replace(&mut walked[side][p], n) == n {
                            break;
                        }
                        if let Some(place) = places[side][p] {
                            around[place] = n;
                            outside.push(place);
                        }
                        next = trees[side].parents[p];
                    }
                }
            }
            let says = if changed {
                Evidence::Unsure(UnsureReason::SharedLines, self.path)
            } else if edit.endings {
                Evidence::Unsure(UnsureReason::LineEndings, self.path)
            } else {
                Evidence::Touched
            };
            for &place in &same {
                touched[place] |= around[place] != n;
            }
            for place in same.into_iter().chain(outside) {
                let seen = evidence[place].get_or_insert(says);
                if says == Evidence::Touched {
                    *seen = says;
                }
            }
        }
        left.spend(steps.saturating_mul(STEP_BYTES));
        let mut container = None;
        for (place, d) in new.definitions.iter().enumerate() {
            if let Some(says) = evidence[place]
                && let Some(id) = self.planned.node(&d.id)
            {
                out.evidence.push((id, says));
            }
            // One that the diff has is listed as what it says. A planned one shows in its entry, unless
            // that is about a copy that the diff has.
            let id = d.id.as_str();
            let shown = self.planned.has_node(id) && !self.changed.contains(id);
            if !touched[place] || known(id).is_some() || shown {
                continue;
            }
            out.touched_total += 1;
            if left.items == 0 {
                continue;
            }
            let container = container.get_or_insert_with(|| self.meaning.container_of(self.path));
            let node = NodeSide {
                id: d.id.clone(),
                label: d.label.clone(),
                kind: node_kind(d.kind),
                pack_kind: d.pack_kind.clone(),
                path: self.path.to_owned(),
                lines: d.lines.clone(),
                container: container.map(str::to_owned),
            };
            let bytes = std::mem::size_of::<NodeSide>() + side_bytes(&node);
            match left.bytes.checked_sub(bytes) {
                Some(rest) => (left.items, left.bytes) = (left.items - 1, rest),
                None => {
                    left.items = 0;
                    continue;
                }
            }
            out.touched.push(node);
        }
        out
    }
}

/// Whose lines each of `edits` is on, by edit: every definition of `tree` with a line in it that no
/// definition directly under it covers. `edits` are in order and share no line.
fn owners<'e>(tree: &FileTree, edits: impl Iterator<Item = &'e Range<u32>>) -> Vec<(usize, usize)> {
    // One with no lines on this side is on none of its lines.
    let edits: Vec<(usize, &Range<u32>)> =
        edits.enumerate().filter(|(_, e)| !e.is_empty()).collect();
    let mut under: Vec<Vec<&Range<u32>>> = vec![Vec::new(); tree.definitions.len()];
    for (d, parent) in tree.definitions.iter().zip(&tree.parents) {
        if let Some(p) = parent {
            under[*p as usize].push(&d.lines);
        }
    }
    let mut out = Vec::new();
    for (ord, (d, mut under)) in tree.definitions.iter().zip(under).enumerate() {
        under.sort_unstable_by_key(|lines| lines.start);
        let mut from = d.lines.start;
        let end = std::iter::once(d.lines.end..d.lines.end);
        for next in under.into_iter().cloned().chain(end) {
            let own = from..next.start.min(d.lines.end);
            from = from.max(next.end);
            if own.is_empty() {
                continue;
            }
            let first = edits.partition_point(|(_, e)| e.end <= own.start);
            let on = edits[first..].iter().take_while(|(_, e)| e.start < own.end);
            out.extend(on.map(|&(n, _)| (n, ord)));
        }
    }
    out.sort_unstable();
    out
}
