//! A real watcher on a repository of its own, for the tests that need the system's events, and in
//! [`server`] a real server.
//!
//! No test sleeps for a set time: each waits for an event, for at most [`PATIENCE`]. That nothing
//! happened is shown by a marker: a file saved last, which the next refresh must be about.

#![allow(
    dead_code,
    reason = "each test binary uses a different part of the support"
)]

pub mod client;
pub mod server;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use arch_cli::watcher::{Changed, Event, Watcher};
use arch_core::extract::PackRegistry;
use arch_core::git_reader::{BlobId, GitReader, PathFilter, Refs, Source};
use arch_core::index::{Index, StoredOutcome, list_name};

/// The longest wait for one event. CI machines are slow and shared, and after a slow run the watcher
/// rests four times as long.
pub const PATIENCE: Duration = Duration::from_secs(300);

/// An empty folder for one test, wiped first.
pub fn fresh(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(root).unwrap();
    let dir = root.canonicalize().unwrap().join("watcher").join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        // No work in the background that goes on after the command.
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A new repository on `main` with `files`, each with a class `First`, in one commit.
pub fn repository(name: &str, files: &[&str]) -> PathBuf {
    let dir = fresh(name).join("repo");
    std::fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    for file in files {
        write(&dir, file, "class First {}");
    }
    commit_all(&dir);
    dir
}

pub fn commit_all(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "all"]);
}

pub fn write(dir: &Path, path: &str, content: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

pub fn registry() -> Arc<PackRegistry> {
    let mut registry = PackRegistry::new();
    let java = arch_lang_java::JavaPack;
    registry.register(Box::new(java)).unwrap();
    Arc::new(registry)
}

pub struct Watched {
    pub dir: PathBuf,
    pub reader: GitReader,
    pub watcher: Option<Watcher>,
    events: Receiver<Event>,
    index: Index,
    list: String,
    markers: usize,
}

impl Watched {
    /// Watches `dir`, and waits until what happened before that is dealt with.
    pub fn start(dir: &Path) -> Watched {
        let mut watched = Watched::begin(dir);
        watched.next_refresh();
        watched.marker();
        watched
    }

    /// Watches `dir`.
    pub fn begin(dir: &Path) -> Watched {
        let reader = GitReader::open_isolated(dir).unwrap();
        let folder = dir.parent().unwrap().join("index");
        let (send, events) = channel();
        let on_event = move |event| {
            let _ = send.send(event);
        };
        let filter = PathFilter::all();
        let watcher = Watcher::start(&reader, &folder, registry(), filter, on_event).unwrap();
        let list = list_name(&reader.handle(), &Source::Worktree).unwrap();
        Watched {
            dir: dir.to_path_buf(),
            reader,
            watcher: Some(watcher),
            events,
            index: Index::open(&folder).unwrap(),
            list,
            markers: 0,
        }
    }

    pub fn next(&self) -> Event {
        let event = self.events.recv_timeout(PATIENCE);
        event.expect("an event before the test runs out of patience")
    }

    /// The paths of the next refresh; `*` for everything. Refs told before it are dropped.
    pub fn next_refresh(&self) -> Vec<String> {
        loop {
            match self.next() {
                Event::Refreshed { changed, .. } => {
                    return match changed {
                        Changed::Paths(paths) => paths,
                        _ => vec!["*".to_owned()],
                    };
                }
                Event::RefsChanged(_) => {}
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    /// The next refs told. Refreshes before them are dropped.
    pub fn next_refs(&self) -> Refs {
        loop {
            match self.next() {
                Event::RefsChanged(refs) => return refs,
                Event::Refreshed { .. } => {}
                other => panic!("unexpected: {other:?}"),
            }
        }
    }

    /// Saves a file that no other change is about and returns what was refreshed until it was: the
    /// paths of each refresh, without the marker, that were about anything else.
    pub fn marker(&mut self) -> Vec<Vec<String>> {
        self.markers += 1;
        let marker = format!("Marker{}.java", self.markers);
        write(&self.dir, &marker, "class Marker {}");
        let mut before = Vec::new();
        loop {
            let mut paths = self.next_refresh();
            if paths == ["*"] {
                // It may have had the marker in it.
                before.push(paths);
                write(
                    &self.dir,
                    &marker,
                    &format!("class Marker{} {{}}", before.len()),
                );
                continue;
            }
            let found = paths.contains(&marker);
            // The system can report an earlier one again.
            paths.retain(|path| !path.starts_with("Marker"));
            if !paths.is_empty() {
                before.push(paths);
            }
            if found {
                return before;
            }
        }
    }

    /// The class that the index has for `path`; `None` when the file is not listed.
    pub fn class(&mut self, path: &str) -> Option<String> {
        let file = self.index.file(&self.list, path).unwrap()?;
        match file.outcome {
            StoredOutcome::Extracted(found) => Some(found.definitions.first()?.label.clone()),
            other => panic!("{path}: {other:?}"),
        }
    }

    /// The id of the content that the index has for `path`; `None` when the file is not listed.
    pub fn blob(&mut self, path: &str) -> Option<BlobId> {
        Some(self.index.file(&self.list, path).unwrap()?.blob)
    }

    /// Lets through the files that the registry's pack claims.
    pub fn sources(&self) -> PathFilter {
        PathFilter::new(&["**/*.java"], &[]).unwrap()
    }

    /// Waits until the index has `class` for `path`, through as many refreshes as that takes.
    pub fn until(&mut self, path: &str, class: Option<&str>) {
        let start = Instant::now();
        while self.class(path).as_deref() != class {
            assert!(start.elapsed() < PATIENCE, "{path} never became {class:?}");
            self.next_refresh();
        }
    }
}
