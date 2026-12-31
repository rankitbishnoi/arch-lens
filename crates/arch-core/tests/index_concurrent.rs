//! Several users of one index: the pointer to the live generation, the generation's shared
//! lock, and one indexing run at a time.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::fs::File;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use arch_core::git_reader::PathFilter;
use arch_core::index::{CheckOutcome, Index, IndexError, IndexOptions, Phase};
use support::index::{
    branch, folder, generation, index, is_rebuilt, many_files, move_pointer, open, raw,
    rebuild_often, registry, settled,
};

const MAIN: &str = "refs/heads/main";
use support::{commit_all, init, write};

fn lock_file(at: &std::path::Path, name: &str) -> File {
    File::options()
        .read(true)
        .write(true)
        .open(at.join(name))
        .unwrap_or_else(|e| panic!("open {name}: {e}"))
}

/// Opens `name` in `at` for locking, creating it.
fn lock_file_create(at: &std::path::Path, name: &str) -> File {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(at.join(name))
        .unwrap_or_else(|e| panic!("create {name}: {e}"))
}

/// Whether `file` can be locked exclusively within a few seconds. A lock that is free can look
/// held for a moment: a `git` child that another test is starting holds a copy of every open
/// descriptor until it runs `git`.
fn frees_up(file: &File) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if file.try_lock().is_ok() {
            return true;
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A repository with one file, indexed into `at`.
fn indexed(name: &str, at: &std::path::Path, options: IndexOptions) -> (std::path::PathBuf, Index) {
    let dir = init(name);
    write(&dir, "a.toy", "type t:Alpha Alpha pub 1\n");
    commit_all(&dir, "base");
    let mut idx = Index::open_with(at, options).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    (dir, idx)
}

/// Damages the stored definition, so the next connection to read it finds a checksum mismatch.
fn damage(at: &std::path::Path) {
    raw(at)
        .execute("UPDATE defs SET label = 'Alphx' WHERE id = 't:Alpha'", [])
        .unwrap();
}

#[test]
fn open_index_follows_a_moved_pointer() {
    let at = folder("moved-pointer");
    let (dir, mut idx) = indexed("index-moved-pointer", &at, IndexOptions::default());
    assert_eq!(idx.search(MAIN, "alpha").unwrap().len(), 1);

    // Another `Index` finds damage and rebuilds, moving everyone to generation 2.
    damage(&at);
    let mut other = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || other.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(generation(&at), 2);
    // The first `Index` is told once, then answers from the new, empty generation.
    assert!(is_rebuilt(&settled(|| idx.search(MAIN, "alpha"))));
    assert_eq!(idx.generation(), 2);
    assert!(idx.search(MAIN, "alpha").unwrap().is_empty());
    assert!(idx.lists().unwrap().is_empty());
    // It let go of generation 1 and holds generation 2.
    assert!(
        frees_up(&lock_file(&at, "index-v5-g1.lock")),
        "g1 is still held"
    );
    assert!(lock_file(&at, "index-v5-g2.lock").try_lock().is_err());

    // Indexing now writes to generation 2, where a fresh process finds it.
    index(&mut idx, &open(&dir), &branch("main"));
    let mut fresh = Index::open(&at).unwrap();
    assert_eq!(fresh.search(MAIN, "alpha").unwrap().len(), 1);
    assert_eq!(fresh.generation(), 2);
}

#[test]
fn a_bad_pointer_is_rebuilt() {
    let at = folder("bad-pointer");
    let mut idx = settled(|| Index::open_with(&at, rebuild_often())).unwrap();
    for bad in [
        "../../elsewhere\n",
        "0\n",
        "",
        "1 2\n",
        "99999999999999999999\n",
    ] {
        let before = idx.generation();
        std::fs::write(at.join("index-v5.current"), bad).unwrap();
        let error = settled(|| idx.lists());
        assert!(is_rebuilt(&error), "{bad:?}: {error:?}");
        assert!(generation(&at) > before, "{bad:?}");
        assert!(idx.lists().unwrap().is_empty());
        // Opening a bad pointer rebuilds too.
        std::fs::write(at.join("index-v5.current"), bad).unwrap();
        let reopened = settled(|| Index::open_with(&at, rebuild_often())).unwrap();
        assert_eq!(reopened.generation(), generation(&at));
        // And so does a check.
        std::fs::write(at.join("index-v5.current"), bad).unwrap();
        assert!(matches!(idx.check(), Ok(CheckOutcome::Rebuilt { .. })));
        assert_eq!(idx.generation(), generation(&at));
        assert!(idx.lists().unwrap().is_empty());
    }
    #[cfg(unix)]
    {
        let elsewhere = folder("bad-pointer-target");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("p"), "1\n").unwrap();
        std::fs::remove_file(at.join("index-v5.current")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("p"), at.join("index-v5.current")).unwrap();
        // A linked pointer is damage: never followed, and replaced by a rebuild.
        let before = idx.generation();
        assert!(is_rebuilt(&settled(|| idx.lists())));
        assert!(generation(&at) > before);
        assert_eq!(std::fs::read_to_string(elsewhere.join("p")).unwrap(), "1\n");
    }
}

#[test]
fn generation_lock_is_shared_while_open() {
    let at = folder("generation-lock");
    let first = Index::open(&at).unwrap();
    let second = Index::open(&at).unwrap();
    let lock = lock_file(&at, "index-v5-g1.lock");
    assert!(lock.try_lock().is_err(), "nobody may take it exclusively");
    lock.try_lock_shared().expect("others may share it");
    lock.unlock().unwrap();
    drop(first);
    assert!(lock.try_lock().is_err(), "the second index still holds it");
    drop(second);
    assert!(frees_up(&lock), "still held once every index is closed");
}

#[test]
fn second_indexer_waits_for_the_lock() {
    let dir = init("index-waits");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("waits");
    let mut idx = Index::open(&at).unwrap();
    // Another indexer holds the lock.
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let run = std::thread::spawn(move || {
        let report = index(&mut idx, &open(&dir), &branch("main"));
        done_tx.send(()).unwrap();
        report
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "the run did not wait for the lock"
    );
    held.unlock().unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the run finishes");
    assert_eq!(run.join().unwrap().parsed, 1);
}

#[test]
fn a_waiting_run_says_so() {
    let dir = init("index-waiting-progress");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("waiting-progress");
    let mut idx = Index::open(&at).unwrap();
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    let (phase_tx, phase_rx) = std::sync::mpsc::channel();
    let run = std::thread::spawn(move || {
        idx.index_source_with_progress(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
            &mut |p| {
                let _ = phase_tx.send(p.phase);
            },
        )
    });
    // The first thing the run says is that it waits, while the lock is still held.
    assert_eq!(
        phase_rx.recv_timeout(Duration::from_secs(10)),
        Ok(Phase::Waiting)
    );
    assert!(
        phase_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the run went on while the lock was held"
    );
    held.unlock().unwrap();
    let report = run
        .join()
        .unwrap()
        .expect("it finishes once the lock is free");
    assert_eq!(report.parsed, 1);
    let rest: Vec<Phase> = phase_rx.try_iter().collect();
    assert_eq!(rest.last(), Some(&Phase::Finished));
    assert!(!rest.contains(&Phase::Waiting), "{rest:?}");
}

#[test]
fn two_indexers_at_once_parse_each_file_once() {
    let dir = init("index-two-indexers");
    many_files(&dir, "src", 40, "item");
    commit_all(&dir, "base");
    let at = folder("two-indexers");
    let barrier = Arc::new(Barrier::new(2));
    let runs: Vec<_> = (0..2)
        .map(|_| {
            let (dir, at, barrier) = (dir.clone(), at.clone(), barrier.clone());
            std::thread::spawn(move || {
                let opened = Index::open(&at);
                let handle = open(&dir);
                // Wait even when opening failed, so the other thread is not left waiting.
                barrier.wait();
                index(&mut opened.unwrap(), &handle, &branch("main"))
            })
        })
        .collect();
    let reports: Vec<_> = runs.into_iter().map(|r| r.join().unwrap()).collect();
    let parsed: usize = reports.iter().map(|r| r.parsed).sum();
    assert_eq!(parsed, 40, "{reports:?}");
    let mut idx = Index::open(&at).unwrap();
    assert_eq!(idx.search("refs/heads/main", "item").unwrap().len(), 40);
    assert_eq!(
        idx.symbol_by_id("refs/heads/main", "t:src.item007", 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn opening_a_new_index_at_once_never_fails() {
    for round in 0..10 {
        let at = folder(&format!("open-at-once-{round}"));
        let barrier = Arc::new(Barrier::new(4));
        let opens: Vec<_> = (0..4)
            .map(|_| {
                let (at, barrier) = (at.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    Index::open(&at).map(drop)
                })
            })
            .collect();
        for open in opens {
            open.join()
                .unwrap()
                .unwrap_or_else(|e| panic!("round {round}: {e}"));
        }
    }
}

#[test]
fn a_pointer_to_a_missing_generation_is_rebuilt() {
    let at = folder("missing-generation");
    let (dir, mut idx) = indexed("index-missing-generation", &at, rebuild_often());
    move_pointer(&at, 7);
    assert!(is_rebuilt(&settled(|| idx.lists())));
    // The next number past every generation the folder has seen.
    assert_eq!(generation(&at), 8);
    assert!(
        !at.join("index-v5-g7.sqlite").exists(),
        "the missing generation was made up"
    );
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
    // Opening on a missing generation rebuilds too.
    move_pointer(&at, 20);
    let reopened = settled(|| Index::open_with(&at, rebuild_often())).unwrap();
    assert_eq!(reopened.generation(), 21);
}

#[test]
fn a_pointer_removed_by_clean_is_recreated_and_reported_rebuilt() {
    let at = folder("removed-pointer");
    let (_dir, mut idx) = indexed("index-removed-pointer", &at, IndexOptions::default());
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    // While another run holds the repository, it says so rather than wait.
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    assert!(matches!(
        idx.lists(),
        Err(IndexError::RebuildWaiting { .. })
    ));
    held.unlock().unwrap();
    // Then the pointer is written again, to a new generation, and the caller told once.
    assert!(is_rebuilt(&settled(|| idx.lists())));
    assert_eq!(generation(&at), 2);
    assert_eq!(idx.generation(), 2);
    assert!(idx.lists().unwrap().is_empty());
}

#[test]
fn a_rebuild_writes_the_next_generation_and_moves_the_pointer() {
    let at = folder("rebuild-next");
    let (dir, mut idx) = indexed("index-rebuild-next", &at, IndexOptions::default());
    damage(&at);
    let mut fresh = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || fresh.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(generation(&at), 2);
    assert!(at.join("index-v5-g2.sqlite").exists());
    // Its tables are in the database file itself, not only in a write-ahead log.
    drop(fresh);
    let conn = rusqlite::Connection::open_with_flags(
        at.join("index-v5-g2.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let tables: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(tables > 0);
    drop(conn);
    assert!(is_rebuilt(&settled(|| idx.lists())));
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
}

#[test]
fn generation_numbers_are_never_reused() {
    let at = folder("never-reused");
    let (_dir, mut idx) = indexed("index-never-reused", &at, IndexOptions::default());
    // A generation 5 someone still holds, left from before.
    let stale = lock_file_create(&at, "index-v5-g5.lock");
    stale.lock_shared().unwrap();
    damage(&at);
    let mut fresh = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || fresh.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(
        generation(&at),
        6,
        "a number some file still has is not used again"
    );
    assert!(is_rebuilt(&settled(|| idx.lists())));
    assert_eq!(idx.generation(), 6);
    assert!(
        at.join("index-v5-g5.lock").exists(),
        "a held generation is kept"
    );
    drop(stale);
}

#[test]
fn a_generation_number_past_the_pointer_limit_is_refused() {
    let at = folder("number-limit");
    let (_dir, idx) = indexed("index-number-limit", &at, IndexOptions::default());
    drop(idx);
    let last = lock_file_create(&at, "index-v5-g9999999999999999999.lock");
    last.lock_shared().unwrap();
    damage(&at);
    let mut fresh = Index::open(&at).unwrap();
    let result = settled(|| fresh.symbol_by_id(MAIN, "t:Alpha", 10));
    assert!(matches!(result, Err(IndexError::Io { .. })), "{result:?}");
    assert_eq!(generation(&at), 1, "nothing was switched");
    drop(last);
}

#[test]
fn a_waiting_indexer_writes_to_the_new_generation() {
    let at = folder("waiting-new-generation");
    let (dir, mut idx) = indexed("index-waiting-new-generation", &at, IndexOptions::default());
    // An empty generation made elsewhere, to switch to while the lock is held, as a rebuild
    // in another process would.
    let spare = folder("waiting-new-generation-spare");
    drop(Index::open(&spare).unwrap());
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let run = std::thread::spawn(move || {
        let report = index(&mut idx, &open(&dir), &branch("main"));
        done_tx.send(()).unwrap();
        (report, idx)
    });
    assert!(done_rx.recv_timeout(Duration::from_millis(300)).is_err());
    std::fs::copy(
        spare.join("index-v5-g1.sqlite"),
        at.join("index-v5-g2.sqlite"),
    )
    .unwrap();
    move_pointer(&at, 2);
    held.unlock().unwrap();
    let (report, idx) = run.join().unwrap();
    assert!(report.rebuilt, "{report:?}");
    assert_eq!(idx.generation(), 2);
    drop(idx);
    let mut fresh = Index::open(&at).unwrap();
    assert_eq!(fresh.generation(), 2);
    assert_eq!(fresh.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
    // Swept by the run; a moment's hold by another test's `git` child leaves it to the next
    // run's sweep.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while at.join("index-v5-g1.sqlite").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        fresh.drop_list("refs/heads/none").unwrap();
    }
    assert!(
        !at.join("index-v5-g1.sqlite").exists(),
        "the old generation was swept"
    );
}

#[test]
fn a_rebuild_sweeps_the_generation_it_replaced() {
    // A `git` child another test is starting can hold any lock for a moment, and the sweep
    // rightly leaves a held generation; so a few tries, each from the start. On a busy machine such
    // moments are long and many: three tries in a row have met one.
    let mut left = Vec::new();
    for attempt in 0..10 {
        let at = folder(&format!("rebuild-sweeps-{attempt}"));
        let (_dir, idx) = indexed("index-rebuild-sweeps", &at, IndexOptions::default());
        damage(&at);
        // This `Index`'s connection checked the file when it indexed; a fresh one has not.
        drop(idx);
        let mut idx = Index::open(&at).unwrap();
        assert!(is_rebuilt(&settled(
            || idx.symbol_by_id(MAIN, "t:Alpha", 10)
        )));
        assert!(at.join("index-v5-g2.sqlite").exists());
        left = [
            "index-v5-g1.sqlite",
            "index-v5-g1.sqlite-wal",
            "index-v5-g1.sqlite-shm",
            "index-v5-g1.lock",
        ]
        .into_iter()
        .filter(|name| at.join(name).exists())
        .collect();
        if left.is_empty() {
            return;
        }
    }
    panic!("{left:?} are left");
}

#[test]
fn a_second_rebuild_within_the_interval_is_reported() {
    let at = folder("rebuild-limit");
    let (dir, idx) = indexed("index-rebuild-limit", &at, IndexOptions::default());
    damage(&at);
    drop(idx);
    let mut idx = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || idx.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    index(&mut idx, &open(&dir), &branch("main"));
    damage(&at);
    drop(idx);
    let mut idx = Index::open(&at).unwrap();
    let second = settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10));
    assert!(
        matches!(second, Err(IndexError::Damaged { .. })),
        "{second:?}"
    );
    assert_eq!(generation(&at), 2, "no second rebuild within the hour");
}

#[test]
fn after_the_interval_it_rebuilds_again() {
    let at = folder("rebuild-again");
    let (dir, mut idx) = indexed("index-rebuild-again", &at, rebuild_often());
    for round in 0..2u64 {
        damage(&at);
        drop(idx);
        idx = settled(|| Index::open_with(&at, rebuild_often())).unwrap();
        assert!(is_rebuilt(&settled(
            || idx.symbol_by_id(MAIN, "t:Alpha", 10)
        )));
        assert_eq!(generation(&at), 2 + round);
        index(&mut idx, &open(&dir), &branch("main"));
    }
}

#[test]
fn damage_found_by_a_query_while_indexing_is_rebuild_waiting() {
    let at = folder("query-waiting");
    let (_dir, idx) = indexed("index-query-waiting", &at, IndexOptions::default());
    drop(idx);
    damage(&at);
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let at2 = at.clone();
    std::thread::spawn(move || {
        let mut idx = Index::open(&at2).unwrap();
        let first = idx.symbol_by_id(MAIN, "t:Alpha", 10);
        tx.send((first, idx)).unwrap();
    });
    let (first, mut idx) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the query does not wait for the lock");
    assert!(
        matches!(first, Err(IndexError::RebuildWaiting { .. })),
        "{first:?}"
    );
    assert_eq!(generation(&at), 1);
    held.unlock().unwrap();
    assert!(is_rebuilt(&settled(
        || idx.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(generation(&at), 2);
}

#[test]
fn open_on_damage_while_indexing_is_rebuild_waiting() {
    let at = folder("open-waiting");
    drop(Index::open(&at).unwrap());
    // An overwritten header: SQLite no longer sees a database.
    let file = at.join("index-v5-g1.sqlite");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[..100].fill(0x5a);
    std::fs::write(&file, bytes).unwrap();
    let held = lock_file(&at, "index-v5.indexing.lock");
    held.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let at2 = at.clone();
    std::thread::spawn(move || tx.send(Index::open(&at2).map(drop)).unwrap());
    let opened = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("opening does not wait for the lock");
    assert!(
        matches!(opened, Err(IndexError::RebuildWaiting { .. })),
        "{opened:?}"
    );
    held.unlock().unwrap();
    assert_eq!(settled(|| Index::open(&at)).unwrap().generation(), 2);
}

#[test]
fn index_source_rebuilds_and_finishes_its_run() {
    let at = folder("index-source-rebuilds");
    let dir = init("index-source-rebuilds");
    many_files(&dir, "src", 5, "item");
    commit_all(&dir, "base");
    let mut idx = Index::open(&at).unwrap();
    // The next stored file's id is past the largest the index can hold: the file is damaged.
    raw(&at)
        .execute(
            "INSERT INTO sqlite_sequence(name, seq) VALUES('blobs', ?1)",
            [(1i64 << 39) - 2],
        )
        .unwrap();
    let report = index(&mut idx, &open(&dir), &branch("main"));
    assert!(report.rebuilt);
    assert_eq!((report.parsed, report.listed), (5, 5));
    assert_eq!(generation(&at), 2);
    assert_eq!(idx.search(MAIN, "item").unwrap().len(), 5);
}

#[test]
fn a_generation_lock_file_removed_under_a_waiter_is_taken_again() {
    let at = folder("lock-file-removed");
    drop(Index::open(&at).unwrap());
    // A sweep or a clean holds generation 1's lock; an opener waits on it.
    let sweeper = lock_file(&at, "index-v5-g1.lock");
    sweeper.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let at2 = at.clone();
    std::thread::spawn(move || tx.send(Index::open(&at2)).unwrap());
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "it waits"
    );
    // The lock file is removed and the lock let go, as a sweep does.
    std::fs::remove_file(at.join("index-v5-g1.lock")).unwrap();
    drop(sweeper);
    let idx = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(idx.generation(), 1);
    // It holds the lock file that is there now, not the removed one.
    let now = lock_file(&at, "index-v5-g1.lock");
    assert!(now.try_lock().is_err(), "the lock at the name is not held");
    drop(idx);
}

#[test]
fn a_removed_pointer_after_locking_starts_over() {
    let at = folder("pointer-removed-after-lock");
    drop(Index::open(&at).unwrap());
    let sweeper = lock_file(&at, "index-v5-g1.lock");
    sweeper.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let at2 = at.clone();
    std::thread::spawn(move || tx.send(Index::open(&at2)).unwrap());
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "it waits"
    );
    // A clean removes the pointer while the opener waits for the generation.
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    drop(sweeper);
    let idx = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(
        idx.generation(),
        2,
        "it made a new generation rather than open the old one"
    );
    assert_eq!(generation(&at), 2);
}

#[test]
fn drop_list_after_another_index_rebuilt_is_rebuilt() {
    let at = folder("drop-after-rebuild");
    let (dir, mut idx) = indexed("index-drop-after-rebuild", &at, IndexOptions::default());
    damage(&at);
    let mut other = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || other.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    index(&mut other, &open(&dir), &branch("main"));
    // Told once, dropping nothing; then the list the other `Index` indexed again is dropped.
    assert!(is_rebuilt(&idx.drop_list(MAIN)));
    assert!(idx.drop_list(MAIN).unwrap());
    assert!(!idx.drop_list(MAIN).unwrap());
}

#[test]
fn drop_list_on_a_bad_pointer_rebuilds() {
    let at = folder("drop-bad-pointer");
    let (_dir, mut idx) = indexed("index-drop-bad-pointer", &at, IndexOptions::default());
    std::fs::write(at.join("index-v5.current"), "nonsense\n").unwrap();
    assert!(is_rebuilt(&idx.drop_list(MAIN)));
    assert_eq!(generation(&at), 2);
    assert!(!idx.drop_list(MAIN).unwrap());
}

#[test]
fn drop_list_on_a_damaged_page_rebuilds() {
    let at = folder("drop-damaged-page");
    let (_dir, idx) = indexed("index-drop-damaged-page", &at, IndexOptions::default());
    drop(idx);
    support::index::checkpoint(&at);
    // The page type of the file list's leaf page: SQLite finds it malformed when it reads it.
    let (size, pages) = support::index::leaf_pages(&at, "ref_files");
    let file = support::index::live_file(&at);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[(pages[0] as usize - 1) * size] = 0xff;
    std::fs::write(&file, bytes).unwrap();
    let mut idx = Index::open(&at).unwrap();
    let dropped = settled(|| idx.drop_list(MAIN));
    assert!(is_rebuilt(&dropped), "{dropped:?}");
    assert_eq!(generation(&at), 2);
    assert!(!idx.drop_list(MAIN).unwrap());
}

#[test]
fn index_source_on_a_bad_pointer_rebuilds_and_says_so() {
    let at = folder("index-source-bad-pointer");
    let (dir, mut idx) = indexed("index-source-bad-pointer", &at, IndexOptions::default());
    std::fs::write(at.join("index-v5.current"), "nonsense\n").unwrap();
    let report = index(&mut idx, &open(&dir), &branch("main"));
    assert!(report.rebuilt);
    assert_eq!(generation(&at), 2);
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
}

#[test]
fn a_replacement_seen_by_a_failed_run_is_told_by_the_next_call() {
    let at = folder("replacement-told-later");
    let (dir, mut idx) = indexed("index-replacement-told-later", &at, IndexOptions::default());
    damage(&at);
    let mut other = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || other.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    // A run that fails for another reason after moving to the new generation.
    let failed = idx.index_source(
        &open(&dir),
        &branch("no-such-branch"),
        &PathFilter::all(),
        &registry(),
    );
    assert!(matches!(failed, Err(IndexError::Reader(_))), "{failed:?}");
    assert!(is_rebuilt(&idx.lists()));
    assert!(idx.lists().unwrap().is_empty());
}

#[test]
fn a_rebuild_that_fails_does_not_use_up_the_hour() {
    let at = folder("failed-rebuild-not-counted");
    let (_dir, idx) = indexed(
        "index-failed-rebuild-not-counted",
        &at,
        IndexOptions::default(),
    );
    drop(idx);
    // No number is left past this file's, so the first rebuild fails.
    let last = at.join("index-v5-g9999999999999999999.lock");
    std::fs::write(&last, "").unwrap();
    damage(&at);
    let mut idx = Index::open(&at).unwrap();
    let first = settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10));
    assert!(matches!(first, Err(IndexError::Io { .. })), "{first:?}");
    assert_eq!(generation(&at), 1);
    // Once the cause is gone, the next call rebuilds, within the same hour.
    std::fs::remove_file(&last).unwrap();
    assert!(is_rebuilt(&settled(
        || idx.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_rebuild_that_fails_leaves_no_files_behind() {
    let at = folder("failed-rebuild-no-files");
    let (_dir, idx) = indexed(
        "index-failed-rebuild-no-files",
        &at,
        IndexOptions::default(),
    );
    drop(idx);
    // A folder where SQLite wants generation 2's rollback journal: creating it fails.
    let journal = at.join("index-v5-g2.sqlite-journal");
    std::fs::create_dir(&journal).unwrap();
    damage(&at);
    let mut idx = Index::open(&at).unwrap();
    for _ in 0..3 {
        let failed = settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10));
        assert!(
            matches!(failed, Err(IndexError::Database { .. })),
            "{failed:?}"
        );
        assert_eq!(generation(&at), 1);
        assert!(
            !at.join("index-v5-g2.sqlite").exists(),
            "a failed try left its file"
        );
        assert!(
            !at.join("index-v5-g3.sqlite").exists(),
            "failed tries pile up"
        );
    }
    std::fs::remove_dir(&journal).unwrap();
    assert!(is_rebuilt(&settled(
        || idx.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_first_pointer_that_fails_leaves_no_files_behind() {
    let at = folder("failed-first-pointer-no-files");
    drop(Index::open(&at).unwrap());
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    let journal = at.join("index-v5-g2.sqlite-journal");
    std::fs::create_dir(&journal).unwrap();
    for _ in 0..3 {
        assert!(Index::open(&at).is_err());
        assert!(
            !at.join("index-v5-g2.sqlite").exists(),
            "a failed try left its file"
        );
        assert!(!at.join("index-v5.current").exists());
    }
    std::fs::remove_dir(&journal).unwrap();
    assert_eq!(Index::open(&at).unwrap().generation(), 2);
}

/// A link at `name` in `at`, to a file in a folder of its own, which is returned.
#[cfg(unix)]
fn plant_link(at: &std::path::Path, name: &str, tag: &str) -> std::path::PathBuf {
    let target = folder(&format!("planted-target-{tag}"));
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(target.join("x"), at.join(name)).unwrap();
    target
}

/// Whether `at/name` is still a symbolic link.
#[cfg(unix)]
fn is_link(at: &std::path::Path, name: &str) -> bool {
    std::fs::symlink_metadata(at.join(name)).is_ok_and(|m| m.file_type().is_symlink())
}

#[cfg(unix)]
#[test]
fn a_link_at_a_generation_lock_name_is_stepped_past_by_sweeps() {
    let at = folder("sweep-steps-past-link");
    let (dir, mut idx) = indexed("index-sweep-steps-past-link", &at, IndexOptions::default());
    let target = plant_link(&at, "index-v5-g5.lock", "sweep");
    // Every run and drop sweeps first; the link must not stop them.
    index(&mut idx, &open(&dir), &branch("main"));
    assert!(!idx.drop_list("refs/heads/none").unwrap());
    assert!(is_link(&at, "index-v5-g5.lock"), "the link was removed");
    assert_eq!(
        std::fs::read_dir(&target).unwrap().count(),
        0,
        "the link was followed"
    );
}

#[cfg(unix)]
#[test]
fn a_link_at_a_generation_name_does_not_stop_a_rebuild() {
    let at = folder("rebuild-steps-past-link");
    let (dir, idx) = indexed(
        "index-rebuild-steps-past-link",
        &at,
        IndexOptions::default(),
    );
    drop(idx);
    let target = plant_link(&at, "index-v5-g2.sqlite", "rebuild");
    damage(&at);
    let mut idx = Index::open(&at).unwrap();
    assert!(is_rebuilt(&settled(
        || idx.symbol_by_id(MAIN, "t:Alpha", 10)
    )));
    // The number the link has is not used again; the link stays.
    assert_eq!(generation(&at), 3);
    assert!(is_link(&at, "index-v5-g2.sqlite"));
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_pointer_that_is_a_link_is_rebuilt_without_following_it() {
    let at = folder("pointer-link-rebuilt");
    let (dir, idx) = indexed("index-pointer-link-rebuilt", &at, IndexOptions::default());
    drop(idx);
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    let target = plant_link(&at, "index-v5.current", "pointer-open");
    std::fs::write(target.join("x"), "1\n").unwrap();
    let mut idx = settled(|| Index::open(&at)).unwrap();
    assert_eq!(idx.generation(), 2);
    assert_eq!(generation(&at), 2);
    assert_eq!(
        std::fs::read_to_string(target.join("x")).unwrap(),
        "1\n",
        "written through"
    );
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
}

#[test]
fn a_pointer_over_the_size_limit_is_rebuilt() {
    let at = folder("pointer-too-large");
    let (_dir, mut idx) = indexed("index-pointer-too-large", &at, IndexOptions::default());
    std::fs::write(at.join("index-v5.current"), vec![b'1'; (1 << 20) + 1]).unwrap();
    assert!(is_rebuilt(&settled(|| idx.lists())));
    assert_eq!(generation(&at), 2);
}

#[cfg(unix)]
#[test]
fn a_check_on_a_pointer_that_is_a_link_rebuilds() {
    let at = folder("check-pointer-link");
    let (_dir, mut idx) = indexed("index-check-pointer-link", &at, IndexOptions::default());
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    plant_link(&at, "index-v5.current", "pointer-check");
    let outcome = settled(|| idx.check());
    assert!(
        matches!(outcome, Ok(CheckOutcome::Rebuilt { .. })),
        "{outcome:?}"
    );
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_pointer_that_is_a_folder_is_left_and_reported() {
    let at = folder("pointer-folder");
    let (_dir, idx) = indexed("index-pointer-folder", &at, IndexOptions::default());
    drop(idx);
    std::fs::remove_file(at.join("index-v5.current")).unwrap();
    std::fs::create_dir(at.join("index-v5.current")).unwrap();
    // It cannot be replaced without removing a folder, which the index never does.
    let opened = settled(|| Index::open(&at));
    assert!(matches!(opened, Err(IndexError::Io { .. })), "{opened:?}");
    assert!(at.join("index-v5.current").is_dir());
    assert!(
        !at.join("index-v5-g2.sqlite").exists(),
        "a failed try left its file"
    );
}
