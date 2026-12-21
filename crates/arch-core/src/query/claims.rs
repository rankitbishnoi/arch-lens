//! Which container claims each file of a list, counted from the list's summary: one row per
//! file, no definition rows.

use rusqlite::Connection;

use crate::index::IndexError;
use crate::index::summary::list_files;

use super::meaning::Meaning;
use super::{Capped, MAX_PROBLEMS, Problem};

/// Files, types and callables, summed as `u64`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) files: u64,
    pub(crate) types: u64,
    pub(crate) callables: u64,
}

impl Tally {
    fn add(&mut self, types: u32, callables: u32) {
        self.files += 1;
        self.types += u64::from(types);
        self.callables += u64::from(callables);
    }
}

/// What every container claims in one list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Claims {
    /// One tally per container rule, in `system.json` order.
    pub(crate) containers: Vec<Tally>,
    /// Code no container claims.
    pub(crate) unassigned: Tally,
    /// Files a later container claims too.
    pub(crate) twice: Capped<Problem>,
}

impl Claims {
    /// Works out the claims of list `list` inside the caller's read transaction. `Ok(None)`
    /// when the list is not stored.
    pub(crate) fn build(
        conn: &Connection,
        list: &str,
        meaning: &Meaning,
    ) -> Result<Option<Claims>, IndexError> {
        let mut claims = Claims {
            containers: vec![Tally::default(); meaning.rules.len()],
            unassigned: Tally::default(),
            twice: Capped::new(),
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
            match first {
                Some(i) => claims.containers[i].add(file.types, file.callables),
                None => claims.unassigned.add(file.types, file.callables),
            }
            Ok(())
        })?;
        Ok(found.then_some(claims))
    }
}
