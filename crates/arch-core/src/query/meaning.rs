//! The meaning layer at one source, read once and kept: `system.json`, flow files, module files
//! and ticket records, with every file that cannot be used reported as a problem.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::git_reader::{BlobId, FileEntry, PathFilter, ReaderHandle, Source};
use crate::meaning_write::MAX_FILE_BYTES;
use crate::schema::{
    Annotation, FileKind, Flow, MeaningFile, SystemFile, TicketKind, TicketRecord, parse_file,
};
use crate::tickets::list::{ReadBudget, list_tickets_within};
use crate::tickets::{ListProblem, MAX_KEY_LEN, TICKETS_DIR};

use super::{
    Capped, MAX_CONTAINER_ID_BYTES, MAX_MEANING_BYTES, MAX_MEANING_FILES, MAX_PATTERN_BYTES,
    MAX_PATTERNS, MAX_PROBLEMS, Problem, QueryError, UNASSIGNED,
};

/// One container's rule for claiming files.
#[derive(Debug)]
pub(crate) struct Rule {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: Option<String>,
    /// `None`: claims nothing (no paths, or a pattern that cannot be read).
    pub(crate) filter: Option<PathFilter>,
}

/// The meaning layer at one source.
#[derive(Debug, Default)]
pub(crate) struct Meaning {
    /// `system.json`, when it parses.
    pub(crate) system: SystemFile,
    /// One rule per container, in `system.json` order.
    pub(crate) rules: Vec<Rule>,
    /// The indices of the rules that claim something, in order.
    pub(crate) claiming: Vec<usize>,
    /// Annotations by node id, each with the module file it came from (one shared copy of the
    /// path per file).
    pub(crate) annotations: HashMap<String, (Arc<str>, Annotation)>,
    /// Flows by id, each with the file that declares it (one shared copy of the path per file).
    pub(crate) flows: HashMap<String, (Arc<str>, Flow)>,
    /// Ticket records by id.
    pub(crate) tickets: HashMap<String, TicketRecord>,
    /// For each node id a ticket plans to add, the tickets (one shared copy of each id), sorted.
    pub(crate) planned: HashMap<String, Vec<Arc<str>>>,
    /// Ids that `system.json` declares.
    pub(crate) system_ids: HashSet<String>,
    /// xxh3-64, in hex, of `system.json` as used (an empty one when it is missing or cannot be
    /// read): what tells two readings of a working tree apart.
    pub(crate) system_digest: String,
    /// Problems: the files the budget left out first, then in reading order (`system.json`, its
    /// patterns, flow files, module files, tickets); at most [`MAX_PROBLEMS`].
    pub(crate) problems: Capped<Problem>,
    /// The meaning text read and the file paths kept, in bytes: what the cache counts.
    pub(crate) bytes: usize,
}

fn file_problem(path: &str, message: impl Into<String>) -> Problem {
    Problem::File {
        path: path.to_owned(),
        message: message.into(),
    }
}

/// Whether the ticket record at `path` is named for `id`: `.arch/tickets/<id>.json`.
fn named_for(path: &str, id: &str) -> bool {
    path.strip_prefix(TICKETS_DIR)
        .and_then(|p| p.strip_prefix('/'))
        .and_then(|p| p.strip_suffix(".json"))
        == Some(id)
}

/// Reads one meaning file of `kind`, or says why it could not be used.
fn read_file(
    handle: &ReaderHandle,
    entry: &FileEntry,
    kind: FileKind,
    budget: &mut ReadBudget,
) -> Result<MeaningFile, Problem> {
    let path = entry.path();
    let (_, content): (BlobId, Vec<u8>) = handle
        .read_at_most(entry, MAX_FILE_BYTES)
        .map_err(|e| file_problem(path, e.to_string()))?;
    // The path is kept with what the file declares, so it counts too.
    budget.spend(content.len().saturating_add(path.len()));
    let text = String::from_utf8(content)
        .map_err(|e| file_problem(path, format!("not UTF-8 text: {}", e.utf8_error())))?;
    parse_file(kind, path.as_ref(), &text).map_err(|e| file_problem(path, e.to_string()))
}

/// The entries directly in `dir` that hold a meaning file of `kind`, in path order.
fn entries_in(
    handle: &ReaderHandle,
    source: &Source,
    dir: &str,
    kind: FileKind,
) -> Result<Vec<FileEntry>, QueryError> {
    Ok(handle
        .files_in_dir(source, dir)?
        .entries
        .into_iter()
        .filter(|e| FileKind::detect(e.path()) == Some(kind))
        .collect())
}

impl Meaning {
    /// Reads the meaning layer at `source`. Fails only when `source` cannot be listed; a file
    /// that cannot be read or parsed is a problem.
    pub(crate) fn load(handle: &ReaderHandle, source: &Source) -> Result<Meaning, QueryError> {
        let mut m = Meaning::default();
        let mut budget = ReadBudget::new(MAX_MEANING_FILES, MAX_MEANING_BYTES);

        for entry in entries_in(handle, source, ".arch", FileKind::System)? {
            if !budget.admit() {
                continue;
            }
            match read_file(handle, &entry, FileKind::System, &mut budget) {
                Ok(MeaningFile::System(system)) => m.system = system,
                Ok(_) => unreachable!("a system file parsed as another kind"),
                Err(problem) => m.problem(problem),
            }
        }
        m.rules_from_system();

        let mut flow_files = entries_in(handle, source, ".arch/flows", FileKind::Flow)?;
        flow_files.sort_by(|a, b| a.path().cmp(b.path()));
        for entry in flow_files {
            if !budget.admit() {
                continue;
            }
            match read_file(handle, &entry, FileKind::Flow, &mut budget) {
                Ok(MeaningFile::Flow(file)) => {
                    let path: Arc<str> = entry.path().into();
                    for flow in file.flows {
                        m.add_flow(&path, flow);
                    }
                }
                Ok(_) => unreachable!("a flow file parsed as another kind"),
                Err(problem) => m.problem(problem),
            }
        }

        let modules = PathFilter::new(&["**/.arch.json"], &[]).expect("a fixed pattern is valid");
        let mut module_files: Vec<FileEntry> = handle
            .files(source, &modules)?
            .entries
            .into_iter()
            .filter(|e| FileKind::detect(e.path()) == Some(FileKind::Module))
            .collect();
        module_files.sort_by(|a, b| a.path().cmp(b.path()));
        for entry in module_files {
            if !budget.admit() {
                continue;
            }
            match read_file(handle, &entry, FileKind::Module, &mut budget) {
                Ok(MeaningFile::Module(module)) => {
                    let path: Arc<str> = entry.path().into();
                    for (id, annotation) in module.annotations {
                        m.add_annotation(&path, id, annotation);
                    }
                    for flow in module.flows {
                        m.add_flow(&path, flow);
                    }
                }
                Ok(_) => unreachable!("a module file parsed as another kind"),
                Err(problem) => m.problem(problem),
            }
        }

        let listing = list_tickets_within(handle, source, &mut budget)?;
        for problem in listing.problems {
            m.problem(match problem {
                ListProblem::Schema(e) => file_problem(&e.file.to_string_lossy(), e.to_string()),
                ListProblem::Read { path, error } => file_problem(&path, error.to_string()),
                // A record whose id is too long is reported below instead.
                ListProblem::IdMismatch { id, .. } if id.chars().count() > MAX_KEY_LEN => continue,
                ListProblem::IdMismatch { path, id } => file_problem(
                    &path,
                    format!("the record's id {id:?} is not its file name"),
                ),
            });
        }
        for listed in listing.records {
            let record = listed.record;
            if record.id.chars().count() > MAX_KEY_LEN {
                m.problem(file_problem(
                    &listed.path,
                    format!("the record's id is longer than {MAX_KEY_LEN} characters"),
                ));
                continue;
            }
            if !named_for(&listed.path, &record.id) {
                // Its id is not its file name (reported above): left out, so it never stands in
                // for the record that is.
                continue;
            }
            if m.tickets.contains_key(&record.id) {
                // Not reached while file names are unique; a record never replaces another.
                continue;
            }
            if record.kind == TicketKind::Ticket
                && let Some(plan) = &record.plan
            {
                let ticket: Arc<str> = record.id.as_str().into();
                let adds: HashSet<&String> = plan.nodes.add.iter().collect();
                for id in adds {
                    m.planned
                        .entry(id.clone())
                        .or_default()
                        .push(Arc::clone(&ticket));
                }
            }
            m.tickets.insert(record.id.clone(), record);
        }
        // Each ticket is in each list once: its own adds were deduplicated, and a second
        // record with its id was left out.
        for tickets in m.planned.values_mut() {
            tickets.sort();
        }
        if budget.skipped > 0 {
            // First, so the cap on problems never hides that the meaning was cut short.
            m.problems.total += 1;
            m.problems.items.insert(
                0,
                Problem::TooManyFiles {
                    limit_files: MAX_MEANING_FILES as u64,
                    limit_bytes: MAX_MEANING_BYTES as u64,
                    ignored: budget.skipped,
                },
            );
            m.problems.items.truncate(MAX_PROBLEMS);
        }
        m.bytes = budget.spent;
        Ok(m)
    }

    fn problem(&mut self, problem: Problem) {
        self.problems.push(problem, MAX_PROBLEMS);
    }

    /// Builds the container rules and the set of system ids from `system`.
    fn rules_from_system(&mut self) {
        // A parsed file always serialises; were it not to, every reading shares one digest.
        let used = serde_json::to_vec(&self.system).unwrap_or_default();
        self.system_digest = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&used));
        let system = &self.system;
        for id in system
            .actors
            .iter()
            .chain(&system.external)
            .map(|e| &e.id)
            .chain(system.containers.iter().map(|c| &c.id))
            .chain(system.infra.iter().map(|i| &i.id))
        {
            self.system_ids.insert(id.clone());
        }
        let mut counted = 0usize;
        let mut ignored = 0u64;
        let mut rules = Vec::with_capacity(system.containers.len());
        let mut problems = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for c in &system.containers {
            // Screens are addressed by container id, and `unassigned` names the box for code no
            // container claims: neither a second container with an id nor one with that id gets
            // a rule (no claims, no box). Their patterns are not read.
            if c.id == UNASSIGNED {
                problems.push(Problem::ReservedContainerId {
                    container: c.id.clone(),
                });
                continue;
            }
            if !seen.insert(c.id.as_str()) {
                problems.push(Problem::DuplicateContainer {
                    container: c.id.chars().take(100).collect(),
                });
                continue;
            }
            if c.id.len() > MAX_CONTAINER_ID_BYTES {
                // Reported once; its patterns are not read, so they add no problems of their own.
                problems.push(Problem::LongContainerId {
                    container: c.id.chars().take(100).collect(),
                    limit: MAX_CONTAINER_ID_BYTES as u64,
                });
                rules.push(Rule {
                    id: c.id.clone(),
                    label: c.label.clone(),
                    kind: c.kind.clone(),
                    filter: None,
                });
                continue;
            }
            let mut patterns = Vec::new();
            let mut bad = false;
            for pattern in &c.paths {
                if counted >= MAX_PATTERNS {
                    ignored += 1;
                    continue;
                }
                counted += 1;
                if pattern.len() > MAX_PATTERN_BYTES {
                    bad = true;
                    problems.push(Problem::Glob {
                        container: c.id.clone(),
                        pattern: pattern.chars().take(100).collect(),
                        message: format!(
                            "the pattern is longer than {MAX_PATTERN_BYTES} bytes, so the \
                             container claims nothing"
                        ),
                    });
                    continue;
                }
                if PathFilter::new(&[pattern.as_str()], &[]).is_err() {
                    bad = true;
                    problems.push(Problem::Glob {
                        container: c.id.clone(),
                        pattern: pattern.clone(),
                        message: "the pattern cannot be read (a leading `!` or a trailing `/` is \
                                  not allowed), so the container claims nothing"
                            .to_owned(),
                    });
                    continue;
                }
                if pattern.contains('/') && !pattern.contains(['*', '?', '[']) {
                    problems.push(Problem::Glob {
                        container: c.id.clone(),
                        pattern: pattern.clone(),
                        message: format!(
                            "the pattern names one path; to claim a folder, write `{}/**`",
                            pattern.trim_end_matches('/')
                        ),
                    });
                }
                patterns.push(pattern.as_str());
            }
            let filter = if bad || patterns.is_empty() {
                None
            } else {
                PathFilter::new(&patterns, &[]).ok()
            };
            rules.push(Rule {
                id: c.id.clone(),
                label: c.label.clone(),
                kind: c.kind.clone(),
                filter,
            });
        }
        if ignored > 0 {
            problems.push(Problem::TooManyPatterns {
                limit: MAX_PATTERNS as u64,
                ignored,
            });
        }
        self.claiming = (0..rules.len())
            .filter(|&i| rules[i].filter.is_some())
            .collect();
        self.rules = rules;
        for problem in problems {
            self.problem(problem);
        }
    }

    fn add_flow(&mut self, path: &Arc<str>, flow: Flow) {
        match self.flows.entry(flow.id.clone()) {
            Entry::Occupied(kept) => {
                self.problems
                    .push_with(MAX_PROBLEMS, || Problem::DuplicateFlow {
                        id: flow.id,
                        kept: kept.get().0.to_string(),
                        ignored: path.to_string(),
                    })
            }
            Entry::Vacant(slot) => {
                slot.insert((Arc::clone(path), flow));
            }
        }
    }

    fn add_annotation(&mut self, path: &Arc<str>, id: String, annotation: Annotation) {
        match self.annotations.entry(id.clone()) {
            Entry::Occupied(kept) => {
                self.problems
                    .push_with(MAX_PROBLEMS, || Problem::DuplicateAnnotation {
                        id,
                        kept: kept.get().0.to_string(),
                        ignored: path.to_string(),
                    })
            }
            Entry::Vacant(slot) => {
                slot.insert((Arc::clone(path), annotation));
            }
        }
    }

    /// The index of the first container that claims `path`.
    pub(crate) fn rule_of(&self, path: &str) -> Option<usize> {
        self.claiming.iter().copied().find(|&i| {
            self.rules[i]
                .filter
                .as_ref()
                .is_some_and(|f| f.matches(path))
        })
    }

    /// The index of the rule of container `id`; `None` for [`UNASSIGNED`] and for an id no
    /// rule has.
    pub(crate) fn rule_named(&self, id: &str) -> Option<usize> {
        self.rules.iter().position(|r| r.id == id)
    }

    /// The id of the first container that claims `path`; `None` for unclaimed code.
    pub(crate) fn container_of(&self, path: &str) -> Option<&str> {
        self.rule_of(path).map(|i| self.rules[i].id.as_str())
    }

    /// The annotation of node `id`.
    pub(crate) fn annotation(&self, id: &str) -> Option<&Annotation> {
        self.annotations.get(id).map(|(_, a)| a)
    }
}
