//! Watching folders through `notify`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use notify::event::EventKindMask;
use notify::{
    Config, ErrorKind, PathOp, RecommendedWatcher, RecursiveMode, WatchPathConfig, Watcher as _,
};

use super::pending::Shared;

/// How many folders are given to `notify` at a time. For each that cannot be watched it returns all
/// that come after it, so with thousands of both one long list would take minutes.
const AT_ONCE: usize = 100;

/// Why a folder could not be watched.
#[derive(Debug)]
pub(super) enum Refused {
    /// The system watches no more folders for this user.
    Limit,
    /// Anything else, as the system says it.
    Other(String),
}

/// Watches folders, and gives what happens in them to [`Shared::note`]. Dropping it ends that.
pub(super) trait Backend {
    /// Whether watching a folder deep costs the system no more than watching it alone, so that one
    /// watch on the root is enough.
    fn watches_trees(&self) -> bool;

    /// Watches these folders, `deep` with everything under them. Those that are watched already stay
    /// so. Returns those that are gone or may not be read, which are not watched.
    ///
    /// Alone, a folder that is a link is not followed. Deep it is, so that is only for git's own.
    fn watch(&mut self, folders: Vec<PathBuf>, deep: bool) -> Result<Vec<PathBuf>, Refused>;

    /// Stops watching these folders, if they are watched.
    fn unwatch(&mut self, folders: Vec<PathBuf>);
}

/// The system's own way: FSEvents on macOS, inotify on Linux.
pub(super) struct System(RecommendedWatcher);

impl System {
    pub(super) fn new(shared: &Arc<Shared>) -> Result<Self, Refused> {
        let config = Config::default()
            // Not that a file was opened or read, which looking files up does too.
            .with_event_kinds(EventKindMask::CORE)
            .with_follow_symlinks(false);
        let shared = shared.clone();
        let note = move |event| shared.note(event, Instant::now());
        match RecommendedWatcher::new(note, config) {
            Ok(watcher) => Ok(System(watcher)),
            Err(error) => Err(refused(&error)),
        }
    }
}

fn refused(error: &notify::Error) -> Refused {
    match error.kind {
        ErrorKind::MaxFilesWatch => Refused::Limit,
        _ => Refused::Other(error.to_string()),
    }
}

/// Whether `error` is about the one folder: it is gone, is something else now, or may not be read.
fn is_unreachable(error: &notify::Error) -> bool {
    matches!(error.kind, ErrorKind::PathNotFound | ErrorKind::Io(_))
}

impl Backend for System {
    fn watches_trees(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn watch(&mut self, folders: Vec<PathBuf>, deep: bool) -> Result<Vec<PathBuf>, Refused> {
        let mode = if deep {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        let config = WatchPathConfig::new(mode).with_dereference_symlinks(false);
        let watch = |folder| PathOp::Watch(folder, config.clone());
        let mut unreachable = Vec::new();
        for some in folders.chunks(AT_ONCE) {
            let mut left: Vec<_> = some.iter().cloned().map(watch).collect();
            while !left.is_empty() {
                match self.0.update_paths(left) {
                    Ok(()) => break,
                    Err(error) => match error.origin {
                        Some(op) if is_unreachable(&error.source) => {
                            unreachable.push(op.into_path());
                            left = error.remaining;
                        }
                        _ => return Err(refused(&error.source)),
                    },
                }
            }
        }
        Ok(unreachable)
    }

    fn unwatch(&mut self, folders: Vec<PathBuf>) {
        for some in folders.chunks(AT_ONCE) {
            let mut left: Vec<_> = some.iter().map(PathOp::unwatch).collect();
            // One that is gone is not watched any more, which is as good.
            while let Err(error) = self.0.update_paths(left) {
                if error.origin.is_none() {
                    break;
                }
                left = error.remaining;
            }
        }
    }
}
