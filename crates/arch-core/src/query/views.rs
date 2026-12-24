//! The answers: each reads the list in one transaction, checks that the list is still the one
//! its meaning was read for, and returns `None` to start again when it is not.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::Connection;

use crate::extract::DefinitionKind;
use crate::index::IndexError;
use crate::index::changes::held_ids;
use crate::index::lists;
use crate::schema::Annotation;

use super::meaning::Meaning;
use super::{
    Capped, Change, EndStatus, FlowSlice, FlowStep, Hit, MAX_ITEMS, MAX_PLANNED_BY, MAX_PROBLEMS,
    NodeKind, PlanStatus, PlannedFlow, PlannedNode, Prepared, Problem, Query, QueryError,
    SearchResults, StepEnd, TicketNodes, also_in, cut,
};

/// The most paths looked up for one id, in path order, from the first this many stored files
/// that hold it. A node held at more paths than this has its `path`, `container` and `also_in`
/// worked out from these only.
pub(super) const PATHS_PER_ID: usize = 16;

/// Whether list `p.list` is still in the state `p` was prepared for.
pub(super) fn unchanged(conn: &Connection, p: &Prepared) -> Result<bool, IndexError> {
    same_state(conn, &p.list, &p.state)
}

/// Whether list `list` is stored and in `state`.
fn same_state(conn: &Connection, list: &str, state: &lists::ListState) -> Result<bool, IndexError> {
    Ok(lists::state(conn, list)?.as_ref() == Some(state))
}

/// The meaning's problems, capped, followed by `more`.
pub(super) fn problems(meaning: &Meaning, more: Option<&Capped<Problem>>) -> Capped<Problem> {
    let kept = &meaning.problems;
    let mut out = Capped {
        items: kept.items.iter().map(|p| (**p).clone()).collect(),
        total: kept.total,
    };
    if let Some(more) = more {
        for p in &more.items {
            out.push(p.clone(), MAX_PROBLEMS);
        }
        // Those past `more`'s own cap count too.
        out.total += more.total - more.items.len() as u64;
    }
    out
}

/// Up to [`PATHS_PER_ID`] paths that hold each of `ids` in the list, in path order, taken from
/// the first [`PATHS_PER_ID`] stored files that hold it in store order (not always the first
/// paths in the whole list).
fn paths_of(
    q: &mut Query<'_>,
    p: &Prepared,
    ids: &[&str],
) -> Result<Option<HashMap<String, Vec<String>>>, QueryError> {
    Ok(q.index.read(|conn, checked| {
        if !unchanged(conn, p)? {
            return Ok(None);
        }
        crate::index::query::paths_by_id(conn, checked, &p.list, ids, PATHS_PER_ID).map(Some)
    })?)
}

/// The ids looked up in one read transaction.
pub(super) const BATCH_IDS: usize = 1024;

/// Which of `ids` `p`'s list holds. `None` when the list has moved.
pub(super) fn held_in<'i>(
    q: &mut Query<'_>,
    p: &Prepared,
    ids: &[&'i str],
) -> Result<Option<HashSet<&'i str>>, QueryError> {
    let mut out = HashSet::new();
    for batch in ids.chunks(BATCH_IDS) {
        let held = q.index.read(|conn, _| {
            if !unchanged(conn, p)? {
                return Ok(None);
            }
            held_ids(conn, &p.list, batch).map(Some)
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

/// What `id` is as a step's end, or as the subject of an annotation, given whether the list
/// holds a definition with it.
pub(super) fn end_status(meaning: &Meaning, id: &str, held: bool) -> EndStatus {
    if held {
        EndStatus::Exists
    } else if meaning.system_ids.contains(id) {
        EndStatus::System
    } else {
        EndStatus::Missing
    }
}

/// The paths found for `id`; none when the lookup left it out.
fn held<'p>(paths: &'p HashMap<String, Vec<String>>, id: &str) -> &'p [String] {
    paths.get(id).map_or(&[], Vec::as_slice)
}

fn end(meaning: &Meaning, id: &str, paths: &[String]) -> StepEnd {
    let status = end_status(meaning, id, !paths.is_empty());
    let path = paths.first().cloned();
    StepEnd {
        id: id.to_owned(),
        status,
        container: path
            .as_deref()
            .and_then(|p| meaning.container_of(p))
            .map(str::to_owned),
        path,
        also_in: also_in(meaning, paths),
        planned_by: Capped::of(
            meaning
                .planned
                .get(id)
                .into_iter()
                .flatten()
                .map(|t| t.to_string()),
            MAX_PLANNED_BY,
        ),
    }
}

/// The annotations of `ids`, each once.
fn annotations<'i>(
    meaning: &Meaning,
    ids: impl IntoIterator<Item = &'i str>,
) -> BTreeMap<String, Annotation> {
    let mut out = BTreeMap::new();
    for id in ids {
        if !out.contains_key(id)
            && let Some(a) = meaning.annotation(id)
        {
            out.insert(id.to_owned(), a.clone());
        }
    }
    out
}

pub(super) fn flow(
    q: &mut Query<'_>,
    p: &Prepared,
    id: &str,
) -> Result<Option<FlowSlice>, QueryError> {
    let meaning = Arc::clone(&p.meaning);
    let (file, flow) = meaning
        .flows
        .get(id)
        .ok_or_else(|| QueryError::NoSuchFlow { id: cut(id) })?;
    let shown = &flow.steps[..flow.steps.len().min(MAX_ITEMS)];
    let ids: Vec<&str> = shown
        .iter()
        .flat_map(|s| [s.from.as_str(), s.to.as_str()])
        .collect();
    let Some(paths) = paths_of(q, p, &ids)? else {
        return Ok(None);
    };
    let mut steps = Capped::new();
    for step in shown {
        steps.push(
            FlowStep {
                from: end(&meaning, &step.from, held(&paths, &step.from)),
                to: end(&meaning, &step.to, held(&paths, &step.to)),
                label: step.label.clone(),
            },
            MAX_ITEMS,
        );
    }
    steps.total = flow.steps.len() as u64;
    Ok(Some(FlowSlice {
        snapshot: p.snapshot(),
        id: flow.id.clone(),
        flow_type: flow.flow_type,
        label: flow.label.clone(),
        file: file.to_string(),
        steps,
        annotations: annotations(&meaning, ids),
        problems: problems(&meaning, None),
    }))
}

pub(super) fn ticket(
    q: &mut Query<'_>,
    p: &Prepared,
    key: &str,
) -> Result<Option<TicketNodes>, QueryError> {
    let meaning = Arc::clone(&p.meaning);
    let record = meaning
        .tickets
        .get(key)
        .ok_or_else(|| QueryError::NoSuchTicket { key: cut(key) })?;
    let plan = record.plan.clone().unwrap_or_default();
    let changes = |set: &crate::schema::ChangeSet| -> Vec<(Change, String)> {
        let tag = |c: Change| move |id: &String| (c, id.clone());
        set.add
            .iter()
            .map(tag(Change::Add))
            .chain(set.modify.iter().map(tag(Change::Modify)))
            .chain(set.remove.iter().map(tag(Change::Remove)))
            .collect()
    };
    let nodes = changes(&plan.nodes);
    let shown = &nodes[..nodes.len().min(MAX_ITEMS)];
    let ids: Vec<&str> = shown.iter().map(|(_, id)| id.as_str()).collect();
    let Some(paths) = paths_of(q, p, &ids)? else {
        return Ok(None);
    };
    let mut planned = Capped::new();
    for (change, id) in shown {
        let held = held(&paths, id);
        let path = held.first().cloned();
        planned.push(
            PlannedNode {
                id: id.clone(),
                change: *change,
                status: match (held.is_empty(), change) {
                    (false, _) => PlanStatus::Exists,
                    (true, Change::Add) => PlanStatus::Planned,
                    (true, _) => PlanStatus::Missing,
                },
                container: path
                    .as_deref()
                    .and_then(|p| meaning.container_of(p))
                    .map(str::to_owned),
                path,
            },
            MAX_ITEMS,
        );
    }
    planned.total = nodes.len() as u64;
    let flows = Capped::of(
        changes(&plan.flows)
            .into_iter()
            .map(|(change, id)| PlannedFlow {
                status: match (meaning.flows.contains_key(&id), change) {
                    (true, _) => PlanStatus::Exists,
                    (false, Change::Add) => PlanStatus::Planned,
                    (false, _) => PlanStatus::Missing,
                },
                id,
                change,
            }),
        MAX_ITEMS,
    );
    Ok(Some(TicketNodes {
        snapshot: p.snapshot(),
        id: record.id.clone(),
        title: record.title.clone(),
        status: record.status.clone(),
        nodes: planned,
        flows,
        problems: problems(&meaning, None),
    }))
}

pub(super) fn search(
    q: &mut Query<'_>,
    p: &Prepared,
    text: &str,
) -> Result<Option<SearchResults>, QueryError> {
    let meaning = Arc::clone(&p.meaning);
    let found = q.index.read(|conn, checked| {
        if !unchanged(conn, p)? {
            return Ok(None);
        }
        let hits = crate::index::query::search(conn, checked, &p.list, text)?;
        let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        let paths = crate::index::query::paths_by_id(conn, checked, &p.list, &ids, PATHS_PER_ID)?;
        let out: Vec<_> = hits
            .into_iter()
            .map(|hit| {
                let held = paths.get(&hit.id).cloned().unwrap_or_default();
                (hit, held)
            })
            .collect();
        Ok(Some(out))
    })?;
    let Some(found) = found else {
        return Ok(None);
    };
    let hits = found
        .into_iter()
        .map(|(hit, paths)| {
            // The hit's own path first, then the rest in path order.
            let mut ordered = vec![hit.path.clone()];
            ordered.extend(paths.into_iter().filter(|p| *p != hit.path));
            Hit {
                kind: match hit.kind {
                    DefinitionKind::Type => NodeKind::Type,
                    DefinitionKind::Callable => NodeKind::Callable,
                },
                container: meaning.container_of(&hit.path).map(str::to_owned),
                also_in: also_in(&meaning, &ordered),
                id: hit.id,
                label: hit.label,
                path: hit.path,
            }
        })
        .collect::<Vec<Hit>>();
    Ok(Some(SearchResults {
        snapshot: p.snapshot(),
        annotations: annotations(&meaning, hits.iter().map(|h| h.id.as_str())),
        hits,
        problems: problems(&meaning, None),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_replaced_or_gone_is_not_the_same_state() {
        let dir =
            std::env::temp_dir().join(format!("arch-core-query-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = crate::index::schema::open(&dir.join("t.sqlite"), true).unwrap();
        conn.execute(
            "INSERT INTO refs(ref_id, name, commit_hex, indexed_at, version)
             VALUES(1, 'refs/heads/main', 'abc', 0, 5)",
            [],
        )
        .unwrap();
        let state = |version, commit: Option<&str>| lists::ListState {
            version,
            commit: commit.map(str::to_owned),
        };
        let main = "refs/heads/main";
        assert!(same_state(&conn, main, &state(5, Some("abc"))).unwrap());
        assert!(!same_state(&conn, main, &state(4, Some("abc"))).unwrap());
        assert!(!same_state(&conn, main, &state(5, Some("abd"))).unwrap());
        assert!(!same_state(&conn, main, &state(5, None)).unwrap());
        conn.execute("UPDATE refs SET version = 6", []).unwrap();
        assert!(!same_state(&conn, main, &state(5, Some("abc"))).unwrap());
        conn.execute("DELETE FROM refs", []).unwrap();
        assert!(!same_state(&conn, main, &state(6, Some("abc"))).unwrap());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
