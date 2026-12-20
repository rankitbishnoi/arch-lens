//! The parallel indexer: threads, the parse budget, progress, the order results are stored in,
//! and ending cleanly when something fails. Measured from inside the pack by the gauge.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, ReadLimits, Source};
use arch_core::index::{Index, IndexError, IndexOptions, IndexReport, Phase, Progress};
use support::gauge::{Gauge, file};
use support::index::{branch, folder, open, raw};
use support::{commit_all, init, write};

const KIB: usize = 1 << 10;

fn gauged(gauge: &Gauge) -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(gauge.clone())).unwrap();
    registry
}

/// `n` files `f000.toy` … of `size` bytes, each with `extra` lines.
fn files(dir: &std::path::Path, n: usize, size: usize, extra: &str) {
    for i in 0..n {
        write(
            dir,
            &format!("f{i:03}.toy"),
            file(&format!("f{i:03}"), size, extra),
        );
    }
}

/// Runs `work` on its own thread and fails if it takes longer than `secs`. Returns what it
/// returned, or its panic.
fn within<T: Send + 'static>(
    secs: u64,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::thread::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(std::panic::catch_unwind(AssertUnwindSafe(work)));
    });
    rx.recv_timeout(Duration::from_secs(secs))
        .unwrap_or_else(|_| panic!("the run did not end within {secs} s"))
}

/// Indexes `main` of `dir` into a fresh folder with `options` and the gauge, reporting progress
/// to `progress`.
fn run(
    name: &str,
    dir: &std::path::Path,
    options: IndexOptions,
    gauge: &Gauge,
    progress: &mut dyn FnMut(&Progress),
) -> Result<IndexReport, IndexError> {
    let mut idx = Index::open_with(folder(name), options).unwrap();
    idx.index_source_with_progress(
        &open(dir),
        &branch("main"),
        &PathFilter::all(),
        &gauged(gauge),
        progress,
    )
}

#[test]
fn files_are_parsed_on_several_threads_at_once() {
    let dir = init("parallel-threads");
    // The first two files in path order each wait, inside their parse, for the other. The
    // second is always admitted while the first is unwritten, so on two or more workers both
    // are parsing at once whatever the scheduling. Waiting for any overlap with the first was
    // not enough: if the first file's worker stalls before parsing, the later files can all
    // finish first, and the window then holds the rest until the first is written.
    write(&dir, "a.toy", file("a", 100, "gauge-hold"));
    write(&dir, "b.toy", file("b", 100, "gauge-hold"));
    files(&dir, 8, 100, "");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let report = run(
        "parallel-threads",
        &dir,
        IndexOptions::default().with_workers(4),
        &gauge,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.parsed, 10);
    let seen = gauge.0.seen();
    assert!(!seen.hold_timed_out, "no second parse ran beside the first");
    assert!(seen.max_running >= 2);
}

#[test]
fn progress_counts_up_to_the_listing_and_ends_finished() {
    let dir = init("parallel-progress");
    files(&dir, 300, 100, "gauge-sleep 1");
    write(&dir, "zz-big.toy", file("big", 3000, ""));
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let handle = GitReader::open_isolated_with(&dir, ReadLimits::default().with_file_bytes(2000))
        .unwrap()
        .handle();
    let mut seen: Vec<Progress> = Vec::new();
    // One worker, so the indexing phase lasts at least the 300 ms of parses.
    let mut idx = Index::open_with(
        folder("parallel-progress"),
        IndexOptions::default().with_workers(1),
    )
    .unwrap();
    let report = idx
        .index_source_with_progress(
            &handle,
            &branch("main"),
            &PathFilter::all(),
            &gauged(&gauge),
            &mut |p| seen.push(p.clone()),
        )
        .unwrap();
    assert_eq!((report.listed, report.unreadable), (301, 1));
    let indexing: Vec<&Progress> = seen.iter().filter(|p| p.phase == Phase::Indexing).collect();
    assert!(indexing.len() >= 2, "{seen:?}");
    assert!(indexing.windows(2).all(|w| w[0].done <= w[1].done));
    assert!(indexing.iter().all(|p| p.listed == 301));
    let phases: Vec<Phase> = seen.iter().map(|p| p.phase).collect();
    let rank = |p: &Phase| match p {
        Phase::Waiting => 0,
        Phase::Indexing => 1,
        Phase::Deleting => 2,
        _ => 3,
    };
    assert!(
        phases.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
        "{phases:?}"
    );
    let last = seen.last().unwrap();
    assert_eq!(last.phase, Phase::Finished);
    assert_eq!((last.done, last.parsed), (300, 300));
    assert_eq!(
        seen.iter().filter(|p| p.phase == Phase::Finished).count(),
        1
    );
}

#[test]
fn same_content_at_two_paths_is_parsed_once() {
    let dir = init("parallel-dedup");
    for path in ["a.toy", "b/a.toy", "c/a.toy"] {
        write(&dir, path, file("same", 100, "gauge-sleep 50"));
    }
    write(&dir, "d.toy", file("other", 100, ""));
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let at = folder("parallel-dedup");
    let mut idx = Index::open_with(&at, IndexOptions::default().with_workers(4)).unwrap();
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &gauged(&gauge),
        )
        .unwrap();
    let started = gauge.0.seen().started.clone();
    assert_eq!(started.len(), 2, "{started:?}");
    assert_eq!((report.parsed, report.reused), (2, 2));
    for path in ["a.toy", "b/a.toy", "c/a.toy", "d.toy"] {
        assert!(
            idx.file("refs/heads/main", path).unwrap().is_some(),
            "{path}"
        );
    }
    let blobs: i64 = raw(&at)
        .query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(blobs, 2);
}

#[test]
fn results_are_stored_in_path_order_whatever_order_they_finish() {
    let dir = init("parallel-path-order");
    // The first file in path order finishes last.
    write(&dir, "a.toy", file("a", 100, "gauge-sleep 300"));
    files(&dir, 20, 100, "");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let at = folder("parallel-path-order");
    let mut idx = Index::open_with(&at, IndexOptions::default().with_workers(4)).unwrap();
    idx.index_source(
        &open(&dir),
        &branch("main"),
        &PathFilter::all(),
        &gauged(&gauge),
    )
    .unwrap();
    let ids: Vec<i64> = raw(&at)
        .prepare("SELECT blob_id FROM ref_files ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(ids.len(), 21);
    // Stored files get ids in the order they are written, so the ids follow path order.
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
}

#[test]
fn bytes_being_parsed_never_pass_the_budget() {
    let dir = init("parallel-budget");
    files(&dir, 40, 16 * KIB, "gauge-sleep 20");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let options = IndexOptions::default()
        .with_workers(8)
        .with_parse_budget_bytes(64 * KIB as u64);
    run("parallel-budget", &dir, options, &gauge, &mut |_| {}).unwrap();
    let seen = gauge.0.seen();
    assert!(seen.max_running >= 2, "{seen:?}");
    assert!(
        seen.max_running_bytes <= 64 * KIB as u64,
        "{} bytes parsed at once",
        seen.max_running_bytes
    );
}

#[test]
fn a_stalled_writer_stops_new_parses_at_the_budget() {
    let dir = init("parallel-stalled-writer");
    files(&dir, 40, 16 * KIB, "");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let options = IndexOptions::default()
        .with_workers(8)
        .with_parse_budget_bytes(64 * KIB as u64);
    let state = gauge.0.clone();
    let mut worst = 0usize;
    let report = run("parallel-stalled-writer", &dir, options, &gauge, &mut |p| {
        if p.phase == Phase::Indexing {
            // While the writer sleeps here, only what the budget holds may be parsed ahead.
            std::thread::sleep(Duration::from_millis(300));
            let started = state.seen().started.len();
            worst = worst.max(started - p.done);
        }
    })
    .unwrap();
    assert_eq!(report.parsed, 40);
    assert!(
        worst <= 4,
        "{worst} files parsed but not written, over 64 KiB"
    );
    assert!(worst >= 2, "the test did not stall the writer: {worst}");
}

#[test]
fn a_slow_first_file_holds_back_at_most_two_files_per_worker() {
    // While the first file in path order parses slowly, later ones finish and wait for the
    // writer. The byte budget would let a thousand tiny files wait, and each file's result can be
    // far larger than its source (here 16 ids of 16 KiB, 256 KiB each), so their number is
    // bounded too.
    let dir = init("parallel-window");
    write(
        &dir,
        "a.toy",
        file("a", 100, "gauge-sleep 500\ngauge-count"),
    );
    files(&dir, 60, 100, "gauge-expand 16");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let report = run(
        "parallel-window",
        &dir,
        IndexOptions::default().with_workers(2),
        &gauge,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(report.parsed, 61);
    let counted = gauge.0.seen().counted.expect("the first file was parsed");
    // The first file itself, and at most four after it.
    assert!(
        counted <= 5,
        "{counted} parses started while the first file was still being parsed"
    );
}

#[test]
fn a_file_over_the_budget_runs_alone_in_its_turn() {
    let dir = init("parallel-big-alone");
    files(&dir, 200, 16 * KIB, "gauge-sleep 2");
    // Between f100 and f101 in path order.
    write(&dir, "f100b.toy", file("big", 100 * KIB, "gauge-sleep 50"));
    commit_all(&dir, "base");
    let gauge = Gauge::new(64 * KIB as u64);
    let options = IndexOptions::default()
        .with_workers(8)
        .with_parse_budget_bytes(64 * KIB as u64);
    let report = within(60, move || {
        let report = run("parallel-big-alone", &dir, options, &gauge, &mut |_| {});
        (report, gauge)
    });
    let (report, gauge) = report.expect("the run does not panic");
    assert_eq!(report.unwrap().parsed, 201);
    let seen = gauge.0.seen();
    assert!(!seen.big_overlapped, "the big file did not run alone");
    let at = seen.started.iter().position(|id| id == "t:big").unwrap();
    let later = seen
        .started
        .iter()
        .position(|id| id.as_str() > "t:f100" && id != "t:big")
        .unwrap();
    assert!(
        at < later,
        "a later file started before the big one: {at} vs {later}"
    );
}

#[test]
fn a_write_error_ends_the_run_with_an_error() {
    let dir = init("parallel-write-error");
    files(&dir, 40, 16 * KIB, "");
    commit_all(&dir, "base");
    let at = folder("parallel-write-error");
    let options = IndexOptions::default()
        .with_workers(4)
        .with_parse_budget_bytes(96 * KIB as u64);
    let mut idx = Index::open_with(&at, options).unwrap();
    // The next stored file's id is past the largest the index allows, so the first write
    // fails.
    raw(&at)
        .execute(
            "INSERT INTO sqlite_sequence(name, seq) VALUES('blobs', ?1)",
            [(1i64 << 39) - 2],
        )
        .unwrap();
    let gauge = Gauge::new(u64::MAX);
    let state = gauge.0.clone();
    let outcome = within(20, move || {
        let result = idx.index_source_with_progress(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &gauged(&gauge),
            // Workers fill the budget and the channel while the writer waits here.
            &mut |_| std::thread::sleep(Duration::from_millis(300)),
        );
        (result, idx, dir, gauge)
    });
    let (result, mut idx, dir, gauge) = outcome.expect("the run does not panic");
    assert!(
        matches!(result, Err(IndexError::Damaged { .. })),
        "{result:?}"
    );
    std::thread::sleep(Duration::from_millis(300));
    let started = state.seen().started.len();
    assert!(started <= 6, "{started} parses started; the budget holds 6");
    // The index still works: with the planted id gone, the next run stores everything.
    raw(&at)
        .execute("DELETE FROM sqlite_sequence WHERE name = 'blobs'", [])
        .unwrap();
    let again = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &gauged(&gauge),
        )
        .unwrap();
    assert_eq!((again.parsed, again.reused), (40, 0));
    assert!(idx.file("refs/heads/main", "f039.toy").unwrap().is_some());
}

#[test]
fn a_panicking_pack_does_not_hang_the_run() {
    let dir = init("parallel-pack-panic");
    files(&dir, 100, 16 * KIB, "");
    write(&dir, "f010.toy", file("f010", 16 * KIB, "gauge-panic"));
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let options = IndexOptions::default()
        .with_workers(4)
        .with_parse_budget_bytes(64 * KIB as u64);
    let outcome = within(20, move || {
        run("parallel-pack-panic", &dir, options, &gauge, &mut |_| {})
    });
    // Either the error or the worker's panic comes back; what matters is that it ends.
    assert!(!matches!(outcome, Ok(Ok(_))), "{outcome:?}");
}

#[test]
fn a_panicking_progress_callback_does_not_hang_the_run() {
    let dir = init("parallel-progress-panic");
    files(&dir, 200, 100, "");
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let options = IndexOptions::default().with_workers(2);
    let outcome = within(20, move || {
        run("parallel-progress-panic", &dir, options, &gauge, &mut |p| {
            if p.phase == Phase::Indexing {
                // Workers fill the channel and block sending while this sleeps.
                std::thread::sleep(Duration::from_millis(300));
                panic!("the callback was asked to panic");
            }
        })
    });
    assert!(outcome.is_err(), "the callback's panic comes back");
}

#[test]
fn an_unreadable_file_leaves_out_every_path_that_shares_it() {
    let dir = init("parallel-unreadable-shared");
    // a0 takes the whole budget, so b and c are read only after it is written, which is after
    // the first progress call.
    write(&dir, "a0.toy", file("a0", 64 * KIB, ""));
    write(&dir, "b.toy", file("same", 100, ""));
    write(&dir, "c.toy", file("same", 100, ""));
    commit_all(&dir, "base");
    let gauge = Gauge::new(u64::MAX);
    let options = IndexOptions::default()
        .with_workers(4)
        .with_parse_budget_bytes(64 * KIB as u64);
    let at = folder("parallel-unreadable-shared");
    let mut idx = Index::open_with(&at, options).unwrap();
    let changed = Arc::new(Mutex::new(false));
    let report = idx
        .index_source_with_progress(
            &open(&dir),
            &Source::Worktree,
            &PathFilter::all(),
            &gauged(&gauge),
            &mut |p| {
                let mut changed = changed.lock().unwrap();
                if p.phase == Phase::Indexing && !*changed {
                    write(&dir, "b.toy", file("changed", 100, ""));
                    *changed = true;
                }
            },
        )
        .unwrap();
    assert_eq!((report.parsed, report.unreadable), (1, 2), "{report:?}");
    for path in ["b.toy", "c.toy"] {
        assert!(idx.file(&report.list, path).unwrap().is_none(), "{path}");
    }
    // Both are tried again next time.
    let again = idx
        .index_source(
            &open(&dir),
            &Source::Worktree,
            &PathFilter::all(),
            &gauged(&gauge),
        )
        .unwrap();
    assert_eq!((again.parsed, again.unreadable, again.reused), (2, 0, 1));
}

#[test]
fn a_shared_handle_keeps_limits_and_worktree() {
    let dir = init("parallel-shared-handle");
    write(&dir, "a.toy", file("a", 100, ""));
    write(&dir, "big1.toy", file("big", 3000, ""));
    write(&dir, "big2.toy", file("big", 3000, ""));
    commit_all(&dir, "base");
    // Uncommitted, so only the working tree has it.
    write(&dir, "new.toy", file("new", 100, ""));
    let handle = GitReader::open_isolated_with(&dir, ReadLimits::default().with_file_bytes(2000))
        .unwrap()
        .handle();
    let gauge = Gauge::new(u64::MAX);
    let mut idx = Index::open_with(
        folder("parallel-shared-handle"),
        IndexOptions::default().with_workers(4),
    )
    .unwrap();
    let report = idx
        .index_source(
            &handle,
            &Source::Worktree,
            &PathFilter::all(),
            &gauged(&gauge),
        )
        .unwrap();
    // The workers' handles refuse what the caller's refuses, and read the working tree.
    assert_eq!((report.listed, report.parsed, report.unreadable), (4, 2, 2));
    assert!(idx.file(&report.list, "new.toy").unwrap().is_some());
}
