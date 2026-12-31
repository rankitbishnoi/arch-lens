//! What the system reported and the watcher has not dealt with yet.
//!
//! [`Shared::note`] runs on the thread of `notify` for every event, so it opens no file: it goes by the
//! path and the kind of event alone, and keeps what may matter in a bounded set.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::PathFilter;
use notify::event::{CreateKind, MetadataKind, ModifyKind, RemoveKind};
use notify::{ErrorKind, EventKind};

/// The most changed paths kept, and the most text they may come to. Past either, they are forgotten
/// and everything is read again.
pub(super) const MAX_PATHS: usize = 100_000;
pub(super) const MAX_PATH_BYTES: usize = 16 << 20;

/// How long nothing may have changed before a burst counts as over.
pub(super) const QUIET: Duration = Duration::from_millis(150);

/// The longest wait for that.
pub(super) const LONGEST_BURST: Duration = Duration::from_secs(2);

/// What a changed path may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum What {
    /// A renamed or replaced thing with a name that says nothing. It matters if it is, or was, a
    /// folder.
    Unsure,
    /// A file that counts by its name.
    File,
    /// A `.gitignore`.
    Rules,
    /// A folder that came or went, or in which changes were lost.
    Folder,
    /// What a run was to look up and did not get to. It is not judged again: what was known of it then
    /// is not known any more.
    Owed,
}

/// What changed and has not been dealt with.
#[derive(Debug, Default)]
pub(super) struct Pending {
    /// Changed paths of the working tree, relative to its root.
    pub(super) paths: HashMap<String, What>,
    path_bytes: usize,
    /// Changes were lost, or were too many to keep.
    pub(super) everything: bool,
    /// Files may have come into the listing or left it with no change of their own.
    pub(super) names: bool,
    /// Something at the place of git's index changed.
    pub(super) index: bool,
    /// `HEAD`, a branch, a tag or a remote branch changed.
    pub(super) refs: bool,
    /// The watching itself failed, and how.
    pub(super) broken: Option<String>,
    /// The root or a git directory was moved or removed, or was reported to be.
    pub(super) moved: bool,
    /// The caller asked to read everything again.
    pub(super) asked: bool,
}

impl Pending {
    /// Forgets everything but what the caller asked for.
    pub(super) fn clear(&mut self) {
        *self = Pending {
            asked: self.asked,
            ..Pending::default()
        };
    }

    /// Whether anything changed beside the refs.
    pub(super) fn has_changes(&self) -> bool {
        !self.paths.is_empty() || self.names || self.index
    }

    pub(super) fn add(&mut self, path: String, what: What) {
        let bytes = path.len();
        match self.paths.get_mut(&path) {
            Some(known) => *known = what.max(*known),
            None => {
                self.path_bytes += bytes;
                self.paths.insert(path, what);
            }
        }
        if self.paths.len() > MAX_PATHS || self.path_bytes > MAX_PATH_BYTES {
            self.take_paths();
            self.lost();
        }
    }

    pub(super) fn take_paths(&mut self) -> HashMap<String, What> {
        self.path_bytes = 0;
        std::mem::take(&mut self.paths)
    }

    /// Any change may have been missed.
    pub(super) fn lost(&mut self) {
        (self.everything, self.index, self.refs) = (true, true, true);
    }
}

/// Where the working tree and its git directories are, all resolved.
#[derive(Debug, Clone)]
pub(super) struct Places {
    pub(super) root: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) common_dir: PathBuf,
}

impl Places {
    /// git's lock on its index, which it holds while it writes the working tree.
    pub(super) fn lock(&self) -> PathBuf {
        self.git_dir.join("index.lock")
    }
}

/// The state under the lock.
#[derive(Default)]
pub(super) struct State {
    pub(super) pending: Pending,
    /// When the burst that is pending began, and when it last grew.
    pub(super) burst: Option<(Instant, Instant)>,
    /// Folders that are not listed: what happens in them is dropped.
    pub(super) ignored: HashSet<String>,
    /// Repositories inside this one. Only their `.git` matters here.
    pub(super) nested: HashSet<String>,
    /// The length of the longest path in `ignored` and `nested`.
    pub(super) longest: usize,
    /// Folders of the working tree that are listed, as far as the last plan knew.
    pub(super) folders: BTreeSet<String>,
    /// git writes the working tree, so changed paths have to wait and need not wake the thread.
    pub(super) git_writes: bool,
    /// Until when the watcher's thread sleeps; the outer `None` while it is awake.
    asleep: Option<Option<Instant>>,
    woken: bool,
}

impl State {
    /// Whether `path` is in an ignored folder.
    pub(super) fn is_ignored(&self, path: &str) -> bool {
        is_in(&self.ignored, self.longest, path)
    }

    /// Whether `path` is in a repository inside this one.
    fn is_nested(&self, path: &str) -> bool {
        is_in(&self.nested, self.longest, path)
    }
}

/// What the thread of `notify` and that of the watcher share.
pub(super) struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    /// Whether git's lock was seen come or go since the last question.
    lock_seen: AtomicBool,
    places: Places,
    pub(super) registry: Arc<PackRegistry>,
    pub(super) filter: PathFilter,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("places", &self.places)
            .finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn new(places: Places, registry: Arc<PackRegistry>, filter: PathFilter) -> Self {
        Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            lock_seen: AtomicBool::new(false),
            places,
            registry,
            filter,
        }
    }

    pub(super) fn places(&self) -> &Places {
        &self.places
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, SeqCst);
        self.wake_now(self.state());
    }

    pub(super) fn stopped(&self) -> bool {
        self.stop.load(SeqCst)
    }

    /// Whether git's lock came or went since the last call.
    pub(super) fn take_lock_seen(&self) -> bool {
        self.lock_seen.swap(false, SeqCst)
    }

    /// The caller asks to read everything again.
    pub(super) fn ask(&self) {
        let mut state = self.state();
        state.pending.asked = true;
        self.wake_now(state);
    }

    fn wake_now(&self, mut state: MutexGuard<'_, State>) {
        state.woken = true;
        self.wake.notify_all();
    }

    /// Sleeps until `until`, or with `None` until something happens. Returns at once if something did
    /// since the last call.
    pub(super) fn sleep(&self, until: Option<Instant>) {
        let mut state = self.state();
        state.asleep = Some(until);
        while !state.woken && !self.stopped() {
            state = match until {
                None => self.wake.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let woken = self.wake.wait_timeout(state, left);
                    woken.unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
        state.asleep = None;
        state.woken = false;
    }

    /// Notes what `notify` reports at `now`.
    pub(super) fn note(&self, event: notify::Result<notify::Event>, now: Instant) {
        if self.stopped() {
            return;
        }
        let mut state = self.state();
        // What must not wait for git to finish.
        let mut urgent = false;
        let mut grew = false;
        match event {
            Ok(event) if event.need_rescan() => {
                grew = self.note_lost(&mut state, &event.paths);
            }
            Ok(event) => {
                for path in &event.paths {
                    let noted = self.note_path(&mut state, path, event.kind);
                    grew |= noted != Noted::Nothing;
                    urgent |= noted == Noted::Urgent;
                }
            }
            // About one folder that came with others, as when it is gone again already.
            Err(error)
                if !error.paths.is_empty() && !matches!(error.kind, ErrorKind::MaxFilesWatch) =>
            {
                grew = self.note_lost(&mut state, &error.paths);
            }
            Err(error) => {
                state.pending.broken = Some(error.to_string());
                (grew, urgent) = (true, true);
            }
        }
        if !grew {
            return;
        }
        let began = state.burst.map_or(now, |(began, _)| began);
        state.burst = Some((began, now));
        if state.git_writes && !urgent {
            return;
        }
        // While the thread sleeps for less than the quiet this needs, it finds this by itself.
        let soon_enough = matches!(state.asleep, Some(Some(until)) if until <= now + QUIET);
        if !soon_enough {
            self.wake_now(state);
        }
    }

    /// Changes at and under `paths` were lost; anywhere, if there are none.
    fn note_lost(&self, state: &mut State, paths: &[PathBuf]) -> bool {
        let Places {
            root,
            git_dir,
            common_dir,
        } = &self.places;
        if paths.is_empty() {
            state.pending.lost();
            return true;
        }
        let mut grew = false;
        for path in paths {
            if root.starts_with(path) {
                state.pending.lost();
                return true;
            }
            if self.is_git(path) || git_dir.starts_with(path) || common_dir.starts_with(path) {
                // Also a change to the ignore rules there.
                state.pending.names = true;
                (state.pending.index, state.pending.refs) = (true, true);
                self.lock_seen.store(true, SeqCst);
                grew = true;
            } else if let Some(path) = relative(root, path)
                && !state.is_ignored(path)
                && !state.is_nested(path)
            {
                state.pending.add(path.to_owned(), What::Folder);
                grew = true;
            }
        }
        grew
    }

    /// Whether `path` is in one of the git directories, and not in the working tree, which can be in one
    /// itself: a worktree is often made inside a bare repository.
    fn is_git(&self, path: &Path) -> bool {
        let Places { root, .. } = &self.places;
        let holds = |dir: &PathBuf| {
            path.starts_with(dir) && !(root.starts_with(dir) && path.starts_with(root))
        };
        holds(&self.places.git_dir) || holds(&self.places.common_dir)
    }

    fn note_path(&self, state: &mut State, path: &Path, kind: EventKind) -> Noted {
        let came_or_went = matches!(
            kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        if self.is_git(path) {
            return self.note_git(state, path, came_or_went);
        }
        let Some(path) = relative(&self.places.root, path) else {
            // A name that is not UTF-8, with nothing under it that is ever listed.
            return Noted::Nothing;
        };
        if path.is_empty() {
            if matches!(
                kind,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
            ) {
                state.pending.moved = true;
                return Noted::Urgent;
            }
            return Noted::Nothing;
        }
        if state.is_ignored(path) {
            return Noted::Nothing;
        }
        if let Some((within, below)) = nested_git(path) {
            // A `.git` below the root makes its folder a repository of its own, once it holds these.
            let decides = matches!(below, "" | "HEAD" | "objects" | "refs");
            // A `.git` that is a file says where the repository is, once it is filled.
            let filled = below.is_empty() && matches!(kind, EventKind::Modify(ModifyKind::Data(_)));
            if within.is_empty() || !decides || !(came_or_went || filled) {
                return Noted::Nothing;
            }
            state.pending.names = true;
            state.pending.add(within.to_owned(), What::Folder);
            return Noted::Something;
        }
        if state.is_nested(path) {
            return Noted::Nothing;
        }
        let Some(what) = self.what_changed(state, path, kind, came_or_went) else {
            return Noted::Nothing;
        };
        state.pending.add(path.to_owned(), what);
        Noted::Something
    }

    /// What a change at `path` of the working tree is about; `None` when it does not matter.
    fn what_changed(
        &self,
        state: &State,
        path: &str,
        kind: EventKind,
        came_or_went: bool,
    ) -> Option<What> {
        // Neither changes what is read, and other programs set them at any time.
        if let EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::Extended | MetadataKind::Other,
        )) = kind
        {
            return None;
        }
        if matches!(
            kind,
            EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
        ) {
            return Some(What::Folder);
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.eq_ignore_ascii_case(".gitignore") {
            return Some(What::Rules);
        }
        let by_name = path.starts_with(".arch/")
            || name == ".arch.json"
            || (self.filter.matches(path) && self.registry.pack_for(path).is_some());
        if by_name {
            // It may have been a folder, all the same.
            let was_folder = came_or_went && state.folders.contains(path);
            return Some(if was_folder { What::Folder } else { What::File });
        }
        // A folder that may be entered now, or no longer.
        let entry_changed = matches!(kind, EventKind::Modify(ModifyKind::Metadata(_)))
            && state.folders.contains(path);
        if entry_changed {
            return Some(What::Folder);
        }
        // A rename does not say whether it is of a folder, and neither does every other event.
        let plain = matches!(
            kind,
            EventKind::Create(CreateKind::File) | EventKind::Remove(RemoveKind::File)
        );
        ((came_or_went && !plain) || matches!(kind, EventKind::Any)).then_some(What::Unsure)
    }

    fn note_git(&self, state: &mut State, path: &Path, came_or_went: bool) -> Noted {
        let Places {
            git_dir,
            common_dir,
            ..
        } = &self.places;
        let pending = &mut state.pending;
        if path == git_dir || path == common_dir {
            if !came_or_went {
                return Noted::Nothing;
            }
            pending.moved = true;
            return Noted::Urgent;
        }
        match relative(git_dir, path) {
            Some("index.lock") => {
                self.lock_seen.store(true, SeqCst);
                // While git writes, this is what the thread waits for. Otherwise it is no change.
                if state.git_writes {
                    return Noted::Urgent;
                }
                return Noted::Nothing;
            }
            Some("index") => {
                pending.index = true;
                return if state.git_writes {
                    Noted::Urgent
                } else {
                    Noted::Something
                };
            }
            Some("HEAD") => {
                pending.refs = true;
                return Noted::Urgent;
            }
            _ => {}
        }
        match relative(common_dir, path) {
            Some("info" | "info/exclude") => {
                pending.names = true;
                Noted::Something
            }
            Some(path)
                if path == "packed-refs"
                    || path == "refs"
                    || (path.starts_with("refs/") && !path.ends_with(".lock")) =>
            {
                pending.refs = true;
                Noted::Urgent
            }
            _ => Noted::Nothing,
        }
    }
}

/// What came of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Noted {
    Nothing,
    Something,
    /// Something that does not wait until git has finished writing.
    Urgent,
}

/// `path` relative to `dir` with `/` separators; `None` when it is not under it or not UTF-8.
fn relative<'p>(dir: &Path, path: &'p Path) -> Option<&'p str> {
    path.strip_prefix(dir).ok()?.to_str()
}

/// Splits a path at a `.git` in it: the folder that holds it, and what is below it.
fn nested_git(path: &str) -> Option<(&str, &str)> {
    let mut from = 0;
    for name in path.split('/') {
        let end = from + name.len();
        if name.eq_ignore_ascii_case(".git") {
            let within = path[..from].trim_end_matches('/');
            return Some((within, path[end..].trim_start_matches('/')));
        }
        from = end + 1;
    }
    None
}

/// Whether `path` is under one of `folders`, none of which is longer than `longest`. The folder itself
/// is not: when it goes, something else may come in its place.
fn is_in(folders: &HashSet<String>, longest: usize, path: &str) -> bool {
    !folders.is_empty()
        && path
            .match_indices('/')
            .take_while(|&(at, _)| at <= longest)
            .any(|(at, _)| folders.contains(&path[..at]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_at_a_nested_git() {
        assert_eq!(nested_git("a/b.git/c"), None);
        assert_eq!(nested_git(".git"), Some(("", "")));
        assert_eq!(nested_git("a/b/.git"), Some(("a/b", "")));
        assert_eq!(nested_git("a/.git/HEAD"), Some(("a", "HEAD")));
        assert_eq!(nested_git("a/.GIT/refs/x"), Some(("a", "refs/x")));
    }

    #[test]
    fn only_what_is_under_an_ignored_folder_is_dropped() {
        let ignored = HashSet::from(["target".to_owned(), "a/out".to_owned()]);
        for (path, dropped) in [
            ("target/x", true),
            ("target/x/y", true),
            ("target", false),
            ("targets/x", false),
            ("a/out/x", true),
            ("a/x/out/y", false),
            ("b/a/out/x", false),
        ] {
            assert_eq!(is_in(&ignored, 6, path), dropped, "{path}");
        }
    }

    #[test]
    fn too_many_paths_become_everything() {
        let mut pending = Pending::default();
        for i in 0..MAX_PATHS {
            pending.add(format!("a{i}"), What::File);
            pending.add(format!("a{i}"), What::Unsure);
        }
        assert!(!pending.everything && pending.paths.len() == MAX_PATHS);
        assert_eq!(pending.paths["a7"], What::File);
        pending.add("one more".to_owned(), What::File);
        assert!(pending.everything && pending.index && pending.refs && pending.paths.is_empty());

        let mut pending = Pending::default();
        for i in 0..17 {
            pending.add(format!("{i}{}", "x".repeat(1 << 20)), What::File);
        }
        assert!(pending.everything && pending.paths.len() < 3);
    }
}
