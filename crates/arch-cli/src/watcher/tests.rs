//! The watcher's decisions, against a clock and a system that the tests move by hand. Files, git and
//! the index are real.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::{Index, IndexOptions, list_name};
use notify::EventKind;
use notify::event::{CreateKind, DataChange, Flag, ModifyKind, RemoveKind, RenameMode};

use super::backend::{Backend, Refused};
use super::pending::{Places, Shared};
use super::worker::Worker;
use super::{Changed, Event, Failure};

const WRITTEN: EventKind = EventKind::Modify(ModifyKind::Data(DataChange::Any));
const MADE: EventKind = EventKind::Create(CreateKind::File);
const FOLDER_MADE: EventKind = EventKind::Create(CreateKind::Folder);
const REMOVED: EventKind = EventKind::Remove(RemoveKind::File);
const RENAMED: EventKind = EventKind::Modify(ModifyKind::Name(RenameMode::Any));

/// What the pretended system knows.
#[derive(Default)]
struct System {
    /// Whether it watches trees, as macOS does, or folders one by one, as Linux does.
    trees: bool,
    /// How many folders it watches at most.
    limit: Option<usize>,
    watched: BTreeSet<PathBuf>,
    /// Watchers made and not dropped yet.
    open: usize,
    /// Called for each folder before it is watched.
    before: Option<Before>,
}

/// How many files one run opens at most: few enough that a test can have more.
const STEPS: usize = 40;

type Before = Box<dyn FnMut(&Path) + Send>;
type Hook = Box<dyn FnMut() + Send>;

struct Pretended(Arc<Mutex<System>>);

impl Backend for Pretended {
    fn watches_trees(&self) -> bool {
        self.0.lock().unwrap().trees
    }

    fn watch(&mut self, folders: Vec<PathBuf>, deep: bool) -> Result<Vec<PathBuf>, Refused> {
        let mut gone = Vec::new();
        for folder in folders {
            let own = folder.ends_with(".git/refs") || self.watches_trees();
            assert!(!deep || own, "follows links and has no bound: {folder:?}");
            let mut system = self.0.lock().unwrap();
            if let Some(before) = &mut system.before {
                before(&folder);
            }
            if !folder.exists() {
                gone.push(folder);
                continue;
            }
            if !system.watched.contains(&folder)
                && system
                    .limit
                    .is_some_and(|limit| system.watched.len() >= limit)
            {
                return Err(Refused::Limit);
            }
            system.watched.insert(folder);
        }
        Ok(gone)
    }

    fn unwatch(&mut self, folders: Vec<PathBuf>) {
        let mut system = self.0.lock().unwrap();
        for folder in folders {
            system.watched.remove(&folder);
        }
    }
}

impl Drop for Pretended {
    fn drop(&mut self) {
        let mut system = self.0.lock().unwrap();
        system.open -= 1;
        system.watched.clear();
    }
}

/// A watcher on a repository of its own, driven by hand.
struct Rig {
    dir: PathBuf,
    now: Arc<Mutex<Instant>>,
    /// How far the clock goes on by itself each time it is read.
    tick: Arc<Mutex<Duration>>,
    /// Called each time the clock is read, which every run does when it begins and before it reads.
    on_clock: Arc<Mutex<Option<Hook>>>,
    system: Arc<Mutex<System>>,
    shared: Arc<Shared>,
    worker: Worker<Pretended>,
    events: Arc<Mutex<Vec<Event>>>,
    list: String,
    index: Index,
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

impl Rig {
    /// A repository with `files` committed, and a watcher that has not done anything yet.
    fn new(name: &str, files: &[&str], system: System) -> Rig {
        let base =
            std::env::temp_dir().join(format!("arch-lens-rig-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("repo")).unwrap();
        let dir = base.canonicalize().unwrap().join("repo");
        git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
        for file in files {
            write(&dir, file, "class First {}");
        }
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "one"]);

        let handle = GitReader::open_isolated(&dir).unwrap().handle();
        let places = Places {
            root: dir.clone(),
            git_dir: dir.join(".git"),
            common_dir: dir.join(".git"),
        };
        let mut registry = PackRegistry::new();
        let java = arch_lang_java::JavaPack;
        registry.register(Box::new(java)).unwrap();
        let shared = Arc::new(Shared::new(places, Arc::new(registry), PathFilter::all()));
        let now = Arc::new(Mutex::new(Instant::now()));
        let tick = Arc::new(Mutex::new(Duration::ZERO));
        let on_clock = Arc::new(Mutex::new(None::<Hook>));
        let clock = {
            let (now, tick, on_clock) = (now.clone(), tick.clone(), on_clock.clone());
            Arc::new(move || {
                if let Some(hook) = &mut *on_clock.lock().unwrap() {
                    hook();
                }
                let mut now = now.lock().unwrap();
                *now += *tick.lock().unwrap();
                *now
            })
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let on_event = {
            let events = events.clone();
            Box::new(move |event| events.lock().unwrap().push(event))
        };
        let system = Arc::new(Mutex::new(system));
        let make = {
            let system = system.clone();
            Box::new(move || {
                let mut known = system.lock().unwrap();
                assert_eq!(known.open, 0, "the one before is let go first");
                known.open += 1;
                drop(known);
                Ok(Pretended(system.clone()))
            })
        };
        let options = IndexOptions::default()
            .with_update_wait(ms(50))
            .with_update_steps(STEPS);
        let list = list_name(&handle, &Source::Worktree).unwrap();
        let folder = base.join("index");
        let index = Index::open(&folder).unwrap();
        let worker = Worker::new(
            shared.clone(),
            handle,
            // The one thing that waits in real time: a run that finds git writing.
            Index::open_with(&folder, options).unwrap(),
            on_event,
            make,
            clock,
        );
        Rig {
            dir,
            now,
            tick,
            on_clock,
            system,
            shared,
            worker,
            events,
            list,
            index,
        }
    }

    /// As [`Rig::new`], with the first run done.
    fn started(name: &str, files: &[&str], system: System) -> Rig {
        let mut rig = Rig::new(name, files, system);
        rig.settle();
        let events = rig.told();
        assert!(
            matches!(
                &events[..],
                [
                    Event::RefsChanged(_),
                    Event::Refreshed {
                        changed: Changed::Everything,
                        ..
                    }
                ]
            ),
            "{events:?}"
        );
        rig
    }

    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    fn pass(&self, time: Duration) {
        *self.now.lock().unwrap() += time;
    }

    /// The system reports `kind` at `path`.
    fn report(&self, kind: EventKind, path: &str) {
        let event = notify::Event::new(kind).add_path(self.dir.join(path));
        self.shared.note(Ok(event), self.now());
    }

    /// Writes a class named `class` to `path`, and reports that.
    fn save(&self, path: &str, class: &str) {
        write(&self.dir, path, &format!("class {class} {{}}"));
        self.report(WRITTEN, path);
    }

    /// Lets time pass until nothing is left to do.
    fn settle(&mut self) {
        for _ in 0..200 {
            match self.worker.step() {
                None => return,
                Some(at) => {
                    let wait = at.saturating_duration_since(self.now());
                    self.pass(wait);
                }
            }
        }
        panic!("never idle: {:?}", self.events.lock().unwrap());
    }

    fn told(&self) -> Vec<Event> {
        std::mem::take(&mut self.events.lock().unwrap())
    }

    /// What the refreshes since the last call were about; `*` for everything. Fails on other events.
    fn refreshed(&self) -> Vec<Vec<String>> {
        let paths = |event| match event {
            Event::Refreshed { changed, .. } => match changed {
                Changed::Paths(paths) => paths,
                Changed::Everything => vec!["*".to_owned()],
            },
            other => panic!("unexpected: {other:?}"),
        };
        self.told().into_iter().map(paths).collect()
    }

    /// The name of the class that the index has for `path`; `None` when it is not listed.
    fn class(&mut self, path: &str) -> Option<String> {
        let file = self.index.file(&self.list, path).unwrap()?;
        let arch_core::index::StoredOutcome::Extracted(found) = file.outcome else {
            return Some("failed".to_owned());
        };
        found.definitions.first().map(|d| d.label.clone())
    }

    fn watched(&self) -> Vec<String> {
        let system = self.system.lock().unwrap();
        let below = |path: &PathBuf| {
            let path = path.strip_prefix(&self.dir).ok()?.to_str()?.to_owned();
            (!path.starts_with(".git")).then_some(path)
        };
        system.watched.iter().filter_map(below).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(self.dir.parent().unwrap());
        }
    }
}

fn write(dir: &Path, path: &str, content: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn linux() -> System {
    System::default()
}

fn macos() -> System {
    System {
        trees: true,
        ..System::default()
    }
}

#[test]
fn a_burst_is_one_refresh() {
    let mut rig = Rig::started("burst", &["A.java", "B.java"], linux());
    assert_eq!(rig.worker.step(), None, "idle: nothing to wake for");
    for n in 0..10 {
        rig.save("A.java", &format!("A{n}"));
        rig.save("B.java", &format!("B{n}"));
        rig.pass(ms(100));
        let next = rig.worker.step();
        assert_eq!(next, Some(rig.now() + ms(50)), "not before 150 ms of quiet");
    }
    assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);
    rig.pass(ms(50));
    assert_eq!(rig.worker.step(), None);
    assert_eq!(rig.refreshed(), [["A.java", "B.java"]]);
    assert_eq!(rig.class("A.java").unwrap(), "A9");

    // One that goes on is looked at after two seconds, and then again.
    for _ in 0..41 {
        rig.save("A.java", "Last");
        rig.pass(ms(100));
        rig.worker.step();
    }
    assert_eq!(rig.refreshed(), [["A.java"], ["A.java"]]);
}

#[test]
fn nothing_is_looked_up_while_the_lock_exists() {
    let mut rig = Rig::started("lock", &["A.java", "B.java"], linux());
    let start = rig.now();
    write(&rig.dir, ".git/index.lock", "");
    rig.report(MADE, ".git/index.lock");
    assert_eq!(rig.worker.step(), None, "a lock alone is no change");
    // Gaps far longer than the quiet that ends a burst.
    for n in 0..20 {
        rig.save("A.java", &format!("A{n}"));
        rig.pass(ms(1_000));
        let next = rig.worker.step().unwrap();
        assert!(
            next > rig.now(),
            "it waits, and does not look again and again"
        );
    }
    assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);
    assert_eq!(rig.class("A.java").unwrap(), "First");

    // The caller is told once, 30 s after the first change, and refs are read all the same.
    git(&rig.dir, &["branch", "other"]);
    rig.report(RENAMED, ".git/refs/heads/other");
    while rig.now() < start + ms(120_000) {
        let next = rig.worker.step().unwrap();
        assert!(next > rig.now());
        rig.pass(next - rig.now());
    }
    let events = rig.told();
    let [Event::RefsChanged(refs), Event::WaitingForGit { lock }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(refs.local.len(), 2);
    assert_eq!(*lock, rig.dir.join(".git/index.lock"));

    std::fs::remove_file(rig.dir.join(".git/index.lock")).unwrap();
    rig.report(RENAMED, ".git/index.lock");
    rig.report(RENAMED, ".git/index");
    let quiet = rig.worker.step().unwrap();
    assert_eq!(quiet, rig.now() + ms(150));
    rig.settle();
    assert_eq!(rig.refreshed(), [["A.java"]]);
    assert_eq!(rig.class("A.java").unwrap(), "A19");
}

#[test]
fn the_end_of_the_lock_is_found_also_when_its_event_is_lost() {
    let mut rig = Rig::started("lock-lost", &["A.java"], linux());
    write(&rig.dir, ".git/index.lock", "");
    rig.save("A.java", "New");
    rig.pass(ms(200));
    let next = rig.worker.step().unwrap();
    std::fs::remove_file(rig.dir.join(".git/index.lock")).unwrap();
    assert!(next <= rig.now() + ms(30_000));
    rig.settle();
    assert_eq!(rig.class("A.java").unwrap(), "New");
}

#[test]
fn a_folder_made_while_watching_is_watched() {
    let mut rig = Rig::new("folders", &["src/a/A.java"], linux());
    // Between the plan that finds a folder and the watch on it, something is made in it: the system
    // never reports that.
    let dir = rig.dir.clone();
    let mut made = 0;
    rig.system.lock().unwrap().before = Some(Box::new(move |folder| {
        for (at, new) in [
            ("src/a", "src/a/b/B.java"),
            ("src/a/b", "src/a/b/c/C.java"),
            ("new", "new/d/D.java"),
        ] {
            if folder == dir.join(at) && !dir.join(new).exists() {
                write(&dir, new, "class Made {}");
                made += 1;
            }
        }
        assert!(made <= 3);
    }));
    rig.settle();
    assert_eq!(rig.watched(), ["", "src", "src/a", "src/a/b", "src/a/b/c"]);
    assert_eq!(rig.class("src/a/b/c/C.java").unwrap(), "Made");
    rig.told();

    std::fs::create_dir(rig.dir.join("new")).unwrap();
    rig.report(FOLDER_MADE, "new");
    rig.settle();
    assert_eq!(rig.class("new/d/D.java").unwrap(), "Made");
    assert!(rig.watched().contains(&"new/d".to_owned()));
    assert_eq!(rig.refreshed(), [["new", "new/d"]]);
}

#[test]
fn a_renamed_folder_takes_its_files_along() {
    for system in [linux(), macos()] {
        let name = if system.trees { "rename-mac" } else { "rename" };
        let mut rig = Rig::started(name, &["src/old/x/A.java", "B.java"], system);
        std::fs::rename(rig.dir.join("src/old"), rig.dir.join("src/new")).unwrap();
        rig.report(RENAMED, "src/old");
        rig.report(RENAMED, "src/new");
        // Not a folder, never was one, and no pack claims it.
        write(&rig.dir, "notes.txt", "");
        rig.report(RENAMED, "notes.txt");
        rig.report(RENAMED, "notes.txt~");
        rig.settle();
        assert_eq!(rig.class("src/old/x/A.java"), None);
        assert_eq!(rig.class("src/new/x/A.java").unwrap(), "First");
        let told = rig.refreshed();
        assert_eq!(told.len(), 1);
        assert!(
            !told[0].iter().any(|path| path.contains("notes")),
            "{told:?}"
        );

        // One that is replaced is watched again.
        std::fs::remove_dir_all(rig.dir.join("src/new")).unwrap();
        write(&rig.dir, "src/new/x/A.java", "class Again {}");
        rig.system.lock().unwrap().watched.clear();
        rig.report(EventKind::Remove(RemoveKind::Folder), "src/new");
        rig.report(FOLDER_MADE, "src/new");
        rig.settle();
        assert_eq!(rig.class("src/new/x/A.java").unwrap(), "Again");
        if !rig.system.lock().unwrap().trees {
            assert_eq!(rig.watched(), ["src/new", "src/new/x"]);
        }
    }
}

#[test]
fn past_the_limit_it_falls_back_and_says_so_once() {
    let files: Vec<_> = (0..40).map(|i| format!("d{i}/A.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let system = System {
        limit: Some(20),
        ..linux()
    };
    let mut rig = Rig::new("limit", &files, system);
    rig.settle();
    let events = rig.told();
    let [
        Event::RefsChanged(_),
        Event::Limited { reason },
        Event::Refreshed { .. },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert!(reason.contains("fs.inotify.max_user_watches"), "{reason}");
    assert_eq!(rig.watched(), [""], "the others are given back");
    assert_eq!(rig.class("d7/A.java").unwrap(), "First");

    // An edit is not seen. Once it is staged, everything is read.
    write(&rig.dir, "d7/A.java", "class Edited {}");
    assert_eq!(rig.worker.step(), None);
    git(&rig.dir, &["add", "-A"]);
    rig.report(RENAMED, ".git/index");
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    assert_eq!(rig.class("d7/A.java").unwrap(), "Edited");

    // An index written again with the same content is not a reason.
    rig.report(RENAMED, ".git/index");
    rig.settle();
    assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);

    // `.arch` is watched as soon as it is there.
    write(&rig.dir, ".arch/config.json", "{}");
    rig.report(FOLDER_MADE, ".arch");
    rig.settle();
    assert_eq!(rig.watched(), ["", ".arch"]);
    assert_eq!(rig.refreshed(), [[".arch"]]);

    // After a failure it is tried in full again, and not told again.
    rig.shared
        .note(Err(notify::Error::generic("gone wrong")), rig.now());
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    assert_eq!(rig.system.lock().unwrap().open, 1);
}

#[test]
fn a_failed_fallback_says_so() {
    let system = System {
        limit: Some(2),
        ..linux()
    };
    let mut rig = Rig::new("no-fallback", &["a/A.java"], system);
    rig.settle();
    let events = rig.told();
    // What there is now is read all the same.
    let [
        Event::Failed(Failure::Watching(why)),
        Event::RefsChanged(_),
        Event::Refreshed { .. },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert!(why.contains("not even git's own files"), "{why}");
    assert_eq!(rig.class("a/A.java").unwrap(), "First");
    assert_eq!(rig.system.lock().unwrap().open, 0);

    // A refresh tries again, and says so again when it is no use.
    write(&rig.dir, "a/A.java", "class Second {}");
    rig.shared.ask();
    rig.settle();
    let events = rig.told();
    assert!(
        matches!(
            &events[..],
            [Event::Failed(Failure::Watching(_)), Event::Refreshed { .. }]
        ),
        "{events:?}"
    );
    assert_eq!(rig.class("a/A.java").unwrap(), "Second");
    rig.system.lock().unwrap().limit = None;
    rig.shared.ask();
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    rig.save("a/A.java", "Third");
    rig.settle();
    assert_eq!(rig.refreshed(), [["a/A.java"]]);
}

#[test]
fn watching_that_fails_is_set_up_again_once() {
    let mut rig = Rig::started("broken", &["A.java"], linux());
    let away = rig.dir.with_file_name("away");
    // Reported, and not so: an event can be about a time before the watching began.
    rig.report(EventKind::Remove(RemoveKind::Folder), "");
    rig.settle();
    assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);

    // Away for a moment, with a change that nobody reports.
    std::fs::rename(&rig.dir, &away).unwrap();
    rig.report(RENAMED, "");
    let back = rig.worker.step().unwrap();
    assert_eq!(rig.system.lock().unwrap().open, 0);
    std::fs::rename(&away, &rig.dir).unwrap();
    write(&rig.dir, "A.java", "class Moved {}");
    rig.pass(back - rig.now());
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    assert_eq!(rig.class("A.java").unwrap(), "Moved");

    // Away for good. The system reports only that a file changed, which no longer has its old path.
    rig.pass(ms(61_000));
    std::fs::rename(&rig.dir, &away).unwrap();
    rig.report(WRITTEN, "A.java");
    rig.settle();
    assert_eq!(rig.class("A.java").unwrap(), "Moved", "nothing was deleted");
    let events = rig.told();
    assert!(
        matches!(&events[..], [Event::Failed(Failure::Watching(_))]),
        "{events:?}"
    );
    std::fs::rename(&away, &rig.dir).unwrap();
    rig.shared.ask();
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
}

#[test]
fn a_change_during_a_run_is_not_lost() {
    let mut rig = Rig::started("during", &["A.java", "B.java", "C.java"], linux());
    rig.save("A.java", "Saved");
    // While the first change is being told, a file is saved, and the same file again.
    let (shared, dir, now) = (rig.shared.clone(), rig.dir.clone(), rig.now.clone());
    let events = rig.events.clone();
    let mut saves = vec![("B.java", "class B1 {}"), ("A.java", "class A2 {}")];
    rig.worker.on_event(Box::new(move |event| {
        if let Some((path, content)) = saves.pop() {
            write(&dir, path, content);
            let event = notify::Event::new(WRITTEN).add_path(dir.join(path));
            shared.note(Ok(event), *now.lock().unwrap());
        }
        events.lock().unwrap().push(event);
    }));
    rig.settle();
    assert_eq!(rig.refreshed(), [["A.java"], ["A.java"], ["B.java"]]);
    assert_eq!(rig.class("A.java").unwrap(), "A2");
    assert_eq!(rig.class("B.java").unwrap(), "B1");
}

#[test]
fn ignored_folders_are_dropped_until_they_are_not_ignored() {
    for system in [linux(), macos()] {
        let name = if system.trees {
            "ignored-mac"
        } else {
            "ignored"
        };
        let mut rig = Rig::new(name, &["src/A.java"], system);
        write(&rig.dir, ".gitignore", "out/\n");
        write(&rig.dir, "out/gen/G.java", "class First {}");
        rig.settle();
        rig.told();
        assert_eq!(rig.class("out/gen/G.java"), None);
        rig.save("out/gen/G.java", "Second");
        assert_eq!(rig.worker.step(), None, "it does not even wake the thread");

        // A build that makes its folder anew, and one that is new.
        write(&rig.dir, "src/out/H.java", "class H {}");
        for made in ["out", "src/out"] {
            rig.report(EventKind::Remove(RemoveKind::Folder), made);
            rig.report(FOLDER_MADE, made);
            rig.report(FOLDER_MADE, &format!("{made}/gen"));
        }
        rig.settle();
        assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);
        rig.report(WRITTEN, "src/out/H.java");
        assert_eq!(rig.worker.step(), None);

        // The rule goes. The edits made meanwhile were never reported.
        write(&rig.dir, ".gitignore", "");
        rig.report(WRITTEN, ".gitignore");
        rig.settle();
        assert_eq!(rig.refreshed(), [["*"]]);
        assert_eq!(rig.class("out/gen/G.java").unwrap(), "Second");
        rig.save("out/gen/G.java", "Third");
        rig.settle();
        assert_eq!(rig.refreshed(), [["out/gen/G.java"]]);

        // It comes back, and goes again before the run that would have seen it.
        write(&rig.dir, ".gitignore", "out/\n");
        rig.report(WRITTEN, ".gitignore");
        rig.settle();
        assert_eq!(rig.class("out/gen/G.java"), None);
        rig.told();
    }
}

#[test]
fn a_run_that_git_ends_is_made_up_for() {
    let mut rig = Rig::new("git-ends", &["src/A.java"], macos());
    write(&rig.dir, "gen/G.java", "class First {}");
    rig.settle();
    rig.told();
    assert_eq!(rig.class("gen/G.java").unwrap(), "First");
    write(&rig.dir, ".gitignore", "gen/\n");
    rig.report(MADE, ".gitignore");
    rig.save("src/A.java", "Saved");
    // git begins to write once the folder is known to be ignored, and before the list is updated.
    let (shared, lock) = (rig.shared.clone(), rig.dir.join(".git/index.lock"));
    let begins = lock.clone();
    *rig.on_clock.lock().unwrap() = Some(Box::new(move || {
        if shared.state().ignored.contains("gen") && !begins.exists() {
            std::fs::write(&begins, "").unwrap();
        }
    }));
    rig.pass(ms(200));
    rig.worker.step();
    *rig.on_clock.lock().unwrap() = None;
    assert!(lock.exists());
    assert_eq!(
        rig.refreshed(),
        [] as [Vec<String>; 0],
        "nothing is read while git writes"
    );
    assert_eq!(rig.class("src/A.java").unwrap(), "First");

    // An edit in the folder, which is dropped, and then the rule is gone again.
    rig.save("gen/G.java", "Second");
    std::fs::remove_file(rig.dir.join(".gitignore")).unwrap();
    rig.report(REMOVED, ".gitignore");
    std::fs::remove_file(&lock).unwrap();
    rig.report(REMOVED, ".git/index.lock");
    rig.settle();
    assert_eq!(rig.class("gen/G.java").unwrap(), "Second");
    assert_eq!(rig.class("src/A.java").unwrap(), "Saved");
}

#[test]
fn a_plan_that_met_git_is_made_again() {
    let mut rig = Rig::started("git-plans", &["A.java"], linux());
    write(&rig.dir, "new/N.java", "class N {}");
    let (new, lock) = (rig.dir.join("new"), rig.dir.join(".git/index.lock"));
    let begins = lock.clone();
    rig.system.lock().unwrap().before = Some(Box::new(move |folder| {
        if folder == new {
            std::fs::write(&begins, "").unwrap();
        }
    }));
    rig.report(FOLDER_MADE, "new");
    rig.pass(ms(200));
    rig.worker.step();
    assert!(lock.exists());
    assert_eq!(rig.class("new/N.java"), None);
    rig.system.lock().unwrap().before = None;
    std::fs::remove_file(&lock).unwrap();
    rig.report(REMOVED, ".git/index.lock");
    rig.settle();
    assert_eq!(rig.refreshed(), [["new"]]);
    assert_eq!(rig.class("new/N.java").unwrap(), "N");
}

#[test]
fn a_folder_that_is_ignored_for_a_while_is_watched_again() {
    let mut rig = Rig::new("ignored-while", &["src/A.java"], linux());
    write(&rig.dir, "gen/api/X.java", "class One {}");
    rig.settle();
    write(&rig.dir, ".gitignore", "gen/\n");
    rig.report(MADE, ".gitignore");
    rig.settle();
    assert_eq!(rig.watched(), ["", "src"], "its watches are given back");
    std::fs::remove_file(rig.dir.join(".gitignore")).unwrap();
    rig.report(REMOVED, ".gitignore");
    rig.settle();
    assert_eq!(rig.watched(), ["", "gen", "gen/api", "src"]);
    assert_eq!(rig.class("gen/api/X.java").unwrap(), "One");
}

#[test]
fn a_changed_index_matters_only_when_it_tracks_other_files() {
    let mut rig = Rig::new("tracked", &["src/A.java"], linux());
    write(&rig.dir, ".gitignore", "out/\n");
    write(&rig.dir, "out/G.java", "class G {}");
    rig.settle();
    rig.told();
    rig.save("src/A.java", "Staged");
    rig.settle();
    rig.told();
    git(&rig.dir, &["add", "src/A.java"]);
    rig.report(RENAMED, ".git/index");
    rig.settle();
    assert_eq!(rig.refreshed(), [] as [Vec<String>; 0]);

    git(&rig.dir, &["add", "-f", "out/G.java"]);
    rig.report(RENAMED, ".git/index");
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    assert_eq!(rig.class("out/G.java").unwrap(), "G");
    assert!(rig.watched().contains(&"out".to_owned()));
}

#[test]
fn refs_are_told_when_they_change() {
    let mut rig = Rig::started("refs", &["A.java"], linux());
    let mut change = |args: &[&str], paths: &[&str]| {
        git(&rig.dir, args);
        for path in paths {
            rig.report(RENAMED, path);
        }
        rig.settle();
        let mut events = rig.told();
        assert!(events.len() < 2, "{events:?}");
        events.pop().map(|event| match event {
            Event::RefsChanged(refs) => refs,
            other => panic!("{other:?}"),
        })
    };
    let refs = change(
        &["commit", "-q", "--allow-empty", "-m", "elsewhere"],
        &[".git/refs/heads/main", ".git/COMMIT_EDITMSG", ".git/index"],
    );
    let main = refs.expect("a commit").local.remove(0).target;
    let refs = change(&["tag", "v1"], &[".git/refs/tags/v1"]).expect("a tag");
    assert_eq!((refs.tags.len(), refs.tags[0].target), (1, main));
    let packed = &[".git/packed-refs", ".git/refs/tags"];
    assert_eq!(change(&["pack-refs", "--all"], packed), None);
    let refs = change(&["checkout", "-q", "--detach"], &[".git/HEAD"]);
    let head = refs.expect("another head").head;
    assert_eq!(head, arch_core::git_reader::Head::Detached(main));
    let lock = &[
        ".git/refs/heads/x.lock",
        ".git/objects/aa",
        ".git/HEAD.lock",
    ];
    assert_eq!(change(&["branch", "x"], lock), None, "not told of locks");
}

#[test]
fn lost_events_lead_to_a_full_run() {
    let mut rig = Rig::started("lost", &["src/A.java", "lib/B.java"], macos());
    for file in ["src/A.java", "lib/B.java"] {
        write(&rig.dir, file, "class Unseen {}");
    }
    let lost = |path: Option<&str>| {
        let event = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
        path.map_or(event.clone(), |path| event.add_path(rig.dir.join(path)))
    };
    // In one folder, as macOS can tell.
    let (one, all) = (lost(Some("src")), lost(None));
    rig.shared.note(Ok(one), rig.now());
    rig.settle();
    assert_eq!(rig.refreshed(), [["src"]]);
    assert_eq!(rig.class("src/A.java").unwrap(), "Unseen");
    assert_eq!(rig.class("lib/B.java").unwrap(), "First");
    rig.shared.note(Ok(all), rig.now());
    rig.settle();
    assert_eq!(rig.refreshed(), [["*"]]);
    assert_eq!(rig.class("lib/B.java").unwrap(), "Unseen");
}

#[test]
fn runs_rest_four_times_as_long_as_they_take() {
    let mut rig = Rig::started("rest", &["A.java", "B.java"], linux());
    // Every look at the clock takes a while, so a run takes some: more than the quiet that ends a
    // burst, and too little for the longest rest.
    *rig.tick.lock().unwrap() = ms(160);
    rig.save("A.java", "One");
    let mut busy = Duration::ZERO;
    let start = rig.now();
    for n in 0..20 {
        let before = rig.now();
        let next = rig.worker.step().unwrap_or_else(|| rig.now());
        busy += rig.now() - before;
        rig.pass(next.saturating_duration_since(rig.now()));
        rig.save("A.java", &format!("N{n}"));
    }
    let share = busy.as_secs_f64() / (rig.now() - start).as_secs_f64();
    assert!(rig.refreshed().len() > 5);
    // A step that only finds that it is too early takes time here too.
    assert!(share < 0.4, "busy for {share} of the time");
}

/// What a run was about. Each kind has a rest of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    SomeFiles,
    AllFiles,
    Refs,
}

impl Kind {
    /// Makes a change that leads to a run of this kind.
    fn change(self, rig: &Rig, n: usize) {
        match self {
            Kind::SomeFiles => rig.save("A.java", &format!("N{n}")),
            Kind::AllFiles => {
                let lost = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
                rig.shared.note(Ok(lost), rig.now());
            }
            Kind::Refs => {
                git(&rig.dir, &["tag", &format!("v{n}")]);
                rig.report(RENAMED, &format!(".git/refs/tags/v{n}"));
            }
        }
    }

    /// Lets time pass until a run of this kind is over, the only one that tells anything.
    fn run(self, rig: &mut Rig) {
        for _ in 0..20 {
            let next = rig.worker.step();
            let ran = rig.told().into_iter().map(|event| match event {
                Event::Refreshed { changed, .. } => match changed {
                    Changed::Paths(_) => Kind::SomeFiles,
                    Changed::Everything => Kind::AllFiles,
                },
                Event::RefsChanged(_) => Kind::Refs,
                other => panic!("unexpected: {other:?}"),
            });
            let ran: Vec<_> = ran.collect();
            if !ran.is_empty() {
                assert_eq!(ran, [self]);
                return;
            }
            let next = next.expect("a change is pending");
            rig.pass(next.saturating_duration_since(rig.now()));
        }
        panic!("no run: {self:?}");
    }
}

#[test]
fn a_rest_is_at_most_five_seconds() {
    let mut rig = Rig::started("longest-rest", &["A.java", "B.java"], linux());
    let mut n = 0;
    // The time between a run that looks at the clock every `tick` and the next one of its kind, for
    // which a change is waiting all the while.
    let mut rest = |kind: Kind, tick| {
        n += 2;
        *rig.tick.lock().unwrap() = tick;
        kind.change(&rig, n);
        kind.run(&mut rig);
        *rig.tick.lock().unwrap() = Duration::ZERO;
        let end = rig.now();
        kind.change(&rig, n + 1);
        kind.run(&mut rig);
        rig.now() - end
    };
    for kind in [Kind::SomeFiles, Kind::AllFiles, Kind::Refs] {
        // Reading the refs is one tick long, the other runs are longer.
        let short = rest(kind, ms(100));
        if kind == Kind::Refs {
            assert_eq!(short, ms(400));
        }
        assert!(short >= ms(400), "{kind:?}: {short:?} after a short run");
        assert!(short < ms(5_000), "{kind:?}: {short:?} after a short run");
        assert_eq!(rest(kind, ms(10_000)), ms(5_000), "{kind:?}");
        assert_eq!(rest(kind, ms(600_000)), ms(5_000), "{kind:?}");
    }
}

#[test]
fn an_unreadable_file_is_tried_again_and_then_told() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut rig = Rig::started("unreadable", &["A.java", "B.java"], linux());
    let file = rig.dir.join("A.java");
    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&file, mode).unwrap();
    };
    rig.save("A.java", "Hidden");
    mode(0o000);
    if std::fs::read(&file).is_ok() {
        eprintln!("skipped: this user may read every file");
        return;
    }
    rig.save("B.java", "Seen");
    let start = rig.now();
    rig.settle();
    let mut events = rig.told();
    let Some(Event::Failed(Failure::Unreadable(paths))) = events.pop() else {
        panic!("{events:?}");
    };
    assert_eq!(paths, ["A.java"]);
    assert_eq!(
        events.len(),
        4,
        "the first run, and one after 1, 5 and 30 s"
    );
    assert_eq!(rig.now() - start, ms(150 + 36_000));
    assert_eq!(rig.class("A.java").unwrap(), "First", "it keeps its row");
    assert_eq!(rig.class("B.java").unwrap(), "Seen");

    mode(0o644);
    let changed = EventKind::Modify(ModifyKind::Metadata(notify::event::MetadataKind::Any));
    rig.report(changed, "A.java");
    rig.settle();
    assert_eq!(rig.refreshed(), [["A.java"]]);
    assert_eq!(rig.class("A.java").unwrap(), "Hidden");
}

#[test]
fn more_unreadable_files_than_one_run_opens_come_to_an_end() {
    use std::os::unix::fs::PermissionsExt as _;

    let files: Vec<_> = (0..3 * STEPS).map(|n| format!("src/F{n}.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let mut rig = Rig::started("many-unreadable", &files, linux());
    for file in &files {
        let mode = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(rig.dir.join(file), mode).unwrap();
        rig.report(WRITTEN, file);
    }
    if std::fs::read(rig.dir.join(files[0])).is_ok() {
        eprintln!("skipped: this user may read every file");
        return;
    }
    rig.settle();
    let given_up = |event| match event {
        Event::Failed(Failure::Unreadable(paths)) => paths.len(),
        Event::Refreshed { .. } => 0,
        other => panic!("{other:?}"),
    };
    let told: usize = rig.told().into_iter().map(given_up).sum();
    assert_eq!(told, files.len(), "each is told once");
}

#[test]
fn refs_that_never_rest_do_not_hold_up_files() {
    let mut rig = Rig::started("busy-refs", &["A.java"], linux());
    *rig.tick.lock().unwrap() = ms(100);
    rig.save("A.java", "Saved");
    let start = rig.now();
    while rig.class("A.java").unwrap() != "Saved" {
        assert!(
            rig.now() - start < ms(20_000),
            "the file has to wait for ever"
        );
        rig.report(RENAMED, ".git/refs/heads/main");
        let next = rig.worker.step().unwrap_or(rig.now());
        rig.pass(next.saturating_duration_since(rig.now()));
    }
}

#[test]
fn folders_that_add_up_to_too_many_are_too_many() {
    let files: Vec<_> = (0..40).map(|n| format!("a/d{n}/A.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let mut rig = Rig::started("add-up", &files, linux());
    for n in 0..40 {
        write(&rig.dir, &format!("b/d{n}/B.java"), "class B {}");
    }
    rig.report(FOLDER_MADE, "b");
    rig.settle();
    let events = rig.told();
    assert!(
        matches!(
            &events[..],
            [Event::Limited { .. }, Event::Refreshed { .. }]
        ),
        "{events:?}"
    );
    assert_eq!(rig.watched(), [""]);
    assert_eq!(rig.class("b/d7/B.java").unwrap(), "B");
}

#[test]
fn in_the_fallback_a_linked_arch_folder_is_not_followed() {
    let files: Vec<_> = (0..40).map(|n| format!("d{n}/A.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let system = System {
        limit: Some(12),
        ..linux()
    };
    let mut rig = Rig::new("arch-link", &files, system);
    let outside = rig.dir.with_file_name("outside");
    std::fs::create_dir_all(outside.join("private")).unwrap();
    std::os::unix::fs::symlink(&outside, rig.dir.join(".arch")).unwrap();
    rig.settle();
    assert_eq!(rig.watched(), [""]);
    rig.told();

    // A real one with more folders than there is room for costs git's own files nothing.
    std::fs::remove_file(rig.dir.join(".arch")).unwrap();
    for n in 0..40 {
        write(&rig.dir, &format!(".arch/f{n}/x.json"), "{}");
    }
    rig.report(FOLDER_MADE, ".arch");
    rig.settle();
    assert_eq!(rig.refreshed().len(), 1);
    let system = rig.system.lock().unwrap();
    assert!(system.watched.contains(&rig.dir.join(".git/refs")));
    assert!(system.watched.contains(&rig.dir.join(".arch")));
}

#[test]
fn a_git_that_writes_again_and_again_is_told() {
    let mut rig = Rig::started("again-and-again", &["A.java"], macos());
    rig.save("A.java", "Saved");
    // Its lock comes and goes at every look.
    let shared = rig.shared.clone();
    let lock = rig.dir.join(".git/index.lock");
    *rig.on_clock.lock().unwrap() = Some(Box::new(move || {
        let event = notify::Event::new(MADE).add_path(lock.clone());
        shared.note(Ok(event), Instant::now());
    }));
    let start = rig.now();
    while rig.now() - start < ms(300_000) {
        let next = rig.worker.step().unwrap();
        rig.pass(next.saturating_duration_since(rig.now()));
    }
    let events = rig.told();
    assert!(
        matches!(&events[..], [Event::WaitingForGit { .. }]),
        "{events:?}"
    );
    *rig.on_clock.lock().unwrap() = None;
    rig.settle();
    assert_eq!(rig.class("A.java").unwrap(), "Saved");
}

#[test]
fn a_git_that_meets_every_plan_is_told() {
    let mut rig = Rig::started("every-plan", &["A.java"], linux());
    write(&rig.dir, "new/N.java", "class N {}");
    // Its lock comes and goes each time the new folder is about to be watched.
    let (shared, now) = (rig.shared.clone(), rig.now.clone());
    let (new, lock) = (rig.dir.join("new"), rig.dir.join(".git/index.lock"));
    rig.system.lock().unwrap().before = Some(Box::new(move |folder| {
        if folder == new {
            let event = notify::Event::new(MADE).add_path(lock.clone());
            shared.note(Ok(event), *now.lock().unwrap());
        }
    }));
    rig.report(FOLDER_MADE, "new");
    let start = rig.now();
    let mut steps = 0;
    while rig.now() - start < ms(300_000) {
        let next = rig.worker.step().unwrap();
        rig.pass(next.saturating_duration_since(rig.now()));
        steps += 1;
    }
    assert!(steps < 100, "{steps} steps");
    let events = rig.told();
    assert!(
        matches!(&events[..], [Event::WaitingForGit { .. }]),
        "{events:?}"
    );
    rig.system.lock().unwrap().before = None;
    rig.settle();
    assert_eq!(rig.class("new/N.java").unwrap(), "N");
}

#[test]
fn what_git_held_up_is_not_lost_beside_a_folder_at_fault() {
    let mut rig = Rig::started("mixed", &["a/A.java", "b/B.java"], linux());
    write(&rig.dir, "a/.gitignore", &"x\n".repeat(600 << 10));
    git(&rig.dir, &["add", "-A"]);
    rig.report(MADE, "a/.gitignore");
    rig.settle();
    assert_eq!(rig.told().len(), 1, "it cannot be read");

    write(&rig.dir, "new/N.java", "class N {}");
    let (shared, now) = (rig.shared.clone(), rig.now.clone());
    let (new, lock) = (rig.dir.join("new"), rig.dir.join(".git/index.lock"));
    rig.system.lock().unwrap().before = Some(Box::new(move |folder| {
        if folder == new {
            let event = notify::Event::new(MADE).add_path(lock.clone());
            shared.note(Ok(event), *now.lock().unwrap());
        }
    }));
    rig.report(FOLDER_MADE, "new");
    let start = rig.now();
    while rig.now() - start < ms(20_000) {
        let next = rig.worker.step().unwrap();
        rig.pass(next.saturating_duration_since(rig.now()));
    }
    rig.system.lock().unwrap().before = None;
    rig.settle();
    assert_eq!(rig.class("new/N.java").unwrap(), "N");
}

#[test]
fn what_cannot_be_read_does_not_hold_up_the_rest() {
    let mut rig = Rig::started("set-aside", &["a/A.java", "b/B.java"], linux());
    write(&rig.dir, "a/.gitignore", &"x\n".repeat(600 << 10));
    git(&rig.dir, &["add", "-A"]);
    rig.report(MADE, "a/.gitignore");
    rig.report(RENAMED, ".git/index");
    rig.save("a/A.java", "Behind");
    rig.settle();
    let events = rig.told();
    let [Event::Failed(failure @ Failure::Reading(_))] = &events[..] else {
        panic!("{events:?}");
    };
    assert!(failure.to_string().contains("a/.gitignore"), "{failure}");
    for n in 0..3 {
        rig.save("b/B.java", &format!("B{n}"));
        rig.settle();
        assert_eq!(rig.refreshed(), [["b/B.java"]]);
    }
    // Also when something comes with it that is a reason to try the other again.
    for class in ["Edited", "Staged"] {
        rig.save("b/B.java", class);
        rig.report(RENAMED, ".git/index");
        rig.settle();
        assert_eq!(rig.class("b/B.java").unwrap(), class);
        assert_eq!(rig.refreshed(), [["b/B.java"]], "the failure is told once");
    }
    rig.save("b/B.java", "Beside");
    rig.report(WRITTEN, "a/.gitignore");
    rig.settle();
    assert_eq!(rig.class("b/B.java").unwrap(), "Beside");
    rig.told();

    // Also a change to the folder at fault itself.
    rig.save("b/B.java", "Apart");
    rig.report(FOLDER_MADE, "a");
    rig.settle();
    assert_eq!(rig.class("b/B.java").unwrap(), "Apart");
    rig.told();

    // Put right and wrong again before what was set aside had its turn: that is told anew.
    let bad = std::fs::read_to_string(rig.dir.join("a/.gitignore")).unwrap();
    write(&rig.dir, "a/.gitignore", "x\n");
    rig.report(WRITTEN, "a/.gitignore");
    rig.pass(ms(60_000));
    rig.worker.step();
    assert_eq!(rig.refreshed(), [["*"]]);
    write(&rig.dir, "a/.gitignore", &bad);
    rig.report(WRITTEN, "a/.gitignore");
    rig.settle();
    let events = rig.told();
    assert!(
        matches!(&events[..], [Event::Failed(Failure::Reading(_))]),
        "{events:?}"
    );

    // Fixed: what was set aside is made up for.
    write(&rig.dir, "a/.gitignore", "x\n");
    rig.report(WRITTEN, "a/.gitignore");
    rig.settle();
    assert_eq!(
        rig.refreshed(),
        [["*"], ["*"]],
        "the rule, and then the rest"
    );
    assert_eq!(rig.class("a/A.java").unwrap(), "Behind");
    assert_eq!(rig.worker.step(), None);
}

#[test]
fn a_repository_inside_is_left_out_while_it_is_one() {
    let mut rig = Rig::started("nested", &["A.java"], linux());
    write(&rig.dir, "lib/L.java", "class L {}");
    rig.report(FOLDER_MADE, "lib");
    rig.settle();
    assert_eq!(rig.class("lib/L.java").unwrap(), "L");
    git(&rig.dir, &["init", "-q", "--object-format=sha1", "lib"]);
    rig.report(FOLDER_MADE, "lib/.git");
    rig.settle();
    assert_eq!(rig.class("lib/L.java"), None);
    assert!(
        rig.system
            .lock()
            .unwrap()
            .watched
            .contains(&rig.dir.join("lib/.git"))
    );
    rig.told();
    rig.report(WRITTEN, "lib/.git/index");
    rig.report(MADE, "lib/.git/objects/aa/bb");
    // Its own files are not listed, so what happens to them wakes nobody.
    rig.save("lib/L.java", "Inside");
    assert_eq!(rig.worker.step(), None);
    // One that is a file counts when it is filled.
    std::fs::remove_dir_all(rig.dir.join("lib/.git")).unwrap();
    std::fs::write(rig.dir.join("lib/.git"), "").unwrap();
    rig.report(EventKind::Remove(RemoveKind::Folder), "lib/.git");
    rig.settle();
    assert_eq!(rig.class("lib/L.java").unwrap(), "Inside");
    git(
        &rig.dir,
        &["init", "-q", "--object-format=sha1", "../other"],
    );
    std::fs::write(rig.dir.join("lib/.git"), "gitdir: ../../other/.git\n").unwrap();
    rig.report(WRITTEN, "lib/.git");
    rig.settle();
    assert_eq!(rig.class("lib/L.java"), None);
    std::fs::remove_file(rig.dir.join("lib/.git")).unwrap();
    rig.report(EventKind::Remove(RemoveKind::Folder), "lib/.git");
    rig.settle();
    assert_eq!(rig.class("lib/L.java").unwrap(), "Inside");
}

#[test]
fn a_deleted_file_leaves_and_nothing_runs_after_the_end() {
    let mut rig = Rig::started("end", &["A.java", "B.java"], macos());
    std::fs::remove_file(rig.dir.join("A.java")).unwrap();
    rig.report(REMOVED, "A.java");
    rig.settle();
    assert_eq!(rig.class("A.java"), None);
    rig.told();
    rig.save("B.java", "Late");
    rig.pass(ms(200));
    rig.shared.stop();
    rig.worker.step();
    assert!(rig.told().is_empty());
    assert_eq!(rig.class("B.java").unwrap(), "First");
}
