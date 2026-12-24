//! The screens: Level 1, a container's or a directory group's screen, a definition's members,
//! and the pages past each one's cap. Each screen works out its boxes in the one order, from one
//! list or from a list and its base list together, shows the first [`MAX_BOXES`] and folds the
//! rest; [`more`] pages through the folded ones in the same order.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rusqlite::Connection;

use crate::extract::DefinitionKind;
use crate::index::IndexError;
use crate::index::query::{
    Checked, FileTree, TopDefinition, blob_at, file_tree, paths_by_id, top_definitions,
};
use crate::schema::Annotation;

use super::claims::{Claims, Tally};
use super::meaning::Meaning;
use super::tree::{Tree, presence};
use super::views::{PATHS_PER_ID, problems, unchanged};
use super::{
    ContainerBox, Crumb, GroupScreen, Level1, MAX_BOXES, MAX_ITEMS, MAX_SCREEN_BYTES,
    MembersScreen, More, NodeKind, PAGE_BOXES, Page, Pair, Prepared, Presence, Query, QueryError,
    ScreenBox, ScreenRef, Snapshots, TreeKey, UNASSIGNED, also_in, cut,
};
use crate::query::Capped;

/// What one box is, with what it is ordered by.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Types plus callables in it: the larger of the two lists'.
    pub(crate) size: u64,
    pub(crate) label: String,
    pub(crate) id: String,
    /// Shared by every box of one file.
    pub(crate) path: Arc<str>,
    pub(crate) presence: Presence,
    /// What it holds in the list it is shown from: the list asked about when it has the box,
    /// else the base list.
    pub(crate) counts: Tally,
    pub(crate) what: What,
    /// The last key of the one order: where the box is in its screen's own listing (its file's
    /// position in path order and its position in the file, or its directory), so boxes with the
    /// same size, label and id are told apart without comparing their paths.
    pub(crate) seq: u64,
    /// For a node or file box in both lists from two different stored files: where the base
    /// list's copy is, and what it holds, so a shown box is checked in both.
    pub(crate) also: Option<Also>,
}

/// The base list's copy of a box in both lists.
#[derive(Debug, Clone)]
pub(crate) struct Also {
    pub(crate) what: What,
    pub(crate) counts: Tally,
}

/// Which kind of box, and where its definitions are read from.
#[derive(Debug, Clone)]
pub(crate) enum What {
    Container {
        kind: Option<String>,
        unassigned: bool,
    },
    Group,
    /// A definition at position `ord` of stored file `blob_id`, in list `side` (0: the list
    /// asked about, 1: the base list).
    Node {
        kind: DefinitionKind,
        blob_id: i64,
        ord: u32,
        side: usize,
    },
    /// The top-level callables of stored file `blob_id`, `callables` of them.
    File {
        blob_id: i64,
        callables: u32,
    },
}

impl Entry {
    /// Whether this is a directory group's box (whose path is its own, not a file's).
    pub(crate) fn is_group(&self) -> bool {
        matches!(self.what, What::Group)
    }

    /// Roughly what the entry holds, in bytes, without its path (which its file's boxes share):
    /// what the screen budget and the cache count.
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Entry>() + self.label.len() + self.id.len()
    }
}

/// What one screen's boxes may take while they are worked out: [`MAX_SCREEN_BYTES`], or less
/// in tests.
pub(crate) fn screen_budget() -> usize {
    #[cfg(test)]
    if let Some(bytes) = tests::BUDGET.with(std::cell::Cell::get) {
        return bytes;
    }
    MAX_SCREEN_BYTES
}

/// Counts what a screen's boxes take while they are worked out.
struct Budget {
    used: usize,
    limit: usize,
}

/// A screen past its budget.
#[derive(Debug)]
struct TooLarge;

impl Budget {
    fn new() -> Self {
        Budget {
            used: 0,
            limit: screen_budget(),
        }
    }

    fn spend(&mut self, bytes: usize) -> Result<(), TooLarge> {
        self.used = self.used.saturating_add(bytes);
        #[cfg(test)]
        tests::LAST_SPEND.with(|n| n.set(self.used));
        if self.used > self.limit {
            Err(TooLarge)
        } else {
            Ok(())
        }
    }
}

fn too_large() -> QueryError {
    QueryError::ScreenTooLarge {
        limit: screen_budget() as u64,
    }
}

/// A container's directory tree past its budget.
fn tree_too_large() -> QueryError {
    QueryError::ScreenTooLarge {
        limit: super::tree::tree_budget() as u64,
    }
}

/// The one order: connections (none until lines arrive), then size, largest first, then label,
/// id and place (path order), so two boxes never tie (decision log 29).
fn order(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.seq.cmp(&b.seq))
    });
}

/// Joins the entries of the two lists by key: an entry in both is shown from the list asked
/// about, with the larger size.
fn merge<K: std::hash::Hash + Eq>(compare: Vec<(K, Entry)>, base: Vec<(K, Entry)>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(compare.len());
    let mut at: HashMap<K, usize> = HashMap::with_capacity(compare.len());
    for (key, entry) in compare {
        at.insert(key, out.len());
        out.push(entry);
    }
    for (key, mut entry) in base {
        match at.get(&key) {
            Some(&i) => {
                out[i].size = out[i].size.max(entry.size);
                out[i].presence = Presence::Both;
                let same_file = match (&out[i].what, &entry.what) {
                    (What::Node { blob_id: a, .. }, What::Node { blob_id: b, .. })
                    | (What::File { blob_id: a, .. }, What::File { blob_id: b, .. }) => a == b,
                    _ => true,
                };
                if !same_file {
                    out[i].also = Some(Also {
                        what: entry.what,
                        counts: entry.counts,
                    });
                }
            }
            None => {
                entry.presence = Presence::Base;
                out.push(entry);
            }
        }
    }
    out
}

/// Keys that tell apart two definitions with the same id under one parent or in one file.
fn numbered<'e>(ids: impl IntoIterator<Item = &'e str>) -> Vec<(String, u32)> {
    let mut seen: HashMap<&str, u32> = HashMap::new();
    ids.into_iter()
        .map(|id| {
            let n = seen.entry(id).or_default();
            *n += 1;
            (id.to_owned(), *n)
        })
        .collect()
}

/// The totals of the folded entries.
fn folded(entries: &[Entry]) -> Option<More> {
    (!entries.is_empty()).then(|| More {
        boxes: entries.len() as u64,
        files: entries.iter().map(|e| e.counts.files).sum(),
        types: entries.iter().map(|e| e.counts.types).sum(),
        callables: entries.iter().map(|e| e.counts.callables).sum(),
        changes: None,
    })
}

/// The entries of `all` from `offset` among those past `skip`, at most [`PAGE_BOXES`].
fn page_of(all: &[Entry], skip: usize, offset: u64) -> &[Entry] {
    let past = all.get(skip..).unwrap_or_default();
    let start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(past.len());
    &past[start..past.len().min(start.saturating_add(PAGE_BOXES))]
}

/// The claims of a screen's lists.
struct Lists {
    compare: Arc<Claims>,
    base: Option<Arc<Claims>>,
}

impl Lists {
    fn meaning(&self, side: usize) -> &Meaning {
        match (side, &self.base) {
            (1, Some(b)) => &b.meaning,
            _ => &self.compare.meaning,
        }
    }

    fn snapshots(&self, pair: &Pair) -> Snapshots {
        Snapshots {
            compare: pair.compare.snapshot_with(&self.compare.meaning),
            base: pair
                .base
                .as_ref()
                .zip(self.base.as_ref())
                .map(|(p, c)| p.snapshot_with(&c.meaning)),
        }
    }
}

/// The claims of list `p` in the caller's transaction: `cached`, or worked out. `None` when
/// the list is no longer in the state `p` was prepared for.
fn claims_in(
    conn: &Connection,
    p: &Prepared,
    cached: &Option<Arc<Claims>>,
) -> Result<Option<Arc<Claims>>, IndexError> {
    if !unchanged(conn, p)? {
        return Ok(None);
    }
    Ok(match cached {
        Some(c) => Some(Arc::clone(c)),
        None => Claims::build(conn, &p.list, &p.meaning)?.map(Arc::new),
    })
}

/// The claims of both lists, read in one transaction and kept in the cache.
fn lists(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Lists>, QueryError> {
    let compare_key = pair.compare.claims_key();
    let base_key = pair.base.as_ref().map(Prepared::claims_key);
    let cached_compare = q.cache.claims(&compare_key);
    let cached_base = base_key.as_ref().and_then(|k| q.cache.claims(k));
    let got = q.index.read(|conn, _| {
        let Some(compare) = claims_in(conn, &pair.compare, &cached_compare)? else {
            return Ok(None);
        };
        let base = match &pair.base {
            Some(p) => match claims_in(conn, p, &cached_base)? {
                Some(b) => Some(b),
                None => return Ok(None),
            },
            None => None,
        };
        Ok(Some(Lists { compare, base }))
    })?;
    let Some(lists) = got else {
        return Ok(None);
    };
    if cached_compare.is_none() {
        q.cache.keep_claims(compare_key, Arc::clone(&lists.compare));
    }
    if let (Some(key), Some(base), None) = (base_key, &lists.base, &cached_base) {
        q.cache.keep_claims(key, Arc::clone(base));
    }
    Ok(Some(lists))
}

/// Whether both lists are still in the states the pair was prepared for.
fn pair_unchanged(conn: &Connection, pair: &Pair) -> Result<bool, IndexError> {
    Ok(unchanged(conn, &pair.compare)?
        && match &pair.base {
            Some(b) => unchanged(conn, b)?,
            None => true,
        })
}

/// `Stale` when `at` is not `now`, naming the list that moved.
fn check_stale(pair: &Pair, at: &Snapshots, now: &Snapshots) -> Result<(), QueryError> {
    if at.compare != now.compare {
        return Err(QueryError::Stale {
            list: pair.compare.list.clone(),
        });
    }
    if at.base != now.base {
        return Err(QueryError::Stale {
            list: pair
                .base
                .as_ref()
                .map_or_else(|| pair.compare.list.clone(), |b| b.list.clone()),
        });
    }
    Ok(())
}

/// Level 1's container entries in the one order, without Unassigned, and the Unassigned
/// entry when either list has code no container claims.
fn level1_entries(lists: &Lists) -> (Vec<Entry>, Option<Entry>) {
    let side = |claims: &Claims| -> Vec<(String, Entry)> {
        claims
            .meaning
            .rules
            .iter()
            .zip(&claims.containers)
            .enumerate()
            .map(|(seq, (rule, tally))| {
                (
                    rule.id.clone(),
                    Entry {
                        size: tally.size(),
                        label: rule.label.clone(),
                        id: rule.id.clone(),
                        path: "".into(),
                        presence: Presence::Compare,
                        counts: *tally,
                        what: What::Container {
                            kind: rule.kind.clone(),
                            unassigned: false,
                        },
                        seq: seq as u64,
                        also: None,
                    },
                )
            })
            .collect()
    };
    let mut containers = merge(
        side(&lists.compare),
        lists.base.as_deref().map(side).unwrap_or_default(),
    );
    order(&mut containers);
    let here = lists.compare.unassigned;
    let there = lists
        .base
        .as_ref()
        .map(|b| b.unassigned)
        .unwrap_or_default();
    let unassigned = (here.files > 0 || there.files > 0).then(|| Entry {
        size: here.size().max(there.size()),
        label: "Unassigned".to_owned(),
        id: UNASSIGNED.to_owned(),
        path: "".into(),
        presence: presence(here.files > 0, there.files > 0),
        counts: if here.files > 0 { here } else { there },
        what: What::Container {
            kind: None,
            unassigned: true,
        },
        seq: u64::MAX,
        also: None,
    });
    (containers, unassigned)
}

fn container_box(e: &Entry) -> ContainerBox {
    let (kind, unassigned) = match &e.what {
        What::Container { kind, unassigned } => (kind.clone(), *unassigned),
        _ => (None, false),
    };
    ContainerBox {
        id: e.id.clone(),
        label: e.label.clone(),
        kind,
        unassigned,
        files: e.counts.files,
        types: e.counts.types,
        callables: e.counts.callables,
        presence: e.presence,
        changes: None,
    }
}

/// How many containers Level 1 shows before folding: one slot fewer when Unassigned holds
/// one, since it never folds.
fn level1_cap(unassigned: &Option<Entry>) -> usize {
    MAX_BOXES - usize::from(unassigned.is_some())
}

pub(super) fn level1(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Level1>, QueryError> {
    let Some(lists) = lists(q, pair)? else {
        return Ok(None);
    };
    let (mut containers, unassigned) = level1_entries(&lists);
    let cap = level1_cap(&unassigned);
    let more = folded(containers.get(cap..).unwrap_or_default());
    containers.truncate(cap);
    if let Some(u) = unassigned {
        // In its place in the one order, among the boxes shown.
        let at = containers.partition_point(|e| {
            (std::cmp::Reverse(e.size), &e.label, &e.id)
                < (std::cmp::Reverse(u.size), &u.label, &u.id)
        });
        containers.insert(at, u);
    }
    let meaning = &lists.compare.meaning;
    let system = &meaning.system;
    Ok(Some(Level1 {
        snapshots: lists.snapshots(pair),
        actors: Capped::of(system.actors.iter().cloned(), MAX_ITEMS),
        external: Capped::of(system.external.iter().cloned(), MAX_ITEMS),
        infra: Capped::of(system.infra.iter().cloned(), MAX_ITEMS),
        edges: Capped::of(system.edges.iter().cloned(), MAX_ITEMS),
        containers: containers.iter().map(container_box).collect(),
        more,
        changes: None,
        problems: problems(meaning, Some(&lists.compare.twice)),
    }))
}

/// A group screen's tree and which directory it shows (`None`: the container has no files).
struct GroupPlan {
    lists: Lists,
    tree: Arc<Tree>,
    screen: Option<usize>,
    /// The container's label, for the first crumb.
    label: String,
}

/// The tree and screen of container `container` and directory `dir`, over `lists`.
fn group_plan(
    q: &mut Query<'_>,
    pair: &Pair,
    lists: Lists,
    container: &str,
    dir: Option<&str>,
) -> Result<GroupPlan, QueryError> {
    let owners = [
        lists.compare.owner_of(container),
        lists.base.as_ref().and_then(|b| b.owner_of(container)),
    ];
    let no_such = |dir: Option<&str>| QueryError::NoSuchGroup {
        container: cut(container),
        dir: dir.map(cut),
    };
    if owners.iter().all(Option::is_none) {
        return Err(no_such(None));
    }
    let label = if container == UNASSIGNED {
        "Unassigned".to_owned()
    } else {
        [Some(&lists.compare), lists.base.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|c| {
                c.meaning
                    .rule_named(container)
                    .map(|i| c.meaning.rules[i].label.clone())
            })
            .unwrap_or_default()
    };
    // Claims keys carry each list's `system.json` digest, so a tree never outlives the rules
    // it was built with.
    let key = TreeKey {
        container: container.to_owned(),
        compare: pair.compare.claims_key(),
        base: pair.base.as_ref().map(Prepared::claims_key),
    };
    let tree = match q.cache.tree(&key) {
        Some(t) => t,
        None => {
            let t = Arc::new(
                Tree::build([
                    owners[0].map(|o| (&*lists.compare, o)),
                    owners[1].zip(lists.base.as_deref()).map(|(o, b)| (b, o)),
                ])
                .map_err(|e| match e {
                    super::tree::TreeTooLarge::Budget => tree_too_large(),
                    super::tree::TreeTooLarge::OutOfOrder => {
                        QueryError::Index(IndexError::Damaged {
                            message: "a list's files are not in path order".to_owned(),
                        })
                    }
                })?,
            );
            q.cache.keep_tree(key, Arc::clone(&t));
            t
        }
    };
    let screen = match dir {
        None => tree.top,
        Some(d) => Some(tree.screen(d).ok_or_else(|| no_such(Some(d)))?),
    };
    Ok(GroupPlan {
        lists,
        tree,
        screen,
        label,
    })
}

/// The boxes of group `screen` in the one order: child groups from the tree, then each direct
/// file's top-level types and its file box, sized from a narrow read of each stored file's rows
/// (see `index::query::top_definitions`), once per stored file however many paths hold it. Kept
/// with the tree once worked out. Past the screen budget, `Err(TooLarge)`.
fn group_entries(
    conn: &Connection,
    tree: &Tree,
    screen: usize,
) -> Result<Result<Arc<Vec<Entry>>, TooLarge>, IndexError> {
    if let Some(done) = tree.ordered(screen) {
        return Ok(Ok(done));
    }
    let mut budget = Budget::new();
    let d = &tree.dirs[screen];
    let mut entries = Vec::new();
    for &c in &d.children {
        let f = tree.fold(c);
        let child = &tree.dirs[f];
        let [here, there] = tree.dirs[c].tally;
        let id = tree.path_of(f);
        let label = tree.relative(screen, f);
        // Charged before the box is made: its id, label and its own copy of the path.
        if budget
            .spend(std::mem::size_of::<Entry>() + 2 * id.len() + label.len())
            .is_err()
        {
            return Ok(Err(TooLarge));
        }
        entries.push(Entry {
            size: here.size().max(there.size()),
            label,
            path: id.as_str().into(),
            id,
            presence: child.presence(),
            counts: if here.files > 0 { here } else { there },
            what: What::Group,
            seq: f as u64,
            also: None,
        });
    }
    // Each stored file's types and free callables, worked out once in this call however many
    // paths hold it.
    let mut read: HashMap<i64, Arc<BlobTops>> = HashMap::new();
    for &fi in &d.files {
        let file = &tree.files[fi];
        let mut sides: [Vec<Keyed>; 2] = [Vec::new(), Vec::new()];
        let mut path_spent = false;
        for (side, at) in file.sides.iter().enumerate() {
            let Some(at) = at else {
                continue;
            };
            if at.types == 0 && at.callables == 0 {
                // Nothing to show, nothing to read.
                continue;
            }
            let tops = match read.get(&at.blob_id) {
                Some(tops) => Arc::clone(tops),
                None => {
                    let tops = match BlobTops::read(conn, at, &mut budget)? {
                        Ok(tops) => Arc::new(tops),
                        Err(TooLarge) => return Ok(Err(TooLarge)),
                    };
                    read.insert(at.blob_id, Arc::clone(&tops));
                    tops
                }
            };
            for (t, key) in &tops.types {
                let path = if path_spent { 0 } else { file.path.len() };
                path_spent = true;
                if budget
                    .spend(std::mem::size_of::<Entry>() + t.id.len() + t.label.len() + path)
                    .is_err()
                {
                    return Ok(Err(TooLarge));
                }
                sides[side].push((
                    Some(key.clone()),
                    Entry {
                        size: u64::from(t.types) + u64::from(t.callables),
                        label: t.label.clone(),
                        id: t.id.clone(),
                        path: Arc::clone(&file.path),
                        presence: Presence::Compare,
                        counts: Tally {
                            files: 0,
                            types: u64::from(t.types),
                            callables: u64::from(t.callables),
                        },
                        what: What::Node {
                            kind: DefinitionKind::Type,
                            blob_id: at.blob_id,
                            ord: t.ord,
                            side,
                        },
                        seq: ((fi as u64) << 32) | u64::from(t.ord),
                        also: None,
                    },
                ));
            }
            if let Some((n, types, callables)) = tops.free {
                let label = file.path.rsplit('/').next().unwrap_or_default().to_owned();
                let path = if path_spent { 0 } else { file.path.len() };
                path_spent = true;
                if budget
                    .spend(std::mem::size_of::<Entry>() + file.path.len() + label.len() + path)
                    .is_err()
                {
                    return Ok(Err(TooLarge));
                }
                sides[side].push((
                    None,
                    Entry {
                        size: types + callables,
                        label,
                        id: file.path.to_string(),
                        path: Arc::clone(&file.path),
                        presence: Presence::Compare,
                        counts: Tally {
                            files: 1,
                            types,
                            callables,
                        },
                        what: What::File {
                            blob_id: at.blob_id,
                            callables: n,
                        },
                        seq: ((fi as u64) << 32) | u64::from(u32::MAX),
                        also: None,
                    },
                ));
            }
        }
        let [here, there] = sides;
        entries.extend(merge(here, there));
    }
    drop(read);
    order(&mut entries);
    entries.shrink_to_fit();
    let entries = Arc::new(entries);
    tree.keep_ordered(screen, Arc::clone(&entries));
    Ok(Ok(entries))
}

/// One stored file's top-level types, each with its join key, and the count and sizes of its
/// top-level callables: what each path that holds the file shows.
pub(crate) struct BlobTops {
    types: Vec<(TopDefinition, (String, u32))>,
    /// How many top-level callables, and the types and callables under them; `None` when there
    /// are none.
    free: Option<(u32, u64, u64)>,
}

impl BlobTops {
    /// Reads stored file `at`'s rows once (see `index::query::top_definitions`), charging what is
    /// kept to `budget`.
    fn read(
        conn: &Connection,
        at: &super::tree::FileSide,
        budget: &mut Budget,
    ) -> Result<Result<BlobTops, TooLarge>, IndexError> {
        let tops = top_definitions(conn, at.blob_id, at.types, at.callables)?;
        let (types, free): (Vec<_>, Vec<_>) = tops
            .into_iter()
            .partition(|t| t.kind == DefinitionKind::Type);
        let held = std::mem::size_of::<(i64, Arc<BlobTops>)>()
            + std::mem::size_of::<BlobTops>()
            + types
                .iter()
                .map(|t| {
                    std::mem::size_of::<(TopDefinition, (String, u32))>()
                        + 2 * t.id.len()
                        + t.label.len()
                })
                .sum::<usize>();
        if budget.spend(held).is_err() {
            return Ok(Err(TooLarge));
        }
        let keys = numbered(types.iter().map(|t| t.id.as_str()));
        let free = (!free.is_empty()).then(|| {
            (
                free.len() as u32,
                free.iter().map(|t| u64::from(t.types)).sum(),
                free.iter().map(|t| u64::from(t.callables)).sum(),
            )
        });
        Ok(Ok(BlobTops {
            types: types.into_iter().zip(keys).collect(),
            free,
        }))
    }
}

/// A file's entry with its join key: a type's id and occurrence, or `None` for the file box.
type Keyed = (Option<(String, u32)>, Entry);

/// The most stored files kept loaded whole during one call; past it they are dropped and
/// loaded again when needed, as the index's own queries do.
const FILES_CAP: usize = 64;

/// Stored files loaded whole during one call, at most [`FILES_CAP`] at a time.
#[derive(Default)]
struct Files(HashMap<i64, FileTree>);

impl Files {
    fn get(
        &mut self,
        conn: &Connection,
        checked: &mut Checked,
        blob_id: i64,
    ) -> Result<&FileTree, IndexError> {
        if !self.0.contains_key(&blob_id) && self.0.len() >= FILES_CAP {
            self.0.clear();
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = self.0.entry(blob_id) {
            slot.insert(file_tree(conn, checked, blob_id)?);
        }
        #[cfg(test)]
        tests::FILES_PEAK.with(|n| n.set(n.get().max(self.0.len())));
        Ok(&self.0[&blob_id])
    }
}

fn disagrees(blob_id: i64) -> IndexError {
    IndexError::Damaged {
        message: format!(
            "stored file {blob_id}: its definition rows disagree with its checked definitions"
        ),
    }
}

/// The boxes for `entries`, with node and file boxes read from their checked files (a box
/// whose narrow read disagrees with its checked file is damage), and the node boxes'
/// annotations.
fn materialize(
    conn: &Connection,
    checked: &mut Checked,
    pair: &Pair,
    meanings: [&Meaning; 2],
    entries: &[Entry],
    files: &mut Files,
) -> Result<(Vec<ScreenBox>, BTreeMap<String, Annotation>), IndexError> {
    let mut ids: [Vec<&str>; 2] = [Vec::new(), Vec::new()];
    for e in entries {
        if let What::Node { side, .. } = e.what {
            ids[side].push(e.id.as_str());
        }
    }
    let lists = [
        Some(pair.compare.list.as_str()),
        pair.base.as_ref().map(|b| b.list.as_str()),
    ];
    let mut held: [HashMap<String, Vec<String>>; 2] = [HashMap::new(), HashMap::new()];
    for side in 0..2 {
        if let (Some(list), false) = (lists[side], ids[side].is_empty()) {
            held[side] = paths_by_id(conn, checked, list, &ids[side], PATHS_PER_ID)?;
        }
    }
    let mut boxes = Vec::with_capacity(entries.len());
    let mut annotations = BTreeMap::new();
    for e in entries {
        boxes.push(match &e.what {
            What::Container { .. } => ScreenBox::Container(container_box(e)),
            What::Group => ScreenBox::Group {
                id: e.id.clone(),
                label: e.label.clone(),
                files: e.counts.files,
                types: e.counts.types,
                callables: e.counts.callables,
                size: e.size,
                presence: e.presence,
            },
            &What::Node { kind, side, .. } => {
                if let Some(also) = &e.also {
                    check(conn, checked, files, e, &also.what, also.counts)?;
                }
                let pack_kind = check(conn, checked, files, e, &e.what, e.counts)?;
                // The box's own path first, then the others in path order.
                let mut paths = vec![e.path.to_string()];
                if let Some(more) = held[side].get(&e.id) {
                    paths.extend(more.iter().filter(|p| **p != *e.path).cloned());
                }
                if !annotations.contains_key(&e.id)
                    && let Some(a) = meanings[side].annotation(&e.id)
                {
                    annotations.insert(e.id.clone(), a.clone());
                }
                ScreenBox::Node {
                    id: e.id.clone(),
                    label: e.label.clone(),
                    kind: node_kind(kind),
                    pack_kind,
                    path: e.path.to_string(),
                    size: e.size,
                    also_in: also_in(meanings[side], &paths),
                    presence: e.presence,
                }
            }
            &What::File { callables, .. } => {
                if let Some(also) = &e.also {
                    check(conn, checked, files, e, &also.what, also.counts)?;
                }
                check(conn, checked, files, e, &e.what, e.counts)?;
                ScreenBox::File {
                    id: e.id.clone(),
                    label: e.label.clone(),
                    callables: u64::from(callables),
                    size: e.size,
                    presence: e.presence,
                }
            }
        });
    }
    Ok((boxes, annotations))
}

/// Checks one list's copy of box `e` (`what`, holding `counts`) against its checked file, and
/// returns a node's pack kind. A copy that disagrees is damage.
fn check(
    conn: &Connection,
    checked: &mut Checked,
    files: &mut Files,
    e: &Entry,
    what: &What,
    counts: Tally,
) -> Result<String, IndexError> {
    match *what {
        What::Node {
            kind, blob_id, ord, ..
        } => {
            let t = files.get(conn, checked, blob_id)?;
            let at = ord as usize;
            let d = t.definitions.get(at).ok_or_else(|| disagrees(blob_id))?;
            let (ct, cc) = t.counts[at];
            if d.id != e.id
                || d.label != e.label
                || d.kind != kind
                || (u64::from(ct), u64::from(cc)) != (counts.types, counts.callables)
            {
                return Err(disagrees(blob_id));
            }
            Ok(d.pack_kind.clone())
        }
        What::File { blob_id, callables } => {
            let t = files.get(conn, checked, blob_id)?;
            let (mut n, mut types, mut calls) = (0u32, 0u64, 0u64);
            for (i, d) in t.definitions.iter().enumerate() {
                if t.parents[i].is_none() && d.kind == DefinitionKind::Callable {
                    n += 1;
                    types += u64::from(t.counts[i].0);
                    calls += u64::from(t.counts[i].1);
                }
            }
            if (n, types, calls) != (callables, counts.types, counts.callables) {
                return Err(disagrees(blob_id));
            }
            Ok(String::new())
        }
        What::Container { .. } | What::Group => Ok(String::new()),
    }
}

pub(super) fn node_kind(kind: DefinitionKind) -> NodeKind {
    match kind {
        DefinitionKind::Type => NodeKind::Type,
        DefinitionKind::Callable => NodeKind::Callable,
    }
}

/// A group's ordered entries and the boxes shown from them.
struct Shown {
    entries: Arc<Vec<Entry>>,
    boxes: Vec<ScreenBox>,
    annotations: BTreeMap<String, Annotation>,
}

/// The ordered entries of a group plan and the boxes of those from `offset` among those past
/// `skip`, at most `limit`, read in one transaction.
fn group_boxes(
    q: &mut Query<'_>,
    pair: &Pair,
    plan: &GroupPlan,
    skip: usize,
    offset: u64,
    limit: usize,
) -> Result<Option<Shown>, QueryError> {
    let meanings = [plan.lists.meaning(0), plan.lists.meaning(1)];
    let got = q.index.read(|conn, checked| {
        if !pair_unchanged(conn, pair)? {
            return Ok(None);
        }
        let Some(screen) = plan.screen else {
            return Ok(Some(Ok(Shown {
                entries: Arc::new(Vec::new()),
                boxes: Vec::new(),
                annotations: BTreeMap::new(),
            })));
        };
        let entries = match group_entries(conn, &plan.tree, screen)? {
            Ok(entries) => entries,
            Err(TooLarge) => return Ok(Some(Err(TooLarge))),
        };
        let shown = page_of(&entries, skip, offset);
        let shown = &shown[..shown.len().min(limit)];
        let (boxes, annotations) =
            materialize(conn, checked, pair, meanings, shown, &mut Files::default())?;
        Ok(Some(Ok(Shown {
            entries: Arc::clone(&entries),
            boxes,
            annotations,
        })))
    })?;
    match got {
        None => Ok(None),
        Some(Err(TooLarge)) => Err(too_large()),
        Some(Ok(shown)) => Ok(Some(shown)),
    }
}

pub(super) fn group(
    q: &mut Query<'_>,
    pair: &Pair,
    container: &str,
    dir: Option<&str>,
) -> Result<Option<GroupScreen>, QueryError> {
    let Some(lists) = lists(q, pair)? else {
        return Ok(None);
    };
    let plan = group_plan(q, pair, lists, container, dir)?;
    let Some(Shown {
        entries,
        boxes,
        annotations,
    }) = group_boxes(q, pair, &plan, 0, 0, MAX_BOXES)?
    else {
        return Ok(None);
    };
    let mut crumbs = vec![Crumb { label: plan.label }];
    let id = match plan.screen {
        Some(screen) => {
            crumbs.extend(
                plan.tree
                    .crumbs(screen)
                    .into_iter()
                    .map(|label| Crumb { label }),
            );
            plan.tree.path_of(screen)
        }
        None => String::new(),
    };
    Ok(Some(GroupScreen {
        snapshots: plan.lists.snapshots(pair),
        container: container.to_owned(),
        id,
        crumbs,
        boxes,
        more: folded(entries.get(MAX_BOXES..).unwrap_or_default()),
        annotations,
        problems: problems(&plan.lists.compare.meaning, Some(&plan.lists.compare.twice)),
    }))
}

/// Where a definition is read from: its first path's stored file, the file's definitions and
/// the definition's position, and the paths looked up for it.
struct Located {
    path: Arc<str>,
    blob_id: i64,
    ord: usize,
    paths: Vec<String>,
}

/// The definition with id `id` in list `list`, at the first of its paths looked up.
fn locate(
    conn: &Connection,
    checked: &mut Checked,
    files: &mut Files,
    list: &str,
    id: &str,
) -> Result<Option<Located>, IndexError> {
    let mut found = paths_by_id(conn, checked, list, &[id], PATHS_PER_ID)?;
    let paths = found.remove(id).unwrap_or_default();
    let Some(path) = paths.first().cloned() else {
        return Ok(None);
    };
    let blob_id = blob_at(conn, list, &path)?.ok_or_else(|| IndexError::Damaged {
        message: format!("a list holds {path:?} and then does not"),
    })?;
    let path: Arc<str> = path.into();
    let t = files.get(conn, checked, blob_id)?;
    let ord = t
        .definitions
        .iter()
        .position(|d| d.id == id)
        .ok_or_else(|| disagrees(blob_id))?;
    Ok(Some(Located {
        path,
        blob_id,
        ord,
        paths,
    }))
}

/// A member's entry with its join key: its id and occurrence under the definition.
type MemberEntry = ((String, u32), Entry);

/// The entries for what is declared directly under a located definition, keyed for joining,
/// counted against `budget`.
fn member_entries(
    t: &FileTree,
    at: &Located,
    side: usize,
    budget: &mut Budget,
) -> Result<Vec<MemberEntry>, TooLarge> {
    budget.spend(at.path.len())?;
    let children: Vec<usize> = (0..t.definitions.len())
        .filter(|&i| t.parents[i] == Some(at.ord as u32))
        .collect();
    let keys = numbered(children.iter().map(|&i| t.definitions[i].id.as_str()));
    let mut out = Vec::with_capacity(children.len());
    for (i, key) in children.into_iter().zip(keys) {
        let d = &t.definitions[i];
        let (types, callables) = t.counts[i];
        // Charged before the box is made: its id, label and join key.
        budget.spend(std::mem::size_of::<Entry>() + 2 * d.id.len() + d.label.len())?;
        let entry = Entry {
            size: u64::from(types) + u64::from(callables),
            label: d.label.clone(),
            id: d.id.clone(),
            path: Arc::clone(&at.path),
            presence: Presence::Compare,
            counts: Tally {
                files: 0,
                types: u64::from(types),
                callables: u64::from(callables),
            },
            what: What::Node {
                kind: d.kind,
                blob_id: at.blob_id,
                ord: i as u32,
                side,
            },
            seq: i as u64,
            also: None,
        };
        out.push((key, entry));
    }
    Ok(out)
}

/// A definition's screen, with the boxes from `offset` among those past `skip`, at most
/// `limit`; and all its entries.
struct MembersOut {
    screen: MembersScreen,
    total: usize,
}

fn members_in(
    q: &mut Query<'_>,
    pair: &Pair,
    id: &str,
    skip: usize,
    offset: u64,
    limit: usize,
) -> Result<Option<MembersOut>, QueryError> {
    let meanings = [
        &*pair.compare.meaning,
        pair.base
            .as_ref()
            .map_or(&*pair.compare.meaning, |b| &*b.meaning),
    ];
    let got = q.index.read(|conn, checked| {
        if !pair_unchanged(conn, pair)? {
            return Ok(None);
        }
        let mut files = Files::default();
        let here = locate(conn, checked, &mut files, &pair.compare.list, id)?;
        let there = match &pair.base {
            Some(b) => locate(conn, checked, &mut files, &b.list, id)?,
            None => None,
        };
        let (side, at) = match (&here, &there) {
            (Some(h), _) => (0, h),
            (None, Some(t)) => (1, t),
            (None, None) => return Ok(Some(Err(Missing::Node))),
        };
        let mut budget = Budget::new();
        let mut sides = [Vec::new(), Vec::new()];
        for (side, found) in [&here, &there].into_iter().enumerate() {
            if let Some(found) = found {
                let t = files.get(conn, checked, found.blob_id)?;
                match member_entries(t, found, side, &mut budget) {
                    Ok(entries) => sides[side] = entries,
                    Err(TooLarge) => return Ok(Some(Err(Missing::Room))),
                }
            }
        }
        let [compare_side, base_side] = sides;
        let mut entries = merge(compare_side, base_side);
        order(&mut entries);
        let shown = page_of(&entries, skip, offset);
        let shown = &shown[..shown.len().min(limit)];
        let (boxes, mut annotations) =
            materialize(conn, checked, pair, meanings, shown, &mut files)?;
        let t = files.get(conn, checked, at.blob_id)?;
        let d = &t.definitions[at.ord];
        if let Some(a) = meanings[side].annotation(id) {
            annotations.insert(id.to_owned(), a.clone());
        }
        let screen = MembersScreen {
            snapshots: Snapshots {
                compare: pair.compare.snapshot(),
                base: pair.base.as_ref().map(Prepared::snapshot),
            },
            id: d.id.clone(),
            label: d.label.clone(),
            kind: node_kind(d.kind),
            pack_kind: d.pack_kind.clone(),
            path: at.path.to_string(),
            container: meanings[side].container_of(&at.path).map(str::to_owned),
            also_in: also_in(meanings[side], &at.paths),
            presence: presence(here.is_some(), there.is_some()),
            boxes,
            more: folded(entries.get(MAX_BOXES..).unwrap_or_default()),
            annotations,
            problems: problems(meanings[0], None),
        };
        Ok(Some(Ok(MembersOut {
            screen,
            total: entries.len(),
        })))
    })?;
    match got {
        None => Ok(None),
        Some(Err(Missing::Node)) => Err(QueryError::NoSuchNode { id: cut(id) }),
        Some(Err(Missing::Room)) => Err(too_large()),
        Some(Ok(out)) => Ok(Some(out)),
    }
}

/// Why a definition's screen has no answer.
enum Missing {
    /// No definition has the id.
    Node,
    /// Its members are past the screen budget.
    Room,
}

pub(super) fn members(
    q: &mut Query<'_>,
    pair: &Pair,
    id: &str,
) -> Result<Option<MembersScreen>, QueryError> {
    Ok(members_in(q, pair, id, 0, 0, MAX_BOXES)?.map(|out| out.screen))
}

pub(super) fn more(
    q: &mut Query<'_>,
    pair: &Pair,
    at: &Snapshots,
    screen: &ScreenRef,
    offset: u64,
) -> Result<Option<Page>, QueryError> {
    let page = |boxes, total: usize, annotations| Page {
        snapshots: at.clone(),
        screen: screen.clone(),
        offset,
        total: total as u64,
        boxes,
        annotations,
    };
    match screen {
        ScreenRef::Level1 => {
            let Some(lists) = lists(q, pair)? else {
                return Ok(None);
            };
            check_stale(pair, at, &lists.snapshots(pair))?;
            let (containers, unassigned) = level1_entries(&lists);
            let cap = level1_cap(&unassigned);
            let boxes = page_of(&containers, cap, offset)
                .iter()
                .map(|e| ScreenBox::Container(container_box(e)))
                .collect();
            Ok(Some(page(
                boxes,
                containers.len().saturating_sub(cap),
                BTreeMap::new(),
            )))
        }
        ScreenRef::Group { container, dir } => {
            let Some(lists) = lists(q, pair)? else {
                return Ok(None);
            };
            // Before the group is looked for: a group that is gone because the list moved is
            // stale, not missing.
            check_stale(pair, at, &lists.snapshots(pair))?;
            let plan = group_plan(q, pair, lists, container, dir.as_deref())?;
            let Some(Shown {
                entries,
                boxes,
                annotations,
            }) = group_boxes(q, pair, &plan, MAX_BOXES, offset, PAGE_BOXES)?
            else {
                return Ok(None);
            };
            Ok(Some(page(
                boxes,
                entries.len().saturating_sub(MAX_BOXES),
                annotations,
            )))
        }
        ScreenRef::Members { id } => {
            let now = Snapshots {
                compare: pair.compare.snapshot(),
                base: pair.base.as_ref().map(Prepared::snapshot),
            };
            check_stale(pair, at, &now)?;
            let Some(out) = members_in(q, pair, id, MAX_BOXES, offset, PAGE_BOXES)? else {
                return Ok(None);
            };
            let MembersScreen {
                boxes, annotations, ..
            } = out.screen;
            // The definition's own annotation is not a box on the page.
            let annotations = annotations
                .into_iter()
                .filter(|(k, _)| {
                    boxes
                        .iter()
                        .any(|b| matches!(b, ScreenBox::Node { id, .. } if id == k))
                })
                .collect();
            Ok(Some(page(
                boxes,
                out.total.saturating_sub(MAX_BOXES),
                annotations,
            )))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    thread_local! {
        /// A smaller screen budget for this thread's tests.
        pub(crate) static BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
        /// What the last screen's budget had counted when it stopped.
        pub(crate) static LAST_SPEND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// The most stored files held loaded whole at once.
        pub(crate) static FILES_PEAK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}
