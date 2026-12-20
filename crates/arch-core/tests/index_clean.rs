//! Removing an index from the cache: only what no process holds, the pointer before the live
//! generation's files, and nothing that is not this index's own.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arch_core::index::{Index, IndexError, clean, clean_all};
use support::index::{folder, make_private};

/// Opens and closes the index in `at` on 4 threads while `clean` runs over and over for
/// `run`; returns every error an open gave.
fn open_while_cleaning(at: &std::path::Path, run: Duration) -> Vec<String> {
    drop(Index::open(at).unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let openers: Vec<_> = (0..4)
        .map(|_| {
            let (at, stop) = (at.to_path_buf(), stop.clone());
            std::thread::spawn(move || {
                let mut errors = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    // Damage found while clean holds the repository is `RebuildWaiting`; found
                    // after, it is rebuilt once and then, within the hour, `Damaged`.
                    if let Err(e) = Index::open(&at) {
                        errors.push(format!("{e:?}"));
                    }
                    // Leave gaps, so clean finds the generation free now and then.
                    std::thread::sleep(Duration::from_millis(3));
                }
                errors
            })
        })
        .collect();
    let deadline = Instant::now() + run;
    let mut removed = 0;
    let limit = Instant::now() + Duration::from_secs(10);
    // At least `run`, and on a busy machine until clean has found the index free once.
    while Instant::now() < deadline || (removed == 0 && Instant::now() < limit) {
        removed += clean(at).unwrap().removed.len();
    }
    stop.store(true, Ordering::Relaxed);
    let errors: Vec<String> = openers
        .into_iter()
        .flat_map(|o| o.join().unwrap())
        .collect();
    assert!(removed > 0, "clean never found the index free");
    errors
}

#[test]
fn an_opener_during_clean_never_rebuilds() {
    let at = folder("clean-opener-never-rebuilds");
    let errors = open_while_cleaning(&at, Duration::from_secs(2));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn an_open_racing_clean_succeeds() {
    let at = folder("clean-open-racing");
    let errors = open_while_cleaning(&at, Duration::from_millis(500));
    assert!(errors.is_empty(), "{errors:?}");
    // The folder and its indexing lock stay.
    assert!(at.join("index-v2.indexing.lock").exists());
    Index::open(&at).unwrap();
}

#[test]
fn pointer_temporaries_are_removed() {
    let at = folder("clean-temporaries");
    drop(Index::open(&at).unwrap());
    std::fs::write(at.join(".index-v2.current.tmp-123-0"), "2\n").unwrap();
    let report = clean(&at).unwrap();
    assert!(
        report
            .removed
            .iter()
            .any(|(p, _)| p.ends_with(".index-v2.current.tmp-123-0")),
        "{report:?}"
    );
    assert!(!at.join(".index-v2.current.tmp-123-0").exists());
}

#[test]
fn clean_removes_every_generation_and_reports_sizes() {
    let at = folder("clean-everything");
    drop(Index::open(&at).unwrap());
    // A generation left from before.
    std::fs::write(at.join("index-v2-g7.sqlite"), vec![0u8; 4096]).unwrap();
    let report = clean(&at).unwrap();
    let mut names: Vec<String> = report
        .removed
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert!(names.contains(&"index-v2.current".to_owned()), "{names:?}");
    assert!(
        names.contains(&"index-v2-g1.sqlite".to_owned()),
        "{names:?}"
    );
    assert!(names.contains(&"index-v2-g1.lock".to_owned()), "{names:?}");
    assert!(
        names.contains(&"index-v2-g7.sqlite".to_owned()),
        "{names:?}"
    );
    // The pointer goes before the live generation's files, so an opener meanwhile never finds
    // a pointer to a missing file.
    let at_position = |name: &str| {
        report
            .removed
            .iter()
            .position(|(p, _)| p.ends_with(name))
            .unwrap()
    };
    assert!(at_position("index-v2.current") < at_position("index-v2-g1.sqlite"));
    assert!(at_position("index-v2-g1.sqlite") < at_position("index-v2-g1.lock"));
    let g7 = report
        .removed
        .iter()
        .find(|(p, _)| p.ends_with("index-v2-g7.sqlite"))
        .unwrap();
    assert_eq!(g7.1, 4096);
    assert!(
        report.in_use.is_empty() && report.left.is_empty(),
        "{report:?}"
    );
    // What is left: the folder and its indexing lock.
    let left: Vec<_> = std::fs::read_dir(&at)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["index-v2.indexing.lock"]);
    // Nothing more to remove.
    assert!(clean(&at).unwrap().removed.is_empty());
}

#[test]
fn a_held_generation_is_in_use_and_kept() {
    let at = folder("clean-held");
    let idx = Index::open(&at).unwrap();
    let report = clean(&at).unwrap();
    assert!(report.removed.is_empty(), "{report:?}");
    assert_eq!(report.in_use, [at.join("index-v2-g1.sqlite")]);
    assert!(at.join("index-v2.current").exists());
    drop(idx);
}

#[test]
fn others_files_and_links_are_left() {
    let at = folder("clean-others");
    drop(Index::open(&at).unwrap());
    let target = folder("clean-others-target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("x"), "keep").unwrap();
    std::fs::write(at.join("index-v1-g1.sqlite"), "another version").unwrap();
    std::fs::write(at.join("notes.txt"), "not ours").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(target.join("x"), at.join("index-v2-g9.lock")).unwrap();
    let report = clean(&at).unwrap();
    let mut left: Vec<String> = report
        .left
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    left.sort();
    #[cfg(unix)]
    assert_eq!(
        left,
        ["index-v1-g1.sqlite", "index-v2-g9.lock", "notes.txt"]
    );
    assert!(at.join("notes.txt").exists() && at.join("index-v1-g1.sqlite").exists());
    #[cfg(unix)]
    {
        assert!(std::fs::symlink_metadata(at.join("index-v2-g9.lock")).is_ok());
        assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "keep");
        // Opening steps past it, to a number above it, and leaves it as it is.
        assert_eq!(Index::open(&at).unwrap().generation(), 10);
        assert!(std::fs::symlink_metadata(at.join("index-v2-g9.lock")).is_ok());
        assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "keep");
    }
}

#[test]
fn a_missing_folder_has_nothing_to_remove() {
    let at = folder("clean-missing");
    let report = clean(&at).unwrap();
    assert!(report.removed.is_empty() && report.in_use.is_empty() && report.left.is_empty());
    assert!(!at.exists(), "clean made the folder");
}

#[cfg(unix)]
#[test]
fn a_folder_others_can_use_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let at = folder("clean-open-to-others");
    drop(Index::open(&at).unwrap());
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    let refused = clean(&at);
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(refused, Err(IndexError::Io { .. })), "{refused:?}");
    assert!(at.join("index-v2-g1.sqlite").exists());
}

#[test]
fn clean_all_takes_only_repository_folders() {
    let root = folder("clean-all-root");
    make_private(&root);
    let a = root.join("0123456789abcdef");
    let b = root.join("fedcba9876543210");
    drop(Index::open(&a).unwrap());
    drop(Index::open(&b).unwrap());
    let other = root.join("not-a-repository");
    make_private(&other);
    std::fs::write(other.join("index-v2.current"), "1\n").unwrap();
    std::fs::write(root.join("README"), "keep").unwrap();
    let reports: Vec<_> = clean_all(&root)
        .unwrap()
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        reports.iter().map(|r| r.folder.clone()).collect::<Vec<_>>(),
        [a.clone(), b.clone()]
    );
    assert!(!a.join("index-v2.current").exists() && !b.join("index-v2.current").exists());
    assert!(other.join("index-v2.current").exists() && root.join("README").exists());
    assert!(clean_all(folder("clean-all-missing")).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn clean_all_carries_on_past_a_folder_it_cannot_clean() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = folder("clean-all-carries-on");
    make_private(&root);
    let bad = root.join("0000000000000000");
    let good = root.join("ffffffffffffffff");
    drop(Index::open(&bad).unwrap());
    drop(Index::open(&good).unwrap());
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
    let results = clean_all(&root).unwrap();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(results.len(), 2);
    assert!(
        matches!(results[0], Err(IndexError::Io { .. })),
        "{results:?}"
    );
    assert!(!results[1].as_ref().unwrap().removed.is_empty());
    assert!(!good.join("index-v2.current").exists());
    assert!(bad.join("index-v2.current").exists());
}

#[test]
fn a_name_no_index_file_could_have_is_left() {
    let at = folder("clean-odd-names");
    drop(Index::open(&at).unwrap());
    std::fs::write(at.join(".git"), "not ours").unwrap();
    std::fs::write(at.join("a\\b"), "not ours").unwrap();
    let report = clean(&at).unwrap();
    assert_eq!(report.left.len(), 2, "{report:?}");
    assert!(!at.join("index-v2.current").exists());
}

#[cfg(unix)]
#[test]
fn a_pointer_that_cannot_be_read_does_not_stop_clean() {
    let at = folder("clean-unreadable-pointer");
    drop(Index::open(&at).unwrap());
    let target = folder("clean-unreadable-pointer-target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("x"), "1\n").unwrap();
    std::fs::remove_file(at.join("index-v2.current")).unwrap();
    std::os::unix::fs::symlink(target.join("x"), at.join("index-v2.current")).unwrap();
    let report = clean(&at).unwrap();
    assert!(!at.join("index-v2-g1.sqlite").exists(), "{report:?}");
    assert_eq!(report.left, [at.join("index-v2.current")], "{report:?}");
    assert!(std::fs::symlink_metadata(at.join("index-v2.current")).is_ok());
    assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "1\n");
    // A folder there is left and listed too.
    std::fs::remove_file(at.join("index-v2.current")).unwrap();
    std::fs::create_dir(at.join("index-v2.current")).unwrap();
    let report = clean(&at).unwrap();
    assert_eq!(report.left, [at.join("index-v2.current")], "{report:?}");
}

#[test]
fn a_pointer_over_the_size_limit_is_removed_by_clean() {
    let at = folder("clean-large-pointer");
    drop(Index::open(&at).unwrap());
    std::fs::write(at.join("index-v2.current"), vec![b'1'; (1 << 20) + 1]).unwrap();
    let report = clean(&at).unwrap();
    assert!(!at.join("index-v2.current").exists(), "{report:?}");
    assert!(!at.join("index-v2-g1.sqlite").exists(), "{report:?}");
}

#[cfg(unix)]
#[test]
fn a_folder_that_is_a_link_is_refused() {
    let real = folder("clean-link-real");
    drop(Index::open(&real).unwrap());
    let at = folder("clean-link");
    std::os::unix::fs::symlink(&real, &at).unwrap();
    assert!(matches!(clean(&at), Err(IndexError::Io { .. })));
    assert!(
        real.join("index-v2-g1.sqlite").exists(),
        "the link was followed"
    );
}

#[cfg(unix)]
#[test]
fn clean_all_skips_a_repository_folder_that_is_a_link() {
    let root = folder("clean-all-link-root");
    make_private(&root);
    let real = folder("clean-all-link-real");
    drop(Index::open(&real).unwrap());
    std::os::unix::fs::symlink(&real, root.join("0123456789abcdef")).unwrap();
    let results = clean_all(&root).unwrap();
    assert!(results.is_empty(), "{results:?}");
    assert!(
        real.join("index-v2-g1.sqlite").exists(),
        "the link was followed"
    );
}

#[cfg(unix)]
#[test]
fn a_link_left_by_clean_does_not_stop_the_next_open() {
    let at = folder("clean-link-then-open");
    drop(Index::open(&at).unwrap());
    let target = folder("clean-link-then-open-target");
    std::fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(target.join("x"), at.join("index-v2-g4.lock")).unwrap();
    let report = clean(&at).unwrap();
    assert_eq!(report.left, [at.join("index-v2-g4.lock")], "{report:?}");
    assert!(!at.join("index-v2.current").exists());
    // The next open makes a new index past the link's number, and leaves the link alone.
    let idx = Index::open(&at).unwrap();
    assert_eq!(idx.generation(), 5);
    assert!(std::fs::symlink_metadata(at.join("index-v2-g4.lock")).is_ok());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

/// A link at `name` in `at` to a file in a folder of its own; returns that folder.
#[cfg(unix)]
fn link_at(at: &std::path::Path, name: &str, tag: &str) -> std::path::PathBuf {
    let target = folder(&format!("clean-link-target-{tag}"));
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("x"), "keep").unwrap();
    std::os::unix::fs::symlink(target.join("x"), at.join(name)).unwrap();
    target
}

#[cfg(unix)]
#[test]
fn a_generation_with_a_linked_lock_is_kept_and_reported() {
    let at = folder("clean-linked-lock");
    drop(Index::open(&at).unwrap());
    std::fs::write(at.join("index-v2-g7.sqlite"), "old").unwrap();
    let target = link_at(&at, "index-v2-g7.lock", "lock");
    let report = clean(&at).unwrap();
    // No lock can show generation 7 is free: its database stays, and the link with it.
    assert_eq!(report.in_use, [at.join("index-v2-g7.sqlite")], "{report:?}");
    assert_eq!(report.left, [at.join("index-v2-g7.lock")], "{report:?}");
    assert!(at.join("index-v2-g7.sqlite").exists());
    assert!(std::fs::symlink_metadata(at.join("index-v2-g7.lock")).is_ok());
    assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "keep");
    // The live generation, which has its own lock, still goes.
    assert!(!at.join("index-v2-g1.sqlite").exists(), "{report:?}");
}

#[cfg(unix)]
#[test]
fn a_live_generation_with_a_linked_lock_is_kept_and_reported() {
    let at = folder("clean-linked-live-lock");
    drop(Index::open(&at).unwrap());
    std::fs::remove_file(at.join("index-v2-g1.lock")).unwrap();
    let target = link_at(&at, "index-v2-g1.lock", "live-lock");
    let report = clean(&at).unwrap();
    assert_eq!(report.in_use, [at.join("index-v2-g1.sqlite")], "{report:?}");
    assert_eq!(report.left, [at.join("index-v2-g1.lock")], "{report:?}");
    assert!(at.join("index-v2-g1.sqlite").exists());
    assert!(
        at.join("index-v2.current").exists(),
        "the pointer went before its files"
    );
    assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "keep");
}

#[cfg(unix)]
#[test]
fn a_linked_pointer_is_reported_while_its_generation_is_in_use() {
    let at = folder("clean-linked-pointer-in-use");
    let held = Index::open(&at).unwrap();
    std::fs::remove_file(at.join("index-v2.current")).unwrap();
    let target = link_at(&at, "index-v2.current", "pointer-in-use");
    let report = clean(&at).unwrap();
    assert_eq!(report.in_use, [at.join("index-v2-g1.sqlite")], "{report:?}");
    assert_eq!(report.left, [at.join("index-v2.current")], "{report:?}");
    assert!(std::fs::symlink_metadata(at.join("index-v2.current")).is_ok());
    assert_eq!(std::fs::read_to_string(target.join("x")).unwrap(), "keep");
    drop(held);
}
