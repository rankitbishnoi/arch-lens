//! Comparing definitions: file by file, then what is left over across files, and the marks on
//! the definitions around each change.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use rusqlite::Connection;

use crate::extract::{BodyHash, Definition};
use crate::index::IndexError;
use crate::index::changes::listed_file;
use crate::index::query::{Checked, FileTree, Stamp, StoredTree, blob_at, stored_tree};

use super::super::{Capped, MAX_PROBLEMS, NodeKind, screens::node_kind};
use super::meaning::Marks;
use super::{
    BASE, Budget, COMPARE, ChangeCounts, ChangedField, ChangedPath, Dir, FileCounts, FileDiff,
    FileGap, FileProblem, FileStatus, NodeChange, NodeDiff, NodeSide, NotComparable, ParentDiff,
    ParentRef, Places, RenameLink, Sides, Tally, TooLarge, dir_of, other,
};

/// A definition that encloses one that is kept, so the marks on it can be counted.
#[derive(Debug)]
pub(super) struct Enclosing {
    pub(super) id: String,
    kind: NodeKind,
    /// Its own enclosing definition's position in the same list.
    up: Option<u32>,
}

/// What an answer says of one definition.
#[derive(Debug)]
pub(super) struct Kept {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) kind: NodeKind,
    pub(super) pack_kind: String,
    lines: Range<u32>,
    /// The definition around it, in its file's [`Enclosing`] list.
    pub(super) up: Option<u32>,
}

impl Kept {
    fn of(d: &Definition, up: Option<u32>) -> Self {
        Kept {
            id: d.id.clone(),
            label: d.label.clone(),
            kind: node_kind(d.kind),
            pack_kind: d.pack_kind.clone(),
            lines: d.lines.clone(),
            up,
        }
    }

    /// The text it holds, in bytes.
    fn text(d: &Definition) -> usize {
        d.id.len() + d.label.len() + d.pack_kind.len()
    }
}

/// A definition its file has on one side only.
#[derive(Debug)]
pub(super) struct Lone {
    pub(super) kept: Kept,
    pub(super) signature: String,
    pub(super) body: Option<BodyHash>,
    /// Its position in the file, and its parent's.
    pub(super) ord: u32,
    pub(super) parent: Option<u32>,
    /// Why its being on this side alone proves nothing, if so.
    gap: Option<NotComparable>,
}

/// What a definition is called, whatever is around it. A problem can put a definition inside
/// another one, or outside it, and so under another id, but never under another name.
type Name<'a> = (NodeKind, &'a str);

impl Kept {
    fn name(&self) -> Name<'_> {
        (self.kind, &self.label)
    }
}

/// What became of a definition found on both sides.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Same,
    Modified(Vec<ChangedField>),
    NotComparable(NotComparable),
}

impl Verdict {
    /// The verdict when the two may not be the same definition at all, only one that a problem
    /// put under the other's id: a difference between them then proves nothing.
    fn doubted(self, misplaced: bool) -> Self {
        match self {
            Verdict::Modified(_) if misplaced => Verdict::NotComparable(NotComparable::Flagged),
            verdict => verdict,
        }
    }
}

/// One changed file, compared by itself.
#[derive(Debug)]
pub(super) struct ComparedFile {
    pub(super) path: String,
    pub(super) exists: [bool; 2],
    /// The stamp of each side a list holds.
    pub(super) stamps: [Option<Stamp>; 2],
    gaps: [Vec<NotComparable>; 2],
    problems: [Capped<FileProblem>; 2],
    namespaces: [Option<String>; 2],
    /// Definitions on both sides that differ or cannot be compared: compare's, then base's.
    both: Vec<([Kept; 2], Verdict)>,
    /// By side, in the order of `ord`.
    pub(super) lone: [Vec<Lone>; 2],
    pub(super) enclosing: [Vec<Enclosing>; 2],
}

impl ComparedFile {
    /// Whether either list holds the file.
    pub(super) fn is_listed(&self) -> bool {
        self.stamps.iter().any(Option::is_some)
    }

    pub(super) fn flagged(&self, side: usize) -> bool {
        self.gaps[side].contains(&NotComparable::Flagged)
    }

    /// Whether the file is only on `side`, and cannot be fully read there.
    fn is_new_and_unusable(&self, side: usize) -> bool {
        self.exists[side]
            && !self.exists[other(side)]
            && self.gaps[side].iter().any(|g| {
                matches!(
                    g,
                    NotComparable::Flagged | NotComparable::PackFailed | NotComparable::NotIndexed
                )
            })
    }

    fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// The two rules every definition on both sides is judged by. `may_hide` says that a file with
/// a problem lost something under this definition: a definition left out has its text counted in
/// the body around it, so another body hash then proves nothing.
fn judge(same_signature: bool, same_body: bool, same_stamp: bool, may_hide: bool) -> Verdict {
    if same_signature && same_body {
        return Verdict::Same;
    }
    if !same_stamp {
        return Verdict::NotComparable(NotComparable::PackVersion);
    }
    if !same_body && may_hide {
        return Verdict::NotComparable(NotComparable::Flagged);
    }
    let mut fields = Vec::new();
    if !same_signature {
        fields.push(ChangedField::Signature);
    }
    if !same_body {
        fields.push(ChangedField::Body);
    }
    Verdict::Modified(fields)
}

/// The definitions around the ones kept from one file, each once.
struct Around<'t> {
    tree: &'t FileTree,
    at: HashMap<u32, u32>,
    out: Vec<Enclosing>,
}

impl<'t> Around<'t> {
    fn new(tree: &'t FileTree) -> Self {
        Around {
            tree,
            at: HashMap::new(),
            out: Vec::new(),
        }
    }

    /// The position in `out` of definition `ord`'s parent, adding it and what is around it.
    fn parent_of(&mut self, ord: usize, budget: &mut Budget) -> Result<Option<u32>, TooLarge> {
        let mut new = Vec::new();
        let mut next = self.tree.parents[ord];
        let mut up = loop {
            let Some(p) = next else { break None };
            if let Some(&known) = self.at.get(&p) {
                break Some(known);
            }
            new.push(p);
            next = self.tree.parents[p as usize];
        };
        for p in new.into_iter().rev() {
            let d = &self.tree.definitions[p as usize];
            budget.spend(std::mem::size_of::<Enclosing>() + d.id.len())?;
            let at = self.out.len() as u32;
            self.out.push(Enclosing {
                id: d.id.clone(),
                kind: node_kind(d.kind),
                up,
            });
            self.at.insert(p, at);
            up = Some(at);
        }
        Ok(up)
    }
}

/// Marks everything around each of `ords`, given each definition's parent.
fn mark_around(marks: &mut [bool], parents: &[Option<u32>], ords: impl Iterator<Item = usize>) {
    for ord in ords {
        let mut next = parents[ord];
        while let Some(p) = next {
            // Marked already, and so is everything around it.
            if std::mem::replace(&mut marks[p as usize], true) {
                break;
            }
            next = parents[p as usize];
        }
    }
}

/// Compares each file of `batch` by itself, inside the caller's transaction, holding at most
/// one file's two versions at a time.
#[allow(clippy::type_complexity)]
pub(super) fn compare_files(
    conn: &Connection,
    checked: &mut Checked,
    sides: Sides<'_>,
    batch: &[ChangedPath],
    mut budget: Budget,
) -> Result<Result<(Vec<ComparedFile>, Budget), TooLarge>, IndexError> {
    let mut out = Vec::with_capacity(batch.len());
    for at in batch {
        let compare = listed_file(conn, checked, sides.list(COMPARE), &at.path)?;
        let base = listed_file(conn, checked, sides.list(BASE), &at.path)?;
        let read = [&compare, &base].map(|s| s.as_ref().map_or(0, |s| s.bytes));
        let compared = budget
            .has_read(read[COMPARE] + read[BASE])
            .and_then(|()| compare_file(at, [compare, base], &mut budget));
        match compared {
            Ok(file) => out.push(file),
            Err(over) => return Ok(Err(over)),
        }
    }
    Ok(Ok((out, budget)))
}

/// Definitions at one path whose annotation changed and whose code there did not.
#[derive(Debug)]
pub(super) struct Annotated {
    pub(super) path: String,
    /// Compare's, then base's.
    both: Vec<[Kept; 2]>,
    enclosing: [Vec<Enclosing>; 2],
}

/// Where a definition was found on both sides, by its path and id on the side asked about: in one
/// file, or moved.
pub(super) fn found_in_both<'f>(
    files: &'f [ComparedFile],
    settled: &Settled,
) -> HashSet<(&'f str, &'f str)> {
    let in_place = files.iter().flat_map(|file| {
        let ids = file.both.iter().map(|([c, _], _)| c.id.as_str());
        ids.map(|id| (file.path.as_str(), id))
    });
    let moved = settled.moved.iter().map(|([(f, i), _], _)| {
        let file = &files[*f];
        (file.path.as_str(), file.lone[COMPARE][*i].kept.id.as_str())
    });
    in_place.chain(moved).collect()
}

/// Finds the definitions of each of `batch` on both sides, inside the caller's transaction. A
/// batch entry is one path, repeated with the position in `ids` of each id it holds. One that the
/// base list does not have at that path is left out: it is in the answer as added there.
#[allow(clippy::type_complexity)]
pub(super) fn annotated(
    conn: &Connection,
    checked: &mut Checked,
    sides: Sides<'_>,
    batch: &[&[(String, usize)]],
    ids: &[&str],
    mut budget: Budget,
) -> Result<Result<(Vec<Annotated>, Budget), TooLarge>, IndexError> {
    let mut out = Vec::with_capacity(batch.len());
    for at in batch {
        let Some((path, _)) = at.first() else {
            continue;
        };
        let rows = (
            blob_at(conn, sides.list(COMPARE), path)?,
            blob_at(conn, sides.list(BASE), path)?,
        );
        let (Some(compare), Some(base)) = rows else {
            continue;
        };
        let compare_tree = stored_tree(conn, checked, compare)?;
        // One stored file on both sides is read once.
        let base_tree = match base == compare {
            true => None,
            false => Some(stored_tree(conn, checked, base)?),
        };
        let read = compare_tree.bytes + base_tree.as_ref().map_or(0, |t| t.bytes);
        let trees = [&compare_tree, base_tree.as_ref().unwrap_or(&compare_tree)];
        let found = budget
            .has_read(read)
            .and_then(|()| annotated_in(path, trees, at, ids, &mut budget));
        match found {
            Ok(found) => out.push(found),
            Err(over) => return Ok(Err(over)),
        }
    }
    Ok(Ok((out, budget)))
}

fn annotated_in(
    path: &str,
    stored: [&StoredTree; 2],
    wanted: &[(String, usize)],
    ids: &[&str],
    budget: &mut Budget,
) -> Result<Annotated, TooLarge> {
    let wanted: HashSet<&str> = wanted.iter().map(|&(_, i)| ids[i]).collect();
    let ords = stored.map(|s| {
        let mut ords: HashMap<&str, usize> = HashMap::with_capacity(wanted.len());
        for (ord, d) in s.tree.definitions.iter().enumerate() {
            if wanted.contains(d.id.as_str()) {
                ords.entry(&d.id).or_insert(ord);
            }
        }
        ords
    });
    // In file order, so that the answer does not depend on a hash map's.
    let mut found: Vec<[usize; 2]> = ords[COMPARE]
        .iter()
        .filter_map(|(id, &c)| Some([c, *ords[BASE].get(id)?]))
        .collect();
    found.sort_unstable();
    budget.spend(std::mem::size_of::<Annotated>() + path.len())?;
    let mut around = stored.map(|s| Around::new(&s.tree));
    let mut both = Vec::with_capacity(found.len());
    for ords in found {
        let [c, b] = [COMPARE, BASE].map(|s| &stored[s].tree.definitions[ords[s]]);
        budget.spend(std::mem::size_of::<NodeDiff>() + Kept::text(c) + Kept::text(b))?;
        let c_up = around[COMPARE].parent_of(ords[COMPARE], budget)?;
        let b_up = around[BASE].parent_of(ords[BASE], budget)?;
        both.push([Kept::of(c, c_up), Kept::of(b, b_up)]);
    }
    Ok(Annotated {
        path: path.to_owned(),
        both,
        enclosing: around.map(|a| a.out),
    })
}

/// Why each side of a file cannot be fully compared.
fn gaps_of(exists: [bool; 2], stored: &[Option<StoredTree>; 2]) -> [Vec<NotComparable>; 2] {
    let mut gaps = [COMPARE, BASE].map(|side| match &stored[side] {
        None if exists[side] => vec![NotComparable::NotIndexed],
        None => Vec::new(),
        Some(s) if s.failed.is_some() => vec![NotComparable::PackFailed],
        Some(s) if !s.problems.is_empty() => vec![NotComparable::Flagged],
        Some(_) => Vec::new(),
    });
    if let [Some(compare), Some(base)] = stored
        && compare.stamp != base.stamp
    {
        let version = |s: &Stamp| (s.format_version, s.pack_version);
        let (c, b) = (version(&compare.stamp), version(&base.stamp));
        // On the older side: indexing that one again clears it. Two packs have no older one.
        let two_packs = compare.stamp.pack != base.stamp.pack;
        if two_packs || c < b {
            gaps[COMPARE].push(NotComparable::PackVersion);
        }
        if two_packs || b < c {
            gaps[BASE].push(NotComparable::PackVersion);
        }
    }
    gaps
}

/// Why a definition missing from `side` of a file may be there all the same.
fn absence_gap(
    side: usize,
    exists: [bool; 2],
    stored: &[Option<StoredTree>; 2],
) -> Option<NotComparable> {
    let Some(here) = &stored[side] else {
        return exists[side].then_some(NotComparable::NotIndexed);
    };
    if here.failed.is_some() {
        return Some(NotComparable::PackFailed);
    }
    if !here.problems.is_empty() {
        return Some(NotComparable::Flagged);
    }
    stored[other(side)]
        .as_ref()
        .is_some_and(|there| there.stamp != here.stamp)
        .then_some(NotComparable::PackVersion)
}

fn compare_file(
    at: &ChangedPath,
    stored: [Option<StoredTree>; 2],
    budget: &mut Budget,
) -> Result<ComparedFile, TooLarge> {
    let none = FileTree::default();
    // A list never holds a path its source did not.
    let exists = [COMPARE, BASE].map(|s| at.exists[s] || stored[s].is_some());
    budget.spend(std::mem::size_of::<ComparedFile>() + at.path.len())?;
    let mut problems = [Capped::new(), Capped::new()];
    for (side, stored) in stored.iter().enumerate() {
        let Some(stored) = stored else { continue };
        let failed = stored.failed.iter().map(|e| (e.line, &e.message));
        for (line, message) in failed.chain(stored.problems.iter().map(|p| (p.line, &p.message))) {
            if problems[side].items.len() < MAX_PROBLEMS {
                budget.spend(std::mem::size_of::<FileProblem>() + message.len())?;
            }
            problems[side].push_with(MAX_PROBLEMS, || FileProblem {
                line,
                message: message.clone(),
            });
        }
    }

    let trees = [COMPARE, BASE].map(|s| stored[s].as_ref().map_or(&none, |s| &s.tree));
    let by_id: HashMap<&str, usize> = trees[BASE]
        .definitions
        .iter()
        .enumerate()
        .map(|(i, d)| (d.id.as_str(), i))
        .collect();
    let mut matched = Vec::new();
    let mut in_both = trees.map(|t| vec![false; t.definitions.len()]);
    for (c, d) in trees[COMPARE].definitions.iter().enumerate() {
        if let Some(&b) = by_id.get(d.id.as_str()) {
            matched.push([c, b]);
            in_both[COMPARE][c] = true;
            in_both[BASE][b] = true;
        }
    }
    // What a file with a problem is missing, seen from the other side's tree.
    let gap = [COMPARE, BASE].map(|s| absence_gap(s, exists, &stored));
    let flagged = [COMPARE, BASE].map(|s| {
        stored[s]
            .as_ref()
            .is_some_and(|s| s.failed.is_none() && !s.problems.is_empty())
    });
    let mut lost = trees.map(|t| vec![false; t.definitions.len()]);
    for side in [COMPARE, BASE] {
        if flagged[other(side)] {
            let alone = (0..in_both[side].len()).filter(|&i| !in_both[side][i]);
            mark_around(&mut lost[side], &trees[side].parents, alone);
        }
    }

    let same_stamp = match &stored {
        [Some(c), Some(b)] => c.stamp == b.stamp,
        _ => true,
    };
    // The names only one side has, by side.
    let names: [HashSet<Name<'_>>; 2] = [COMPARE, BASE].map(|side| {
        let definitions = trees[side].definitions.iter().zip(&in_both[side]);
        definitions
            .filter(|&(_, &in_both)| !in_both)
            .map(|(d, _)| (node_kind(d.kind), d.label.as_str()))
            .collect()
    });
    // In a file with a problem, a definition may be the other side's of the same name, under the
    // id the problem gave it.
    let misplaced = |side: usize, d: &Definition| {
        flagged[side] && names[other(side)].contains(&(node_kind(d.kind), d.label.as_str()))
    };
    let mut around = trees.map(Around::new);
    let mut both = Vec::new();
    for ords in matched {
        let [c, b] = [COMPARE, BASE].map(|s| &trees[s].definitions[ords[s]]);
        let may_hide = lost[COMPARE][ords[COMPARE]] || lost[BASE][ords[BASE]];
        let verdict = judge(
            c.signature == b.signature,
            c.body_hash == b.body_hash,
            same_stamp,
            may_hide,
        )
        .doubted(misplaced(COMPARE, c) || misplaced(BASE, b));
        if verdict == Verdict::Same {
            continue;
        }
        budget.spend(std::mem::size_of::<NodeDiff>() + Kept::text(c) + Kept::text(b))?;
        let c_up = around[COMPARE].parent_of(ords[COMPARE], budget)?;
        let b_up = around[BASE].parent_of(ords[BASE], budget)?;
        both.push(([Kept::of(c, c_up), Kept::of(b, b_up)], verdict));
    }
    let mut lone = [Vec::new(), Vec::new()];
    for side in [COMPARE, BASE] {
        for (ord, d) in trees[side].definitions.iter().enumerate() {
            if in_both[side][ord] {
                continue;
            }
            budget.spend(std::mem::size_of::<NodeDiff>() + Kept::text(d) + d.signature.len())?;
            let up = around[side].parent_of(ord, budget)?;
            lone[side].push(Lone {
                kept: Kept::of(d, up),
                signature: d.signature.clone(),
                body: d.body_hash,
                ord: ord as u32,
                parent: trees[side].parents[ord],
                gap: gap[other(side)].or(misplaced(side, d).then_some(NotComparable::Flagged)),
            });
        }
    }
    let gaps = gaps_of(exists, &stored);
    let enclosing = around.map(|a| a.out);
    let mut stamps = [None, None];
    let mut namespaces = [None, None];
    for (side, stored) in stored.into_iter().enumerate() {
        if let Some(stored) = stored {
            budget.spend(
                stored.stamp.pack.len() + stored.namespace.as_ref().map_or(0, String::len),
            )?;
            stamps[side] = Some(stored.stamp);
            namespaces[side] = stored.namespace;
        }
    }
    Ok(ComparedFile {
        path: at.path.clone(),
        exists,
        stamps,
        gaps,
        problems,
        namespaces,
        both,
        lone,
        enclosing,
    })
}

/// A definition in one of the files: the file, and its position among the file's lone ones.
pub(super) type At = (usize, usize);

/// A definition only one side has, whose id to look up in the other side's list.
#[derive(Debug)]
pub(super) struct Lookup {
    /// Whether that list holds it.
    pub(super) held: bool,
    pub(super) at: At,
    pub(super) reason: Option<NotComparable>,
}

impl Lookup {
    /// The id, which `side` of its file has.
    pub(super) fn id<'f>(&self, files: &'f [ComparedFile], side: usize) -> &'f str {
        &files[self.at.0].lone[side][self.at.1].kept.id
    }
}

/// What is left over from every file, settled across files.
#[derive(Debug)]
pub(super) struct Settled {
    /// The same definition at another path: the compare side, the base side, and what it is.
    pub(super) moved: Vec<([At; 2], Verdict)>,
    /// The same definition under another id. None of these is in `lookups`.
    pub(super) renamed: Vec<Renamed>,
    /// By the side whose list to look in: the definitions only the *other* side has.
    pub(super) lookups: [Vec<Lookup>; 2],
}

/// A definition with another id on each side.
#[derive(Debug)]
pub(super) struct Renamed {
    /// The compare side, the base side.
    pub(super) ats: [At; 2],
    pub(super) fields: Vec<ChangedField>,
    pub(super) link: RenameLink,
}

/// Settles the definitions their files have on one side only.
///
/// When exactly one copy of an id is left on each side, it moved. That claims the id is gone
/// from its old file and was not in its new one before, so it holds only when both files can be
/// trusted on it. With more copies, or a file that cannot be trusted, each place stands on its
/// own.
pub(super) fn settle(files: &[ComparedFile]) -> Settled {
    let mut by_id: HashMap<&str, [(usize, Option<At>); 2]> = HashMap::new();
    for (f, file) in files.iter().enumerate() {
        for side in [COMPARE, BASE] {
            for (i, lone) in file.lone[side].iter().enumerate() {
                let slot = &mut by_id.entry(&lone.kept.id).or_default()[side];
                *slot = (slot.0 + 1, Some((f, i)));
            }
        }
    }
    let lone = |side: usize, (f, i): At| &files[f].lone[side][i];
    let mut pairs: Vec<[At; 2]> = by_id
        .into_values()
        .filter_map(|[c, b]| match (c, b) {
            ((1, Some(c)), (1, Some(b))) => Some([c, b]),
            _ => None,
        })
        .filter(|&[c, b]| lone(COMPARE, c).gap.is_none() && lone(BASE, b).gap.is_none())
        .collect();
    pairs.sort_unstable();
    let mut paired: [Vec<Vec<bool>>; 2] =
        [COMPARE, BASE].map(|s| files.iter().map(|f| vec![false; f.lone[s].len()]).collect());
    for ats in &pairs {
        for side in [COMPARE, BASE] {
            let (f, i) = ats[side];
            paired[side][f][i] = true;
        }
    }

    // What lost something under it: a moved definition whose own file holds a definition the
    // other side does not.
    let lost: [Vec<Vec<bool>>; 2] = [COMPARE, BASE].map(|side| {
        files
            .iter()
            .enumerate()
            .map(|(f, file)| lost_under(&file.lone[side], &paired[side][f]))
            .collect()
    });
    // The names each file has left over, for the doubt a misplaced definition raises.
    let mut left: HashSet<(usize, usize, Name<'_>)> = HashSet::new();
    for side in [COMPARE, BASE] {
        for (f, file) in files.iter().enumerate() {
            let unpaired = file.lone[side].iter().zip(&paired[side][f]);
            left.extend(
                unpaired
                    .filter(|&(_, &paired)| !paired)
                    .map(|(lone, _)| (side, f, lone.kept.name())),
            );
        }
    }
    let moved = pairs
        .iter()
        .map(|&[c, b]| {
            let (new, old) = (lone(COMPARE, c), lone(BASE, b));
            let may_hide = (files[c.0].flagged(COMPARE) && lost[BASE][b.0][b.1])
                || (files[b.0].flagged(BASE) && lost[COMPARE][c.0][c.1]);
            let verdict = judge(
                new.signature == old.signature,
                new.body == old.body,
                files[c.0].stamps[COMPARE] == files[b.0].stamps[BASE],
                may_hide,
            )
            .doubted(
                (files[c.0].flagged(COMPARE) && left.contains(&(BASE, b.0, new.kept.name())))
                    || (files[b.0].flagged(BASE)
                        && left.contains(&(COMPARE, c.0, old.kept.name()))),
            );
            ([c, b], verdict)
        })
        .collect();

    // New files a definition whose own file is gone may have moved into, by side.
    let suspects = [COMPARE, BASE].map(|side| {
        let new: Vec<&ComparedFile> = files
            .iter()
            .filter(|f| f.is_new_and_unusable(side))
            .collect();
        let names: HashSet<&str> = new.iter().map(|f| f.file_name()).collect();
        let namespaces: HashSet<&str> = new
            .iter()
            .filter_map(|f| f.namespaces[side].as_deref())
            .collect();
        (names, namespaces)
    });
    let mut lookups = [Vec::new(), Vec::new()];
    for side in [COMPARE, BASE] {
        let there = other(side);
        let (names, namespaces) = &suspects[there];
        for (f, file) in files.iter().enumerate() {
            let may_have_moved = !file.exists[there]
                && (names.contains(file.file_name())
                    || file.namespaces[side]
                        .as_deref()
                        .is_some_and(|n| namespaces.contains(n)));
            for (i, lone) in file.lone[side].iter().enumerate() {
                if paired[side][f][i] {
                    continue;
                }
                lookups[there].push(Lookup {
                    held: false,
                    at: (f, i),
                    reason: lone
                        .gap
                        .or(may_have_moved.then_some(NotComparable::MayHaveMoved)),
                });
            }
        }
    }
    doubt_misplaced(files, &mut lookups);
    Settled {
        moved,
        renamed: Vec::new(),
        lookups,
    }
}

/// The same doubt as in one file, for a file that moved and has a problem at its new place: a
/// definition left over in it may be one that seems to have been lost on the way, under the id
/// the problem gave it.
fn doubt_misplaced(files: &[ComparedFile], lookups: &mut [Vec<Lookup>; 2]) {
    let names = [COMPARE, BASE].map(|there| -> HashSet<Name<'_>> {
        let side = other(there);
        lookups[there]
            .iter()
            .filter(|l| l.reason == Some(NotComparable::MayHaveMoved))
            .map(|l| files[l.at.0].lone[side][l.at.1].kept.name())
            .collect()
    });
    for there in [COMPARE, BASE] {
        let side = other(there);
        for lookup in &mut lookups[there] {
            let (f, i) = lookup.at;
            let file = &files[f];
            if lookup.reason.is_none()
                && !file.exists[there]
                && file.flagged(side)
                && names[side].contains(&file.lone[side][i].kept.name())
            {
                lookup.reason = Some(NotComparable::Flagged);
            }
        }
    }
}

/// For each of one file's lone definitions, whether one that is not paired is under it.
fn lost_under(lone: &[Lone], paired: &[bool]) -> Vec<bool> {
    let parents: Vec<Option<u32>> = lone
        .iter()
        .map(|l| {
            let p = l.parent?;
            lone.binary_search_by_key(&p, |l| l.ord)
                .ok()
                .map(|i| i as u32)
        })
        .collect();
    let mut lost = vec![false; lone.len()];
    let left = (0..lone.len()).filter(|&i| !paired[i]);
    mark_around(&mut lost, &parents, left);
    lost
}

/// The finished lists.
pub(super) struct Marked {
    pub(super) total: ChangeCounts,
    pub(super) total_files: FileCounts,
    pub(super) files: Vec<FileDiff>,
    pub(super) nodes: Vec<NodeDiff>,
    pub(super) parents: Vec<ParentDiff>,
}

/// One change before it is written out: its definition on each side, with its file.
struct Found {
    change: NodeChange,
    on: [Option<(usize, Kept)>; 2],
    fields: Vec<ChangedField>,
    link: Option<RenameLink>,
    reason: Option<NotComparable>,
    held: bool,
}

impl Found {
    fn of(compare: (usize, Kept), base: (usize, Kept), verdict: Verdict) -> Self {
        let (change, fields, reason) = match verdict {
            Verdict::Same => (NodeChange::Renamed, Vec::new(), None),
            Verdict::Modified(fields) => (NodeChange::Modified, fields, None),
            Verdict::NotComparable(reason) => (NodeChange::NotComparable, Vec::new(), Some(reason)),
        };
        Found {
            change,
            on: [Some(compare), Some(base)],
            fields,
            link: None,
            reason,
            held: false,
        }
    }

    /// The same, when its annotation changed too. A definition on both sides has then changed for
    /// certain, also when its code cannot be compared; `reason` still says that it cannot.
    fn with_meaning(mut self) -> Self {
        if self.on.iter().all(Option::is_some) && self.link.is_none() {
            self.change = NodeChange::Modified;
        }
        self.fields.push(ChangedField::Meaning);
        self
    }

    /// Its id: the compare side's, when it is there.
    fn id(&self) -> &str {
        let on = self.on[COMPARE].as_ref().or(self.on[BASE].as_ref());
        on.map_or("", |(_, kept)| &kept.id)
    }
}

/// What is around the changes of one file: its path, and by side its enclosing definitions.
struct FileAround {
    path: String,
    enclosing: [Vec<Enclosing>; 2],
}

/// Counts changes under the definitions around them, by path and id.
type Enclosed<'a> = HashMap<(&'a str, &'a str), (NodeKind, ChangeCounts)>;

/// The definitions around one file's changes, with the changes directly under each counted, so
/// that a chain of parents is walked once per file and not once per change.
struct Chains {
    /// By side, one for each of the file's enclosing definitions.
    direct: [Vec<ChangeCounts>; 2],
    /// For each on the base side, the compare side's that is the same all the way up.
    twins: Vec<Option<u32>>,
    /// Changes whose parents, on the two sides, are not such twins, by those parents.
    apart: HashMap<(u32, u32), ChangeCounts>,
}

impl Chains {
    fn of(file: &FileAround) -> Self {
        let [compare, base] = &file.enclosing;
        let by_id: HashMap<&str, u32> = compare
            .iter()
            .zip(0..)
            .map(|(e, at)| (e.id.as_str(), at))
            .collect();
        let mut twins: Vec<Option<u32>> = Vec::with_capacity(base.len());
        // What encloses a definition comes before it in the list.
        for e in base {
            let twin = by_id.get(e.id.as_str()).copied().filter(|&at| {
                let up = compare[at as usize].up;
                match e.up {
                    None => up.is_none(),
                    Some(b) => up.is_some() && twins[b as usize] == up,
                }
            });
            twins.push(twin);
        }
        Chains {
            direct: [compare, base].map(|e| vec![ChangeCounts::default(); e.len()]),
            twins,
            apart: HashMap::new(),
        }
    }

    /// Adds each count to everything around it, and all of them to `out`.
    fn roll_up<'a>(mut self, file: &'a FileAround, out: &mut Enclosed<'a>) {
        // What is around these differs from side to side: once in each that either side has. Each
        // id gets a number first, so that a deep chain is not hashed again for every change.
        let mut numbers: HashMap<&str, usize> = HashMap::new();
        let mut each: Vec<(&'a Enclosing, ChangeCounts, usize)> = Vec::new();
        let number = [COMPARE, BASE].map(|side| -> Vec<usize> {
            if self.apart.is_empty() {
                return Vec::new();
            }
            let of = |e: &'a Enclosing| {
                #[cfg(test)]
                super::tests::count_id();
                *numbers.entry(&e.id).or_insert_with(|| {
                    each.push((e, ChangeCounts::default(), usize::MAX));
                    each.len() - 1
                })
            };
            file.enclosing[side].iter().map(of).collect()
        });
        for (n, ((compare, base), counts)) in self.apart.iter().enumerate() {
            for (side, at) in [(COMPARE, *compare), (BASE, *base)] {
                let mut next = Some(at);
                while let Some(at) = next {
                    let (_, sum, seen) = &mut each[number[side][at as usize]];
                    if std::mem::replace(seen, n) != n {
                        sum.add(counts);
                    }
                    next = file.enclosing[side][at as usize].up;
                }
            }
        }
        for (e, counts, _) in each {
            if counts != ChangeCounts::default() {
                #[cfg(test)]
                super::tests::count_id();
                out.entry((&file.path, &e.id))
                    .or_insert((e.kind, ChangeCounts::default()))
                    .1
                    .add(&counts);
            }
        }
        for side in [COMPARE, BASE] {
            for (at, e) in file.enclosing[side].iter().enumerate().rev() {
                let counts = self.direct[side][at];
                if let Some(up) = e.up {
                    self.direct[side][up as usize].add(&counts);
                }
                if counts != ChangeCounts::default() {
                    out.entry((&file.path, &e.id))
                        .or_insert((e.kind, ChangeCounts::default()))
                        .1
                        .add(&counts);
                }
            }
        }
    }
}

/// Counts `found` under the definitions around it, once in each on either side.
fn count_enclosing(found: &Found, chains: &mut [Chains]) {
    let up = |side: usize| {
        let (f, kept) = found.on[side].as_ref()?;
        Some((*f, kept.up?))
    };
    match (up(COMPARE), up(BASE)) {
        (Some((c, c_up)), Some((b, b_up))) if c == b => {
            if chains[b].twins[b_up as usize] == Some(c_up) {
                // The same definitions around it on both sides.
                chains[c].direct[COMPARE][c_up as usize].count(found.change);
                return;
            }
            chains[c]
                .apart
                .entry((c_up, b_up))
                .or_default()
                .count(found.change);
        }
        (compare, base) => {
            for (side, at) in [(COMPARE, compare), (BASE, base)] {
                if let Some((f, up)) = at {
                    chains[f].direct[side][up as usize].count(found.change);
                }
            }
        }
    }
}

/// Writes every change out and marks what is around it.
pub(super) fn finish(
    files: Vec<ComparedFile>,
    settled: Settled,
    annotated: Vec<Annotated>,
    marks: &Marks<'_>,
    places: &Places<'_>,
    budget: &mut Budget,
) -> Result<Marked, TooLarge> {
    let mut found: Vec<Found> = Vec::new();
    // The changed files, then `annotated`: a path in both is here twice, and the marks on what is
    // in it add up by path and id.
    let mut around: Vec<FileAround> = Vec::with_capacity(files.len() + annotated.len());
    let mut diffs: Vec<FileDiff> = Vec::with_capacity(files.len());
    // Each lone definition is used once: in the pair it moved in, or on its own.
    let mut lone: Vec<[Vec<Option<Kept>>; 2]> = Vec::with_capacity(files.len());
    for (f, file) in files.into_iter().enumerate() {
        diffs.push(file_diff(&file.path, file.exists, file.gaps, file.problems));
        for ([c, b], verdict) in file.both {
            found.push(Found::of((f, c), (f, b), verdict));
        }
        lone.push(
            file.lone
                .map(|lone| lone.into_iter().map(|l| Some(l.kept)).collect()),
        );
        around.push(FileAround {
            path: file.path,
            enclosing: file.enclosing,
        });
    }
    for file in annotated {
        let f = around.len();
        for [c, b] in file.both {
            let same = Verdict::Modified(Vec::new());
            found.push(Found::of((f, c), (f, b), same));
        }
        around.push(FileAround {
            path: file.path,
            enclosing: file.enclosing,
        });
    }
    let mut take = |side: usize, (f, i): At| lone[f][side][i].take().map(|kept| (f, kept));
    for ([c, b], verdict) in settled.moved {
        if let (Some(c), Some(b)) = (take(COMPARE, c), take(BASE, b)) {
            found.push(Found::of(c, b, verdict));
        }
    }
    for Renamed { ats, fields, link } in settled.renamed {
        if let (Some(c), Some(b)) = (take(COMPARE, ats[COMPARE]), take(BASE, ats[BASE])) {
            found.push(Found {
                fields,
                link: Some(link),
                ..Found::of(c, b, Verdict::Same)
            });
        }
    }
    // Everything so far is on both sides.
    let mut found: Vec<Found> = found
        .into_iter()
        .map(|f| match marks.both.contains(f.id()) {
            true => f.with_meaning(),
            false => f,
        })
        .collect();
    for (there, lookups) in settled.lookups.into_iter().enumerate() {
        let side = other(there);
        for lookup in lookups {
            let mut on = [None, None];
            on[side] = take(side, lookup.at);
            let one = Found {
                change: match lookup.reason {
                    Some(_) => NodeChange::NotComparable,
                    None if side == COMPARE => NodeChange::Added,
                    None => NodeChange::Removed,
                },
                on,
                fields: Vec::new(),
                link: None,
                reason: lookup.reason,
                held: lookup.held,
            };
            // One that is added or removed has all of it added or removed.
            let marked = marks.both.contains(one.id()) || marks.one.contains(one.id());
            found.push(match one.reason.is_some() && marked {
                true => one.with_meaning(),
                false => one,
            });
        }
    }
    // By path, then id, then side: no two are alike, so the order is the same on every run.
    found.sort_unstable_by(|x, y| {
        let key = |f: &Found| -> Option<(usize, usize)> {
            let side = if f.on[COMPARE].is_some() {
                COMPARE
            } else {
                BASE
            };
            f.on[side].as_ref().map(|(file, _)| (*file, side))
        };
        let (kx, ky) = (key(x), key(y));
        let path = |k: Option<(usize, usize)>| k.map(|(f, _)| around[f].path.as_str());
        path(kx)
            .cmp(&path(ky))
            .then_with(|| x.id().cmp(y.id()))
            .then_with(|| kx.map(|k| k.1).cmp(&ky.map(|k| k.1)))
    });

    let mut tally = Tally::default();
    let mut enclosed = Enclosed::new();
    let mut chains: Vec<Chains> = around.iter().map(Chains::of).collect();
    let mut nodes = Vec::with_capacity(found.len());
    for found in found {
        let mut dirs: [Option<Dir<'_>>; 2] = [None, None];
        for side in [COMPARE, BASE] {
            if let Some((f, _)) = &found.on[side] {
                dirs[side] = Some((places.0[*f][side], dir_of(&around[*f].path)));
            }
        }
        tally.count(found.change, dirs);
        count_enclosing(&found, &mut chains);
        let mut out: [Option<NodeSide>; 2] = [None, None];
        for (side, on) in found.on.into_iter().enumerate() {
            let Some((f, kept)) = on else { continue };
            let path = &around[f].path;
            let container = places.0[f][side];
            budget.spend(path.len() + container.map_or(0, str::len))?;
            out[side] = Some(NodeSide {
                id: kept.id,
                label: kept.label,
                kind: kept.kind,
                pack_kind: kept.pack_kind,
                path: path.clone(),
                lines: kept.lines,
                container: container.map(str::to_owned),
            });
        }
        let [compare, base] = out;
        nodes.push(NodeDiff {
            change: found.change,
            base,
            compare,
            fields: found.fields,
            linked_by: found.link,
            reason: found.reason,
            still_held: found.held,
        });
    }

    for (chains, file) in chains.into_iter().zip(&around) {
        chains.roll_up(file, &mut enclosed);
    }
    // Every changed file, whether or not a definition in it is known to have changed.
    let counted: Vec<FileCounts> = diffs.iter().map(FileCounts::of).collect();
    for (f, file) in diffs.iter().enumerate() {
        let on = [
            file.change != FileStatus::Removed,
            file.change != FileStatus::Added,
        ];
        let dir = dir_of(&around[f].path);
        let dirs = [COMPARE, BASE].map(|side| on[side].then_some((places.0[f][side], dir)));
        tally.count_file(&counted[f], dirs);
    }
    let mut parents = tally.parents(budget)?;
    let of_path: HashMap<&str, FileCounts> = around
        .iter()
        .zip(&counted)
        .map(|(file, counts)| (file.path.as_str(), *counts))
        .collect();
    let mut enclosed: Vec<_> = enclosed.into_iter().collect();
    enclosed.sort_unstable_by_key(|&(key, _)| key);
    for ((path, id), (kind, counts)) in enclosed {
        budget.spend(std::mem::size_of::<ParentDiff>() + path.len() + id.len())?;
        parents.push(ParentDiff {
            at: ParentRef::Node {
                id: id.to_owned(),
                kind,
                path: path.to_owned(),
            },
            contains_changes: counts.any_change(),
            counts,
            files: of_path.get(path).copied().unwrap_or_default(),
        });
    }
    Ok(Marked {
        total: tally.total.nodes,
        total_files: tally.total.files,
        files: diffs,
        nodes,
        parents,
    })
}

/// What the answer says of one file.
fn file_diff(
    path: &str,
    exists: [bool; 2],
    gaps: [Vec<NotComparable>; 2],
    problems: [Capped<FileProblem>; 2],
) -> FileDiff {
    let [compare, base] = gaps;
    let [compare_problems, base_problems] = problems;
    let gap = |reasons: Vec<NotComparable>, problems| {
        (!reasons.is_empty()).then_some(FileGap { reasons, problems })
    };
    FileDiff {
        path: path.to_owned(),
        change: match exists {
            [true, true] => FileStatus::Modified,
            [true, false] => FileStatus::Added,
            _ => FileStatus::Removed,
        },
        base: gap(base, base_problems),
        compare: gap(compare, compare_problems),
    }
}
