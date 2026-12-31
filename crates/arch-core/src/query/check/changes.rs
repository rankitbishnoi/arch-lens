//! What changed that no plan names, the changed files that show no changed definition, and new code
//! that no container claims: all of it read off one diff.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::diff::{
    AnnotationDiff, ChangedField, DeclaredChange, DeclaredGap, Diff, FileStatus, NodeChange,
    NodeDiff, NodeSide, SystemRef,
};
use super::super::meaning::{Meaning, SYSTEM_FILE};
use super::plan::{Entries, Planned};
use super::{Changed, UnsureReason, Why};

/// What the text of a changed definition takes, in bytes.
pub(super) fn node_bytes(node: &NodeDiff) -> usize {
    let sides = [&node.base, &node.compare].into_iter().flatten();
    sides.map(side_bytes).sum::<usize>() + node.fields.len()
}

/// What the text of a definition on one side takes, in bytes.
pub(super) fn side_bytes(s: &NodeSide) -> usize {
    let container = s.container.as_ref().map_or(0, String::len);
    s.id.len() + s.label.len() + s.pack_kind.len() + s.path.len() + container
}

/// The file `node` is in, or was.
pub(super) fn path_of(node: &NodeDiff) -> Option<&str> {
    let side = node.compare.as_ref().or(node.base.as_ref());
    side.map(|s| s.path.as_str())
}

/// Why the code of `node` cannot be compared, if so.
pub(super) fn not_comparable(node: &NodeDiff) -> Option<Why<'_>> {
    node.reason.map(|reason| (reason.into(), path_of(node)))
}

/// Whether `node` is only known to differ in its annotation.
pub(super) fn only_annotation(node: &NodeDiff) -> bool {
    node.change == NodeChange::Modified && node.fields == [ChangedField::Meaning]
}

/// The file `a` is in, or was.
pub(super) fn file_of(a: &AnnotationDiff) -> Option<&str> {
    a.compare.as_deref().or(a.base.as_deref())
}

/// The id of an entry of `system.json`; `None` for a relation, which has none.
pub(super) fn id_of(at: &SystemRef) -> Option<&str> {
    match at {
        SystemRef::Actor { id }
        | SystemRef::External { id }
        | SystemRef::Container { id }
        | SystemRef::Infra { id } => Some(id),
        SystemRef::Relation { .. } => None,
    }
}

fn is_planned(node: &NodeDiff, planned: &Planned<'_>) -> bool {
    let mut sides = [&node.compare, &node.base].into_iter().flatten();
    sides.any(|s| planned.has_node(&s.id))
}

/// Of the definitions whose id the plan names, the new copies that it does not: all of them when the
/// base has the id or something was renamed to it, and else all but the first, which is what the
/// plan's entry is about. And the copies that went, when the id is still there and not to be removed.
fn more_copies(diff: &Diff, planned: &Planned<'_>) -> HashSet<*const NodeDiff> {
    let renamed = diff.nodes.iter().filter(|n| n.linked_by.is_some());
    let new_ids = renamed.filter_map(|n| n.compare.as_ref());
    let mut seen: HashSet<&str> = new_ids.map(|s| s.id.as_str()).collect();
    let mut out = HashSet::new();
    for node in &diff.nodes {
        if let (Some(old), None) = (&node.base, &node.compare)
            && node.change == NodeChange::Removed
            && node.still_held
            && planned.has_node(&old.id)
            && !planned.removes_node(&old.id)
        {
            out.insert(std::ptr::from_ref(node));
        }
    }
    for node in diff.nodes.iter().filter(|n| n.base.is_none()) {
        let Some(new) = node.compare.as_ref().filter(|s| planned.has_node(&s.id)) else {
            continue;
        };
        if node.still_held || !seen.insert(&new.id) {
            out.insert(std::ptr::from_ref(node));
        }
    }
    out
}

/// Where the definitions are that the plan names and that were added, removed or renamed.
#[derive(Default)]
struct Around<'d> {
    /// By file, and whether at the base: the lines of each, by where it starts, with the furthest end
    /// among it and those before it.
    at: HashMap<(&'d str, bool), Vec<(u32, u32)>>,
}

impl<'d> Around<'d> {
    fn of(diff: &'d Diff, planned: &Planned<'_>) -> Self {
        let mut out = Around::default();
        for node in &diff.nodes {
            let came_or_went = match node.change {
                NodeChange::Added | NodeChange::Removed => true,
                NodeChange::Renamed => node.linked_by.is_some(),
                _ => false,
            };
            if !came_or_went || !is_planned(node, planned) {
                continue;
            }
            for (side, base) in [(&node.compare, false), (&node.base, true)] {
                if let Some(s) = side {
                    let lines = (s.lines.start, s.lines.end);
                    out.at.entry((&s.path, base)).or_default().push(lines);
                }
            }
        }
        for lines in out.at.values_mut() {
            lines.sort_unstable();
            let mut furthest = 0;
            for line in lines {
                furthest = furthest.max(line.1);
                line.1 = furthest;
            }
        }
        out
    }

    /// Whether `node` is inside one of them, on either side. One that lies wholly on the first or the
    /// last line of another may be beside it, so that does not count.
    fn holds(&self, node: &NodeDiff) -> bool {
        let mut sides = [(&node.compare, false), (&node.base, true)].into_iter();
        sides.any(|(side, base)| {
            let Some(s) = side else { return false };
            let Some(lines) = self.at.get(&(s.path.as_str(), base)) else {
                return false;
            };
            let (start, end) = (s.lines.start, s.lines.end);
            let one_line = end <= start.saturating_add(1);
            let before = lines.partition_point(|&(from, _)| from < start + u32::from(!one_line));
            let furthest = before.checked_sub(1).map(|i| lines[i].1);
            furthest.is_some_and(|to| end <= to && start.saturating_add(1) < to)
        })
    }
}

/// Why a change to something declared may be none: it cannot be compared, or it is missing from a
/// sparse checkout.
fn doubt_of(
    change: DeclaredChange,
    gap: Option<DeclaredGap>,
    sparse: bool,
) -> Option<UnsureReason> {
    match change {
        DeclaredChange::NotComparable => {
            Some(gap.map_or(UnsureReason::NotCompared, UnsureReason::from))
        }
        DeclaredChange::Removed if sparse => Some(UnsureReason::SparseCheckout),
        _ => None,
    }
}

/// A change, before it is written out.
#[derive(Debug, Clone, Copy)]
pub(super) enum Found<'d> {
    /// With whether it is under something planned.
    Node(&'d NodeDiff, bool),
    Flow(&'d str, DeclaredChange, Option<&'d str>),
    /// With whether it is a relation with a planned end.
    System(&'d SystemRef, DeclaredChange, bool),
    Annotation(&'d str, DeclaredChange, Option<&'d str>),
}

impl Found<'_> {
    /// What it holds besides its own size, in bytes.
    pub(super) fn bytes(&self) -> usize {
        match self {
            Found::Node(node, _) => std::mem::size_of::<NodeDiff>() + node_bytes(node),
            Found::Flow(id, _, file) | Found::Annotation(id, _, file) => {
                id.len() + file.map_or(0, str::len)
            }
            Found::System(SystemRef::Relation { from, to, .. }, ..) => from.len() + to.len(),
            Found::System(at, ..) => id_of(at).map_or(0, str::len),
        }
    }

    pub(super) fn make(self) -> Changed {
        let owned = |file: Option<&str>| file.map(str::to_owned);
        match self {
            Found::Node(node, under_planned) => Changed::Node {
                node: Box::new(node.clone()),
                under_planned,
            },
            Found::Flow(id, change, file) => Changed::Flow {
                id: id.to_owned(),
                change,
                file: owned(file),
            },
            Found::System(at, change, under_planned) => Changed::System {
                at: at.clone(),
                change,
                under_planned,
            },
            Found::Annotation(id, change, file) => Changed::Annotation {
                id: id.to_owned(),
                change,
                file: owned(file),
            },
        }
    }
}

/// Every change that the plan does not name, those in doubt last. `entries` are the planned ids that
/// stand for entries of `system.json`.
pub(super) fn unplanned<'d>(
    diff: &'d Diff,
    planned: &Planned<'_>,
    entries: &Entries<'_>,
    sparse: bool,
) -> Vec<(Found<'d>, Option<Why<'d>>)> {
    let around = Around::of(diff, planned);
    let mut out: Vec<(Found<'d>, Option<Why<'d>>)> = Vec::new();
    let copies = more_copies(diff, planned);
    let listed =
        |n: &&NodeDiff| !is_planned(n, planned) || copies.contains(&std::ptr::from_ref(*n));
    for node in diff.nodes.iter().filter(listed) {
        let why = match node.change {
            NodeChange::NotComparable => not_comparable(node),
            NodeChange::Removed if sparse => Some((UnsureReason::SparseCheckout, path_of(node))),
            _ => None,
        };
        // A copy of a planned one would be inside itself.
        let under_planned = !is_planned(node, planned) && around.holds(node);
        out.push((Found::Node(node, under_planned), why));
    }
    let mut declare = |found, change, gap, file| {
        if change != DeclaredChange::Bookkeeping {
            let why = doubt_of(change, gap, sparse);
            out.push((found, why.map(|reason| (reason, file))));
        }
    };
    for flow in diff.flows.iter().filter(|f| !planned.has_flow(&f.id)) {
        let file = flow.compare.as_deref().or(flow.base.as_deref());
        let found = Found::Flow(&flow.id, flow.change, file);
        declare(found, flow.change, flow.reason, file);
    }
    // Of several alike with one id, the plan's entry is about the first.
    let mut named: HashSet<&str> = HashSet::new();
    for entry in &diff.system {
        let is_planned =
            id_of(&entry.at).is_some_and(|id| entries.is_own(entry) && named.insert(id));
        if !is_planned {
            let under = match &entry.at {
                SystemRef::Relation { from, to, .. } => {
                    planned.has_node(from) || planned.has_node(to)
                }
                _ => false,
            };
            let found = Found::System(&entry.at, entry.change, under);
            declare(found, entry.change, entry.reason, Some(SYSTEM_FILE));
        }
    }
    for a in &diff.annotations {
        let mut ids = [Some(&a.id), a.base_id.as_ref()].into_iter().flatten();
        let named = ids.any(|id| planned.has_node(id));
        // Any other marks its definition, which is in the diff's nodes.
        let alone = a.node.is_none() || a.change == DeclaredChange::NotComparable;
        if alone && !named {
            let found = Found::Annotation(&a.id, a.change, file_of(a));
            declare(found, a.change, a.reason, file_of(a));
        }
    }
    out.sort_by_key(|(_, why)| why.is_some());
    out
}

/// A changed file, and why what is said of it is not certain.
#[derive(Debug, Clone, Copy)]
pub(super) struct FileFound<'d> {
    pub(super) path: &'d str,
    pub(super) change: FileStatus,
    pub(super) why: Option<Why<'d>>,
}

/// Changed files that show no changed definition, and those that could not be fully compared, which may
/// hold more than they show. A changed annotation does not show that the code changed.
pub(super) fn quiet_files(diff: &Diff, sparse: bool) -> Vec<FileFound<'_>> {
    let shown: HashSet<&str> = diff
        .nodes
        .iter()
        .filter(|n| !only_annotation(n))
        .flat_map(|n| [&n.compare, &n.base].into_iter().flatten())
        .map(|s| s.path.as_str())
        .collect();
    let quiet = diff
        .files
        .iter()
        .filter(|f| f.base.is_some() || f.compare.is_some() || !shown.contains(f.path.as_str()));
    quiet
        .map(|f| {
            let gaps = [&f.compare, &f.base].into_iter().flatten();
            let gap = gaps.flat_map(|g| &g.reasons).next();
            let missing = sparse && f.change == FileStatus::Removed;
            let reason = gap
                .map(|&reason| UnsureReason::from(reason))
                .or(missing.then_some(UnsureReason::SparseCheckout));
            FileFound {
                path: &f.path,
                change: f.change,
                why: reason.map(|reason| (reason, None)),
            }
        })
        .collect()
}

/// Files that are new or have a new definition, and that no container claims at the source, whose
/// meaning is `meaning`. `unseen` are changed files that the diff does not have.
pub(super) fn unassigned<'d>(
    diff: &'d Diff,
    unseen: &[FileFound<'d>],
    meaning: &Meaning,
) -> Vec<FileFound<'d>> {
    let mut out: BTreeMap<&str, (FileStatus, Option<Why<'d>>)> = BTreeMap::new();
    // The diff worked out the container of each file that shows a definition.
    let nodes = diff.nodes.iter().filter_map(|n| n.compare.as_ref());
    let known: HashMap<&str, bool> = nodes
        .map(|s| (s.path.as_str(), s.container.is_some()))
        .collect();
    let is_claimed = |path: &str| {
        let known = known.get(path).copied();
        known.unwrap_or_else(|| meaning.container_of(path).is_some())
    };
    let files = diff.files.iter().map(|f| (f.path.as_str(), f.change));
    for (path, change) in files.chain(unseen.iter().map(|f| (f.path, f.change))) {
        if change == FileStatus::Added && !is_claimed(path) {
            out.insert(path, (change, None));
        }
    }
    for node in &diff.nodes {
        let Some(new) = node.compare.as_ref().filter(|s| s.container.is_none()) else {
            continue;
        };
        // One that only moved within its file, or got another name there, is not new.
        if node.base.as_ref().is_some_and(|old| old.path == new.path) {
            continue;
        }
        let why = not_comparable(node).map(|(reason, _)| (reason, None));
        let seen = out.entry(&new.path).or_insert((FileStatus::Modified, why));
        // One that is new for certain is enough.
        if why.is_none() {
            seen.1 = None;
        }
    }
    let files = out.into_iter();
    files
        .map(|(path, (change, why))| FileFound { path, change, why })
        .collect()
}
