//! Notices changes to one working tree and to its refs, without polling, and keeps the working
//! tree's file list in the index up to date.
//!
//! [`Watcher::start`] watches, then indexes the working tree, then waits. The system wakes it when a
//! file changes; until then it uses no processor time. For each burst of changes it updates the
//! index for only what changed ([`Index::update_worktree`]) and tells the caller once
//! ([`Event::Refreshed`]).
//!
//! # What counts
//!
//! - Files that a language pack claims and the filter lets through.
//! - Everything in `.arch/`, and every `.arch.json`.
//! - Every `.gitignore`, git's `info/exclude`, and which files git tracks: any of these can make
//!   files elsewhere come into the list or leave it.
//! - Folders that come, go or are renamed, and a `.git` that makes a folder a repository of its own.
//! - `HEAD`, branches, tags and remote branches, for [`Event::RefsChanged`].
//!
//! What happens in an ignored folder is dropped before any file is looked at. On Linux such a folder
//! is not watched at all. On macOS one watch on the root covers every folder.
//!
//! # When
//!
//! A burst is over when nothing changed for 150 ms, or after 2 s. While git holds the lock on its index,
//! as it does for all of a switch to another branch, nothing is looked up. The watcher waits for the
//! lock to go, however long that takes; after 30 s it says so once ([`Event::WaitingForGit`]). A git
//! that crashed leaves its lock behind, and git itself refuses to go on until someone removes it.
//! Refs are read all the same.
//!
//! After a run the next one of its kind waits four times as long as the last one took, and at most 5 s.
//! The kinds are runs over some changes, runs that read every file, and reading the refs. Changes that
//! never stop keep the watcher busy with each kind for at most about a fifth of the time as long as a
//! run takes up to 1.25 s, and for more of it when runs take longer: two thirds with runs of 10 s.
//!
//! # Too many folders
//!
//! Linux limits how many folders one user may watch (`fs.inotify.max_user_watches`). Where that is too
//! low, or a repository has more than 100,000 folders, the watcher gives all its watches back and
//! watches only git's own files, up to 1,000 folders of `.arch/`, and the root. It says so once ([`Event::Limited`]). A changed file
//! is then noticed when it is staged or committed, or when git switches to other files, and each of
//! these reads every file again. What only undoes edits that were not staged, such as `git stash`, is
//! not noticed then.
//!
//! # What can be missed
//!
//! When the system says that it lost events, everything is read again; on macOS, everything in the
//! folder it names. Not noticed at all are changes on network drives that another machine makes, writes
//! through a memory map on Linux, writes through a hard link outside the working tree, edits to
//! git's configuration or to the user's global ignore file, and on Linux changed refs when git's `refs`
//! folder is a symbolic link. [`Watcher::refresh`] reads everything again.
//!
//! git can take its lock just after the watcher has looked for it. What was read then is looked up again,
//! since git's changes are reported too, but a `.gitignore` over 1 MiB that git writes in that moment may
//! have been read whole.
//!
//! # Bounds
//!
//! At most 100,000 changed paths, or 16 MiB of them, are kept; past that they are forgotten and
//! everything is read. At most 100,000 folders are watched. What one run looks up is bounded by
//! [`Index::update_worktree`]; what it leaves over comes in the next run. A file that cannot be read is
//! tried again after 1, 5 and 30 s, and then named in [`Event::Failed`].

mod backend;
mod pending;
#[cfg(all(test, unix))]
mod tests;
mod worker;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{self, GitReader, PathFilter, Refs};
use arch_core::index::{Index, IndexError, IndexReport};

use backend::System;
use pending::{Places, Shared};
use worker::Worker;

/// Stack for the watcher's thread: as much as a process's main thread has, on which the index is
/// otherwise updated.
const STACK: usize = 8 << 20;

/// Something the watcher tells its caller.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// The working tree's list in the index is up to date with the changes so far. The first one means
    /// that the working tree is indexed. It can also come when the change made no difference in the
    /// end.
    Refreshed {
        /// What changed.
        changed: Changed,
        /// What the run did. When its [`rebuilt`](IndexReport::rebuilt) is set, the other sources have to
        /// be indexed again.
        report: IndexReport,
    },
    /// The refs are now these: the current branch or commit, a branch, a tag or a remote branch
    /// changed. The first one, soon after the start, tells what they are.
    RefsChanged(Refs),
    /// Not all folders can be watched. Told at most once.
    Limited {
        /// Why, what that means, and what can be done.
        reason: String,
    },
    /// Changes have been waiting for 30 s because git holds its lock. They wait on.
    WaitingForGit {
        /// The lock. If no git is running, it was left by one that crashed, and removing it ends the wait.
        lock: PathBuf,
    },
    /// Something could not be done. Told once, until it works again.
    Failed(Failure),
}

/// What an [`Event::Refreshed`] is about.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Changed {
    /// These files, and anything under those that are folders, sorted. Paths are relative to the
    /// root. Some may be gone, and some may never have been listed.
    Paths(Vec<String>),
    /// Any file: everything was read, an ignore rule changed, or more than 1,000 paths did.
    Everything,
}

/// What the watcher could not do ([`Event::Failed`]).
#[derive(Debug)]
#[non_exhaustive]
pub enum Failure {
    /// Changes cannot be noticed, or no longer. The working tree is still read once after this, if it
    /// is there. [`Watcher::refresh`] tries to set the watching up again.
    Watching(String),
    /// The repository could not be read. The list is as it was. A tracked `.gitignore` over 1 MiB is
    /// one reason. The changes are kept, and tried again when an ignore rule, a folder or git's index changes, or
    /// with the first other change after 30 s.
    Reading(git_reader::Error),
    /// The index could not be updated, also not when tried again. The list is as it was, and the
    /// changes are tried again with the next one.
    Index(IndexError),
    /// These files could not be read, also not when tried again. The list keeps what it had for them.
    /// They are read again when they change.
    Unreadable(Vec<String>),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Watching(why) => write!(f, "not watching for changes: {why}"),
            Failure::Reading(error) => write!(f, "reading the repository: {error}"),
            Failure::Index(error) => write!(f, "updating the index: {error}"),
            Failure::Unreadable(paths) => match &paths[..] {
                [path] => write!(f, "cannot read {path}"),
                [path, rest @ ..] => write!(f, "cannot read {path} and {} more", rest.len()),
                [] => write!(f, "cannot read some files"),
            },
        }
    }
}

/// Why a watcher did not start.
#[derive(Debug)]
#[non_exhaustive]
pub enum WatchError {
    /// The repository has no working tree, or it cannot be read.
    Reader(git_reader::Error),
    /// The index could not be opened.
    Index(IndexError),
    /// The git directory could not be found, or no thread could be started.
    Io(std::io::Error),
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot watch for changes: ")?;
        match self {
            WatchError::Reader(error) => write!(f, "{error}"),
            WatchError::Index(error) => write!(f, "{error}"),
            WatchError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WatchError::Reader(error) => Some(error),
            WatchError::Index(error) => Some(error),
            WatchError::Io(error) => Some(error),
        }
    }
}

/// Watches one working tree until it is dropped. See the [module docs](self).
#[derive(Debug)]
pub struct Watcher {
    shared: Arc<Shared>,
}

impl Watcher {
    /// Starts to watch the working tree of `reader`, and indexes it with `registry` and `filter` into
    /// the index in `index_folder`. This returns before the first run is over.
    ///
    /// `on_event` is called on the watcher's thread, which does nothing else until it returns. Servers
    /// that run side by side on one repository write the same list, so they must pass the same
    /// `registry` and `filter`.
    pub fn start(
        reader: &GitReader,
        index_folder: &Path,
        registry: Arc<PackRegistry>,
        filter: PathFilter,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Watcher, WatchError> {
        let handle = reader.handle();
        // Asks for nothing, and fails when there is no working tree.
        handle.watch_plan_under(&[]).map_err(WatchError::Reader)?;
        let resolved = |path: &Path| path.canonicalize().map_err(WatchError::Io);
        let places = Places {
            root: resolved(handle.path())?,
            git_dir: resolved(handle.git_dir())?,
            common_dir: resolved(handle.common_dir())?,
        };
        let index = Index::open(index_folder).map_err(WatchError::Index)?;
        let shared = Arc::new(Shared::new(places, registry, filter));
        let make = {
            let shared = shared.clone();
            Box::new(move || System::new(&shared))
        };
        let clock = Arc::new(Instant::now);
        let on_event = Box::new(on_event);
        let worker = Worker::new(shared.clone(), handle, index, on_event, make, clock);
        std::thread::Builder::new()
            .name("arch-lens-watcher".to_owned())
            .stack_size(STACK)
            .spawn(move || worker.run())
            .map_err(WatchError::Io)?;
        Ok(Watcher { shared })
    }

    /// Reads every file again now, whether or not a change was noticed. If watching had failed, sets
    /// it up again first.
    pub fn refresh(&self) {
        self.shared.ask();
    }
}

/// Stops the watcher without waiting for its thread, which can be in a run. At most the event that is
/// being delivered still arrives.
impl Drop for Watcher {
    fn drop(&mut self) {
        self.shared.stop();
    }
}
