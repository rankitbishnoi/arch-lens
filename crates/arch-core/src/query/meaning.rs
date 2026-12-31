//! The meaning layer at one source, read once and kept: `system.json`, flow files, module files
//! and ticket records, with every file that cannot be used reported as a problem.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use xxhash_rust::xxh3::Xxh3;

use crate::git_reader::{BlobId, FileEntry, PathFilter, ReaderHandle, Source};
use crate::meaning_write::MAX_FILE_BYTES;
use crate::schema::{
    Annotation, ConfigFile, FileKind, Flow, MeaningFile, SchemaError, SystemFile, TicketKind,
    TicketRecord, parse_file,
};
use crate::tickets::list::{NOT_UTF8, ReadBudget, list_tickets_within};
use crate::tickets::{ListProblem, MAX_KEY_LEN, TICKETS_DIR};

use super::{
    Capped, FileError, MAX_CONTAINER_ID_BYTES, MAX_ERROR_TEXT, MAX_MEANING_BYTES,
    MAX_MEANING_FILES, MAX_PATTERN_BYTES, MAX_PATTERNS, MAX_PROBLEMS, Problem, QueryError,
    UNASSIGNED, cut,
};

/// Where `system.json` is.
pub(crate) const SYSTEM_FILE: &str = ".arch/system.json";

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
    /// Every ticket record read whose id is not its file name, by path. None is in `tickets`.
    pub(crate) misnamed: Vec<Misnamed>,
    /// Ids that `system.json` declares.
    pub(crate) system_ids: HashSet<String>,
    /// xxh3-64, in hex, of `system.json` as used (an empty one when it is missing or cannot be
    /// read): what tells two readings of a working tree apart.
    pub(crate) system_digest: String,
    /// The flow, module and `system.json` files that are there and could not be used.
    pub(crate) unusable: HashSet<String>,
    /// The first flow or module file the budget left out, when it left one out: every later one,
    /// in reading order, was left out too.
    pub(crate) left_out: Option<ReadAt>,
    /// xxh3-64 of every flow, module and `system.json` file as it was read, and of which could
    /// not be: two readings with one digest declare the same.
    pub(crate) digest: u64,
    /// Problems: the files the budget left out first, then in reading order (`system.json`, its
    /// patterns, flow files, module files, tickets); at most [`MAX_PROBLEMS`].
    pub(crate) problems: Capped<Arc<Problem>>,
    /// The same without the files in `file_errors`, for an answer that lists those by themselves.
    /// Each is shared with `problems` when both have it.
    pub(crate) other_problems: Capped<Arc<Problem>>,
    /// Every file of the six kinds that is there and cannot be used, in reading order, with
    /// `config.json` and `approvers.json` last. No query uses those two, so what is wrong with
    /// them is here only.
    pub(crate) file_errors: Vec<FileError>,
    /// Files anywhere in the source whose path is not UTF-8 or too long, so that none is read.
    pub(crate) skipped_paths: u64,
    /// How many files the budget left out.
    pub(crate) files_left_out: u64,
    /// How many flows were left out because an earlier one has their id.
    pub(crate) flows_left_out: u64,
    /// The meaning text read, the file paths kept and the text of `file_errors`, in bytes: what
    /// the cache counts.
    pub(crate) bytes: usize,
}

/// A ticket record whose id is not its file name.
#[derive(Debug)]
pub(crate) struct Misnamed {
    /// The file.
    pub(crate) path: String,
    /// The first 100 characters of the id in it.
    pub(crate) key: String,
}

/// A flow or module file's place in the order they are read in: flow files first, then module
/// files, each in path order.
pub(crate) type ReadAt = (bool, String);

/// What a file may declare, and so which files it may be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Declares {
    /// Annotations: module files only.
    Annotations,
    /// Flows: flow files and module files.
    Flows,
}

/// Why nothing is known of what a file declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// It could not be read or parsed.
    Unreadable,
    /// The budget was spent before its turn came.
    LeftOut,
}

fn file_problem(path: &str, message: impl Into<String>) -> Problem {
    Problem::File {
        path: path.to_owned(),
        message: message.into(),
    }
}

/// `text`, or its start and an ellipsis when it is longer than [`MAX_ERROR_TEXT`]: an error can
/// repeat a key or a value of nearly 1 MiB, three times over.
pub(super) fn shortened(mut text: String) -> String {
    if text.len() > MAX_ERROR_TEXT {
        text.truncate(text.floor_char_boundary(MAX_ERROR_TEXT));
        text.push('…');
        text.shrink_to_fit();
    }
    text
}

/// A file that cannot be used: what every answer says of it, and the error in parts.
type Broken = Box<(Problem, FileError)>;

/// The file at `path` could not be read, or is not text.
fn unreadable(path: &str, message: String) -> Broken {
    let error = FileError {
        path: path.to_owned(),
        pointer: None,
        field: None,
        line: None,
        column: None,
        message: shortened(message.clone()),
    };
    Box::new((file_problem(path, message), error))
}

/// The file at `path` does not match its schema.
fn not_its_schema(path: &str, e: SchemaError) -> Broken {
    let problem = file_problem(path, e.to_string());
    let error = FileError {
        path: path.to_owned(),
        pointer: (!e.message.starts_with(NOT_UTF8)).then(|| shortened(e.location)),
        field: e.field.map(shortened),
        line: e.position.map(|p| p.line as u64),
        column: e.position.map(|p| p.column as u64),
        message: shortened(e.message),
    };
    Box::new((problem, error))
}

/// Whether the ticket record at `path` is named for `id`: `.arch/tickets/<id>.json`.
fn named_for(path: &str, id: &str) -> bool {
    path.strip_prefix(TICKETS_DIR)
        .and_then(|p| p.strip_prefix('/'))
        .and_then(|p| p.strip_suffix(".json"))
        == Some(id)
}

/// Adds `text` to `seen` so that no two lists of texts add up the same.
fn hash_text(seen: &mut Xxh3, text: &str) {
    seen.update(&(text.len() as u64).to_le_bytes());
    seen.update(text.as_bytes());
}

/// Reads one meaning file of `kind`, or says why it could not be used. Either way, `seen` tells
/// this reading of it from any other.
fn read_file(
    handle: &ReaderHandle,
    entry: &FileEntry,
    kind: FileKind,
    budget: &mut ReadBudget,
    seen: &mut Xxh3,
) -> Result<MeaningFile, Broken> {
    let path = entry.path();
    hash_text(seen, path);
    let (_, content): (BlobId, Vec<u8>) =
        handle.read_at_most(entry, MAX_FILE_BYTES).map_err(|e| {
            seen.update(&[0]);
            unreadable(path, e.to_string())
        })?;
    seen.update(&[1]);
    seen.update(&(content.len() as u64).to_le_bytes());
    seen.update(&content);
    // The path is kept with what the file declares, so it counts too.
    budget.spend(content.len().saturating_add(path.len()));
    let text = String::from_utf8(content)
        .map_err(|e| unreadable(path, format!("{NOT_UTF8}: {}", e.utf8_error())))?;
    parse_file(kind, path.as_ref(), &text).map_err(|e| not_its_schema(path, e))
}

/// Those of `entries` that hold a meaning file of `kind`.
fn of_kind(entries: &[FileEntry], kind: FileKind) -> impl Iterator<Item = &FileEntry> {
    let is_kind = move |e: &&FileEntry| FileKind::detect(e.path()) == Some(kind);
    entries.iter().filter(is_kind)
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

/// `.arch/config.json` at `source`: `None` when there is none, or what is wrong with it.
pub(super) fn config(
    handle: &ReaderHandle,
    source: &Source,
) -> Result<Option<Result<ConfigFile, FileError>>, QueryError> {
    let top = handle.files_in_dir(source, ".arch")?.entries;
    let Some(entry) = of_kind(&top, FileKind::Config).next() else {
        return Ok(None);
    };
    let mut budget = ReadBudget::new(1, MAX_MEANING_BYTES);
    let read = read_file(
        handle,
        entry,
        FileKind::Config,
        &mut budget,
        &mut Xxh3::new(),
    );
    Ok(Some(match read {
        Ok(MeaningFile::Config(config)) => Ok(config),
        Ok(_) => unreachable!("a config file parsed as another kind"),
        Err(broken) => Err(broken.1),
    }))
}

/// The most meaning files read: [`MAX_MEANING_FILES`], or less in tests.
fn max_files() -> usize {
    #[cfg(test)]
    if let Some(files) = super::tests::MEANING_FILES.with(std::cell::Cell::get) {
        return files;
    }
    MAX_MEANING_FILES
}

impl Meaning {
    /// Reads the meaning layer at `source`. Fails only when `source` cannot be listed; a file
    /// that cannot be read or parsed is a problem.
    pub(crate) fn load(handle: &ReaderHandle, source: &Source) -> Result<Meaning, QueryError> {
        let mut m = Meaning::default();
        let mut budget = ReadBudget::new(max_files(), MAX_MEANING_BYTES);

        let mut seen = Xxh3::new();
        let top = handle.files_in_dir(source, ".arch")?.entries;
        for entry in of_kind(&top, FileKind::System) {
            if !budget.admit() {
                continue;
            }
            match read_file(handle, entry, FileKind::System, &mut budget, &mut seen) {
                Ok(MeaningFile::System(system)) => m.system = system,
                Ok(_) => unreachable!("a system file parsed as another kind"),
                Err(broken) => m.not_usable(entry, broken),
            }
        }
        m.rules_from_system();

        let mut flow_files = entries_in(handle, source, ".arch/flows", FileKind::Flow)?;
        flow_files.sort_by(|a, b| a.path().cmp(b.path()));
        for entry in flow_files {
            if !budget.admit() {
                m.leave_out(false, &entry);
                continue;
            }
            match read_file(handle, &entry, FileKind::Flow, &mut budget, &mut seen) {
                Ok(MeaningFile::Flow(file)) => {
                    let path: Arc<str> = entry.path().into();
                    for flow in file.flows {
                        m.add_flow(&path, flow);
                    }
                }
                Ok(_) => unreachable!("a flow file parsed as another kind"),
                Err(broken) => m.not_usable(&entry, broken),
            }
        }

        let modules = PathFilter::new(&["**/.arch.json"], &[]).expect("a fixed pattern is valid");
        let listed = handle.files(source, &modules)?;
        m.skipped_paths = listed.skipped as u64;
        let mut module_files: Vec<FileEntry> = listed
            .entries
            .into_iter()
            .filter(|e| FileKind::detect(e.path()) == Some(FileKind::Module))
            .collect();
        module_files.sort_by(|a, b| a.path().cmp(b.path()));
        for entry in module_files {
            if !budget.admit() {
                m.leave_out(true, &entry);
                continue;
            }
            match read_file(handle, &entry, FileKind::Module, &mut budget, &mut seen) {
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
                Err(broken) => m.not_usable(&entry, broken),
            }
        }
        if let Some((_, path)) = &m.left_out {
            hash_text(&mut seen, path);
        }
        m.digest = seen.digest();

        let listing = list_tickets_within(handle, source, &mut budget)?;
        for problem in listing.problems {
            if let ListProblem::IdMismatch { path, id } = &problem {
                m.misnamed.push(Misnamed {
                    path: path.clone(),
                    key: cut(id),
                });
            }
            match problem {
                ListProblem::Schema(e) => {
                    let path = e.file.to_string_lossy().into_owned();
                    m.broken(not_its_schema(&path, e));
                }
                ListProblem::Read { path, error } => m.broken(unreadable(&path, error.to_string())),
                // A record whose id is too long is reported below instead.
                ListProblem::IdMismatch { id, .. } if id.chars().count() > MAX_KEY_LEN => {}
                ListProblem::IdMismatch { path, id } => m.problem(file_problem(
                    &path,
                    format!("the record's id {id:?} is not its file name"),
                )),
            }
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
            let problem = Arc::new(Problem::TooManyFiles {
                limit_files: MAX_MEANING_FILES as u64,
                limit_bytes: MAX_MEANING_BYTES as u64,
                ignored: budget.skipped,
            });
            for list in [&mut m.problems, &mut m.other_problems] {
                list.push_first(Arc::clone(&problem), MAX_PROBLEMS);
            }
        }
        m.files_left_out = budget.skipped;
        m.read_settings(handle, &top);
        m.bytes = budget.spent
            + m.unusable.iter().map(String::len).sum::<usize>()
            + m.file_errors.iter().map(FileError::bytes).sum::<usize>()
            + m.misnamed
                .iter()
                .map(|r| r.path.len() + r.key.len())
                .sum::<usize>()
            + m.kept_apart();
        Ok(m)
    }

    /// The text of the problems that only `other_problems` keeps, in bytes.
    fn kept_apart(&self) -> usize {
        let shared: HashSet<*const Problem> = self.problems.items.iter().map(Arc::as_ptr).collect();
        let others = self.other_problems.items.iter();
        others
            .filter(|p| !shared.contains(&Arc::as_ptr(p)))
            .map(|p| p.bytes())
            .sum()
    }

    /// Reads `config.json` and `approvers.json` for what is wrong with them. They declare nothing
    /// a query uses, so they are outside the budget (at most 1 MiB each), the digest and what the
    /// other answers report.
    fn read_settings(&mut self, handle: &ReaderHandle, top: &[FileEntry]) {
        for kind in [FileKind::Config, FileKind::Approvers] {
            for entry in of_kind(top, kind) {
                let mut budget = ReadBudget::new(1, MAX_MEANING_BYTES);
                let read = read_file(handle, entry, kind, &mut budget, &mut Xxh3::new());
                if let Err(broken) = read {
                    self.file_errors.push(broken.1);
                }
            }
        }
    }

    /// Notes that `entry` is there and could not be used.
    fn not_usable(&mut self, entry: &FileEntry, broken: Broken) {
        self.unusable.insert(entry.path().to_owned());
        self.broken(broken);
    }

    /// Notes what is wrong with a file that cannot be used.
    fn broken(&mut self, broken: Broken) {
        let (problem, error) = *broken;
        self.problems.push(Arc::new(problem), MAX_PROBLEMS);
        self.file_errors.push(error);
    }

    /// Notes that the budget left `entry` out. Once it leaves one out, it leaves out every later
    /// one, so the first is enough.
    fn leave_out(&mut self, module: bool, entry: &FileEntry) {
        if self.left_out.is_none() {
            self.left_out = Some((module, entry.path().to_owned()));
        }
    }

    /// Why what the file at `path` declares is not known, when it is there and that is so.
    pub(crate) fn unusable(&self, path: &str) -> Option<Unusable> {
        if self.unusable.contains(path) {
            return Some(Unusable::Unreadable);
        }
        // Where the budget stopped says nothing of whether the file is there, so one that is not
        // counts as left out too.
        let (module, first) = self.left_out.as_ref()?;
        let past = match FileKind::detect(path) {
            Some(FileKind::Flow) => !module && path >= first.as_str(),
            Some(FileKind::Module) => !module || path >= first.as_str(),
            _ => false,
        };
        past.then_some(Unusable::LeftOut)
    }

    /// Whether a file that may declare `what` could not be used here, and is not one `other`
    /// could not use either: something `other` has may have moved into it.
    pub(crate) fn may_hide_from(&self, other: &Meaning, what: Declares) -> bool {
        let may_declare = |path: &str| match FileKind::detect(path) {
            Some(FileKind::Module) => true,
            Some(FileKind::Flow) => what == Declares::Flows,
            _ => false,
        };
        let stopped_sooner = match (&self.left_out, &other.left_out) {
            (Some(here), Some(there)) => here < there,
            (here, _) => here.is_some(),
        };
        stopped_sooner
            || self
                .unusable
                .iter()
                .any(|p| may_declare(p) && !other.unusable.contains(p))
    }

    fn problem(&mut self, problem: Problem) {
        self.problem_with(|| problem);
    }

    /// Counts one more problem that is not a broken file, and makes it only where it is kept.
    fn problem_with(&mut self, problem: impl FnOnce() -> Problem) {
        // What the shorter list has no room for, the longer has none for either.
        let room = self.other_problems.items.len() < MAX_PROBLEMS;
        let problem = room.then(|| Arc::new(problem()));
        for list in [&mut self.problems, &mut self.other_problems] {
            list.total += 1;
            if let Some(problem) = &problem
                && list.items.len() < MAX_PROBLEMS
            {
                list.items.push(Arc::clone(problem));
            }
        }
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
                let kept = Arc::clone(&kept.get().0);
                self.flows_left_out += 1;
                self.problem_with(|| Problem::DuplicateFlow {
                    id: flow.id.clone(),
                    kept: kept.to_string(),
                    ignored: path.to_string(),
                });
            }
            Entry::Vacant(slot) => {
                slot.insert((Arc::clone(path), flow));
            }
        }
    }

    fn add_annotation(&mut self, path: &Arc<str>, id: String, annotation: Annotation) {
        match self.annotations.entry(id.clone()) {
            Entry::Occupied(kept) => {
                let kept = Arc::clone(&kept.get().0);
                self.problem_with(|| Problem::DuplicateAnnotation {
                    id: id.clone(),
                    kept: kept.to_string(),
                    ignored: path.to_string(),
                });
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
