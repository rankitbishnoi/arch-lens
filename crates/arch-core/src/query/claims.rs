//! Which container claims each file of a list, counted from the list's summary: one row per
//! file, no definition rows.

use std::sync::Arc;

use rusqlite::Connection;

use crate::index::IndexError;
use crate::index::summary::list_files;

use super::meaning::Meaning;
use super::{Capped, MAX_PROBLEMS, Problem};

/// The owner of a file no container claims.
pub(crate) const UNCLAIMED: u32 = u32::MAX;

/// Files, types and callables, summed as `u64`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) files: u64,
    pub(crate) types: u64,
    pub(crate) callables: u64,
}

impl Tally {
    pub(crate) fn add(&mut self, types: u32, callables: u32) {
        self.files += 1;
        self.types += u64::from(types);
        self.callables += u64::from(callables);
    }

    /// Types plus callables: what a box is ordered by.
    pub(crate) fn size(&self) -> u64 {
        self.types + self.callables
    }
}

/// One file of the list and the container that claims it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaimedFile {
    /// The repository-relative path.
    pub(crate) path: String,
    /// Its stored file's row.
    pub(crate) blob_id: i64,
    /// The index of the claiming container's rule, or [`UNCLAIMED`].
    pub(crate) owner: u32,
    pub(crate) types: u32,
    pub(crate) callables: u32,
}

/// What every container claims in one list, and the meaning that says so.
#[derive(Debug)]
pub(crate) struct Claims {
    /// One tally per container rule, in `system.json` order.
    pub(crate) containers: Vec<Tally>,
    /// Code no container claims.
    pub(crate) unassigned: Tally,
    /// Files a later container claims too.
    pub(crate) twice: Capped<Problem>,
    /// Every file of the list, in path order.
    pub(crate) files: Vec<ClaimedFile>,
    /// The meaning the claims were worked out from: a working tree's meaning read again later
    /// can differ, and every view over these claims uses this one.
    pub(crate) meaning: Arc<Meaning>,
    /// Roughly what the claims hold, in bytes, the meaning they keep alive included: what the
    /// cache counts.
    pub(crate) bytes: usize,
}

/// Bytes counted per file on top of its path.
const FILE_BYTES: usize = std::mem::size_of::<ClaimedFile>();

impl Claims {
    /// Works out the claims of list `list` inside the caller's read transaction. `Ok(None)`
    /// when the list is not stored.
    pub(crate) fn build(
        conn: &Connection,
        list: &str,
        meaning: &Arc<Meaning>,
    ) -> Result<Option<Claims>, IndexError> {
        let mut claims = Claims {
            containers: vec![Tally::default(); meaning.rules.len()],
            unassigned: Tally::default(),
            twice: Capped::new(),
            files: Vec::new(),
            meaning: Arc::clone(meaning),
            bytes: meaning.bytes,
        };
        let found = list_files(conn, list, &mut |file| {
            let mut first: Option<usize> = None;
            for &i in &meaning.claiming {
                let rule = &meaning.rules[i];
                if !rule.filter.as_ref().is_some_and(|f| f.matches(&file.path)) {
                    continue;
                }
                match first {
                    None => first = Some(i),
                    Some(kept) => claims
                        .twice
                        .push_with(MAX_PROBLEMS, || Problem::ClaimedTwice {
                            path: file.path.clone(),
                            container: meaning.rules[kept].id.clone(),
                            also: rule.id.clone(),
                        }),
                }
            }
            let owner = match first {
                Some(i) => {
                    claims.containers[i].add(file.types, file.callables);
                    // Rules come from one `system.json` of at most a few MiB.
                    u32::try_from(i).unwrap_or(UNCLAIMED)
                }
                None => {
                    claims.unassigned.add(file.types, file.callables);
                    UNCLAIMED
                }
            };
            claims.bytes += FILE_BYTES + file.path.len();
            claims.files.push(ClaimedFile {
                path: file.path,
                blob_id: file.blob_id,
                owner,
                types: file.types,
                callables: file.callables,
            });
            Ok(())
        })?;
        claims.files.shrink_to_fit();
        Ok(found.then_some(claims))
    }

    /// The owner of container `container`'s files in these claims: its rule, or
    /// [`UNCLAIMED`] for [`UNASSIGNED`](super::UNASSIGNED). `None` when no rule has the id.
    pub(crate) fn owner_of(&self, container: &str) -> Option<u32> {
        if container == super::UNASSIGNED {
            return Some(UNCLAIMED);
        }
        self.meaning
            .rule_named(container)
            .and_then(|i| u32::try_from(i).ok())
    }
}
