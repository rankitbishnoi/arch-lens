//! Several processes on one index: the check beside indexing, two checks at once, a rebuild
//! seen from another process, and old generations deleted only once no process holds them.
//!
//! Each child is this test binary run again with one test, `child`, which does what the
//! `ARCH_LENS_TEST_CHILD_ROLE` variable says on the folder in `ARCH_LENS_TEST_CHILD_FOLDER`.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arch_core::git_reader::PathFilter;
use arch_core::index::{CheckOutcome, Index, IndexError, IndexOptions, Phase};
use support::index::{
    branch, checkpoint, edit_bytes, folder, generation, index, open, raw, registry,
};
use support::{commit_all, git, init, write};

const MAIN: &str = "refs/heads/main";
const CHILD_FOLDER: &str = "ARCH_LENS_TEST_CHILD_FOLDER";
const CHILD_ROLE: &str = "ARCH_LENS_TEST_CHILD_ROLE";

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// Waits for a line `go` on standard input; `false` at its end.
fn wait_for_go() -> bool {
    let mut line = String::new();
    loop {
        line.clear();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            return false;
        }
        if line.trim() == "go" {
            return true;
        }
    }
}

fn say(line: impl std::fmt::Display) {
    println!("{line}");
    std::io::stdout().flush().unwrap();
}

fn kind<T>(result: &Result<T, IndexError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(IndexError::Rebuilt { .. }) => "rebuilt",
        Err(IndexError::RebuildWaiting { .. }) => "waiting",
        Err(IndexError::Damaged { .. }) => "damaged",
        Err(_) => "error",
    }
}

/// Not a test on its own: the body of each child process.
#[test]
fn child() {
    let (Some(at), Ok(role)) = (std::env::var_os(CHILD_FOLDER), std::env::var(CHILD_ROLE)) else {
        return;
    };
    let at = PathBuf::from(at);
    match role.as_str() {
        // Checks with a long pause inside the check's read; says `ready` just before.
        "check-paused" => {
            let options = IndexOptions::default().with_check_pause(Duration::from_secs(2));
            let mut idx = Index::open_with(&at, options).unwrap();
            say("ready");
            let outcome = idx.check().unwrap();
            say(format!("outcome {outcome:?}"));
        }
        // On `go`, checks with a pause, and says when the check started and ended.
        "check-timed" | "check-damaged" => {
            let options = IndexOptions::default().with_check_pause(Duration::from_millis(1500));
            let mut idx = Index::open_with(&at, options).unwrap();
            say("ready");
            assert!(wait_for_go());
            let start = now_ms();
            let outcome = idx.check();
            let end = now_ms();
            let what = match &outcome {
                Ok(CheckOutcome::Clean) => "clean",
                Ok(CheckOutcome::Rebuilt { .. }) => "rebuilt-here",
                Ok(_) => "other",
                Err(_) => kind(&outcome),
            };
            say(format!("check {start} {end} {what}"));
        }
        // Opens the index and holds it until its input ends.
        "hold" => {
            let mut idx = Index::open(&at).unwrap();
            idx.lists().unwrap();
            say("ready");
            while wait_for_go() {}
            drop(idx);
        }
        // Opens the index now; on `go`, queries twice and says what each gave.
        "query" => {
            let mut idx = Index::open(&at).unwrap();
            assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
            say("ready");
            assert!(wait_for_go());
            let first = idx.symbol_by_id(MAIN, "t:Alpha", 10);
            let generation = idx.generation();
            let second = idx.symbol_by_id(MAIN, "t:Alpha", 10).map(|f| f.len());
            say(format!(
                "first {} generation {generation} second {second:?}",
                kind(&first)
            ));
        }
        other => panic!("unknown role {other}"),
    }
}

/// The children, killed if the test ends early.
struct Children(Vec<(Child, BufReader<ChildStdout>)>);

impl Drop for Children {
    fn drop(&mut self) {
        for (child, _) in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Children {
    /// Starts a child with `role` on `at` and waits for its `ready`.
    fn start(&mut self, at: &Path, role: &str) -> usize {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["child", "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_FOLDER, at)
            .env(CHILD_ROLE, role)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        self.0.push((child, out));
        let n = self.0.len() - 1;
        self.line_with(n, "ready");
        n
    }

    /// Reads child `n`'s output until a line holding `word`, and returns that line.
    fn line_with(&mut self, n: usize, word: &str) -> String {
        let out = &mut self.0[n].1;
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(
                out.read_line(&mut line).unwrap(),
                0,
                "child {n} ended early"
            );
            if line.contains(word) {
                return line.trim().to_owned();
            }
        }
    }

    fn send(&mut self, n: usize, line: &str) {
        let stdin = self.0[n].0.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    /// Ends child `n`'s input and waits for it to exit cleanly.
    fn finish(&mut self, n: usize) {
        drop(self.0[n].0.stdin.take());
        assert!(self.0[n].0.wait().unwrap().success(), "child {n} failed");
    }
}

/// Waits, for up to 30 s, until another holder has the indexing lock in `at`.
fn wait_for_indexing_lock_holder(at: &Path) {
    let lock = std::fs::File::options()
        .read(true)
        .write(true)
        .open(at.join("index-v4.indexing.lock"))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match lock.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => return,
            Ok(()) => lock.unlock().unwrap(),
            Err(std::fs::TryLockError::Error(e)) => panic!("{e}"),
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the check never took the lock"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A repository with a `main` branch, indexed into `at`.
fn indexed(name: &str, at: &Path) -> PathBuf {
    let dir = init(name);
    write(&dir, "a.toy", "type t:Alpha Alpha pub 1\n");
    write(&dir, "b.toy", "type t:Beta Beta pub 1\n");
    commit_all(&dir, "base");
    index(&mut Index::open(at).unwrap(), &open(&dir), &branch("main"));
    dir
}

#[test]
fn a_check_never_holds_back_an_indexing_checkpoint() {
    let at = folder("processes-check-checkpoint");
    let dir = indexed("processes-check-checkpoint", &at);
    // A second branch with files of its own, for a run that commits and checkpoints.
    git(&dir, &["checkout", "-q", "-b", "other"]);
    support::index::many_files(&dir, "o", 30, "other");
    commit_all(&dir, "other");
    let mut children = Children(Vec::new());
    let n = children.start(&at, "check-paused");
    // Wait until the check holds the indexing lock (shared), however slow the child is to get
    // there; it then pauses two seconds in its read.
    wait_for_indexing_lock_holder(&at);
    let options = IndexOptions::default()
        .with_wal_trigger_bytes(0)
        .with_checkpoint_busy_timeout(Duration::from_millis(200));
    let mut idx = Index::open_with(&at, options).unwrap();
    let mut phases = Vec::new();
    let report = idx
        .index_source_with_progress(
            &open(&dir),
            &branch("other"),
            &PathFilter::all(),
            &registry(),
            &mut |p| phases.push(p.phase),
        )
        .unwrap();
    assert!(
        phases.contains(&Phase::Waiting),
        "the run did not wait: {phases:?}"
    );
    assert!(report.trigger_checkpoints > 0, "{report:?}");
    assert_eq!(report.busy_checkpoints, 0, "{report:?}");
    assert!(!report.final_checkpoint_busy, "{report:?}");
    assert!(children.line_with(n, "outcome").contains("Clean"));
    children.finish(n);
}

#[test]
fn two_checks_run_at_once() {
    let at = folder("processes-two-checks");
    indexed("processes-two-checks", &at);
    let mut children = Children(Vec::new());
    let a = children.start(&at, "check-timed");
    let b = children.start(&at, "check-timed");
    children.send(a, "go");
    children.send(b, "go");
    let times: Vec<(u128, u128)> = [a, b]
        .into_iter()
        .map(|n| {
            let line = children.line_with(n, "check ");
            let parts: Vec<&str> = line.split(' ').collect();
            assert_eq!(parts[3], "clean", "{line}");
            (parts[1].parse().unwrap(), parts[2].parse().unwrap())
        })
        .collect();
    children.finish(a);
    children.finish(b);
    // Each check pauses 1.5 s inside its read. Checks that took turns span at least 3 s from
    // the first start to the last end, however far apart they started.
    let first = times.iter().map(|t| t.0).min().unwrap();
    let last = times.iter().map(|t| t.1).max().unwrap();
    assert!(last - first < 2900, "the checks took turns: {times:?}");
}

#[test]
fn another_process_sees_rebuilt_then_answers_from_the_new_generation() {
    let at = folder("processes-sees-rebuilt");
    let dir = indexed("processes-sees-rebuilt", &at);
    let mut children = Children(Vec::new());
    let n = children.start(&at, "query");
    // This process finds damage and rebuilds, then indexes the new generation.
    raw(&at)
        .execute("UPDATE defs SET label = 'Alphx' WHERE id = 't:Alpha'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    assert!(matches!(
        support::index::settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10)),
        Err(IndexError::Rebuilt { .. })
    ));
    index(&mut idx, &open(&dir), &branch("main"));
    children.send(n, "go");
    let line = children.line_with(n, "first");
    assert_eq!(line, "first rebuilt generation 2 second Ok(1)");
    children.finish(n);
}

#[test]
fn an_old_generation_goes_at_the_first_run_after_its_last_holder_lets_go() {
    let at = folder("processes-old-generation");
    let dir = indexed("processes-old-generation", &at);
    let mut children = Children(Vec::new());
    let n = children.start(&at, "hold");
    raw(&at)
        .execute("UPDATE defs SET label = 'Alphx' WHERE id = 't:Alpha'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    assert!(matches!(
        support::index::settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10)),
        Err(IndexError::Rebuilt { .. })
    ));
    let old = at.join("index-v4-g1.sqlite");
    assert!(old.exists(), "deleted while another process holds it");
    // A run while the child still holds it leaves it too.
    index(&mut idx, &open(&dir), &branch("main"));
    assert!(old.exists(), "deleted while another process holds it");
    children.finish(n);
    // The first run after: a `git` child of another test can hold the lock for a moment, so
    // a few runs at most.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        index(&mut idx, &open(&dir), &branch("main"));
        if !old.exists() || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!old.exists(), "still there once no process holds it");
    assert!(!at.join("index-v4-g1.lock").exists());
}

#[test]
fn two_processes_finding_damage_rebuild_once() {
    let at = folder("processes-rebuild-once");
    indexed("processes-rebuild-once", &at);
    checkpoint(&at);
    edit_bytes(&at, "defs_label", b"Beta", b"Betx");
    let mut children = Children(Vec::new());
    let a = children.start(&at, "check-damaged");
    let b = children.start(&at, "check-damaged");
    children.send(a, "go");
    children.send(b, "go");
    let mut said: Vec<String> = [a, b]
        .into_iter()
        .map(|n| {
            children
                .line_with(n, "check ")
                .rsplit(' ')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    children.finish(a);
    children.finish(b);
    said.sort();
    assert_eq!(
        said,
        ["rebuilt", "rebuilt-here"],
        "one rebuilds, the other follows"
    );
    assert_eq!(generation(&at), 2, "rebuilt exactly once");
}
