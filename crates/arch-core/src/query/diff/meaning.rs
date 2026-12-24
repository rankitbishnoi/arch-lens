//! What differs in the meaning layer: annotations, which follow a renamed definition, flows and
//! their steps, and the entries of `system.json`; and which definitions a changed annotation
//! marks.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Serialize;

use crate::index::IndexError;
use crate::index::changes::held_ids;
use crate::index::query::unchecked_paths;
use crate::schema::{Annotation, Flow, Relation, Step, SystemFile};

use super::super::meaning::{Declares, Meaning, Unusable};
use super::super::views::PATHS_PER_ID;
use super::super::{Presence, Query, QueryError, UNASSIGNED};
use super::nodes::{self, Annotated, ComparedFile, Settled};
use super::{BASE, BATCH_FILES, BATCH_IDS, Budget, COMPARE, Read, Sides, TooLarge, other};

/// Where `system.json` is.
const SYSTEM_FILE: &str = ".arch/system.json";

/// What happened to something the meaning layer declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeclaredChange {
    /// Only on the side asked about.
    Added,
    /// On both, and not the same.
    Modified,
    /// Only on the base side.
    Removed,
    /// Only bookkeeping differs: approvals, and links to tickets and pull requests. It marks
    /// nothing as changed.
    Bookkeeping,
    /// It cannot be said what happened to it, because a file that may declare it could not be
    /// used on one side.
    NotComparable,
}

/// Why something the meaning layer declares cannot be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeclaredGap {
    /// The file that declares it on one side is there on the other, and could not be read or
    /// parsed.
    Unreadable,
    /// The file that declares it on one side is past what is read of the other side's meaning
    /// ([`MAX_MEANING_FILES`](super::super::MAX_MEANING_FILES),
    /// [`MAX_MEANING_BYTES`](super::super::MAX_MEANING_BYTES)).
    LeftOut,
    /// It is missing on one side, and a file there that may declare it could not be used, though
    /// the other side has no such trouble with that file: it may have moved into it. One such file
    /// is enough for all that is missing there.
    MayHaveMoved,
}

/// A part of an annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AnnotationField {
    /// The description.
    Description,
    /// The tags.
    Tags,
    /// The lifecycle.
    Lifecycle,
    /// The infrastructure it uses.
    Infra,
    /// The linked documents.
    Docs,
    /// The linked tickets. Bookkeeping.
    Tickets,
    /// The linked pull requests. Bookkeeping.
    Prs,
    /// The approvals. Bookkeeping.
    Approvals,
}

impl AnnotationField {
    fn is_bookkeeping(self) -> bool {
        matches!(
            self,
            AnnotationField::Tickets | AnnotationField::Prs | AnnotationField::Approvals
        )
    }
}

/// One annotation that differs, or that could not be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AnnotationDiff {
    /// The id of the node it is about: for a renamed one, the id on the side asked about.
    pub id: String,
    /// The node's id on the base side, when it was renamed.
    pub base_id: Option<String>,
    /// What happened to it. An annotation that is empty on one side and missing on the other is
    /// the same.
    pub change: DeclaredChange,
    /// The parts that differ; for one on a single side, the parts it has. Empty when it cannot
    /// be compared.
    pub fields: Vec<AnnotationField>,
    /// The file it is in on the base side.
    pub base: Option<String>,
    /// The file it is in on the side asked about.
    pub compare: Option<String>,
    /// Why it cannot be compared, for [`DeclaredChange::NotComparable`].
    pub reason: Option<DeclaredGap>,
    /// Which list holds a definition with this id, or both of a renamed one's. `None`: neither
    /// does, so the annotation is about nothing that was indexed and marks nothing.
    pub node: Option<Presence>,
}

/// A part of a flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FlowField {
    /// Which of the six flow types it is.
    Type,
    /// The label.
    Label,
    /// The tags.
    Tags,
    /// The steps, or their order.
    Steps,
    /// The tickets that touched it. Bookkeeping.
    Tickets,
    /// The approvals. Bookkeeping.
    Approvals,
}

impl FlowField {
    fn is_bookkeeping(self) -> bool {
        matches!(self, FlowField::Tickets | FlowField::Approvals)
    }
}

/// One flow that differs, or that could not be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct FlowDiff {
    /// The flow id.
    pub id: String,
    /// What happened to it.
    pub change: DeclaredChange,
    /// The parts that differ, for one on both sides that can be compared.
    pub fields: Vec<FlowField>,
    /// The file that declares it on the base side.
    pub base: Option<String>,
    /// The file that declares it on the side asked about.
    pub compare: Option<String>,
    /// The steps that differ: those on the side asked about in its order, then the removed ones
    /// in the base side's. All of them for a flow on one side only.
    pub steps: Vec<StepDiff>,
    /// Whether the steps both sides have run in another order.
    pub reordered: bool,
    /// Why it cannot be compared, for [`DeclaredChange::NotComparable`].
    pub reason: Option<DeclaredGap>,
}

/// What happened to a step of a flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepChange {
    /// Only on the side asked about.
    Added,
    /// Between the same two ends on both sides, with another label.
    Modified,
    /// Only on the base side.
    Removed,
}

/// One step of a flow that differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StepDiff {
    /// What happened to it.
    pub change: StepChange,
    /// The step on the base side.
    pub base: Option<StepSide>,
    /// The step on the side asked about.
    pub compare: Option<StepSide>,
}

/// A step on one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StepSide {
    /// Its position in the flow, from 0.
    pub position: u64,
    /// The id of the node it starts at.
    pub from: String,
    /// The id of the node it goes to.
    pub to: String,
    /// What passes between them.
    pub label: Option<String>,
}

/// An entry of `system.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "entry",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum SystemRef {
    /// A person or role.
    Actor {
        /// Its id.
        id: String,
    },
    /// A third-party system.
    External {
        /// Its id.
        id: String,
    },
    /// A container.
    Container {
        /// Its id.
        id: String,
    },
    /// A piece of infrastructure.
    Infra {
        /// Its id.
        id: String,
    },
    /// A declared relation, which has no id: with another end or relation it is another one.
    Relation {
        /// The id it starts at.
        from: String,
        /// The id it goes to.
        to: String,
        /// How the one relates to the other.
        relation: Relation,
    },
}

/// A part of a `system.json` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SystemField {
    /// The label.
    Label,
    /// What it is.
    Kind,
    /// The globs of the code a container claims.
    Paths,
}

/// One entry of `system.json` that differs, or that could not be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SystemDiff {
    /// Which entry.
    pub at: SystemRef,
    /// What happened to it. Nothing in an entry is bookkeeping.
    pub change: DeclaredChange,
    /// The parts that differ, for [`DeclaredChange::Modified`].
    pub fields: Vec<SystemField>,
    /// Why it cannot be compared, for [`DeclaredChange::NotComparable`].
    pub reason: Option<DeclaredGap>,
}

/// How many annotations, flows or `system.json` entries changed, by [`DeclaredChange`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DeclaredCounts {
    /// Added.
    pub added: u64,
    /// Modified.
    pub modified: u64,
    /// Removed.
    pub removed: u64,
    /// Only bookkeeping differs.
    pub bookkeeping: u64,
    /// Not comparable.
    pub not_comparable: u64,
}

impl DeclaredCounts {
    fn of(changes: impl Iterator<Item = DeclaredChange>) -> Self {
        let mut out = DeclaredCounts::default();
        for change in changes {
            *match change {
                DeclaredChange::Added => &mut out.added,
                DeclaredChange::Modified => &mut out.modified,
                DeclaredChange::Removed => &mut out.removed,
                DeclaredChange::Bookkeeping => &mut out.bookkeeping,
                DeclaredChange::NotComparable => &mut out.not_comparable,
            } += 1;
        }
        out
    }

    /// Whether anything is known to have changed that is more than bookkeeping.
    pub(super) fn any_change(&self) -> bool {
        self.added + self.modified + self.removed > 0
    }
}

/// How many flow steps changed, by [`StepChange`]. Those of a flow that cannot be compared are not
/// known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct StepCounts {
    /// Added.
    pub added: u64,
    /// Modified.
    pub modified: u64,
    /// Removed.
    pub removed: u64,
}

/// What differs in the meaning layer.
#[derive(Debug)]
pub(super) struct Declared {
    pub(super) annotations: Vec<AnnotationDiff>,
    pub(super) flows: Vec<FlowDiff>,
    pub(super) system: Vec<SystemDiff>,
}

impl Declared {
    /// The counts of the annotations, the flows, their steps and the entries of `system.json`.
    pub(super) fn counts(&self) -> (DeclaredCounts, DeclaredCounts, StepCounts, DeclaredCounts) {
        let mut steps = StepCounts::default();
        for step in self.flows.iter().flat_map(|f| &f.steps) {
            *match step.change {
                StepChange::Added => &mut steps.added,
                StepChange::Modified => &mut steps.modified,
                StepChange::Removed => &mut steps.removed,
            } += 1;
        }
        (
            DeclaredCounts::of(self.annotations.iter().map(|a| a.change)),
            DeclaredCounts::of(self.flows.iter().map(|f| f.change)),
            steps,
            DeclaredCounts::of(self.system.iter().map(|s| s.change)),
        )
    }
}

/// Compares the two sides' meaning. An annotation follows the definitions in `settled` that were
/// renamed. [`AnnotationDiff::node`] is left for [`find_nodes`].
pub(super) fn compare(
    sides: Sides<'_>,
    files: &[ComparedFile],
    settled: &Settled,
    budget: &mut Budget,
) -> Result<Declared, TooLarge> {
    let mut renamed: Vec<[&str; 2]> = settled
        .renamed
        .iter()
        .map(|r| {
            [COMPARE, BASE].map(|side| {
                let (f, i) = r.ats[side];
                files[f].lone[side][i].kept.id.as_str()
            })
        })
        .collect();
    // A definition renamed at two paths has one annotation.
    renamed.sort_unstable();
    renamed.dedup();
    let meanings = [COMPARE, BASE].map(|side| sides.meaning(side));
    Ok(Declared {
        annotations: annotations(meanings, &renamed, budget)?,
        flows: flows(meanings, budget)?,
        system: system(meanings, budget)?,
    })
}

/// By side, whether it may hold what the other side has and it seems not to: see
/// [`Meaning::may_hide_from`], which goes through every unusable file, so it is asked once.
fn may_hide(meanings: [&Meaning; 2], what: Declares) -> [bool; 2] {
    [COMPARE, BASE].map(|side| meanings[side].may_hide_from(meanings[other(side)], what))
}

/// Why something declared in the file `files[side]` on each side, if any, cannot be compared.
fn gap(
    meanings: [&Meaning; 2],
    files: [Option<&Arc<str>>; 2],
    may_hide: [bool; 2],
) -> Option<DeclaredGap> {
    for side in [COMPARE, BASE] {
        // Declared in one file on both sides, so both could read it. In two files, the first in
        // reading order counts, so the other one matters though something was found.
        if files[side] == files[other(side)] {
            return None;
        }
        let Some(there) = files[other(side)] else {
            continue;
        };
        match meanings[side].unusable(there) {
            Some(Unusable::Unreadable) => return Some(DeclaredGap::Unreadable),
            Some(Unusable::LeftOut) => return Some(DeclaredGap::LeftOut),
            None => {}
        }
    }
    [COMPARE, BASE]
        .into_iter()
        .any(|side| files[side].is_none() && may_hide[side])
        .then_some(DeclaredGap::MayHaveMoved)
}

/// What happened to something found on `sides`, whose parts that differ are `bookkeeping` only or
/// not.
fn change_of(found: [bool; 2], bookkeeping: bool) -> DeclaredChange {
    match found {
        _ if bookkeeping => DeclaredChange::Bookkeeping,
        [true, false] => DeclaredChange::Added,
        [false, true] => DeclaredChange::Removed,
        _ => DeclaredChange::Modified,
    }
}

fn annotation_fields(a: &Annotation, b: &Annotation) -> Vec<AnnotationField> {
    use AnnotationField as F;
    [
        (F::Description, a.description != b.description),
        (F::Tags, a.tags != b.tags),
        (F::Lifecycle, a.lifecycle != b.lifecycle),
        (F::Infra, a.infra != b.infra),
        (F::Docs, a.links.docs != b.links.docs),
        (F::Tickets, a.links.tickets != b.links.tickets),
        (F::Prs, a.links.prs != b.links.prs),
        (F::Approvals, a.approvals != b.approvals),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

/// Roughly what an annotation holds, in bytes.
fn text_of(a: &Annotation) -> usize {
    let string = |s: &String| std::mem::size_of::<String>() + s.len();
    let links = &a.links;
    let lists = [&a.tags, &a.infra, &links.docs, &links.tickets, &links.prs];
    let approvals = a.approvals.iter().map(|(gate, approval)| {
        let note = approval.note.as_ref().map_or(0, string);
        string(gate) + string(&approval.by) + string(&approval.date) + note
    });
    std::mem::size_of::<Annotation>()
        + a.description.as_ref().map_or(0, string)
        + lists.into_iter().flatten().map(string).sum::<usize>()
        + approvals.sum::<usize>()
}

fn annotations(
    meanings: [&Meaning; 2],
    renamed: &[[&str; 2]],
    budget: &mut Budget,
) -> Result<Vec<AnnotationDiff>, TooLarge> {
    let none = Annotation::default();
    let may_hide = may_hide(meanings, Declares::Annotations);
    let mut out = Vec::new();
    // `ids`: where to look on each side; one id unless the definition was renamed.
    // `cost`: what comparing them reads that nothing has counted.
    let mut add = |ids: [&str; 2], cost: usize| -> Result<(), TooLarge> {
        budget.has_read(cost)?;
        let found = [COMPARE, BASE].map(|side| meanings[side].annotations.get(ids[side]));
        let [compare, base] = found.map(|f| f.map_or(&none, |(_, a)| a));
        // Compared whole first: nearly all of them are the same.
        if compare == base {
            return Ok(());
        }
        let mut fields = annotation_fields(compare, base);
        let files = found.map(|f| f.map(|(file, _)| file));
        let reason = gap(meanings, files, may_hide);
        let bookkeeping = fields.iter().all(|f| f.is_bookkeeping());
        let change = match reason {
            Some(_) => DeclaredChange::NotComparable,
            None => change_of(found.map(|f| f.is_some()), bookkeeping),
        };
        if reason.is_some() {
            fields = Vec::new();
        }
        let base_id = (ids[COMPARE] != ids[BASE]).then(|| ids[BASE].to_owned());
        let [compare, base] = files.map(|f| f.map(|f| f.to_string()));
        let text = [&base_id, &compare, &base].map(|t| t.as_ref().map_or(0, String::len));
        budget.spend(
            std::mem::size_of::<AnnotationDiff>()
                + ids[COMPARE].len()
                + text.iter().sum::<usize>()
                + fields.len(),
        )?;
        out.push(AnnotationDiff {
            id: ids[COMPARE].to_owned(),
            base_id,
            change,
            fields,
            base,
            compare,
            reason,
            node: None,
        });
        Ok(())
    };
    // One id can be renamed to many, and many to one, each at another path. Its annotation is then
    // read for each pair, so that counts as reading; every other one is read once.
    let mut sizes: [HashMap<&str, usize>; 2] = Default::default();
    for &ids in renamed {
        let [compare, base] = [COMPARE, BASE].map(|side| {
            *sizes[side].entry(ids[side]).or_insert_with(|| {
                let found = meanings[side].annotations.get(ids[side]);
                found.map_or(0, |(_, a)| text_of(a))
            })
        });
        add(ids, compare + base)?;
    }
    // By id, everything a renamed definition did not take. One it left behind is about a
    // definition that is no longer there under that id: it is held against what the other side
    // has under the same id, as any other is, and marks nothing.
    let taken = [COMPARE, BASE]
        .map(|side| -> HashSet<&str> { renamed.iter().map(|ids| ids[side]).collect() });
    let [compare, base] = meanings.map(|m| &m.annotations);
    for id in compare.keys().map(String::as_str) {
        if !taken[COMPARE].contains(id) {
            add([id, id], 0)?;
        }
    }
    for id in base.keys().map(String::as_str) {
        let seen = compare.contains_key(id) && !taken[COMPARE].contains(id);
        if !taken[BASE].contains(id) && !seen {
            add([id, id], 0)?;
        }
    }
    out.sort_unstable_by(|x, y| (&x.id, &x.base_id).cmp(&(&y.id, &y.base_id)));
    Ok(out)
}

fn flows(meanings: [&Meaning; 2], budget: &mut Budget) -> Result<Vec<FlowDiff>, TooLarge> {
    let [compare, base] = meanings.map(|m| &m.flows);
    let mut ids: Vec<&str> = compare.keys().map(String::as_str).collect();
    ids.extend(
        base.keys()
            .filter(|id| !compare.contains_key(*id))
            .map(String::as_str),
    );
    ids.sort_unstable();
    let may_hide = may_hide(meanings, Declares::Flows);
    let mut out = Vec::new();
    for id in ids {
        let found = [compare.get(id), base.get(id)];
        let flows: [Option<&Flow>; 2] = found.map(|f| f.map(|(_, flow)| flow));
        if flows[COMPARE] == flows[BASE] {
            continue;
        }
        let files = found.map(|f| f.map(|(file, _)| file));
        let reason = gap(meanings, files, may_hide);
        let mut steps = Steps::default();
        let mut fields = Vec::new();
        if reason.is_none() {
            let [new, old] = flows.map(|f| f.map_or(&[][..], |f| f.steps.as_slice()));
            steps = Steps::compare(new, old, budget)?;
            if let [Some(new), Some(old)] = flows {
                fields = flow_fields(new, old, &steps);
            }
        }
        let bookkeeping = !fields.is_empty() && fields.iter().all(|f| f.is_bookkeeping());
        let change = match reason {
            Some(_) => DeclaredChange::NotComparable,
            None => change_of(flows.map(|f| f.is_some()), bookkeeping),
        };
        let [compare, base] = files.map(|f| f.map(|f| f.to_string()));
        let text = [&compare, &base].map(|t| t.as_ref().map_or(0, String::len));
        budget.spend(
            std::mem::size_of::<FlowDiff>() + id.len() + text.iter().sum::<usize>() + fields.len(),
        )?;
        out.push(FlowDiff {
            id: id.to_owned(),
            change,
            fields,
            base,
            compare,
            steps: steps.changed,
            reordered: steps.reordered,
            reason,
        });
    }
    Ok(out)
}

fn flow_fields(new: &Flow, old: &Flow, steps: &Steps) -> Vec<FlowField> {
    use FlowField as F;
    [
        (F::Type, new.flow_type != old.flow_type),
        (F::Label, new.label != old.label),
        (F::Tags, new.tags != old.tags),
        (F::Steps, steps.reordered || !steps.changed.is_empty()),
        (F::Tickets, new.tickets != old.tickets),
        (F::Approvals, new.approvals != old.approvals),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

/// How the steps of one flow differ.
#[derive(Default)]
struct Steps {
    changed: Vec<StepDiff>,
    reordered: bool,
}

impl Steps {
    /// Matches steps that are the same first, then those between the same two ends; of several
    /// alike, the first with the first.
    fn compare(new: &[Step], old: &[Step], budget: &mut Budget) -> Result<Steps, TooLarge> {
        if new == old {
            return Ok(Steps::default());
        }
        // For each new step, the old one it is.
        let mut was: Vec<Option<usize>> = vec![None; new.len()];
        let mut used = vec![false; old.len()];
        match_steps(new, old, &mut was, &mut used, |s| {
            (s.from.as_str(), s.to.as_str(), s.label.as_deref())
        });
        match_steps(new, old, &mut was, &mut used, |s| {
            (s.from.as_str(), s.to.as_str())
        });
        let mut out = Steps::default();
        let mut push = |change, on: [Option<usize>; 2]| -> Result<(), TooLarge> {
            let side = |steps: &[Step], at: Option<usize>, budget: &mut Budget| {
                let Some(at) = at else { return Ok(None) };
                let s = &steps[at];
                budget
                    .spend(s.from.len() + s.to.len() + s.label.as_ref().map_or(0, String::len))?;
                Ok(Some(StepSide {
                    position: at as u64,
                    from: s.from.clone(),
                    to: s.to.clone(),
                    label: s.label.clone(),
                }))
            };
            budget.spend(std::mem::size_of::<StepDiff>())?;
            out.changed.push(StepDiff {
                change,
                compare: side(new, on[COMPARE], budget)?,
                base: side(old, on[BASE], budget)?,
            });
            Ok(())
        };
        for (n, was) in was.iter().enumerate() {
            match was {
                None => push(StepChange::Added, [Some(n), None])?,
                Some(o) if new[n].label != old[*o].label => {
                    push(StepChange::Modified, [Some(n), Some(*o)])?;
                }
                Some(_) => {}
            }
        }
        for o in (0..old.len()).filter(|&o| !used[o]) {
            push(StepChange::Removed, [None, Some(o)])?;
        }
        let in_both: Vec<usize> = was.into_iter().flatten().collect();
        out.reordered = !in_both.is_sorted();
        Ok(out)
    }
}

/// Matches each step of `new` that is still free with the first free step of `old` that has the
/// same key.
fn match_steps<'s, K: Hash + Eq>(
    new: &'s [Step],
    old: &'s [Step],
    was: &mut [Option<usize>],
    used: &mut [bool],
    key: impl Fn(&'s Step) -> K,
) {
    let mut free: HashMap<K, Vec<usize>> = HashMap::new();
    // From the last, so that the first is the next one taken.
    for (o, step) in old.iter().enumerate().rev() {
        if !used[o] {
            free.entry(key(step)).or_default().push(o);
        }
    }
    for (n, step) in new.iter().enumerate() {
        if was[n].is_none()
            && let Some(o) = free.get_mut(&key(step)).and_then(Vec::pop)
        {
            was[n] = Some(o);
            used[o] = true;
        }
    }
}

/// An entry of `system.json`, borrowed: what tells it from the others, in the order the answer
/// lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum At<'a> {
    Actor(&'a str),
    External(&'a str),
    Container(&'a str),
    Infra(&'a str),
    /// The two ends, and [`Relation`] as a number.
    Relation(&'a str, &'a str, u8),
}

/// What an entry says, besides its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Says<'a> {
    label: &'a str,
    kind: Option<&'a str>,
    paths: &'a [String],
    relation: Option<Relation>,
}

/// Every entry of `file`. Two alike are told apart by a count, so that a second actor with one id
/// is not lost. Of two containers with one id only the first counts, as on every screen.
fn entries(file: &SystemFile) -> HashMap<(At<'_>, u32), Says<'_>> {
    let named = |label| Says {
        label,
        ..Says::default()
    };
    let actors = file
        .actors
        .iter()
        .map(|e| (At::Actor(&e.id), named(&e.label)));
    let external = file
        .external
        .iter()
        .map(|e| (At::External(&e.id), named(&e.label)));
    let containers = file.containers.iter().map(|c| {
        let says = Says {
            label: &c.label,
            kind: c.kind.as_deref(),
            paths: &c.paths,
            relation: None,
        };
        (At::Container(&c.id), says)
    });
    let infra = file.infra.iter().map(|i| {
        let says = Says {
            kind: i.kind.as_deref(),
            ..named(&i.label)
        };
        (At::Infra(&i.id), says)
    });
    let edges = file.edges.iter().map(|e| {
        let says = Says {
            relation: Some(e.relation),
            ..Says::default()
        };
        (At::Relation(&e.from, &e.to, e.relation as u8), says)
    });
    let mut seen: HashMap<At<'_>, u32> = HashMap::new();
    let mut out = HashMap::new();
    for (at, says) in actors
        .chain(external)
        .chain(containers)
        .chain(infra)
        .chain(edges)
    {
        let n = seen.entry(at).or_default();
        if *n == 0 || !matches!(at, At::Container(_)) {
            out.insert((at, *n), says);
        }
        *n += 1;
    }
    out
}

fn system(meanings: [&Meaning; 2], budget: &mut Budget) -> Result<Vec<SystemDiff>, TooLarge> {
    if meanings[COMPARE].system == meanings[BASE].system {
        return Ok(Vec::new());
    }
    let unreadable = meanings.iter().any(|m| m.unusable(SYSTEM_FILE).is_some());
    let [compare, base] = meanings.map(|m| entries(&m.system));
    let mut keys: Vec<(At<'_>, u32)> = compare.keys().copied().collect();
    keys.extend(base.keys().filter(|k| !compare.contains_key(*k)));
    keys.sort_unstable();
    let mut out = Vec::new();
    for key in keys {
        let found = [compare.get(&key), base.get(&key)];
        let fields = match found {
            [Some(new), Some(old)] => {
                let fields: Vec<SystemField> = [
                    (SystemField::Label, new.label != old.label),
                    (SystemField::Kind, new.kind != old.kind),
                    (SystemField::Paths, new.paths != old.paths),
                ]
                .into_iter()
                .filter_map(|(field, differs)| differs.then_some(field))
                .collect();
                if fields.is_empty() {
                    continue;
                }
                fields
            }
            _ => Vec::new(),
        };
        let says = found[COMPARE].or(found[BASE]).copied().unwrap_or_default();
        let own = str::to_owned;
        let (at, text) = match key.0 {
            At::Actor(id) => (SystemRef::Actor { id: own(id) }, id.len()),
            At::External(id) => (SystemRef::External { id: own(id) }, id.len()),
            At::Container(id) => (SystemRef::Container { id: own(id) }, id.len()),
            At::Infra(id) => (SystemRef::Infra { id: own(id) }, id.len()),
            At::Relation(from, to, _) => {
                let Some(relation) = says.relation else {
                    continue;
                };
                let (from, to) = (own(from), own(to));
                let text = from.len() + to.len();
                (SystemRef::Relation { from, to, relation }, text)
            }
        };
        budget.spend(std::mem::size_of::<SystemDiff>() + text + fields.len())?;
        // An unreadable file declares nothing, so everything the other side has lands here.
        let change = match unreadable {
            true => DeclaredChange::NotComparable,
            false => change_of(found.map(|f| f.is_some()), false),
        };
        out.push(SystemDiff {
            at,
            change,
            fields,
            reason: unreadable.then_some(DeclaredGap::Unreadable),
        });
    }
    Ok(out)
}

/// Fills in [`AnnotationDiff::node`]. Returns `false` when a list has moved.
pub(super) fn find_nodes(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    annotations: &mut [AnnotationDiff],
) -> Result<bool, QueryError> {
    let mut held = [HashSet::new(), HashSet::new()];
    {
        // Both lists hold a renamed one, or it would not be.
        let ids: Vec<&str> = annotations
            .iter()
            .filter(|a| a.base_id.is_none())
            .map(|a| a.id.as_str())
            .collect();
        for side in [COMPARE, BASE] {
            let Some(found) = held_in(q, sides, side, &ids)? else {
                return Ok(false);
            };
            held[side] = found.into_iter().map(str::to_owned).collect();
        }
    }
    for a in annotations {
        let on = |side: usize| a.base_id.is_some() || held[side].contains(&a.id);
        a.node = match (on(COMPARE), on(BASE)) {
            (true, true) => Some(Presence::Both),
            (true, false) => Some(Presence::Compare),
            (false, true) => Some(Presence::Base),
            (false, false) => None,
        };
    }
    Ok(true)
}

/// Which of `ids` side `side`'s list holds. `None` when a list has moved.
pub(super) fn held_in<'i>(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    side: usize,
    ids: &[&'i str],
) -> Result<Option<HashSet<&'i str>>, QueryError> {
    let mut out = HashSet::new();
    for batch in ids.chunks(BATCH_IDS) {
        let held = q.index.read(|conn, _| {
            if !sides.unchanged(conn)? {
                return Ok(None);
            }
            held_ids(conn, sides.list(side), batch).map(Some)
        })?;
        let Some(held) = held else {
            return Ok(None);
        };
        out.extend(
            batch
                .iter()
                .zip(held)
                .filter_map(|(&id, h)| h.then_some(id)),
        );
    }
    Ok(Some(out))
}

/// The definitions whose annotation changed by more than bookkeeping, by the id they have on the
/// side asked about.
#[derive(Debug, Default)]
pub(super) struct Marks<'a> {
    /// Both lists hold these, a renamed one under two ids.
    pub(super) both: HashSet<&'a str>,
    /// Only one list is known to hold these.
    pub(super) one: HashSet<&'a str>,
}

impl<'a> Marks<'a> {
    pub(super) fn of(annotations: &'a [AnnotationDiff]) -> Self {
        let mut out = Marks::default();
        for a in annotations {
            if !matches!(
                a.change,
                DeclaredChange::Added | DeclaredChange::Modified | DeclaredChange::Removed
            ) {
                continue;
            }
            match a.node {
                Some(Presence::Both) => out.both.insert(&a.id),
                Some(_) => out.one.insert(&a.id),
                None => false,
            };
        }
        out
    }
}

/// The definitions in `marks` whose code did not change, or not at that path: where each is on both
/// sides, at up to [`PATHS_PER_ID`] paths. `None` when a list has moved.
pub(super) fn find_unchanged(
    q: &mut Query<'_>,
    sides: Sides<'_>,
    files: &[ComparedFile],
    settled: &Settled,
    marks: &Marks<'_>,
    budget: &mut Budget,
) -> Result<Option<Vec<Annotated>>, QueryError> {
    let done = nodes::found_in_both(files, settled);
    let renamed: HashSet<&str> = settled
        .renamed
        .iter()
        .map(|r| {
            let (f, i) = r.ats[COMPARE];
            files[f].lone[COMPARE][i].kept.id.as_str()
        })
        .collect();
    let mut ids: Vec<&str> = marks
        .both
        .iter()
        .copied()
        .filter(|id| !renamed.contains(id))
        .collect();
    ids.sort_unstable();
    // Each path that holds one, with the id's position in `ids`.
    let mut places: Vec<(String, usize)> = Vec::new();
    for (n, batch) in ids.chunks(BATCH_IDS).enumerate() {
        let read = q.index.read(
            |conn, _| -> Result<Read<Vec<(String, usize)>>, IndexError> {
                if !sides.unchanged(conn)? {
                    return Ok(None);
                }
                let mut budget = *budget;
                let mut found = Vec::new();
                let mut over = None;
                let list = sides.list(COMPARE);
                unchecked_paths(conn, list, batch, PATHS_PER_ID, &mut |i, path| {
                    if done.contains(&(path.as_str(), batch[i])) {
                        return true;
                    }
                    let cost = std::mem::size_of::<(String, usize)>() + path.len();
                    over = budget.spend(cost).err();
                    found.push((path, n * BATCH_IDS + i));
                    over.is_none()
                })?;
                Ok(Some(match over {
                    Some(over) => Err(over),
                    None => Ok((found, budget)),
                }))
            },
        )?;
        let Some(read) = read else {
            return Ok(None);
        };
        let (found, left) = read?;
        *budget = left;
        places.extend(found);
        #[cfg(test)]
        super::tests::after_batch();
    }
    places.sort_unstable();
    let by_path: Vec<&[(String, usize)]> = places.chunk_by(|a, b| a.0 == b.0).collect();
    let mut out = Vec::new();
    for batch in by_path.chunks(BATCH_FILES) {
        let read = q.index.read(|conn, checked| {
            if !sides.unchanged(conn)? {
                return Ok(None);
            }
            nodes::annotated(conn, checked, sides, batch, &ids, *budget).map(Some)
        })?;
        let Some(read) = read else {
            return Ok(None);
        };
        let (found, left) = read?;
        *budget = left;
        out.extend(found);
    }
    Ok(Some(out))
}

/// For each container that has a box, what happened to its own entry in `system.json`.
pub(super) fn containers(system: &[SystemDiff]) -> impl Iterator<Item = (&str, DeclaredChange)> {
    system.iter().filter_map(|s| match &s.at {
        SystemRef::Container { id } if id != UNASSIGNED => Some((id.as_str(), s.change)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Links;

    const DIRS: [&str; 3] = ["a/.arch.json", "b/.arch.json", "c/.arch.json"];

    /// Meaning whose annotations are `held`: each a node id and the file it is in.
    fn meaning(held: &[(&str, &str)]) -> Meaning {
        let mut m = Meaning::default();
        for (id, file) in held {
            let a = Annotation {
                description: Some((*id).to_owned()),
                ..Annotation::default()
            };
            m.annotations.insert((*id).to_owned(), ((*file).into(), a));
        }
        m
    }

    fn compared(compare: &Meaning, base: &Meaning) -> Vec<(String, Option<DeclaredGap>)> {
        annotations([compare, base], &[], &mut Budget::new())
            .unwrap()
            .into_iter()
            .map(|a| (a.id, a.reason))
            .collect()
    }

    /// A file past what one snapshot reads declares nothing that can be compared, and those
    /// before it do. The side that read less may hold what the other seems to have lost.
    #[test]
    fn what_the_budget_left_out_is_not_comparable() {
        let base = meaning(&[("1", DIRS[0]), ("2", DIRS[1]), ("3", DIRS[2])]);
        let mut compare = meaning(&[("1", DIRS[0])]);
        let left_out = Some(DeclaredGap::LeftOut);
        let own = |list: &[(&str, Option<DeclaredGap>)]| -> Vec<(String, Option<DeclaredGap>)> {
            list.iter().map(|(id, r)| ((*id).to_owned(), *r)).collect()
        };
        // It read as far as the second file.
        compare.left_out = Some((true, DIRS[1].to_owned()));
        let want = own(&[("2", left_out), ("3", left_out)]);
        assert_eq!(compared(&compare, &base), want);
        assert_eq!(compared(&base, &compare), want);
        // It read the second one too, which no longer has it: it may be in the third.
        compare.left_out = Some((true, DIRS[2].to_owned()));
        let moved = Some(DeclaredGap::MayHaveMoved);
        let want = own(&[("2", moved), ("3", left_out)]);
        assert_eq!(compared(&compare, &base), want);
        // It stopped at a flow file, before any module file.
        compare.left_out = Some((false, ".arch/flows/z.arch.json".to_owned()));
        assert_eq!(compared(&compare, &base)[0].1, left_out);
        // Both stopped at one place: that says nothing of the files before it.
        let mut base = base;
        base.left_out = Some((true, "d/.arch.json".to_owned()));
        compare.left_out = base.left_out.clone();
        let want = own(&[("2", None), ("3", None)]);
        assert_eq!(compared(&compare, &base), want);
    }

    /// Every part of an annotation is looked at: one that were not would change in silence.
    #[test]
    fn every_part_of_an_annotation_is_compared() {
        let one = || vec!["x".to_owned()];
        let approval = crate::schema::Approval {
            status: crate::schema::ApprovalStatus::Approved,
            by: "a@b.c".to_owned(),
            date: "2026-01-01".to_owned(),
            note: None,
        };
        // Named in full, so a new field does not compile until it is added here.
        let all = Annotation {
            description: Some("x".to_owned()),
            tags: one(),
            lifecycle: Some(crate::schema::Lifecycle::Live),
            links: Links {
                tickets: one(),
                prs: one(),
                docs: one(),
            },
            infra: one(),
            approvals: [("arch".to_owned(), approval)].into(),
        };
        let fields = annotation_fields(&all, &Annotation::default());
        assert_eq!(fields.len(), 8);
        let bookkeeping = fields.iter().filter(|f| f.is_bookkeeping()).count();
        assert_eq!(bookkeeping, 3);
    }

    /// One annotated definition that was renamed to many ids, each at its own path, is compared
    /// with each: that is counted as reading, and past the limit the diff is refused.
    #[test]
    fn an_annotation_compared_for_many_renames_counts_as_read() {
        let long = Annotation {
            tags: vec!["t".to_owned(); 1_000],
            ..Annotation::default()
        };
        let holds = text_of(&long);
        assert!(holds > 1_000 * std::mem::size_of::<String>());
        let ids: Vec<String> = (0..100).map(|i| format!("new{i}")).collect();
        let (mut compare, mut base) = (Meaning::default(), Meaning::default());
        let file: Arc<str> = DIRS[0].into();
        base.annotations
            .insert("old".to_owned(), (Arc::clone(&file), long.clone()));
        for id in &ids {
            compare
                .annotations
                .insert(id.clone(), (Arc::clone(&file), long.clone()));
        }
        let renamed: Vec<[&str; 2]> = ids.iter().map(|id| [id.as_str(), "old"]).collect();
        let mut budget = Budget::new();
        let found = annotations([&compare, &base], &renamed, &mut budget).unwrap();
        assert!(found.is_empty());
        assert_eq!(budget.read, 100 * 2 * holds);
        budget.read_limit = budget.read;
        budget.read = 1;
        assert!(annotations([&compare, &base], &renamed, &mut budget).is_err());
    }

    /// Steps are matched through hash maps: very many alike cost one lookup each, and the budget
    /// stops a flow whose answer would be large.
    #[test]
    fn very_many_steps_alike_are_matched_once_each() {
        let step = |label: usize| Step {
            from: "a".to_owned(),
            to: "b".to_owned(),
            label: Some(label.to_string()),
        };
        let old: Vec<Step> = (0..100_000).map(step).collect();
        let new: Vec<Step> = (0..100_000).rev().map(|n| step(n + 1)).collect();
        let mut budget = Budget::new();
        let steps = Steps::compare(&new, &old, &mut budget).unwrap();
        assert!(steps.reordered);
        assert_eq!(steps.changed.len(), 1);
        assert_eq!(steps.changed[0].change, StepChange::Modified);
        assert!(Steps::compare(&new, &[], &mut Budget::new()).is_ok());
        budget.limit = budget.used + 1_000_000;
        assert!(Steps::compare(&new, &[], &mut budget).is_err());
    }
}
