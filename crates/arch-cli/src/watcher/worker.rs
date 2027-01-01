//! The watcher's own thread: decides when to look at what changed, and does it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arch_core::git_reader::{Error as ReadError, ReaderHandle, Refs, TrackedFiles, WatchPlan};
use arch_core::index::{Index, IndexError, MayRead, UpdateReport, WorktreeChange};

use super::backend::{Backend, Refused};
use super::pending::{LONGEST_BURST, MAX_PATH_BYTES, MAX_PATHS, Places, QUIET, Shared, What};
use super::{Changed, Event, Failure};

/// After a run, how many times as long as it took the next one waits, up to [`LONGEST_REST`].
const REST: u32 = 4;

/// The longest that the next run waits, however long the last one took. Without a limit, a change
/// made after a run of 10 s would not show for 40 s.
const LONGEST_REST: Duration = Duration::from_secs(5);

/// When to try again what failed for a reason that may pass.
const TRY_AGAIN: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

/// How long git may write before the caller is told. As often, its lock is looked for meanwhile, in
/// case the news of its end was lost.
const LONG_WRITE: Duration = Duration::from_secs(30);

/// How long what cannot be read, for a reason that only a change takes away, is left out of the runs
/// over other changes.
const SET_ASIDE: Duration = Duration::from_secs(30);

/// How many times one run looks for folders made while it began to watch others.
const PLANS: usize = 5;

/// The most folders whose insides are looked at one by one. For more, all folders are.
const MAX_SCOPE: usize = 200;

/// The most changed paths an [`Event::Refreshed`] names.
const MAX_NAMED: usize = 1_000;

/// The most files remembered as told to be unreadable.
const MAX_TOLD: usize = 100_000;

/// The most folders watched one by one. A plan has as many at most, and several plans can add up.
const MAX_WATCHED: usize = if cfg!(test) { 60 } else { 100_000 };

/// The most folders of `.arch` watched where the system allows too few for all others.
const MAX_ARCH: usize = 1_000;

/// Watching that fails again within this time after it was set up again is given up.
const STEADY: Duration = Duration::from_secs(60);

const LIMIT: &str = "the system allows too few watched folders for this repository, so changed files are \
     noticed only once they are staged or committed, or git switches to others. On Linux, raise the \
     limit with: sudo sysctl fs.inotify.max_user_watches=524288";

const TOO_MANY: &str = "the repository has more than 100,000 folders, too many to watch, so changed files \
     are noticed only once they are staged or committed, or git switches to others";

pub(super) type MakeBackend<B> = Box<dyn FnMut() -> Result<B, Refused> + Send>;
pub(super) type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// How the folders are watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// All those that are listed.
    All,
    /// Only the root, git's own files and `.arch`, because the system allows no more.
    Limited,
    /// None: it could not be set up. What there is can still be read once.
    Down,
}

/// Why a run did not get to its end.
enum Halt {
    /// git wrote meanwhile, or the watcher stops.
    GitWrote,
    /// Not all folders can be watched, and why.
    Limited(&'static str),
    /// No folder can be watched any more.
    Broken(String),
    Read(ReadError),
}

impl From<ReadError> for Halt {
    fn from(error: ReadError) -> Self {
        Halt::Read(error)
    }
}

impl From<Refused> for Halt {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Limit => Halt::Limited(LIMIT),
            Refused::Other(why) => Halt::Broken(why),
        }
    }
}

/// What one run is over.
#[derive(Default)]
struct Batch {
    paths: HashMap<String, What>,
    everything: bool,
    names: bool,
    index: bool,
    /// Whether it was held for what is wrong with a folder, and is tried again.
    again: bool,
}

impl Batch {
    fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.everything && !self.names && !self.index
    }

    fn add(&mut self, path: String, what: What) {
        let known = self.paths.entry(path).or_insert(what);
        *known = what.max(*known);
    }

    fn merge(&mut self, other: Batch) {
        self.everything |= other.everything;
        self.names |= other.names;
        self.index |= other.index;
        for (path, what) in other.paths {
            self.add(path, what);
        }
        self.bound();
    }

    /// When the paths are more than may be kept, forgets them for a run over everything.
    fn bound(&mut self) {
        let bytes = || self.paths.keys().map(String::len).sum::<usize>();
        if self.paths.len() > MAX_PATHS || bytes() > MAX_PATH_BYTES {
            self.paths = HashMap::new();
            self.everything = true;
        }
    }

    /// Adds what `change` is over.
    fn merge_change(&mut self, change: WorktreeChange) {
        let paths = match change {
            WorktreeChange::Paths(paths) => paths,
            WorktreeChange::PathsAndNames(paths) => {
                self.names = true;
                paths
            }
            _ => {
                self.everything = true;
                Vec::new()
            }
        };
        for path in paths {
            self.add(path, What::Owed);
        }
        self.bound();
    }
}

/// What failed, until it is tried again.
#[derive(Default)]
struct Held {
    batch: Batch,
    /// Whether some of it is held for another reason than what is wrong with a folder.
    mixed: bool,
    /// When to try it by itself.
    at: Option<Instant>,
    /// From when on to try it with the next change, whatever that is.
    with_any: Option<Instant>,
    /// How many times in a row it was tried.
    tries: usize,
}

impl Held {
    /// Adds what may well be done next time, by itself.
    fn add(&mut self, batch: Batch) {
        self.batch.merge(batch);
        self.mixed = true;
    }
}

/// Files that could not be read, until they are tried again.
#[derive(Default)]
struct Unreadable {
    /// Each with how many times it was tried again.
    waiting: BTreeMap<String, usize>,
    /// When to try them all again.
    at: Option<Instant>,
    /// Those given up. They are not told again until they change.
    told: HashSet<String>,
}

impl Unreadable {
    /// Takes note of what a run could not read. `given` are the paths it was over and got to. Returns
    /// the files given up now.
    fn note(&mut self, given: &HashSet<String>, found: &[String], now: Instant) -> Vec<String> {
        let found: HashSet<_> = found.iter().collect();
        self.told.retain(|path| !given.contains(path));
        let mut given_up = Vec::new();
        let mut changed = false;
        self.waiting.retain(|path, tries| {
            if !given.contains(path) {
                return true;
            }
            changed = true;
            *tries += 1;
            let again = found.contains(path);
            if again && *tries >= TRY_AGAIN.len() {
                given_up.push(path.clone());
            }
            again && *tries < TRY_AGAIN.len()
        });
        if self.told.len() + given_up.len() > MAX_TOLD {
            self.told.clear();
        }
        self.told.extend(given_up.iter().take(MAX_TOLD).cloned());
        for path in found {
            if !self.told.contains(path) && !self.waiting.contains_key(path) {
                changed = true;
                self.waiting.insert(path.clone(), 0);
            }
        }
        // Those that came last decide, so none waits longer than its own next time. Each is tried a
        // set number of times, so this has an end.
        let wait = self.waiting.values().min().map(|&tries| TRY_AGAIN[tries]);
        if changed {
            self.at = wait.map(|wait| now + wait);
        }
        given_up
    }
}

pub(super) struct Worker<B> {
    shared: Arc<Shared>,
    handle: ReaderHandle,
    index: Index,
    on_event: Box<dyn FnMut(Event) + Send>,
    make: MakeBackend<B>,
    clock: Clock,
    /// git's lock on its index, which it holds while it writes the working tree.
    lock: PathBuf,

    backend: Option<B>,
    mode: Mode,
    /// The root and the git directory when watching them began, and when that was.
    set_up: Option<([Option<FolderId>; 2], Instant)>,
    /// When to set it up again after it failed, and whether that is being done.
    set_up_at: Option<Instant>,
    repairing: bool,
    /// The folders watched one by one.
    watched: BTreeSet<String>,
    /// Whether there may be more listed folders than are known.
    more_folders: bool,

    tracked: Option<TrackedFiles>,
    refs: Option<Refs>,
    /// What the last run left over, for the next.
    left_over: Option<WorktreeChange>,
    unreadable: Unreadable,
    held: Held,
    /// How many times in a row git wrote while a run looked for folders.
    times_met: usize,

    /// Not before these: a run over some changes, and one over everything.
    next: Instant,
    next_whole: Instant,
    /// Nor before this: reading the refs.
    next_refs: Instant,
    /// Since when changes wait for git, and whether the caller knows.
    waiting: Option<(Instant, bool)>,
    told_limited: bool,
    /// The last failures told: each is told once until something works again.
    last_failure: Option<String>,
    last_refs_failure: Option<String>,
}

impl<B: Backend> Worker<B> {
    pub(super) fn new(
        shared: Arc<Shared>,
        handle: ReaderHandle,
        index: Index,
        on_event: Box<dyn FnMut(Event) + Send>,
        make: MakeBackend<B>,
        clock: Clock,
    ) -> Self {
        let now = clock();
        Worker {
            lock: shared.places().lock(),
            shared,
            handle,
            index,
            on_event,
            make,
            clock,
            backend: None,
            mode: Mode::All,
            set_up: None,
            set_up_at: Some(now),
            repairing: false,
            watched: BTreeSet::new(),
            more_folders: true,
            tracked: None,
            refs: None,
            left_over: None,
            unreadable: Unreadable::default(),
            held: Held::default(),
            times_met: 0,
            next: now,
            next_whole: now,
            next_refs: now,
            waiting: None,
            told_limited: false,
            last_failure: None,
            last_refs_failure: None,
        }
    }

    #[cfg(test)]
    pub(super) fn on_event(&mut self, on_event: Box<dyn FnMut(Event) + Send>) {
        self.on_event = on_event;
    }

    /// Does what is due, until the watcher is dropped.
    pub(super) fn run(mut self) {
        while !self.shared.stopped() {
            let until = self.step();
            self.shared.sleep(until);
        }
    }

    /// Does what is due now. Returns when there is more to do; `None` when only a change can be a
    /// reason.
    pub(super) fn step(&mut self) -> Option<Instant> {
        let now = (self.clock)();
        self.take_asked(now);
        self.take_broken(now);
        if let Some(at) = self.set_up_at {
            if at > now {
                return Some(at);
            }
            self.set_up_at = None;
            if let Err(why) = self.set_up(now) {
                self.down(why);
            }
        }
        self.read_refs(now);
        let due = self.due()?;
        if due > now {
            return Some(due);
        }
        if let Some(until) = self.wait_for_git(now) {
            return Some(until);
        }
        if self.waiting.take().is_some() {
            // git has just finished. What it did last may still be on its way.
            let mut state = self.shared.state();
            state.git_writes = false;
            state.burst = Some((now, now));
            return Some(now + QUIET);
        }
        let places = self.shared.places();
        if self
            .set_up
            .is_some_and(|(before, _)| before != folder_ids(places))
        {
            // Gone, or another one, which not every system reports. Every file would look deleted.
            self.shared.state().pending.moved = true;
            return Some(now);
        }
        self.run_batch(now);
        self.due()
    }

    /// When the changes that are pending are complete, and it is time for another run.
    fn quiet(&self) -> Instant {
        let burst = self.shared.state().burst;
        burst.map_or(self.next, |burst| end_of(burst).max(self.next))
    }

    /// When there is something to do; `None` when there is nothing.
    fn due(&self) -> Option<Instant> {
        let quiet = self.quiet();
        let state = self.shared.state();
        let pending = &state.pending;
        let changes = pending.has_changes().then_some(quiet);
        let refs = pending.refs.then_some(self.refs_quiet(state.burst));
        let mut whole = self.next_whole;
        if state.burst.is_some() {
            whole = whole.max(quiet);
        }
        let whole = pending.everything.then_some(whole);
        let left = self.left_over.is_some().then_some(self.next);
        let again = [self.unreadable.at, self.held.at]
            .into_iter()
            .flatten()
            .min();
        let again = again.map(|at| at.max(self.next));
        let all = [changes, refs, whole, left, again];
        all.into_iter().flatten().min()
    }

    /// When the refs may be read, in a burst that began and last grew at these times.
    fn refs_quiet(&self, burst: Option<(Instant, Instant)>) -> Instant {
        burst.map_or(self.next_refs, |burst| end_of(burst).max(self.next_refs))
    }

    /// Makes a call of [`refresh`](super::Watcher::refresh) into work that is due now.
    fn take_asked(&mut self, now: Instant) {
        let mut state = self.shared.state();
        if !std::mem::take(&mut state.pending.asked) {
            return;
        }
        state.pending.lost();
        state.burst = None;
        drop(state);
        (self.next, self.next_whole, self.next_refs) = (now, now, now);
        self.unreadable.told.clear();
        self.last_failure = None;
        self.last_refs_failure = None;
        if self.mode == Mode::Down {
            self.repairing = false;
            self.set_up_at = Some(now);
        }
    }

    // Setting up.

    /// When the watching itself has failed, prepares to set it up again, once.
    fn take_broken(&mut self, now: Instant) {
        let mut state = self.shared.state();
        let moved = std::mem::take(&mut state.pending.moved);
        let broken = state.pending.broken.take();
        drop(state);
        let Some((before, since)) = self.set_up else {
            return;
        };
        let why = match broken {
            Some(why) => why,
            // Events can be late, and about a time before the watching began.
            None if moved && folder_ids(self.shared.places()) != before => GONE.to_owned(),
            None => return,
        };
        if self.repairing && now.saturating_duration_since(since) < STEADY {
            return self.down(why);
        }
        self.backend = None;
        self.set_up = None;
        self.repairing = true;
        // It may be about to be put back, as when a repository is cloned anew.
        self.set_up_at = Some(now + TRY_AGAIN[0]);
    }

    /// Gives up watching until the caller asks for a refresh. What there is now is read all the same.
    fn down(&mut self, why: String) {
        self.mode = Mode::Down;
        self.backend = None;
        self.set_up = None;
        self.waiting = None;
        self.forget_folders();
        let mut state = self.shared.state();
        state.pending.clear();
        state.burst = None;
        state.git_writes = false;
        if !folder_ids(self.shared.places()).contains(&None) {
            state.pending.lost();
        }
        drop(state);
        self.next_whole = (self.clock)();
        self.fail(Failure::Watching(why));
    }

    fn forget_folders(&mut self) {
        self.watched.clear();
        self.more_folders = true;
        let mut state = self.shared.state();
        state.ignored.clear();
        state.nested.clear();
        state.folders.clear();
    }

    /// Begins to watch the root and git's own files. The folders below come with the first run, which
    /// is over everything.
    fn set_up(&mut self, now: Instant) -> Result<(), String> {
        let ids = folder_ids(self.shared.places());
        if ids.contains(&None) {
            return Err(GONE.to_owned());
        }
        self.mode = Mode::All;
        self.backend = None;
        self.forget_folders();
        match self.watch_git() {
            Ok(()) => {}
            Err(Refused::Limit) => self.fall_back(LIMIT)?,
            Err(Refused::Other(why)) => return Err(why),
        }
        self.set_up = Some((ids, now));
        self.shared.state().pending.lost();
        self.next_whole = now;
        Ok(())
    }

    /// Watches the root and the places where git keeps its index, refs and ignore rules, with a new
    /// watcher if there is none. Again, it adds those that were not there before.
    fn watch_git(&mut self) -> Result<(), Refused> {
        let backend = match &mut self.backend {
            Some(backend) => backend,
            none => none.insert((self.make)()?),
        };
        let Places {
            root,
            git_dir,
            common_dir,
        } = self.shared.places();
        let needed = vec![root.clone(), git_dir.clone(), common_dir.clone()];
        let trees = backend.watches_trees();
        if let Some(folder) = backend.watch(needed, trees)?.first() {
            let folder = folder.display();
            return Err(Refused::Other(format!("{folder} cannot be watched")));
        }
        if trees {
            return Ok(());
        }
        backend.watch(vec![common_dir.join("info")], false)?;
        let refs = common_dir.join("refs");
        if std::fs::symlink_metadata(&refs).is_ok_and(|meta| meta.is_dir()) {
            backend.watch(vec![refs], true)?;
        }
        Ok(())
    }

    /// Watches only what a limit leaves room for, and says so once.
    fn fall_back(&mut self, why: &str) -> Result<(), String> {
        // First, so that other programs get their share back.
        self.backend = None;
        self.mode = Mode::Limited;
        self.forget_folders();
        match self.watch_git() {
            Ok(()) => {}
            Err(Refused::Limit) => return Err(format!("not even git's own files: {why}")),
            Err(Refused::Other(why)) => return Err(why),
        }
        if !std::mem::replace(&mut self.told_limited, true) {
            let reason = why.to_owned();
            self.send(Event::Limited { reason });
        }
        Ok(())
    }

    // Waiting for git.

    fn git_writes(&self) -> bool {
        is_there(&self.lock)
    }

    /// While git writes, when to look again; `None` when it does not.
    fn wait_for_git(&mut self, now: Instant) -> Option<Instant> {
        if !self.git_writes() {
            return None;
        }
        // From here on the end of the lock wakes this thread. It may have ended before that.
        self.shared.state().git_writes = true;
        let (since, told) = *self.waiting.get_or_insert((now, false));
        if !self.git_writes() {
            return None;
        }
        let long = now >= since + LONG_WRITE;
        if long && !told {
            self.waiting = Some((since, true));
            let lock = self.lock.clone();
            self.send(Event::WaitingForGit { lock });
        }
        Some(if long { now } else { since } + LONG_WRITE)
    }

    // Doing it.

    /// Reads the refs if they may have changed, whatever else is going on.
    fn read_refs(&mut self, now: Instant) {
        let mut state = self.shared.state();
        if self.refs_quiet(state.burst) > now {
            return;
        }
        if !std::mem::take(&mut state.pending.refs) {
            return;
        }
        if !state.pending.has_changes() {
            state.burst = None;
        }
        drop(state);
        let read = self.handle.refs();
        let after = (self.clock)();
        self.next_refs = after + rest_after(after - now);
        match read {
            Ok(refs) => {
                self.last_refs_failure = None;
                if self.refs.as_ref() != Some(&refs) {
                    self.refs = Some(refs.clone());
                    self.send(Event::RefsChanged(refs));
                }
            }
            Err(error) => {
                let failure = Failure::Reading(error);
                let text = failure.to_string();
                if self.last_refs_failure.as_ref() != Some(&text) {
                    self.last_refs_failure = Some(text);
                    self.send(Event::Failed(failure));
                }
            }
        }
    }

    /// Takes what is due from what is pending, held or could not be read.
    fn take_batch(&mut self, now: Instant) -> Batch {
        let mut state = self.shared.state();
        let whole = state.pending.everything && self.next_whole <= now;
        let mut batch = Batch::default();
        if !whole && self.left_over.is_some() {
            // First, and alone: it gets shorter with every run, so what came since waits for a time
            // that has an end.
            return batch;
        }
        let is_due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if !whole && is_due(self.held.at) {
            // Alone too: if it fails again, that is no reason for the others to.
            self.held.at = None;
            batch = std::mem::take(&mut self.held.batch);
            batch.again = !std::mem::take(&mut self.held.mixed);
            return batch;
        }
        batch.paths = state.pending.take_paths();
        batch.names = std::mem::take(&mut state.pending.names);
        batch.index = std::mem::take(&mut state.pending.index);
        // Refs that wait on do so for their own time.
        state.burst = None;
        if whole {
            // That covers all the rest.
            state.pending.everything = false;
            batch.paths.clear();
            batch.everything = true;
            drop(state);
            self.left_over = None;
            self.held.batch = Batch::default();
            self.held.at = None;
            self.unreadable.waiting.clear();
            self.unreadable.at = None;
            return batch;
        }
        drop(state);
        if self.unreadable.at.is_some_and(|at| at <= now) {
            self.unreadable.at = None;
            for path in self.unreadable.waiting.keys() {
                batch.add(path.clone(), What::File);
            }
        }
        let held = &mut self.held;
        let may_help = batch.names
            || batch.index
            || batch
                .paths
                .values()
                .any(|what| matches!(what, What::Rules | What::Folder))
            || (is_due(held.with_any) && !batch.is_empty());
        if held.at.is_none() && may_help && !held.batch.is_empty() {
            // Right after this run.
            held.at = Some(now);
        }
        batch
    }

    fn run_batch(&mut self, now: Instant) {
        self.shared.take_lock_seen();
        let mut waited = Duration::ZERO;
        let mut batch = self.take_batch(now);
        let mut whole = batch.everything;
        match self.look(&mut batch, &mut waited) {
            Ok(read_all) => whole = read_all,
            Err(Halt::GitWrote) => self.met_git(batch),
            Err(halt) => {
                whole = false;
                self.halted(halt, batch);
            }
        }
        let after = (self.clock)();
        let rest = rest_after((after - now).saturating_sub(waited));
        if whole {
            self.next_whole = after + rest;
        } else {
            self.next = after + rest;
        }
    }

    /// Finds out what `batch` is about and brings the list up to date. Returns whether every file was
    /// read.
    fn look(&mut self, batch: &mut Batch, waited: &mut Duration) -> Result<bool, Halt> {
        if !batch.everything
            && let Some(change) = self.left_over.take()
        {
            return Ok(self.update(change, batch, waited));
        }
        self.look_at_index(batch)?;
        let sorted = self.sort_out(batch)?;
        let mut paths = sorted.paths;
        if self.mode == Mode::Limited {
            // Of the others, only these are watched, and they may be new.
            let mut read = Vec::new();
            let planned = self.plan(Some(&[".arch".to_owned()]), batch.everything, &mut read);
            for folder in &read {
                batch.add(folder.clone(), What::Folder);
            }
            planned?;
            paths.extend(read);
        }
        let some = !batch.everything && !batch.names && sorted.scope.len() <= MAX_SCOPE;
        let scope = some.then_some(&sorted.scope[..]);
        if self.mode == Mode::All && scope.is_none_or(|scope| !scope.is_empty()) {
            let mut read = Vec::new();
            let planned = self.plan(scope, batch.everything, &mut read);
            // What happened in them so far was not seen, also when this run does not get further.
            for folder in &read {
                batch.add(folder.clone(), What::Folder);
            }
            planned?;
            paths.extend(read);
            // A folder that is ignored, and was not listed before, is no change.
            let state = self.shared.state();
            paths.retain(|path| {
                !sorted.unknown.contains(path)
                    || state.folders.contains(path)
                    || !(sorted.was_ignored.contains(path)
                        || state.ignored.contains(path)
                        || state.is_ignored(path))
            });
        }
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort_unstable();
        let change = if batch.everything {
            WorktreeChange::Everything
        } else if batch.names || batch.paths.values().any(|what| *what == What::Rules) {
            WorktreeChange::PathsAndNames(paths)
        } else if paths.is_empty() {
            return Ok(false);
        } else {
            WorktreeChange::Paths(paths)
        };
        Ok(self.update(change, batch, waited))
    }

    /// Finds out whether git tracks other files than before.
    fn look_at_index(&mut self, batch: &mut Batch) -> Result<(), Halt> {
        if !batch.index && !batch.everything {
            return Ok(());
        }
        let now = self.handle.tracked_files()?;
        let before = self.tracked.replace(now);
        // The answer is in the batch from here on, also if this run has to be made again.
        batch.index = false;
        if let Some(before) = before {
            batch.names |= before.paths != now.paths;
            if self.mode == Mode::Limited && before.contents != now.contents && !batch.everything {
                // The only sign of changed files that there is then.
                self.shared.state().pending.everything = true;
            }
        }
        Ok(())
    }

    /// Which paths of `batch` matter, and which are folders.
    fn sort_out(&mut self, batch: &Batch) -> Result<Sorted, Halt> {
        let (given, what): (Vec<_>, Vec<_>) =
            batch.paths.iter().map(|(p, w)| (p.clone(), *w)).unzip();
        let listed = self.handle.as_listed(&given)?;
        let root = &self.shared.places().root;
        let is_folder =
            |path: &str| std::fs::symlink_metadata(root.join(path)).is_ok_and(|m| m.is_dir());
        let one_by_one = self.backend.as_ref().is_some_and(|b| !b.watches_trees());
        let mut sorted = Sorted::default();
        let mut gits = Vec::new();
        for ((given, listed), what) in given.iter().zip(listed).zip(what) {
            let (known, ignored) = {
                let state = self.shared.state();
                (
                    state.folders.contains(&listed),
                    state.ignored.contains(&listed),
                )
            };
            let folder = match what {
                What::Folder | What::Owed => true,
                What::Unsure => known || self.more_folders || is_folder(given),
                // The name of a file, but folders can have such names too. Where folders are watched
                // one by one, that matters.
                What::File => known || (one_by_one && is_folder(given)),
                What::Rules => {
                    let within = listed.rfind('/').map_or("", |at| &listed[..at]);
                    sorted.scope.push(within.to_owned());
                    false
                }
            };
            if !folder {
                if what != What::Unsure {
                    sorted.paths.insert(listed);
                }
                continue;
            }
            forget_under(&mut self.watched, &listed);
            if one_by_one && is_folder(&format!("{given}/.git")) {
                gits.push(root.join(given).join(".git"));
            }
            sorted.scope.push(listed.clone());
            if !known && matches!(what, What::Folder | What::Unsure) {
                if ignored {
                    sorted.was_ignored.insert(listed.clone());
                }
                sorted.unknown.insert(listed.clone());
            }
            sorted.paths.insert(listed);
        }
        if let Some(backend) = &mut self.backend
            && self.mode == Mode::All
        {
            // `git init` makes a folder a repository of its own only once it has filled its `.git`.
            backend.watch(gits, false)?;
        }
        Ok(sorted)
    }

    /// Finds the folders at and under `scope`, or all, and watches those that are not watched yet,
    /// until there are none. Adds to `read` the folders in which something may have changed without
    /// being seen.
    fn plan(
        &mut self,
        scope: Option<&[String]>,
        all_again: bool,
        read: &mut Vec<String>,
    ) -> Result<(), Halt> {
        if scope.is_none() {
            // git may have made its `info` folder since.
            self.watch_git()?;
        }
        let shared = self.shared.clone();
        let at = |folder: &String| shared.places().root.join(folder);
        let git_wrote =
            || shared.take_lock_seen() || shared.stopped() || is_there(&shared.places().lock());
        for round in 0..PLANS {
            if git_wrote() {
                return Err(Halt::GitWrote);
            }
            let plan = match scope {
                None => self.handle.watch_plan(),
                Some(scope) => self.handle.watch_plan_under(scope),
            };
            // Before an error counts: it can be about a file that git had not finished.
            if git_wrote() {
                return Err(Halt::GitWrote);
            }
            let plan = plan?;
            self.remember(scope, &plan, read);
            if plan.complete {
                self.let_go(scope);
            }
            if all_again && round == 0 {
                self.watched.clear();
            }
            let Some(backend) = &mut self.backend else {
                return Err(Halt::Broken(GONE.to_owned()));
            };
            if backend.watches_trees() {
                return Ok(());
            }
            let limited = self.mode == Mode::Limited;
            let mut new = plan.folders;
            new.retain(|folder| !self.watched.contains(folder));
            if limited {
                new.truncate(MAX_ARCH.saturating_sub(self.watched.len()));
            } else if !plan.complete || self.watched.len() + new.len() > MAX_WATCHED {
                return Err(Halt::Limited(TOO_MANY));
            }
            if !new.is_empty() {
                let unreachable = match backend.watch(new.iter().map(at).collect(), false) {
                    // git's own files are watched already, and matter more.
                    Err(Refused::Limit) if limited => return Ok(()),
                    done => done?,
                };
                let unreachable: HashSet<_> = unreachable.into_iter().collect();
                new.retain(|folder| !unreachable.contains(&at(folder)));
            }
            if new.is_empty() {
                return Ok(());
            }
            self.watched.extend(new.iter().cloned());
            read.extend(new);
        }
        // Folders keep coming. The next run goes on from here.
        let mut state = self.shared.state();
        match scope {
            None => state.pending.names = true,
            Some(scope) => {
                for path in scope {
                    state.pending.add(path.clone(), What::Folder);
                }
            }
        }
        Ok(())
    }

    /// Keeps which folders are listed and which are not, from a plan for `scope`. Adds to `read` those
    /// that are now and were not: until now, changes in them were dropped.
    fn remember(&mut self, scope: Option<&[String]>, plan: &WatchPlan, read: &mut Vec<String>) {
        let mut state = self.shared.state();
        let mut before: HashSet<String> = HashSet::new();
        match scope {
            None => {
                self.more_folders = !plan.complete;
                state.folders.clear();
                before.extend(state.ignored.drain());
                before.extend(state.nested.drain());
            }
            Some(scope) => {
                self.more_folders |= !plan.complete;
                for folder in scope {
                    forget_under(&mut state.folders, folder);
                    let under = |path: &String| is_under(path, folder);
                    before.extend(state.ignored.extract_if(under));
                    before.extend(state.nested.extract_if(under));
                }
            }
        }
        state.folders.extend(plan.folders.iter().cloned());
        state.ignored.extend(plan.ignored.iter().cloned());
        state.nested.extend(plan.repositories.iter().cloned());
        let lengths = state.ignored.iter().chain(&state.nested).map(String::len);
        state.longest = lengths.max().unwrap_or(0);
        before.retain(|f| !state.ignored.contains(f) && !state.nested.contains(f));
        read.extend(before);
    }

    /// Stops watching the folders at and under `scope` that are not listed any more, as when a new rule
    /// ignores them. They are watched anew when they come back.
    fn let_go(&mut self, scope: Option<&[String]>) {
        let state = self.shared.state();
        let under = match scope {
            None => self.watched.iter().cloned().collect(),
            Some(scope) => scope
                .iter()
                .flat_map(|folder| under(&self.watched, folder))
                .collect::<Vec<_>>(),
        };
        let gone = under.into_iter().filter(|f| !state.folders.contains(f));
        let gone: Vec<_> = gone.collect();
        drop(state);
        for folder in &gone {
            self.watched.remove(folder);
        }
        if let Some(backend) = &mut self.backend
            && !gone.is_empty()
        {
            let root = &self.shared.places().root;
            backend.unwatch(gone.iter().map(|folder| root.join(folder)).collect());
        }
    }

    /// Updates the index over `change`, which came of `batch`, and tells the caller. Returns whether
    /// every file was read.
    fn update(&mut self, change: WorktreeChange, batch: &mut Batch, waited: &mut Duration) -> bool {
        let (shared, clock, lock) = (&self.shared, &self.clock, &self.lock);
        // Waiting, first for another process that indexes and then for git, is not work.
        let mut waits_since = Some(clock());
        let mut may_read = || {
            if shared.stopped() {
                return MayRead::Stop;
            }
            let now = clock();
            if shared.take_lock_seen() || is_there(lock) {
                waits_since.get_or_insert(now);
                return MayRead::Wait;
            }
            if let Some(since) = waits_since.take() {
                *waited += now - since;
            }
            MayRead::Yes
        };
        let done = self.index.update_worktree(
            &self.handle,
            &change,
            &shared.filter,
            &shared.registry,
            &mut may_read,
        );
        if let Some(since) = waits_since {
            *waited += (self.clock)() - since;
        }
        if self.shared.stopped() {
            return false;
        }
        match done {
            Ok(report) if !report.stopped => {
                let whole = report.whole_tree;
                self.updated(change, report);
                return whole;
            }
            Ok(_) => {
                batch.merge_change(change);
                self.held.add(std::mem::take(batch));
                self.try_later(None);
            }
            Err(error) => {
                batch.merge_change(change);
                let batch = std::mem::take(batch);
                match error {
                    IndexError::Reader(error) => self.halted(Halt::Read(error), batch),
                    error => {
                        self.held.add(batch);
                        self.try_later(Some(Failure::Index(error)));
                    }
                }
            }
        }
        false
    }

    fn updated(&mut self, change: WorktreeChange, report: UpdateReport) {
        self.times_met = 0;
        self.left_over = report.left_over;
        let (mut paths, names) = match change {
            WorktreeChange::Paths(paths) => (paths, false),
            WorktreeChange::PathsAndNames(paths) => (paths, true),
            _ => (Vec::new(), true),
        };
        // Not those that are left over: they were not tried.
        let mut given: HashSet<_> = paths.iter().cloned().collect();
        if let Some(WorktreeChange::Paths(left) | WorktreeChange::PathsAndNames(left)) =
            &self.left_over
        {
            for path in left {
                given.remove(path);
            }
        }
        let now = (self.clock)();
        // Otherwise what is held has failed, and may go on to.
        let none_held = self.held.batch.is_empty();
        if none_held {
            self.held.tries = 0;
        }
        // These runs go into every folder, so what was wrong with one is over.
        if none_held || names || report.whole_tree {
            self.last_failure = None;
        }
        let given_up = self.unreadable.note(&given, &report.unreadable, now);
        let changed = if names || report.whole_tree || paths.len() > MAX_NAMED {
            Changed::Everything
        } else {
            paths.sort_unstable();
            Changed::Paths(paths)
        };
        let report = report.index;
        self.send(Event::Refreshed { changed, report });
        if !given_up.is_empty() {
            self.send(Event::Failed(Failure::Unreadable(given_up)));
        }
    }

    // When a run fails.

    /// git began to write, or did for a moment, before the files of `batch` were looked up.
    fn met_git(&mut self, batch: Batch) {
        self.times_met += 1;
        if self.times_met > TRY_AGAIN.len() {
            // It does so again and again.
            self.held.add(batch);
            self.held.tries = self.held.tries.max(TRY_AGAIN.len());
            return self.try_later(None);
        }
        let mut state = self.shared.state();
        state.pending.everything |= batch.everything;
        state.pending.names |= batch.names;
        state.pending.index |= batch.index;
        for (path, what) in batch.paths {
            state.pending.add(path, what);
        }
    }

    fn halted(&mut self, halt: Halt, mut batch: Batch) {
        match halt {
            Halt::GitWrote => self.met_git(batch),
            Halt::Limited(why) => match self.fall_back(why) {
                Ok(()) => {
                    // What changed between the two is not known.
                    self.shared.state().pending.lost();
                    self.next_whole = (self.clock)();
                }
                Err(why) => self.down(why),
            },
            Halt::Broken(why) => self.down(why),
            Halt::Read(error) => {
                // What has nothing to do with the folder at fault is tried once more without it. Each
                // time something is left behind, so this has an end.
                let root = &self.shared.places().root;
                let fault = folder_at_fault(&error, root);
                let fault = fault
                    .as_ref()
                    .and_then(|f| f.strip_prefix(root).ok()?.to_str());
                if let Some(fault) = fault.filter(|_| !batch.again && !batch.everything) {
                    let beside = |path: &String| {
                        !is_under(path, fault)
                            && !is_under(fault, path)
                            && !path.rsplit('/').next().is_some_and(is_rules)
                    };
                    if batch.names || !batch.paths.keys().all(beside) {
                        let mut state = self.shared.state();
                        for (path, what) in batch.paths.extract_if(|path, _| beside(path)) {
                            state.pending.add(path, what);
                        }
                    }
                }
                self.held.batch.merge(batch);
                self.unread(error);
            }
        }
    }

    /// The repository could not be read, for what is held.
    fn unread(&mut self, error: ReadError) {
        if !matches!(error, ReadError::TooLarge { .. } | ReadError::Io { .. }) {
            return self.try_later(Some(Failure::Reading(error)));
        }
        // It will not pass by itself. Before the first run is over, the folder in which it can be put
        // right may not be watched.
        let root = &self.shared.places().root;
        if let (Some(folder), Some(backend)) = (folder_at_fault(&error, root), &mut self.backend)
            && !backend.watches_trees()
        {
            let _ = backend.watch(vec![folder], false);
        }
        self.held.with_any = Some((self.clock)() + SET_ASIDE);
        self.fail(Failure::Reading(error));
    }

    /// Tries what is held again after a while. After the last time it waits for the next change, and
    /// the caller is told of `failure`.
    fn try_later(&mut self, failure: Option<Failure>) {
        let now = (self.clock)();
        let held = &mut self.held;
        match (TRY_AGAIN.get(held.tries), failure) {
            (Some(&wait), _) => {
                held.tries += 1;
                held.at = Some(now + wait);
            }
            // git goes on and on, which is no error.
            (None, None) => {
                held.at = Some(now + LONG_WRITE);
                if held.tries == TRY_AGAIN.len() {
                    // Told once.
                    held.tries += 1;
                    let lock = self.lock.clone();
                    self.send(Event::WaitingForGit { lock });
                }
            }
            (None, Some(failure)) => {
                held.tries = 0;
                held.with_any = Some(now);
                self.fail(failure);
            }
        }
    }

    // Telling.

    fn fail(&mut self, failure: Failure) {
        let text = failure.to_string();
        if self.last_failure.as_ref() != Some(&text) {
            self.last_failure = Some(text);
            self.send(Event::Failed(failure));
        }
    }

    fn send(&mut self, event: Event) {
        if !self.shared.stopped() {
            (self.on_event)(event);
        }
    }
}

const GONE: &str = "the working tree or its git directory was moved or removed";

/// The paths of a batch, as a listing spells them.
#[derive(Default)]
struct Sorted {
    /// Those to look up.
    paths: HashSet<String>,
    /// The folders under which there may be other folders than before, or other ignore rules.
    scope: Vec<String>,
    /// Folders that were not known to be listed.
    unknown: HashSet<String>,
    /// Those of them that were known to be ignored.
    was_ignored: HashSet<String>,
}

/// Tells one folder from another that comes in its place.
#[cfg(unix)]
type FolderId = (u64, u64);
#[cfg(not(unix))]
type FolderId = PathBuf;

/// The root and the git directory as they are now; `None` for one that is not there.
fn folder_ids(places: &Places) -> [Option<FolderId>; 2] {
    let id = |folder: &PathBuf| {
        let meta = std::fs::metadata(folder).ok().filter(|m| m.is_dir())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Some((meta.dev(), meta.ino()))
        }
        // Unproven, like everything on other platforms.
        #[cfg(not(unix))]
        {
            let _ = meta;
            folder.canonicalize().ok()
        }
    };
    [id(&places.root), id(&places.git_dir)]
}

/// The folder that holds the file `error` is about, if it is in the working tree.
fn folder_at_fault(error: &ReadError, root: &Path) -> Option<PathBuf> {
    let path = match error {
        ReadError::TooLarge { path, .. } if !path.is_empty() => root.join(path),
        ReadError::Io { path, .. } => path.clone(),
        _ => return None,
    };
    let folder = path.parent()?;
    folder.starts_with(root).then(|| folder.to_path_buf())
}

/// How long the next run of the same kind waits after one that worked for `run`.
fn rest_after(run: Duration) -> Duration {
    (run * REST).min(LONGEST_REST)
}

/// When a burst that began and last grew at these times is over.
fn end_of((began, last): (Instant, Instant)) -> Instant {
    (last + QUIET).min(began + LONGEST_BURST)
}

/// Whether `path` is `folder` or under it; everything is under `""`.
fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| folder.is_empty() || rest.is_empty() || rest.starts_with('/'))
}

/// Removes `folder` and what is under it.
fn forget_under(folders: &mut BTreeSet<String>, folder: &str) {
    if folder.is_empty() {
        return folders.clear();
    }
    for path in under(folders, folder) {
        folders.remove(&path);
    }
}

/// Those of `folders` that are `folder` or under it.
fn under(folders: &BTreeSet<String>, folder: &str) -> Vec<String> {
    if folder.is_empty() {
        return folders.iter().cloned().collect();
    }
    // `0` comes right after `/`.
    let (from, to) = (format!("{folder}/"), format!("{folder}0"));
    let under = (Bound::Included(from), Bound::Excluded(to));
    let itself = folders.get(folder);
    itself
        .into_iter()
        .chain(folders.range(under))
        .cloned()
        .collect()
}

/// Whether `name` is that of a file with ignore rules.
fn is_rules(name: &str) -> bool {
    name.eq_ignore_ascii_case(".gitignore")
}

fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgets_a_folder_and_what_is_under_it() {
        let all = ["", "a", "a-b", "a/b", "a/b/c", "a0", "ab"];
        let mut folders: BTreeSet<_> = all.map(String::from).into();
        forget_under(&mut folders, "a");
        assert!(folders.iter().eq(["", "a-b", "a0", "ab"]));
        forget_under(&mut folders, "");
        assert!(folders.is_empty());
    }

    #[test]
    fn what_is_held_has_a_bound() {
        let mut held = Batch::default();
        for round in 0..3 {
            let paths = (0..40_000).map(|n| format!("f{round}-{n}")).collect();
            held.merge_change(WorktreeChange::Paths(paths));
            assert_eq!(held.everything, round == 2);
        }
        assert!(held.paths.is_empty());
    }

    #[test]
    fn unreadable_files_are_tried_three_times_and_told_once() {
        let now = Instant::now();
        let set = |paths: &[&str]| {
            paths
                .iter()
                .map(|p| (*p).to_owned())
                .collect::<HashSet<_>>()
        };
        let list = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        let mut files = Unreadable::default();
        // Each time: what the run was over, what it could not read, what is given up, and when to
        // try again.
        for (given, found, given_up, at) in [
            (&["a"][..], &["a"][..], &[][..], Some(TRY_AGAIN[0])),
            // Another file changes meanwhile.
            (&["z"], &[], &[], Some(TRY_AGAIN[0])),
            (&["a"], &["a"], &[], Some(TRY_AGAIN[1])),
            // One more: both are tried soon, and the first does not begin anew.
            (&["b"], &["b"], &[], Some(TRY_AGAIN[0])),
            (&["a", "b"], &["a", "b"], &[], Some(TRY_AGAIN[1])),
            (&["a", "b"], &["a", "b"], &["a"], Some(TRY_AGAIN[2])),
            // A listing of all names comes across them again.
            (&[], &["a", "b"], &[], Some(TRY_AGAIN[2])),
            (&["b"], &["b"], &["b"], None),
            // It changes: it is new again, and readable at last.
            (&["a"], &["a"], &[], Some(TRY_AGAIN[0])),
            (&["a"], &[], &[], None),
        ] {
            let told = files.note(&set(given), &list(found), now);
            assert_eq!(told, list(given_up), "{given:?} {found:?}");
            assert_eq!(files.at, at.map(|wait| now + wait), "{given:?} {found:?}");
        }
    }
}
