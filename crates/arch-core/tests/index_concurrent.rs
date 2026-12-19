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
use arch_core::index::{Index, IndexError, Phase};
use support::index::{branch, folder, index, many_files, move_pointer, open, registry};
use support::{commit_all, init, write};

fn lock_file(at: &std::path::Path, name: &str) -> File {
    File::options()
        .read(true)
        .write(true)
        .open(at.join(name))
        .unwrap_or_else(|e| panic!("open {name}: {e}"))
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

#[test]
fn open_index_follows_a_moved_pointer() {
    let dir = init("index-moved-pointer");
    write(&dir, "a.toy", "type t:Alpha Alpha pub 1\n");
    commit_all(&dir, "base");
    let at = folder("moved-pointer");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.search("refs/heads/main", "alpha").unwrap().len(), 1);

    // Another process switches everyone to generation 2 (empty, as after a rebuild, which
    // creates the file before it moves the pointer).
    std::fs::write(at.join("index-v1-g2.sqlite"), b"").unwrap();
    move_pointer(&at, 2);
    assert!(idx.search("refs/heads/main", "alpha").unwrap().is_empty());
    assert!(idx.lists().unwrap().is_empty());
    assert!(at.join("index-v1-g2.sqlite").exists());
    // It let go of generation 1 and holds generation 2.
    assert!(
        frees_up(&lock_file(&at, "index-v1-g1.lock")),
        "g1 is still held"
    );
    assert!(lock_file(&at, "index-v1-g2.lock").try_lock().is_err());

    // Indexing now writes to generation 2, where a fresh process finds it.
    index(&mut idx, &open(&dir), &branch("main"));
    let mut fresh = Index::open(&at).unwrap();
    assert_eq!(fresh.search("refs/heads/main", "alpha").unwrap().len(), 1);
}

#[test]
fn bad_pointer_is_refused() {
    let at = folder("bad-pointer");
    let mut idx = Index::open(&at).unwrap();
    for bad in ["../../elsewhere\n", "0\n", "", "1 2\n"] {
        std::fs::write(at.join("index-v1.current"), bad).unwrap();
        let error = idx.lists().unwrap_err();
        assert!(
            matches!(error, IndexError::Damaged { .. }),
            "{bad:?}: {error}"
        );
        assert!(matches!(Index::open(&at), Err(IndexError::Damaged { .. })));
    }
    #[cfg(unix)]
    {
        let elsewhere = folder("bad-pointer-target");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("p"), "1\n").unwrap();
        std::fs::remove_file(at.join("index-v1.current")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("p"), at.join("index-v1.current")).unwrap();
        assert!(idx.lists().is_err(), "a linked pointer is followed");
    }
}

#[test]
fn generation_lock_is_shared_while_open() {
    let at = folder("generation-lock");
    let first = Index::open(&at).unwrap();
    let second = Index::open(&at).unwrap();
    let lock = lock_file(&at, "index-v1-g1.lock");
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
    let held = lock_file(&at, "index-v1.indexing.lock");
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
    let held = lock_file(&at, "index-v1.indexing.lock");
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
fn pointer_to_a_missing_generation_is_damage() {
    let at = folder("missing-generation");
    let mut idx = Index::open(&at).unwrap();
    move_pointer(&at, 7);
    assert!(matches!(idx.lists(), Err(IndexError::Damaged { .. })));
    assert!(matches!(Index::open(&at), Err(IndexError::Damaged { .. })));
    assert!(
        !at.join("index-v1-g7.sqlite").exists(),
        "an empty generation was made up"
    );
}

#[test]
fn a_removed_pointer_is_not_damage() {
    let at = folder("removed-pointer");
    let mut idx = Index::open(&at).unwrap();
    std::fs::remove_file(at.join("index-v1.current")).unwrap();
    // Not damage: rebuilding would not bring it back (the cache was cleaned under it).
    match idx.lists() {
        Err(IndexError::Io { source, .. }) => {
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("{other:?}"),
    }
}
