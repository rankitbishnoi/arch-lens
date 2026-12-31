//! What became of each planned id: whether each list holds it, then what the diff says of it. The diff
//! alone is not enough, since it says nothing of an id that never was, and calls one of two copies
//! removed while the other is still there.

use std::collections::{HashMap, HashSet};

use crate::index::query::unchecked_paths;
use crate::schema::TicketRecord;

use super::super::diff::{
    DeclaredChange, DeclaredGap, Diff, NodeChange, NodeDiff, NodeSide, ParentRef, SystemDiff,
    SystemRef,
};
use super::super::meaning::{Declares, Meaning, SYSTEM_FILE};
use super::super::validate::{MAX_RENAMED_TO, RenamedTo};
use super::super::views::{BATCH_IDS, PATHS_PER_ID, unchanged};
use super::super::{Capped, Change, Prepared, Query, QueryError};
use super::changes::{file_of, id_of, node_bytes, not_comparable, only_annotation, path_of};
use super::lines::{Evidence, Lines};
use super::{
    Happened, PlanEntry, PlanOutcome, PlanPart, PlanPlace, PlanRename, Unsure, UnsureReason, Why,
};

/// The most places given for one entry.
const MAX_PLACES: usize = 16;

/// The most text of paths gone through to tell which definitions are in files left out.
const MAX_PATH_BYTES: usize = 16 << 20;

/// What each path counts besides its text, so that very many short ones are bounded too.
const PATH_COST: usize = 256;

/// One entry of a plan: its part, its list and its id.
pub(super) type Entry<'m> = (PlanPart, Change, &'m str);

/// The ids a plan names.
#[derive(Debug, Default)]
pub(super) struct Planned<'m> {
    /// As written, each once in each list.
    entries: Vec<Entry<'m>>,
    nodes: HashSet<&'m str>,
    flows: HashSet<&'m str>,
    /// The nodes to add, and those to remove.
    to_add: HashSet<&'m str>,
    to_remove: HashSet<&'m str>,
}

impl<'m> Planned<'m> {
    pub(super) fn of(record: Option<&'m TicketRecord>) -> Self {
        let mut out = Planned::default();
        let Some(plan) = record.and_then(|r| r.plan.as_ref()) else {
            return out;
        };
        for (part, set) in [(PlanPart::Node, &plan.nodes), (PlanPart::Flow, &plan.flows)] {
            let lists = [
                (Change::Add, &set.add),
                (Change::Modify, &set.modify),
                (Change::Remove, &set.remove),
            ];
            for (change, ids) in lists {
                let mut seen = HashSet::new();
                for id in ids.iter().map(String::as_str) {
                    if seen.insert(id) {
                        out.entries.push((part, change, id));
                    }
                }
                match part {
                    PlanPart::Node => out.nodes.extend(&seen),
                    PlanPart::Flow => out.flows.extend(&seen),
                }
                match (part, change) {
                    (PlanPart::Node, Change::Add) => out.to_add = seen,
                    (PlanPart::Node, Change::Remove) => out.to_remove = seen,
                    _ => {}
                }
            }
        }
        out
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether some list of the plan's nodes has `id`.
    pub(super) fn has_node(&self, id: &str) -> bool {
        self.nodes.contains(id)
    }

    /// Node `id` as the plan has it, if some list does.
    pub(super) fn node(&self, id: &str) -> Option<&'m str> {
        self.nodes.get(id).copied()
    }

    /// Whether the plan is to remove node `id`.
    pub(super) fn removes_node(&self, id: &str) -> bool {
        self.to_remove.contains(id)
    }

    /// Whether some list of the plan's flows has `id`.
    pub(super) fn has_flow(&self, id: &str) -> bool {
        self.flows.contains(id)
    }

    /// The ids of its nodes, sorted.
    pub(super) fn node_ids(&self) -> Vec<&'m str> {
        let mut ids: Vec<&str> = self.nodes.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Each entry with its verdict: by outcome, those not built first, then in the plan's order.
    pub(super) fn each<'d>(
        &self,
        judge: impl Fn(Entry<'m>) -> Verdict<'d>,
    ) -> Vec<(Entry<'m>, Verdict<'d>)> {
        let mut out: Vec<_> = self.entries.iter().map(|&e| (e, judge(e))).collect();
        out.sort_by_key(|(_, v)| v.outcome);
        out
    }
}

/// What became of one entry, before it is written out.
#[derive(Debug)]
pub(super) struct Verdict<'d> {
    pub(super) outcome: PlanOutcome,
    pub(super) happened: Option<Happened>,
    /// The definitions with the id that changed or cannot be compared.
    nodes: Vec<&'d NodeDiff>,
    /// Definitions that have the id on one side and another one on the other.
    renamed: Vec<&'d NodeDiff>,
    unsure: Option<Why<'d>>,
}

impl<'d> Verdict<'d> {
    fn of(outcome: PlanOutcome, happened: Happened) -> Self {
        Verdict {
            outcome,
            happened: Some(happened),
            nodes: Vec::new(),
            renamed: Vec::new(),
            unsure: None,
        }
    }

    pub(super) fn unsure(reason: UnsureReason, path: Option<&'d str>) -> Self {
        Verdict {
            outcome: PlanOutcome::Unsure,
            happened: None,
            nodes: Vec::new(),
            renamed: Vec::new(),
            unsure: Some((reason, path)),
        }
    }

    pub(super) fn entry(&self, (part, planned, id): Entry<'_>) -> PlanEntry {
        let mut renamed = Capped::new();
        for node in &self.renamed {
            if let (Some(new), Some(old), Some(linked_by)) =
                (&node.compare, &node.base, node.linked_by)
            {
                renamed.push_with(MAX_RENAMED_TO, || PlanRename {
                    base_id: old.id.clone(),
                    to: RenamedTo {
                        id: new.id.clone(),
                        path: new.path.clone(),
                        linked_by,
                    },
                });
            }
        }
        let mut places = Capped::new();
        for node in &self.nodes {
            places.push_with(MAX_PLACES, || PlanPlace {
                path: path_of(node).unwrap_or_default().to_owned(),
                change: node.change,
                fields: node.fields.clone(),
            });
        }
        PlanEntry {
            id: id.to_owned(),
            part,
            planned,
            outcome: self.outcome,
            happened: self.happened,
            places,
            renamed,
            unsure: self.unsure.map(Unsure::of),
        }
    }

    /// Whether [`Self::entry`] lists every place and rename.
    pub(super) fn is_whole(&self) -> bool {
        self.nodes.len() <= MAX_PLACES && self.renamed.len() <= MAX_RENAMED_TO
    }

    /// The text [`Self::entry`] holds, in bytes, without making it.
    pub(super) fn bytes(&self, (_, _, id): &Entry<'_>) -> usize {
        let renamed = self.renamed.iter().take(MAX_RENAMED_TO);
        let renamed = renamed.map(|n| std::mem::size_of::<PlanRename>() + node_bytes(n));
        let places = self.nodes.iter().take(MAX_PLACES).map(|n| {
            std::mem::size_of::<PlanPlace>() + path_of(n).map_or(0, str::len) + n.fields.len()
        });
        id.len()
            + places.sum::<usize>()
            + self.unsure.and_then(|(_, p)| p).map_or(0, str::len)
            + renamed.sum::<usize>()
    }
}

/// The namespaces of ids that agents write (page 02, "Node IDs"). `system.json` can declare any id, but
/// only one of these stands for its entry in a plan: under another one, a definition was planned.
const ENTRY_NAMESPACES: [&str; 3] = ["sys:", "infra:", "ext:"];

/// The planned ids that stand for entries of `system.json`: which list of the file each is in, and which
/// side has it there. Several entries can share an id: it stands for the first at the base, or at the
/// source when the base has none.
#[derive(Debug, Default)]
pub(super) struct Entries<'d>(HashMap<&'d str, (u8, [bool; 2])>);

/// Which list of `system.json` an entry is in.
fn kind_of(at: &SystemRef) -> u8 {
    match at {
        SystemRef::Actor { .. } => 0,
        SystemRef::External { .. } => 1,
        SystemRef::Container { .. } => 2,
        SystemRef::Infra { .. } => 3,
        SystemRef::Relation { .. } => 4,
    }
}

impl<'d> Entries<'d> {
    /// Those of `planned` that no list holds as a definition; `meanings` and `held` are the base's, then
    /// the source's.
    pub(super) fn of(
        planned: &Planned<'_>,
        meanings: [&'d Meaning; 2],
        held: &[HashSet<&str>; 2],
    ) -> Self {
        let mut out: HashMap<&str, (u8, [bool; 2])> = HashMap::new();
        for (side, meaning) in meanings.into_iter().enumerate() {
            let system = &meaning.system;
            let actors = system.actors.iter().map(|e| (0, &e.id));
            let external = system.external.iter().map(|e| (1, &e.id));
            let containers = system.containers.iter().map(|e| (2, &e.id));
            let infra = system.infra.iter().map(|e| (3, &e.id));
            for (kind, id) in actors.chain(external).chain(containers).chain(infra) {
                let named = ENTRY_NAMESPACES.iter().any(|n| id.starts_with(n));
                if !named || !planned.has_node(id) || held.iter().any(|h| h.contains(&**id)) {
                    continue;
                }
                let (known, on) = out.entry(id).or_insert((kind, [false; 2]));
                if *known == kind {
                    on[side] = true;
                }
            }
        }
        Entries(out)
    }

    pub(super) fn has(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Whether `entry` is what happened to the entry a planned id stands for, and not to another one with
    /// that id.
    pub(super) fn is_own(&self, entry: &SystemDiff) -> bool {
        let Some((kind, on)) = id_of(&entry.at).and_then(|id| self.0.get(id)) else {
            return false;
        };
        // On both sides, one that came or went is another one.
        let came_or_went = matches!(
            entry.change,
            DeclaredChange::Added | DeclaredChange::Removed
        );
        *kind == kind_of(&entry.at) && !(came_or_went && *on == [true; 2])
    }
}

/// What the diff says of something declared in the `.arch` files.
type Declared = (DeclaredChange, Option<DeclaredGap>);

/// What the diff says of the planned ids, gathered in one pass over it.
#[derive(Default)]
struct Facts<'d> {
    /// Definitions with a planned id on either side.
    nodes: HashMap<&'d str, Vec<&'d NodeDiff>>,
    /// Planned definitions around a change: whether something in them is known to have changed, and
    /// the file in which something cannot be compared.
    around: HashMap<&'d str, (bool, Option<&'d str>)>,
    /// Planned ids whose annotation cannot be compared.
    annotations: HashMap<&'d str, Why<'d>>,
    /// The entries of `system.json`, and the flows.
    system: HashMap<&'d str, Declared>,
    /// What happened to the annotations of the entries of `system.json`.
    notes: HashMap<&'d str, Declared>,
    flows: HashMap<&'d str, Declared>,
}

impl<'d> Facts<'d> {
    fn of(diff: &'d Diff, planned: &Planned<'_>, entries: &Entries<'_>) -> Self {
        let mut out = Facts::default();
        for node in &diff.nodes {
            let [new, old] = [&node.compare, &node.base].map(|s| s.as_ref().map(|s| &*s.id));
            for id in [new, old.filter(|_| old != new)].into_iter().flatten() {
                if planned.has_node(id) {
                    out.nodes.entry(id).or_default().push(node);
                }
            }
        }
        for parent in &diff.parents {
            if let ParentRef::Node { id, path, .. } = &parent.at
                && planned.has_node(id)
            {
                let around = out.around.entry(id).or_default();
                around.0 |= parent.contains_changes;
                if parent.counts.not_comparable > 0 {
                    around.1 = around.1.or(Some(path));
                }
            }
        }
        for a in &diff.annotations {
            let Some(reason) = a.reason else { continue };
            for id in [Some(&a.id), a.base_id.as_ref()].into_iter().flatten() {
                if planned.has_node(id) {
                    out.annotations.insert(id, (reason.into(), file_of(a)));
                }
            }
        }
        for entry in &diff.system {
            if let Some(id) = id_of(&entry.at)
                && entries.is_own(entry)
            {
                // Of several alike, the first: the others are listed as not planned.
                let first = (entry.change, entry.reason);
                out.system.entry(id).or_insert(first);
            }
        }
        // An annotation on an entry of `system.json` marks no definition.
        for a in &diff.annotations {
            let same = matches!(a.change, DeclaredChange::Bookkeeping);
            if !same && entries.has(&a.id) {
                let change = match a.reason {
                    Some(_) => DeclaredChange::NotComparable,
                    None => DeclaredChange::Modified,
                };
                out.notes.insert(&a.id, (change, a.reason));
            }
        }
        for flow in &diff.flows {
            if planned.has_flow(&flow.id) {
                out.flows.insert(&flow.id, (flow.change, flow.reason));
            }
        }
        out
    }
}

/// What may keep files out of the working tree's list.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hidden<'d> {
    /// Whether files may be missing from it on purpose.
    pub(super) sparse: bool,
    /// A new or changed file that the diff does not have: what seems to be gone may be in it.
    pub(super) unseen: Option<&'d str>,
}

/// Everything the entries of one plan are judged by.
pub(super) struct Judge<'d> {
    facts: Facts<'d>,
    to_add: HashSet<&'d str>,
    to_remove: HashSet<&'d str>,
    entries: &'d Entries<'d>,
    /// Which planned nodes the base's list and the source's hold.
    held: [HashSet<&'d str>; 2],
    /// The base's meaning, then the source's.
    meanings: [&'d Meaning; 2],
    hidden: Hidden<'d>,
    /// What the changed lines say of them.
    lines: &'d HashMap<&'d str, Evidence<'d>>,
    /// Those to modify that are the same, in a file whose changed lines were not compared.
    in_files_left_out: HashSet<&'d str>,
    /// Why a node that neither side has may be there all the same.
    doubts: HashMap<&'d str, Why<'d>>,
}

impl<'d> Judge<'d> {
    /// `None` when the list of `source` has moved.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        q: &mut Query<'_>,
        source: &Prepared,
        diff: &'d Diff,
        planned: &Planned<'d>,
        entries: &'d Entries<'d>,
        held: &[HashSet<&'d str>; 2],
        meanings: [&'d Meaning; 2],
        hidden: Hidden<'d>,
        lines: &'d Lines<'d>,
        doubts: impl Iterator<Item = (&'d str, Why<'d>)>,
    ) -> Result<Option<Self>, QueryError> {
        let facts = Facts::of(diff, planned, entries);
        let listed = planned.entries.iter();
        let quiet: Vec<&str> = listed
            .filter(|(part, change, _)| (*part, *change) == (PlanPart::Node, Change::Modify))
            .map(|&(_, _, id)| id)
            .filter(|id| held.iter().all(|h| h.contains(id)) && !facts.nodes.contains_key(id))
            .collect();
        let left_out: HashSet<&str> = lines.left_out.keys().copied().collect();
        let Some(in_files_left_out) = in_files(q, source, &quiet, &left_out)? else {
            return Ok(None);
        };
        Ok(Some(Judge {
            facts,
            to_add: planned.to_add.clone(),
            to_remove: planned.to_remove.clone(),
            entries,
            held: held.clone(),
            meanings,
            hidden,
            lines: &lines.evidence,
            in_files_left_out,
            doubts: doubts.collect(),
        }))
    }

    pub(super) fn verdict(&self, (part, planned, id): Entry<'_>) -> Verdict<'d> {
        if part == PlanPart::Flow {
            let on = self.meanings.map(|m| m.flows.contains_key(id));
            let change = self.facts.flows.get(id).copied();
            return self.declared(planned, on, change, self.hidden_flow(on != [false; 2]));
        }
        let held = [0, 1].map(|side| self.held[side].contains(id));
        if let Some(&(_, in_system)) = self.entries.0.get(id) {
            let change = self.facts.system.get(id).copied();
            let note = self.facts.notes.get(id).copied();
            let mut verdict = self.declared(planned, in_system, change.or(note), None);
            if change.is_none() && verdict.happened == Some(Happened::Modified) {
                verdict.happened = Some(Happened::Annotated);
            }
            // Another entry may still have the id, and one that is still there is not removed.
            if planned == Change::Remove
                && verdict.outcome == PlanOutcome::Built
                && self.meanings[1].system_ids.contains(id)
            {
                return Verdict::of(PlanOutcome::NotBuilt, Happened::Modified);
            }
            return verdict;
        }
        let verdict = match held {
            [false, false] => self.on_neither_side(id),
            [false, true] => self.only_at_the_source(planned, id),
            [true, false] => self.only_at_the_base(planned, id),
            [true, true] => self.on_both_sides(planned, id),
        };
        Verdict {
            nodes: self.nodes(id).0.to_vec(),
            ..verdict
        }
    }

    /// What the diff says of node `id`, and why one of its copies cannot be compared, if so.
    fn nodes(&self, id: &str) -> (&[&'d NodeDiff], Option<Why<'d>>) {
        let nodes = self.facts.nodes.get(id).map_or(&[][..], Vec::as_slice);
        (nodes, nodes.iter().find_map(|n| not_comparable(n)))
    }

    fn on_neither_side(&self, id: &str) -> Verdict<'d> {
        if self.hidden.sparse {
            return Verdict::unsure(UnsureReason::SparseCheckout, None);
        }
        // Either may have declared it.
        if self
            .meanings
            .iter()
            .any(|m| m.unusable(SYSTEM_FILE).is_some())
        {
            return Verdict::unsure(UnsureReason::SystemFile, Some(SYSTEM_FILE));
        }
        match self.doubts.get(id) {
            Some(&(reason, path)) => Verdict::unsure(reason, path),
            None => Verdict::of(PlanOutcome::NotBuilt, Happened::NotThere),
        }
    }

    fn only_at_the_source(&self, planned: Change, id: &str) -> Verdict<'d> {
        let (nodes, unclear) = self.nodes(id);
        let renamed = under_two_ids(nodes);
        let happened = match renamed.is_empty() {
            true => Happened::Added,
            false => Happened::Renamed,
        };
        let outcome = match planned {
            // It is there, whatever it was before.
            Change::Remove => PlanOutcome::NotBuilt,
            _ if unclear.is_some() => {
                let (reason, path) = unclear.unwrap_or((UnsureReason::NotCompared, None));
                return Verdict::unsure(reason, path);
            }
            _ if nodes.is_empty() => return Verdict::unsure(UnsureReason::IndexMismatch, None),
            // Under another name before: planned only when that one was to go.
            Change::Add if all_in(&renamed, |n| &n.base, &self.to_remove) => PlanOutcome::Built,
            _ => PlanOutcome::BuiltAnotherWay,
        };
        Verdict {
            renamed,
            ..Verdict::of(outcome, happened)
        }
    }

    fn only_at_the_base(&self, planned: Change, id: &str) -> Verdict<'d> {
        let (nodes, unclear) = self.nodes(id);
        if let Some((reason, path)) = unclear {
            return Verdict::unsure(reason, path);
        }
        if nodes.is_empty() {
            return Verdict::unsure(UnsureReason::IndexMismatch, None);
        }
        let removed = nodes.iter().find(|n| n.change == NodeChange::Removed);
        if let Some(removed) = removed.filter(|_| self.hidden.sparse) {
            return Verdict::unsure(UnsureReason::SparseCheckout, path_of(removed));
        }
        if removed.is_some()
            && planned == Change::Remove
            && let Some(path) = self.hidden.unseen
        {
            return Verdict::unsure(UnsureReason::NotIndexed, Some(path));
        }
        let renamed = under_two_ids(nodes);
        if renamed.is_empty() {
            let outcome = match planned {
                Change::Remove => PlanOutcome::Built,
                _ => PlanOutcome::NotBuilt,
            };
            return Verdict::of(outcome, Happened::Removed);
        }
        let all_to_add = all_in(&renamed, |n| &n.compare, &self.to_add);
        let outcome = match planned {
            Change::Add => PlanOutcome::NotBuilt,
            // The code is still there. Under a name the plan has, that is how it plans a rename.
            Change::Remove if all_to_add => PlanOutcome::Built,
            _ => PlanOutcome::BuiltAnotherWay,
        };
        Verdict {
            renamed,
            ..Verdict::of(outcome, Happened::Renamed)
        }
    }

    fn on_both_sides(&self, planned: Change, id: &str) -> Verdict<'d> {
        let (nodes, unclear) = self.nodes(id);
        let find = |change: NodeChange| {
            let mut known = nodes.iter().filter(|n| n.reason.is_none());
            known.find(|n| n.change == change).copied()
        };
        let (contains, unclear_under) = self.facts.around.get(id).copied().unwrap_or_default();
        let known = nodes.iter().filter(|n| n.reason.is_none());
        let modified: Vec<_> = known.filter(|n| n.change == NodeChange::Modified).collect();
        let elsewhere = |n: &NodeDiff| match (&n.base, &n.compare) {
            (Some(old), Some(new)) => old.path != new.path,
            _ => false,
        };
        // One that moved and has another annotation is modified in the diff.
        let moved = find(NodeChange::Renamed).is_some() || modified.iter().any(|n| elsewhere(n));
        let changed = if modified.iter().any(|n| !only_annotation(n)) {
            Some(Happened::Modified)
        } else if moved {
            Some(Happened::Moved)
        } else if contains {
            Some(Happened::ContainsChanges)
        } else {
            (!modified.is_empty()).then_some(Happened::Annotated)
        };
        let copy = if find(NodeChange::Removed).is_some() {
            Some(Happened::CopyRemoved)
        } else {
            find(NodeChange::Added).map(|_| Happened::CopyAdded)
        };
        let lines = self.lines.get(id).copied();
        let as_lines_say = match lines {
            Some(Evidence::Touched) => Happened::Touched,
            _ => Happened::Unchanged,
        };
        if planned == Change::Remove {
            // Still there: that is all that counts.
            let happened = changed.or(copy).unwrap_or(as_lines_say);
            return Verdict::of(PlanOutcome::NotBuilt, happened);
        }
        if let Some(happened) = changed {
            let outcome = match planned {
                Change::Modify => PlanOutcome::Built,
                _ => PlanOutcome::BuiltAnotherWay,
            };
            return Verdict::of(outcome, happened);
        }
        let unclear = unclear
            .or(unclear_under.map(|path| (UnsureReason::MembersNotComparable, Some(path))))
            .or(self.facts.annotations.get(id).copied());
        if let Some((reason, path)) = unclear {
            return Verdict::unsure(reason, path);
        }
        if let Some(happened) = copy {
            return Verdict::of(PlanOutcome::BuiltAnotherWay, happened);
        }
        match lines {
            // Lines are enough to say that it was worked on, and never that it is new.
            _ if planned != Change::Modify => Verdict::of(PlanOutcome::NotBuilt, as_lines_say),
            Some(Evidence::Touched) => Verdict::of(PlanOutcome::Built, Happened::Touched),
            Some(Evidence::Unsure(reason, path)) => Verdict::unsure(reason, Some(path)),
            None if self.in_files_left_out.contains(id) => {
                Verdict::unsure(UnsureReason::LinesNotCompared, None)
            }
            None => Verdict::of(PlanOutcome::NotBuilt, Happened::Unchanged),
        }
    }

    /// What became of something an `.arch` file declares, given which side declares it, what the diff
    /// says of it, and why it may be there, or have changed, unseen.
    fn declared(
        &self,
        planned: Change,
        on: [bool; 2],
        change: Option<Declared>,
        hidden: Option<Why<'d>>,
    ) -> Verdict<'d> {
        use {Change as C, DeclaredChange as D, Happened as H, PlanOutcome as O};
        let [base, source] = on;
        let (change, gap) = change.map_or((None, None), |(c, gap)| (Some(c), gap));
        let changed = !matches!(change, None | Some(D::Bookkeeping));
        if planned != C::Remove || !source {
            if change == Some(D::NotComparable) {
                let reason = gap.map_or(UnsureReason::NotCompared, UnsureReason::from);
                return Verdict::unsure(reason, None);
            }
            if !source && self.hidden.sparse {
                return Verdict::unsure(UnsureReason::SparseCheckout, None);
            }
        }
        let or_hidden = |happened| match hidden {
            Some((reason, path)) => Verdict::unsure(reason, path),
            None => Verdict::of(O::NotBuilt, happened),
        };
        match (base, source, planned) {
            (false, false, _) => or_hidden(H::NotThere),
            (false, true, C::Add) => Verdict::of(O::Built, H::Added),
            (false, true, C::Modify) => Verdict::of(O::BuiltAnotherWay, H::Added),
            (false, true, C::Remove) => Verdict::of(O::NotBuilt, H::Added),
            (true, false, C::Remove) => Verdict::of(O::Built, H::Removed),
            (true, false, _) => Verdict::of(O::NotBuilt, H::Removed),
            (true, true, C::Remove) if changed => Verdict::of(O::NotBuilt, H::Modified),
            (true, true, C::Modify) if changed => Verdict::of(O::Built, H::Modified),
            (true, true, C::Add) if changed => Verdict::of(O::BuiltAnotherWay, H::Modified),
            (true, true, C::Modify) => or_hidden(H::Unchanged),
            (true, true, _) => Verdict::of(O::NotBuilt, H::Unchanged),
        }
    }

    /// Why a flow may be on a side unseen, or, when one of them has it, may have changed there unseen.
    fn hidden_flow(&self, there: bool) -> Option<Why<'d>> {
        if there {
            // One whose id is taken is left out, whatever it says.
            let twice = self.meanings.iter().any(|m| m.flows_left_out > 0);
            return twice.then_some((UnsureReason::DuplicateFlow, None));
        }
        let nothing = Meaning::default();
        let hides = |m: &&Meaning| m.may_hide_from(&nothing, Declares::Flows);
        let hidden = self.meanings.iter().any(hides);
        hidden.then_some((UnsureReason::MeaningMayHaveMoved, None))
    }
}

/// Those of `nodes` that have another id on each side.
fn under_two_ids<'d>(nodes: &[&'d NodeDiff]) -> Vec<&'d NodeDiff> {
    let nodes = nodes.iter().copied();
    nodes.filter(|n| n.linked_by.is_some()).collect()
}

/// Whether the id that each of `renamed` has on `side` is one of `ids`.
fn all_in(
    renamed: &[&NodeDiff],
    side: impl Fn(&NodeDiff) -> &Option<NodeSide>,
    ids: &HashSet<&str>,
) -> bool {
    let mut sides = renamed.iter().filter_map(|n| side(n).as_ref());
    sides.all(|s| ids.contains(s.id.as_str()))
}

/// Of `ids`, those that are at a path in `wanted` in `p`'s list, or at as many paths as are looked at.
/// The rest count as such too once [`MAX_PATH_BYTES`] of paths were gone through, since many ids can
/// share many long paths. `None` when the list has moved.
fn in_files<'i>(
    q: &mut Query<'_>,
    p: &Prepared,
    ids: &[&'i str],
    wanted: &HashSet<&str>,
) -> Result<Option<HashSet<&'i str>>, QueryError> {
    let mut out = HashSet::new();
    if wanted.is_empty() {
        return Ok(Some(out));
    }
    let mut read = 0usize;
    for batch in ids.chunks(BATCH_IDS) {
        let found = q.index.read(|conn, _| {
            if !unchanged(conn, p)? {
                return Ok(None);
            }
            let mut found: Vec<&'i str> = Vec::new();
            let mut paths = vec![0usize; batch.len()];
            let mut read = read;
            unchecked_paths(conn, &p.list, batch, PATHS_PER_ID, &mut |i, path| {
                paths[i] += 1;
                if paths[i] == PATHS_PER_ID || wanted.contains(path.as_str()) {
                    found.push(batch[i]);
                }
                read = read.saturating_add(path.len() + PATH_COST);
                if read > MAX_PATH_BYTES {
                    found.extend(&batch[i..]);
                }
                read <= MAX_PATH_BYTES
            })?;
            Ok(Some((found, read)))
        })?;
        let Some((found, now)) = found else {
            return Ok(None);
        };
        read = now;
        out.extend(found);
    }
    Ok(Some(out))
}
