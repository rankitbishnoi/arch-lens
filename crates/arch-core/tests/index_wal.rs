//! The write-ahead log while indexing (decision log O9h): the checkpoint at the trigger and at
//! the end, a checkpoint a reader holds back, the size of one commit, large file lists, batched
//! deletes, and four reader processes querying while a repository is indexed.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git, and the reader processes are this test binary"
)]

mod support;

use std::collections::BTreeSet;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::PathFilter;
use arch_core::index::{Index, IndexOptions, IndexReport, Phase, Progress};
use support::index::{branch, folder, live_file, open, raw, registry};
use support::{commit_all, git, init, write};

const MIB: u64 = 1 << 20;

/// The scaled trigger: well clear of SQLite's own checkpoint at 1,000 pages (about 4 MiB).
const TRIGGER: u64 = 16_000_000;

/// The scaled commit size.
const COMMIT: u64 = 2 * MIB;

/// The largest single commit these fixtures write: one id-heavy or problem-heavy file
/// (about 2 and 3.3 MiB of WAL), plus SQLite's own 1,000-page checkpoint interval.
const LARGEST_COMMIT: u64 = 8 * MIB;

fn scaled() -> IndexOptions {
    IndexOptions::default()
        .with_workers(2)
        .with_wal_trigger_bytes(TRIGGER)
        .with_commit_bytes(COMMIT)
        .with_list_commit_paths(500)
}

/// Definitions in each [`id_heavy`] file.
const HEAVY_DEFS: usize = 120;

/// `n` files of [`HEAVY_DEFS`] definitions with 8 KiB ids: about 2 MiB of WAL each.
fn id_heavy(dir: &Path, prefix: &str, n: usize, extra: &str) {
    for f in 0..n {
        let mut text = format!("{extra}\n");
        for i in 0..HEAVY_DEFS {
            let long = format!("{prefix}{f}x").repeat(8192 / (prefix.len() + 4));
            // Each definition runs to the end of the file, so core keeps every one.
            text.push_str(&format!("fn t:{long}{i} m{i} pub 999999 m()\n"));
        }
        write(dir, &format!("{prefix}/heavy{f:02}.toy"), text);
    }
}

/// `n` files with 100,000 problems each: about 3.3 MiB of WAL each.
fn problem_heavy(dir: &Path, prefix: &str, n: usize) {
    for f in 0..n {
        let mut text = format!("type t:{prefix}.p{f} P{f} pub 1\n");
        for i in 0..100_000 {
            text.push_str(&format!("oops problem {f} number {i}\n"));
        }
        write(dir, &format!("{prefix}/problems{f:02}.toy"), text);
    }
}

/// Definition rows stored: checks that a fixture's definitions were kept, not turned into
/// problems.
fn stored_definitions(at: &Path) -> i64 {
    raw(at)
        .query_row("SELECT count(*) FROM defs", [], |r| r.get(0))
        .unwrap()
}

fn wal_size(at: &Path) -> u64 {
    let mut name = live_file(at).into_os_string();
    name.push("-wal");
    std::fs::metadata(name).map_or(0, |m| m.len())
}

/// A connection holding a read transaction, so no checkpoint can reset or truncate the WAL.
fn pin(at: &Path) -> rusqlite::Connection {
    let conn = raw(at);
    conn.execute_batch("BEGIN; SELECT count(*) FROM meta;")
        .unwrap();
    conn
}

/// Polls the WAL's size every 2 ms from outside the index until dropped; keeps the largest.
struct Sampler {
    stop: Arc<AtomicBool>,
    max: Arc<AtomicU64>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    fn start(at: &Path) -> Self {
        let (stop, max) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
        );
        let thread = {
            let (stop, max, at) = (stop.clone(), max.clone(), at.to_path_buf());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    max.fetch_max(wal_size(&at), Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        Sampler {
            stop,
            max,
            thread: Some(thread),
        }
    }

    fn max(mut self) -> u64 {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
        self.max.load(Ordering::SeqCst)
    }
}

/// Indexes `source` of `dir`, with a reader pinning the WAL from the start until the WAL has
/// reached the trigger and the progress callback has run once more. Returns the index still
/// open: closing the last connection would remove the WAL and hide what the run left.
fn index_pinned_until_trigger(
    dir: &Path,
    at: &Path,
    options: IndexOptions,
    registry: &PackRegistry,
) -> (Index, IndexReport) {
    let mut idx = Index::open_with(at, options).unwrap();
    let pinned = Mutex::new(Some(pin(at)));
    let report = idx
        .index_source_with_progress(
            &open(dir),
            &branch("main"),
            &PathFilter::all(),
            registry,
            &mut |_| {
                if wal_size(at) >= TRIGGER {
                    pinned.lock().unwrap().take();
                }
            },
        )
        .unwrap();
    (idx, report)
}

#[test]
fn policy_truncates_at_the_trigger_and_at_the_end() {
    let dir = init("wal-policy");
    id_heavy(&dir, "a", 16, "");
    commit_all(&dir, "base");
    let at = folder("wal-policy");
    let options = scaled().with_checkpoint_busy_timeout(Duration::from_millis(200));
    let (_idx, report) = index_pinned_until_trigger(&dir, &at, options, &registry());
    assert_eq!(stored_definitions(&at), 16 * HEAVY_DEFS as i64);
    assert!(report.wal_peak_bytes >= TRIGGER, "{report:?}");
    let ok = report.trigger_checkpoints - report.busy_checkpoints;
    assert!(ok >= 1, "no checkpoint ran at the trigger: {report:?}");
    // Not after every commit: 16 files commit at least 16 times.
    assert!(report.trigger_checkpoints <= 4, "{report:?}");
    assert!(!report.final_checkpoint_busy, "{report:?}");
    assert_eq!(wal_size(&at), 0, "the final checkpoint did not truncate");
}

#[test]
fn policy_busy_checkpoint_is_counted_and_retried() {
    let dir = init("wal-busy");
    id_heavy(&dir, "a", 16, "");
    commit_all(&dir, "base");
    let at = folder("wal-busy");
    let options = scaled().with_checkpoint_busy_timeout(Duration::from_millis(200));
    let mut idx = Index::open_with(&at, options).unwrap();
    // The reader says it holds a read transaction before the run starts, and lets go once a
    // checkpoint has come back busy.
    let pinned = Mutex::new(Some(pin(&at)));
    let mut busy_seen_while_running = false;
    let report = idx
        .index_source_with_progress(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
            &mut |p: &Progress| {
                if p.busy_checkpoints >= 1 && p.phase == Phase::Indexing {
                    busy_seen_while_running = true;
                    pinned.lock().unwrap().take();
                }
            },
        )
        .expect("a busy checkpoint is not an error");
    assert!(
        busy_seen_while_running,
        "progress never showed the busy checkpoint"
    );
    assert!(report.busy_checkpoints >= 1, "{report:?}");
    assert!(
        report.trigger_checkpoints > report.busy_checkpoints,
        "the busy checkpoint was not tried again: {report:?}"
    );
    assert!(!report.final_checkpoint_busy, "{report:?}");
    assert_eq!(wal_size(&at), 0);
}

#[test]
fn policy_one_commit_stays_under_the_cap() {
    let dir = init("wal-one-commit");
    id_heavy(&dir, "a", 8, "");
    problem_heavy(&dir, "b", 4);
    support::index::many_files(&dir, "c", 50, "small");
    commit_all(&dir, "base");
    let at = folder("wal-one-commit");
    let mut idx = Index::open_with(&at, scaled()).unwrap();
    let sampler = Sampler::start(&at);
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    let outside = sampler.max();
    assert_eq!(report.parsed, 62);
    assert_eq!(stored_definitions(&at), 8 * HEAVY_DEFS as i64 + 4 + 50);
    // With no reader, SQLite starts the log again after each commit it checkpoints, so the
    // log's size is the largest commit, not the run.
    for peak in [report.wal_peak_bytes, outside] {
        assert!(
            peak <= LARGEST_COMMIT,
            "{} MiB of WAL at once (report {report:?})",
            peak / MIB
        );
    }
}

/// Row counts seen from outside while a list is replaced: the live list's, and those of lists
/// being written (`staging:`) and being deleted (`retired:`).
struct ListWatcher {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<(BTreeSet<i64>, BTreeSet<i64>, BTreeSet<i64>)>,
}

impl ListWatcher {
    fn start(at: &Path, list: &'static str) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, at) = (stop.clone(), at.to_path_buf());
            std::thread::spawn(move || {
                let conn = raw(&at);
                let mut seen = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
                while !stop.load(Ordering::SeqCst) {
                    let (live, staging, retired): (i64, i64, i64) = conn
                        .query_row(
                            "SELECT
                               (SELECT count(*) FROM ref_files f JOIN refs r USING(ref_id)
                                WHERE r.name = ?1),
                               (SELECT count(*) FROM ref_files f JOIN refs r USING(ref_id)
                                WHERE substr(r.name, 1, 8) = 'staging:'),
                               (SELECT count(*) FROM ref_files f JOIN refs r USING(ref_id)
                                WHERE substr(r.name, 1, 8) = 'retired:')",
                            [list],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .unwrap();
                    seen.0.insert(live);
                    seen.1.insert(staging);
                    seen.2.insert(retired);
                    std::thread::sleep(Duration::from_millis(5));
                }
                seen
            })
        };
        ListWatcher { stop, thread }
    }

    fn stop(self) -> (BTreeSet<i64>, BTreeSet<i64>, BTreeSet<i64>) {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.join().unwrap()
    }
}

/// Settings under which every commit checkpoints, so a pinned reader makes each commit wait
/// 100 ms and a list's commits are far enough apart to be seen from outside.
fn spaced() -> IndexOptions {
    scaled()
        .with_wal_trigger_bytes(1)
        .with_checkpoint_busy_timeout(Duration::from_millis(100))
}

#[test]
fn a_large_list_is_switched_in_one_small_commit() {
    let dir = init("wal-large-list");
    for i in 0..2000 {
        write(&dir, &format!("a/f{i:04}.toy"), "type t:A A pub 1\n");
    }
    commit_all(&dir, "old");
    let at = folder("wal-large-list");
    let mut idx = Index::open_with(&at, spaced()).unwrap();
    idx.index_source(
        &open(&dir),
        &branch("main"),
        &PathFilter::all(),
        &registry(),
    )
    .unwrap();
    git(&dir, &["rm", "-q", "-r", "a"]);
    for i in 0..3000 {
        write(&dir, &format!("b/f{i:04}.toy"), "type t:B B pub 1\n");
    }
    commit_all(&dir, "new");

    let watcher = ListWatcher::start(&at, "refs/heads/main");
    let pinned = pin(&at);
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    drop(pinned);
    let (main_counts, staged, retired) = watcher.stop();
    assert_eq!(report.listed, 3000);
    // The pinned reader held back the last checkpoint too, and the report says so.
    assert!(report.final_checkpoint_busy, "{report:?}");
    // Readers saw the old list or the new one, never a mix.
    assert!(
        main_counts.iter().all(|c| [2000, 3000].contains(c)),
        "{main_counts:?}"
    );
    // The new list was written in several commits under a name no caller sees, and the old
    // one's rows deleted in several.
    assert!(
        staged.iter().any(|c| (1..3000).contains(c)),
        "no partly written staging list was seen: {staged:?}"
    );
    assert!(
        retired.iter().any(|c| (1..2000).contains(c)),
        "no partly deleted retired list was seen: {retired:?}"
    );
    assert_eq!(idx.lists().unwrap(), ["refs/heads/main"]);
    let left: i64 = raw(&at)
        .query_row(
            "SELECT count(*) FROM refs WHERE name != 'refs/heads/main'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    assert!(
        idx.file("refs/heads/main", "b/f2999.toy")
            .unwrap()
            .is_some()
    );
    assert!(
        idx.file("refs/heads/main", "a/f0000.toy")
            .unwrap()
            .is_none()
    );
}

#[test]
fn long_paths_split_a_list_commit_by_bytes() {
    let dir = init("wal-long-paths");
    // 300 paths of about 900 bytes: far under the 500-path count, far over the bytes a list
    // commit may hold at these settings (a quarter of 256 KiB).
    let deep: String = (0..8).map(|d| format!("{d}{}/", "d".repeat(99))).collect();
    for i in 0..300 {
        write(&dir, &format!("{deep}f{i:03}.toy"), "type t:L L pub 1\n");
    }
    commit_all(&dir, "long");
    let at = folder("wal-long-paths");
    let mut idx = Index::open_with(&at, spaced().with_commit_bytes(256 << 10)).unwrap();
    let watcher = ListWatcher::start(&at, "refs/heads/main");
    let pinned = pin(&at);
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    drop(pinned);
    let (main_counts, staged, _) = watcher.stop();
    assert_eq!(report.listed, 300);
    assert!(
        main_counts.iter().all(|c| [0, 300].contains(c)),
        "{main_counts:?}"
    );
    assert!(
        staged.iter().any(|c| (1..300).contains(c)),
        "the list was written in one commit: {staged:?}"
    );
    // Dropping it deletes its rows in several commits too.
    let watcher = ListWatcher::start(&at, "refs/heads/main");
    let pinned = pin(&at);
    assert!(idx.drop_list("refs/heads/main").unwrap());
    drop(pinned);
    let (_, _, retired) = watcher.stop();
    assert!(
        retired.iter().any(|c| (1..300).contains(c)),
        "the list was deleted in one commit: {retired:?}"
    );
}

#[test]
fn delete_unused_is_batched_under_the_policy() {
    let dir = init("wal-delete");
    write(&dir, "keep.toy", "type t:K K pub 1\n");
    commit_all(&dir, "base");
    git(&dir, &["checkout", "-q", "-b", "big"]);
    id_heavy(&dir, "d", 12, "");
    commit_all(&dir, "big");
    git(&dir, &["checkout", "-q", "main"]);
    let at = folder("wal-delete");
    let options = scaled().with_commit_bytes(MIB);
    let mut idx = Index::open_with(&at, options).unwrap();
    idx.index_source(&open(&dir), &branch("big"), &PathFilter::all(), &registry())
        .unwrap();
    assert_eq!(stored_definitions(&at), 12 * HEAVY_DEFS as i64 + 1);
    git(&dir, &["branch", "-q", "-D", "big"]);

    // While deleting, the callback slows the run down and counts the stored files from
    // outside: a batched delete shows the count going down in steps.
    let conn = raw(&at);
    let mut counts = BTreeSet::new();
    let sampler = Sampler::start(&at);
    let report = idx
        .index_source_with_progress(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
            &mut |p: &Progress| {
                if p.phase == Phase::Deleting {
                    std::thread::sleep(Duration::from_millis(120));
                    let n: i64 = conn
                        .query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))
                        .unwrap();
                    counts.insert(n);
                }
            },
        )
        .unwrap();
    let outside = sampler.max();
    assert_eq!(report.deleted, 12, "{report:?}");
    // Each file's estimate is over the commit size, so each goes alone: the count is seen
    // at 13 and at every step down to 1.
    assert!(
        counts.len() >= 12,
        "the files were not deleted one per commit: {counts:?}"
    );
    assert!(outside <= LARGEST_COMMIT, "{} MiB", outside / MIB);
    let (blobs, defs, refs): (i64, i64, i64) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM blobs), (SELECT count(*) FROM defs),
                    (SELECT count(*) FROM refs)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (blobs, defs, refs),
        (1, 1, 1),
        "something unused or retired was left"
    );
}

// ------------------------------------------------------------------ four reader processes

/// Set in a reader process: the index folder to query.
const READER_FOLDER: &str = "ARCH_LENS_TEST_READER_FOLDER";

/// Set to `reader` in a reader process too, so a stray folder variable alone starts nothing.
const READER_ROLE: &str = "ARCH_LENS_TEST_READER_ROLE";

/// Not a test on its own: the body of each reader process. It queries the `seed` list over
/// and over, checking each answer, and says `ready` once the first full answer is in. It counts
/// the queries answered after the parent writes `start`, and stops at the end of its standard
/// input, printing that count.
#[test]
fn reader_child() {
    let (Some(at), Some("reader")) = (
        std::env::var_os(READER_FOLDER),
        std::env::var(READER_ROLE).ok().as_deref(),
    ) else {
        return;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    {
        let (stop, started) = (stop.clone(), started.clone());
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                match line {
                    Ok(l) if l.trim() == "start" => started.store(true, Ordering::SeqCst),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            stop.store(true, Ordering::SeqCst);
        });
    }
    let mut idx = Index::open(PathBuf::from(at)).unwrap();
    let (mut queries, mut during) = (0u64, 0u64);
    while !stop.load(Ordering::SeqCst) {
        // The seed list has 20 types named seed000..seed019; once dropped, it has none.
        let hits = idx.search("refs/heads/seed", "seed").unwrap().len();
        let by_label = idx
            .symbol_by_label("refs/heads/seed", "seed007", 10)
            .unwrap()
            .len();
        let file = idx
            .file("refs/heads/seed", "seed/f007.toy")
            .unwrap()
            .is_some();
        // Each call is its own read transaction, so the list can go between two of them, but
        // never part-way through one.
        assert!(
            [0, 20].contains(&hits) && [0, 1].contains(&by_label),
            "a reader saw a partial seed list: {hits} hits, {by_label} by label"
        );
        queries += 1;
        if started.load(Ordering::SeqCst) {
            during += 1;
        }
        if queries == 1 {
            assert_eq!(
                (hits, by_label, file),
                (20, 1, true),
                "the seed list is there before indexing starts"
            );
            println!("ready");
            std::io::stdout().flush().unwrap();
        }
    }
    println!("queries {during}");
}

/// The reader processes, killed if the test ends early.
struct Readers(Vec<Child>);

impl Drop for Readers {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Starts `n` reader processes on `at` and waits until each has answered a query.
fn start_readers(at: &Path, n: usize) -> (Readers, Vec<BufReader<std::process::ChildStdout>>) {
    let exe = std::env::current_exe().unwrap();
    let mut readers = Readers(Vec::new());
    let mut outputs = Vec::new();
    for _ in 0..n {
        let mut child = Command::new(&exe)
            .args(["reader_child", "--exact", "--nocapture", "--test-threads=1"])
            .env(READER_FOLDER, at)
            .env(READER_ROLE, "reader")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        readers.0.push(child);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(out.read_line(&mut line).unwrap(), 0, "a reader ended early");
            if line.trim_end().ends_with("ready") {
                break;
            }
        }
        outputs.push(out);
    }
    (readers, outputs)
}

/// Tells every reader that the run it should be querying through has started.
fn signal_start(readers: &mut Readers) {
    for child in &mut readers.0 {
        let stdin = child.stdin.as_mut().expect("a reader's input");
        writeln!(stdin, "start").unwrap();
        stdin.flush().unwrap();
    }
}

/// Ends the readers and returns how many queries each ran after `start`; each must exit
/// cleanly.
fn stop_readers(
    mut readers: Readers,
    outputs: Vec<BufReader<std::process::ChildStdout>>,
) -> Vec<u64> {
    let mut counts = Vec::new();
    for (child, mut out) in readers.0.iter_mut().zip(outputs) {
        drop(child.stdin.take());
        let mut rest = String::new();
        out.read_to_string(&mut rest).unwrap();
        assert!(child.wait().unwrap().success(), "a reader failed: {rest}");
        let n = rest
            .lines()
            .find_map(|l| l.strip_prefix("queries "))
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("no count from a reader: {rest}"));
        counts.push(n);
    }
    readers.0.clear();
    counts
}

/// A repository with a `seed` branch for the readers and a disjoint `main` to index cold.
fn readers_fixture(name: &str, heavy: usize) -> PathBuf {
    let dir = init(name);
    git(&dir, &["checkout", "-q", "--orphan", "seed"]);
    support::index::many_files(&dir, "seed", 20, "seed");
    commit_all(&dir, "seed");
    git(&dir, &["checkout", "-q", "--orphan", "main"]);
    git(&dir, &["rm", "-q", "-r", "--cached", "."]);
    std::fs::remove_dir_all(dir.join("seed")).unwrap();
    id_heavy(&dir, "m", heavy, "");
    problem_heavy(&dir, "p", 2);
    commit_all(&dir, "main");
    dir
}

/// The WAL bound from the report: the trigger, plus one commit, plus one more for each
/// checkpoint a reader held back.
fn bound(report: &IndexReport, largest_commit: u64, trigger: u64) -> u64 {
    trigger + (1 + report.busy_checkpoints as u64) * largest_commit
}

#[test]
fn four_readers() {
    let dir = readers_fixture("wal-four-readers", 16);
    let at = folder("wal-four-readers");
    let mut idx = Index::open_with(&at, scaled()).unwrap();
    idx.index_source(
        &open(&dir),
        &branch("seed"),
        &PathFilter::all(),
        &registry(),
    )
    .unwrap();
    let (mut readers, outputs) = start_readers(&at, 4);
    signal_start(&mut readers);
    let sampler = Sampler::start(&at);

    // A cold index of a disjoint branch while the readers query the seed list.
    let cold = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    assert_eq!(cold.parsed, 18);
    assert!(
        cold.wal_peak_bytes <= bound(&cold, LARGEST_COMMIT, TRIGGER),
        "{cold:?}"
    );
    assert!(cold.final_checkpoint_busy || wal_size(&at) == 0, "{cold:?}");

    // Dropping a ref: the seed branch goes, and the next run drops its list and deletes its
    // files.
    git(&dir, &["branch", "-q", "-D", "seed"]);
    let dropped = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    assert_eq!(dropped.deleted, 20, "{dropped:?}");
    assert!(
        dropped.final_checkpoint_busy || wal_size(&at) == 0,
        "{dropped:?}"
    );

    let outside = sampler.max();
    let busy = (cold.busy_checkpoints + dropped.busy_checkpoints) as u64;
    assert!(
        outside <= TRIGGER + (1 + busy) * LARGEST_COMMIT,
        "{} MiB of WAL seen from outside ({cold:?}, {dropped:?})",
        outside / MIB
    );
    assert!(outside < 256_000_000);
    let counts = stop_readers(readers, outputs);
    assert!(counts.iter().all(|&n| n >= 1), "{counts:?}");
    // With every reader gone, a last checkpoint empties the log.
    if wal_size(&at) != 0 {
        let (busy, _, _): (i64, i64, i64) = raw(&at)
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(busy, 0);
    }
}

/// The decided settings at full scale: about a million definitions, beside four readers.
/// Slow; run by hand in release, and its figures go into 09 · Tech Stack and Resource Budget:
/// `cargo test -p arch-core --release --test index_wal -- --ignored full_scale --nocapture`.
#[test]
#[ignore = "slow: measures the decided settings at full scale"]
fn full_scale() {
    let dir = init("wal-full-scale");
    git(&dir, &["checkout", "-q", "--orphan", "seed"]);
    support::index::many_files(&dir, "seed", 20, "seed");
    commit_all(&dir, "seed");
    git(&dir, &["checkout", "-q", "--orphan", "main"]);
    git(&dir, &["rm", "-q", "-r", "--cached", "."]);
    std::fs::remove_dir_all(dir.join("seed")).unwrap();
    // 2,000 files of 500 definitions, with Java-like ids.
    for f in 0..2000 {
        let mut text = format!("type t:com.acme.mod{f}.OrderServiceImpl{f} Svc pub 600\n");
        for i in 0..499 {
            // On line i + 1, inside its type's lines 0..600.
            text.push_str(&format!(
                "fn t:com.acme.mod{f}.OrderServiceImpl{f}#placeOrderForCustomer{i}(java.lang.String,int) \
                 placeOrderForCustomer{i} pub {} placeOrderForCustomer(String,int) parent=t:com.acme.mod{f}.OrderServiceImpl{f}\n",
                i + 2
            ));
        }
        write(&dir, &format!("src/m{:02}/Svc{f:04}.toy", f % 50), text);
    }
    commit_all(&dir, "main");
    let at = folder("wal-full-scale");
    let mut idx = Index::open(&at).unwrap();
    idx.index_source(
        &open(&dir),
        &branch("seed"),
        &PathFilter::all(),
        &registry(),
    )
    .unwrap();
    let (mut readers, outputs) = start_readers(&at, 4);
    signal_start(&mut readers);
    let sampler = Sampler::start(&at);
    let started = std::time::Instant::now();
    let cold = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    let took = started.elapsed();
    git(&dir, &["branch", "-q", "-D", "seed"]);
    let dropped = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    let outside = sampler.max();
    let counts = stop_readers(readers, outputs);
    assert_eq!(stored_definitions(&at), 1_000_000);
    println!("cold index: {cold:?} in {took:?}");
    println!("drop: {dropped:?}");
    println!(
        "WAL largest seen from outside: {:.1} MB; reader queries: {counts:?}; database {:.1} MB",
        outside as f64 / 1e6,
        std::fs::metadata(live_file(&at)).unwrap().len() as f64 / 1e6
    );
    assert!(outside < 256_000_000);
}

/// A file that calls `n` names of its own.
fn talkative(dir: &Path, name: &str, n: usize) {
    let mut text = format!("fn t:{name} {name} pub 1 {name}()\n");
    for i in 0..n {
        text.push_str(&format!("call 0 {name}x{i} 0\n"));
    }
    write(dir, &format!("{name}.toy"), text);
}

#[test]
fn call_names_are_counted_in_a_commit() {
    // 500 names are about 2 MiB of write-ahead log by the estimate, so each file is a commit of
    // its own; without them all ten would be one. A trigger of one byte counts the commits.
    let name = "wal-call-names";
    let dir = init(name);
    for f in 0..10 {
        talkative(&dir, &format!("f{f}"), 500);
    }
    commit_all(&dir, "base");
    let mut idx = Index::open_with(folder(name), scaled().with_wal_trigger_bytes(1)).unwrap();
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    assert!(report.trigger_checkpoints >= 10, "{report:?}");
}

#[test]
fn one_file_at_the_name_cap_stays_under_its_share() {
    let name = "wal-name-cap";
    let dir = init(name);
    talkative(&dir, "most", 4_096);
    commit_all(&dir, "base");
    let at = folder(name);
    drop(Index::open(&at).unwrap());
    // A table with more pages than the file has names, all of them full, so that a row can split
    // the page it lands on.
    let conn = raw(&at);
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200000)
         INSERT INTO call_names
         SELECT -9223372036854775807 + i * 15372286728091, 1000000 + i FROM n;
         VACUUM;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    drop(conn);
    let mut idx = Index::open(&at).unwrap();
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    let peak = report.wal_peak_bytes;
    // More than a page a name, and within the four that the cap allows for.
    assert!(peak > 16 * MIB && peak < 72 * MIB, "{peak}");
}
