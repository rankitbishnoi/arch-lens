//! [`Query::level1_with_changes`]: Level 1 with what changed between its two lists on each box.
//! The counts come from the same diff [`Query::diff`] gives, and are kept in the [`QueryCache`]:
//! only the counts, which are as small as the list of containers, not the diff.
//!
//! [`QueryCache`]: super::super::QueryCache

use std::collections::HashMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Serialize;

use super::super::{
    ChangesKey, Level1, MAX_PROBLEMS, Pair, Problem, Query, QueryError, UNASSIGNED, screens,
};
use super::{ChangeCounts, DeclaredChange, Diff, DiffSummary, FileCounts, ParentRef, meaning};

/// What changed in one container, or in all the folded ones together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BoxChanges {
    /// The changed definitions in it. One that moved between two containers counts in both, and
    /// so twice in [`More`](super::super::More) when both are folded.
    pub nodes: ChangeCounts,
    /// The changed files in it, those that show no changed definition included.
    pub files: FileCounts,
    /// Whether anything in it is known to have changed: what cannot be compared does not count.
    pub contains_changes: bool,
    /// What happened to the container's own entry in `system.json`. Always `None` on the
    /// Unassigned box and on the folded ones together.
    pub entry: Option<DeclaredChange>,
}

impl BoxChanges {
    fn add(&mut self, other: &BoxChanges) {
        self.nodes.add(&other.nodes);
        self.files.add(&other.files);
        self.contains_changes |= other.contains_changes;
    }
}

/// The counts Level 1 shows from one diff.
#[derive(Debug)]
pub(crate) struct Changes {
    summary: DiffSummary,
    /// Only the containers, and [`UNASSIGNED`], with something to show.
    containers: HashMap<String, BoxChanges>,
    /// What the diff said of the working tree.
    worktree: Option<Problem>,
}

/// What is kept of the last diffs: the counts, or why there are none.
pub(crate) type Kept = Result<Changes, String>;

/// Roughly what `kept` holds, in bytes: what the cache counts.
pub(crate) fn bytes(kept: &Kept) -> usize {
    let text = match kept {
        Ok(c) => {
            let each = std::mem::size_of::<(String, BoxChanges)>();
            c.containers.keys().map(|id| each + id.len()).sum()
        }
        Err(message) => message.len(),
    };
    std::mem::size_of::<Kept>() + text
}

impl Changes {
    fn of(diff: Diff) -> Self {
        let mut containers: HashMap<String, BoxChanges> = HashMap::new();
        for p in diff.parents {
            if let ParentRef::Container { id } = p.at {
                let changes = BoxChanges {
                    nodes: p.counts,
                    files: p.files,
                    contains_changes: p.contains_changes,
                    entry: None,
                };
                containers.insert(id, changes);
            }
        }
        for (id, change) in meaning::containers(&diff.system) {
            containers.entry(id.to_owned()).or_default().entry = Some(change);
        }
        Changes {
            summary: diff.summary,
            containers,
            worktree: diff
                .problems
                .items
                .into_iter()
                .find(|p| matches!(p, Problem::WorktreeNotAsCommitted { .. })),
        }
    }

    /// Puts the counts on `level1`'s boxes. Every container with a box and no box here is one of
    /// the folded ones.
    fn put_on(&self, level1: &mut Level1) {
        level1.changes = Some(self.summary);
        let mut shown = std::collections::HashSet::new();
        for b in &mut level1.containers {
            b.changes = Some(self.containers.get(&b.id).copied().unwrap_or_default());
            shown.insert(b.id.as_str());
        }
        if let Some(more) = &mut level1.more {
            let mut folded = BoxChanges::default();
            for (id, changes) in &self.containers {
                if id != UNASSIGNED && !shown.contains(id.as_str()) {
                    folded.add(changes);
                }
            }
            more.changes = Some(folded);
        }
        if let Some(problem) = &self.worktree {
            warn(level1, problem.clone());
        }
    }
}

/// Adds `problem` first, so the cap on problems never hides it.
fn warn(level1: &mut Level1, problem: Problem) {
    level1.problems.total += 1;
    level1.problems.items.insert(0, problem);
    level1.problems.items.truncate(MAX_PROBLEMS);
}

/// Level 1 of `pair`, whose base list is there, with what changed. `None` when a list moved while
/// it ran. A diff that is refused, or that git cannot read, leaves Level 1 without counts.
pub(crate) fn level1(q: &mut Query<'_>, pair: &Pair) -> Result<Option<Level1>, QueryError> {
    let Some(mut level1) = screens::level1(q, pair)? else {
        return Ok(None);
    };
    let key = ChangesKey::of(pair);
    let kept = match q.cache.changes(&key) {
        Some(kept) => kept,
        None => {
            let (kept, lasting) = match super::diff(q, pair) {
                Ok(None) => return Ok(None),
                Ok(Some(diff)) => (Ok(Changes::of(diff)), true),
                Err(e) => match &e {
                    // Refused for its size, and so it would be again.
                    QueryError::DiffTooLarge { .. }
                    | QueryError::Git(crate::git_reader::Error::TooLarge { .. }) => {
                        (Err(e.to_string()), true)
                    }
                    QueryError::Git(_) => (Err(e.to_string()), false),
                    _ => return Err(e),
                },
            };
            let kept = Arc::new(kept);
            if lasting {
                q.cache.keep_changes(key, Arc::clone(&kept));
            }
            kept
        }
    };
    match &*kept {
        Ok(changes) => changes.put_on(&mut level1),
        Err(message) => warn(
            &mut level1,
            Problem::ChangesNotCounted {
                message: message.clone(),
            },
        ),
    }
    Ok(Some(level1))
}
