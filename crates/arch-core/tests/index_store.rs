//! The on-disk index: what is stored for a file, the key it is stored under, file lists, and
//! how writes and reads use SQLite. Over real repositories built with the `git` command line and
//! the toy pack.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::time::{Duration, Instant};

use arch_core::extract::{FileOutcome, PackError, PackRegistry, run_in_memory};
use arch_core::git_reader::{GitReader, PathFilter, ReadLimits, Source};
use arch_core::index::{Index, IndexError, StoredOutcome, list_name};
use support::index::{branch, folder, index, index_with, open, raw, registry};
use support::toy::{FULL, OTHER, TOY, ToyPack};
use support::{commit_all, git, init, write};

const MAIN: &str = "refs/heads/main";

fn count(folder: &std::path::Path, table: &str) -> i64 {
    raw(folder)
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn round_trip_equals_the_pack_output() {
    let dir = init("index-round-trip");
    write(&dir, "src/full.toy", FULL);
    write(&dir, "src/b.alt", "type o:B B pkg 1\n");
    commit_all(&dir, "base");
    let handle = open(&dir);
    let at = folder("round-trip");
    let mut idx = Index::open(&at).unwrap();
    let report = index(&mut idx, &handle, &branch("main"));
    assert_eq!(report.list, "refs/heads/main");
    assert_eq!((report.listed, report.parsed, report.reused), (2, 2, 0));

    let run = run_in_memory(&handle, &branch("main"), &PathFilter::all(), &registry()).unwrap();
    for file in &run.files {
        let FileOutcome::Extracted(expected) = &file.outcome else {
            panic!("{file:?}");
        };
        // A fresh connection, so the stored rows are read back, not anything held in memory.
        let stored = Index::open(&at)
            .unwrap()
            .file("refs/heads/main", &file.path)
            .unwrap()
            .expect("the file is stored");
        assert_eq!(stored.blob, file.blob);
        assert_eq!(
            (stored.pack.as_str(), stored.pack_version),
            (file.pack.name, file.pack.version)
        );
        assert_eq!(stored.outcome, StoredOutcome::Extracted(expected.clone()));
    }
    // FULL sets every field: parent, supertypes, generated members, imports, calls with
    // arguments, problems, namespace.
    let full = run.files.iter().find(|f| f.path == "src/full.toy").unwrap();
    let FileOutcome::Extracted(x) = &full.outcome else {
        panic!()
    };
    assert!(x.namespace.is_some() && !x.imports.is_empty() && !x.calls.is_empty());
    assert!(!x.problems.is_empty() && x.definitions.iter().any(|d| d.parent.is_some()));
    assert!(x.definitions.iter().any(|d| d.generated_members));
    assert!(x.calls.iter().any(|c| !c.arguments.is_empty()));
}

#[test]
fn parent_is_stored_as_its_position() {
    let dir = init("index-parent-position");
    write(&dir, "src/full.toy", FULL);
    commit_all(&dir, "base");
    let at = folder("parent-position");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let rows: Vec<(String, Option<i64>)> = raw(&at)
        .prepare("SELECT id, parent_ord FROM defs ORDER BY k")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            ("t:Full".to_owned(), None),
            ("t:Full#go".to_owned(), Some(0))
        ]
    );
}

#[test]
fn pack_error_is_stored_and_not_retried() {
    let dir = init("index-pack-error");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    write(&dir, "bad.toy", "type t:B B pub 1\nboom\n");
    commit_all(&dir, "base");
    let handle = open(&dir);
    let at = folder("pack-error");
    let mut idx = Index::open(&at).unwrap();
    let first = index(&mut idx, &handle, &branch("main"));
    assert_eq!((first.parsed, first.failed, first.reused), (2, 1, 0));
    let again = index(&mut Index::open(&at).unwrap(), &handle, &branch("main"));
    assert_eq!((again.parsed, again.failed, again.reused), (0, 0, 2));
    let stored = idx.file("refs/heads/main", "bad.toy").unwrap().unwrap();
    assert_eq!(
        stored.outcome,
        StoredOutcome::Failed(PackError::new("boom").at_line(1))
    );
}

#[test]
fn unreadable_file_is_never_stored() {
    let dir = init("index-unreadable");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    write(
        &dir,
        "big.toy",
        format!("type t:Big Big pub 1\n{}", "x".repeat(2000)),
    );
    commit_all(&dir, "base");
    let handle = GitReader::open_isolated_with(&dir, ReadLimits::default().with_file_bytes(1000))
        .unwrap()
        .handle();
    let at = folder("unreadable");
    let mut idx = Index::open(&at).unwrap();
    let report = index(&mut idx, &handle, &branch("main"));
    assert_eq!((report.listed, report.parsed, report.unreadable), (2, 1, 1));
    assert_eq!(idx.file("refs/heads/main", "big.toy").unwrap(), None);
    assert_eq!(count(&at, "blobs"), 1);
    // Tried again next time.
    let again = index(&mut idx, &handle, &branch("main"));
    assert_eq!((again.parsed, again.reused, again.unreadable), (0, 1, 1));
}

#[test]
fn reopen_parses_nothing_and_a_change_parses_only_it() {
    let dir = init("index-reopen");
    for name in ["a", "b", "c", "d"] {
        write(
            &dir,
            &format!("{name}.toy"),
            format!("type t:{name} {name} pub 1\n"),
        );
    }
    commit_all(&dir, "base");
    git(&dir, &["checkout", "-q", "-b", "ticket"]);
    write(&dir, "b.toy", "type t:b b pub 1\ntype t:b2 b2 pub 2\n");
    commit_all(&dir, "change b");
    let handle = open(&dir);
    let at = folder("reopen");
    let first = index(&mut Index::open(&at).unwrap(), &handle, &branch("main"));
    assert_eq!(first.parsed, 4);
    let again = index(&mut Index::open(&at).unwrap(), &handle, &branch("main"));
    assert_eq!((again.parsed, again.reused), (0, 4));
    let ticket = index(&mut Index::open(&at).unwrap(), &handle, &branch("ticket"));
    assert_eq!((ticket.parsed, ticket.reused), (1, 3));
}

/// A registry with the toy pack at `version` and the second toy pack.
fn toy_at(version: u32) -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry
        .register(Box::new(ToyPack { version, ..TOY }))
        .unwrap();
    registry.register(Box::new(OTHER)).unwrap();
    registry
}

#[test]
fn version_bump_reparses_only_that_pack() {
    let dir = init("index-version-bump");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    write(&dir, "b.toy", "type t:B B pub 1\n");
    write(&dir, "c.alt", "type o:C C pub 1\n");
    commit_all(&dir, "base");
    let handle = open(&dir);
    let at = folder("version-bump");
    let mut idx = Index::open(&at).unwrap();
    let first = index_with(&mut idx, &handle, &branch("main"), &toy_at(1));
    assert_eq!(first.parsed, 3);
    let bumped = index_with(&mut idx, &handle, &branch("main"), &toy_at(2));
    assert_eq!((bumped.parsed, bumped.reused), (2, 1));
    let stored = idx.file("refs/heads/main", "a.toy").unwrap().unwrap();
    assert_eq!((stored.pack.as_str(), stored.pack_version), ("toy", 2));
    // The version-1 rows are no longer used by any list, and are gone.
    assert_eq!(count(&at, "blobs"), 3);
}

#[test]
fn same_blob_other_pack_version_is_a_new_entry() {
    let dir = init("index-same-blob");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    git(&dir, &["branch", "other"]);
    let handle = open(&dir);
    let at = folder("same-blob");
    let mut idx = Index::open(&at).unwrap();
    index_with(&mut idx, &handle, &branch("main"), &toy_at(1));
    let other = index_with(&mut idx, &handle, &branch("other"), &toy_at(2));
    assert_eq!(
        other.parsed, 1,
        "same blob, another pack version: parsed again"
    );
    let keys: Vec<(i64, i64)> = raw(&at)
        .prepare("SELECT pack_version, format_version FROM blobs ORDER BY pack_version")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let format = i64::from(arch_core::extract::FORMAT_VERSION);
    assert_eq!(keys, [(1, format), (2, format)]);
}

#[test]
fn file_list_follows_the_ref() {
    let dir = init("index-list-follows");
    write(&dir, "keep.toy", "type t:K K pub 1\n");
    write(&dir, "change.toy", "type t:C C pub 1\n");
    write(&dir, "gone.toy", "type t:G G pub 1\n");
    commit_all(&dir, "base");
    let handle = open(&dir);
    let at = folder("list-follows");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &handle, &branch("main"));
    write(&dir, "change.toy", "type t:C2 C2 pub 1\n");
    write(&dir, "new.toy", "type t:N N pub 1\n");
    git(&dir, &["rm", "-q", "gone.toy"]);
    commit_all(&dir, "move main");
    let report = index(&mut idx, &handle, &branch("main"));
    assert_eq!((report.parsed, report.reused), (2, 1));
    let ids = |idx: &mut Index, path: &str| match idx.file("refs/heads/main", path).unwrap() {
        Some(f) => match f.outcome {
            StoredOutcome::Extracted(x) => x.definitions.iter().map(|d| d.id.clone()).collect(),
            other => panic!("{other:?}"),
        },
        None => Vec::<String>::new(),
    };
    assert_eq!(ids(&mut idx, "change.toy"), ["t:C2"]);
    assert_eq!(ids(&mut idx, "new.toy"), ["t:N"]);
    assert!(ids(&mut idx, "gone.toy").is_empty());
    assert_eq!(ids(&mut idx, "keep.toy"), ["t:K"]);
    // The old versions of change.toy and gone.toy are used by no list and were deleted.
    assert_eq!(count(&at, "blobs"), 3);
    assert_eq!(count(&at, "defs"), 3);
}

#[test]
fn worktree_lists_are_per_folder() {
    let dir = init("index-worktrees");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let linked = support::root().join("index-worktrees-linked");
    let _ = std::fs::remove_dir_all(&linked);
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    );
    write(&linked, "b.toy", "type t:B B pub 1\n");
    let at = folder("worktrees");
    let mut idx = Index::open(&at).unwrap();
    let main = index(&mut idx, &open(&dir), &Source::Worktree);
    let side = index(&mut idx, &open(&linked), &Source::Worktree);
    assert_ne!(main.list, side.list);
    assert_eq!(
        main.list,
        format!("worktree:{}", dir.canonicalize().unwrap().display())
    );
    assert_eq!((side.parsed, side.reused), (1, 1));
    assert!(idx.file(&main.list, "b.toy").unwrap().is_none());
    assert!(idx.file(&side.list, "b.toy").unwrap().is_some());
}

#[test]
fn vanished_ref_list_is_dropped() {
    let dir = init("index-vanished");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    git(&dir, &["checkout", "-q", "-b", "gone"]);
    write(&dir, "g.toy", "type t:G G pub 1\n");
    commit_all(&dir, "on gone");
    git(&dir, &["checkout", "-q", "main"]);
    let at = folder("vanished");
    let mut idx = Index::open(&at).unwrap();
    let gone_commit = git(&dir, &["rev-parse", "gone"]);
    index(&mut idx, &open(&dir), &branch("gone"));
    index(&mut idx, &open(&dir), &branch(&gone_commit));
    git(&dir, &["branch", "-q", "-D", "gone"]);
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(
        idx.lists().unwrap(),
        [
            format!("commit:{gone_commit}"),
            "refs/heads/main".to_owned()
        ]
    );
    // g.toy is still used by the commit list; dropping it deletes it.
    assert!(idx.drop_list(&format!("commit:{gone_commit}")).unwrap());
    assert!(!idx.drop_list("commit:nothing").unwrap());
    assert_eq!(idx.lists().unwrap(), ["refs/heads/main"]);
    assert_eq!(count(&at, "blobs"), 1);
}

#[test]
fn list_names_follow_the_source() {
    let dir = init("index-list-names");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    let first = commit_all(&dir, "base");
    write(&dir, "b.toy", "type t:B B pub 1\n");
    let second = commit_all(&dir, "second");
    git(&dir, &["tag", "v1"]);
    let handle = open(&dir);
    let name = |s: &Source| list_name(&handle, s).unwrap();
    assert_eq!(name(&branch("main")), "refs/heads/main");
    assert_eq!(name(&branch("refs/heads/main")), "refs/heads/main");
    assert_eq!(name(&branch("HEAD")), "refs/heads/main");
    assert_eq!(name(&branch("v1")), "refs/tags/v1");
    assert_eq!(name(&branch(&second)), format!("commit:{second}"));
    assert_eq!(name(&branch(&first[..7])), format!("commit:{first}"));
    // Revision expressions are refused by the reader, so they name no list.
    assert!(matches!(
        list_name(&handle, &branch("main~1")),
        Err(IndexError::Reader(
            arch_core::git_reader::Error::RevisionNotAllowed { .. }
        ))
    ));
    let commit = handle.resolve("main").unwrap();
    assert_eq!(name(&Source::Commit(commit)), format!("commit:{second}"));
    assert_eq!(
        name(&Source::Worktree),
        format!("worktree:{}", dir.canonicalize().unwrap().display())
    );
    git(&dir, &["checkout", "-q", "--detach", "main"]);
    let detached = open(&dir);
    assert_eq!(
        list_name(&detached, &branch("HEAD")).unwrap(),
        format!("commit:{second}")
    );
    assert!(list_name(&handle, &branch("no-such-branch")).is_err());
}

#[test]
fn write_waits_for_another_writer_and_commits() {
    let dir = init("index-busy-writer");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    write(&dir, "b.toy", "type t:B B pub 1\n");
    commit_all(&dir, "base");
    let handle = open(&dir);
    let at = folder("busy-writer");
    let mut idx = Index::open(&at).unwrap();
    // Another connection takes the write lock, writes, and holds it for a while. The run reads
    // before it writes: with a deferred transaction, its snapshot would be stale by the time
    // the lock comes free, and the write would fail.
    let holder = raw(&at);
    holder
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO meta VALUES('other', 'x');")
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        holder.execute_batch("COMMIT").unwrap();
    });
    let started = Instant::now();
    let report = idx
        .index_source(&handle, &branch("main"), &PathFilter::all(), &registry())
        .expect("the run waits for the lock and commits");
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "it did not wait"
    );
    assert_eq!(report.parsed, 2);
    release.join().unwrap();
    assert_eq!(count(&at, "blobs"), 2);
}

#[test]
fn truncate_checkpoint_succeeds_between_two_calls() {
    let dir = init("index-no-read-held");
    write(&dir, "a.toy", "type t:Alpha Alpha pub 1\n");
    commit_all(&dir, "base");
    let at = folder("no-read-held");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    // A call of every kind, then a checkpoint from another connection while `idx` stays open.
    assert_eq!(idx.search("refs/heads/main", "alp").unwrap().len(), 1);
    assert_eq!(
        idx.symbol_by_id("refs/heads/main", "t:Alpha", 10)
            .unwrap()
            .len(),
        1
    );
    assert!(idx.file("refs/heads/main", "a.toy").unwrap().is_some());
    let other = raw(&at);
    other.busy_timeout(Duration::from_millis(200)).unwrap();
    other
        .execute("INSERT INTO meta VALUES('touch', 'x')", [])
        .unwrap();
    let (busy, _, _): (i64, i64, i64) = other
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(busy, 0, "a read transaction was held after a call returned");
    let wal = std::fs::metadata(format!("{}-wal", support::index::live_file(&at).display()))
        .map(|m| m.len())
        .unwrap_or(0);
    assert_eq!(wal, 0);
}

#[test]
fn same_bytes_under_two_packs_are_two_entries() {
    let dir = init("index-two-packs");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    write(&dir, "a.alt", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("two-packs");
    let mut idx = Index::open(&at).unwrap();
    // Both packs at version 1, so only the pack's name tells the two rows apart.
    let mut registry = PackRegistry::new();
    registry.register(Box::new(TOY)).unwrap();
    registry
        .register(Box::new(ToyPack {
            version: 1,
            ..OTHER
        }))
        .unwrap();
    let report = index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    assert_eq!((report.parsed, report.reused), (2, 0));
    assert_eq!(count(&at, "blobs"), 2);
    let packs: Vec<String> = ["a.alt", "a.toy"]
        .iter()
        .map(|p| idx.file("refs/heads/main", p).unwrap().unwrap().pack)
        .collect();
    assert_eq!(packs, ["other", "toy"]);
}

#[test]
fn a_run_longer_than_one_commit_stores_everything() {
    let dir = init("index-many-commits");
    support::index::many_files(&dir, "src", 600, "item");
    commit_all(&dir, "base");
    let at = folder("many-commits");
    let mut idx = Index::open(&at).unwrap();
    let report = index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!((report.listed, report.parsed), (600, 600));
    assert_eq!((count(&at, "blobs"), count(&at, "defs")), (600, 600));
    let again = index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    assert_eq!((again.parsed, again.reused), (0, 600));
    let found = idx
        .symbol_by_id("refs/heads/main", "t:src.item599", 10)
        .unwrap();
    assert_eq!(found[0].path, "src/f599.toy");
}

#[test]
fn worktree_list_goes_with_its_folder() {
    let dir = init("index-worktree-gone");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let linked = support::root().join("index-worktree-gone-linked");
    let _ = std::fs::remove_dir_all(&linked);
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ],
    );
    write(&linked, "b.toy", "type t:B B pub 1\n");
    let at = folder("worktree-gone");
    let mut idx = Index::open(&at).unwrap();
    let side = index(&mut idx, &open(&linked), &Source::Worktree);
    std::fs::remove_dir_all(&linked).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    assert!(!idx.lists().unwrap().contains(&side.list));
    assert_eq!(count(&at, "blobs"), 1);
}

#[test]
fn leftover_staging_and_retired_lists_are_cleared() {
    let dir = init("index-leftovers");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("leftovers");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    // What a run that stopped part-way leaves: a list being written and one being deleted,
    // each pointing at a stored file.
    let conn = raw(&at);
    let blob: i64 = conn
        .query_row("SELECT blob_id FROM blobs", [], |r| r.get(0))
        .unwrap();
    conn.execute_batch(&format!(
        "INSERT INTO refs(ref_id, name, commit_hex, indexed_at, version) VALUES(98, 'retired:98', NULL, 0, 0);
         INSERT INTO refs(ref_id, name, commit_hex, indexed_at, version) VALUES(99, 'staging:99', NULL, 0, 0);
         INSERT INTO ref_files VALUES(98, 'a.toy', {blob}), (99, 'a.toy', {blob}),
                                     (99, 'b.toy', {blob});"
    ))
    .unwrap();
    // No caller ever sees them.
    assert_eq!(idx.lists().unwrap(), ["refs/heads/main"]);
    // Every read first: dropping a list clears the leftovers.
    for name in ["staging:99", "retired:98"] {
        assert!(idx.file(name, "a.toy").unwrap().is_none(), "{name}");
        assert!(
            idx.symbol_by_id(name, "t:A", 10).unwrap().is_empty(),
            "{name}"
        );
        assert!(idx.search(name, "a").unwrap().is_empty(), "{name}");
    }
    for name in ["staging:99", "retired:98"] {
        assert!(!idx.drop_list(name).unwrap(), "{name}");
    }
    // `drop_list` cleared them, as the next indexing run would.
    let left: i64 = conn
        .query_row(
            "SELECT (SELECT count(*) FROM refs WHERE ref_id IN (98, 99))
                  + (SELECT count(*) FROM ref_files WHERE ref_id IN (98, 99))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    conn.execute_batch(&format!(
        "INSERT INTO refs(ref_id, name, commit_hex, indexed_at, version) VALUES(97, 'staging:97', NULL, 0, 0);
         INSERT INTO ref_files VALUES(97, 'z.toy', {blob});"
    ))
    .unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(count(&at, "refs"), 1);
    assert_eq!(count(&at, "ref_files"), 1);
}

#[test]
fn a_tree_that_names_a_file_twice_still_switches_a_large_list() {
    let dir = init("index-repeated-name");
    write(&dir, "b.toy", "type t:B B pub 1\n");
    commit_all(&dir, "base");
    let blob = git(&dir, &["hash-object", "-w", "b.toy"]);
    // A crafted tree that lists `a.toy` twice; git writes it as given.
    let tree = support::mktree(
        &dir,
        &format!(
            "100644 blob {blob}\ta.toy\n100644 blob {blob}\ta.toy\n100644 blob {blob}\tb.toy\n"
        ),
    );
    let commit = git(&dir, &["commit-tree", "-m", "repeated", &tree]);
    git(&dir, &["update-ref", "refs/heads/repeated", &commit]);
    let at = folder("repeated-name");
    // One path per list commit, so the list is written under its staging name.
    let options = arch_core::index::IndexOptions::default().with_list_commit_paths(1);
    let mut idx = Index::open_with(&at, options).unwrap();
    let report = idx
        .index_source(
            &open(&dir),
            &branch("repeated"),
            &PathFilter::all(),
            &registry(),
        )
        .expect("a repeated name does not fail the run");
    assert!(report.listed >= 2, "{report:?}");
    for path in ["a.toy", "b.toy"] {
        assert!(
            idx.file("refs/heads/repeated", path).unwrap().is_some(),
            "{path}"
        );
    }
    let rows: i64 = raw(&at)
        .query_row("SELECT count(*) FROM ref_files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2, "one row per path");
}

#[test]
fn a_commit_with_a_long_path_is_indexed_without_it() {
    let dir = init("index-long-path");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let deep = "d".repeat(4090);
    let (kept, long) = (format!("{deep}/b.toy"), format!("{deep}/cc.toy"));
    assert_eq!((kept.len(), long.len()), (4096, 4097));
    let files = [
        (kept.as_str(), "type t:Kept Kept pub 1\n"),
        (long.as_str(), "type t:Long Long pub 1\n"),
    ];
    support::commit_beside(&dir, &files);
    let mut idx = Index::open(folder("long-path")).unwrap();
    let report = index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!((report.listed, report.parsed, report.skipped), (2, 2, 1));
    let main = "refs/heads/main";
    assert!(idx.file(main, &kept).unwrap().is_some());
    assert!(idx.file(main, &long).unwrap().is_none());
    assert_eq!(idx.symbol_by_id(main, "t:Kept", 9).unwrap().len(), 1);
    assert!(idx.symbol_by_id(main, "t:Long", 9).unwrap().is_empty());
}

/// Linux allows a folder name that is not UTF-8 (macOS refuses one), so this runs there only.
#[cfg(target_os = "linux")]
#[test]
fn a_working_tree_path_that_is_not_utf8_cannot_name_a_list() {
    use std::os::unix::ffi::OsStrExt as _;

    let parent = support::root().join(std::ffi::OsStr::from_bytes(b"index-not-utf8-\xff"));
    let _ = std::fs::remove_dir_all(&parent);
    std::fs::create_dir_all(&parent).unwrap();
    git(
        &parent,
        &["init", "-q", "--object-format=sha1", "-b", "main"],
    );
    let error = list_name(&open(&parent), &Source::Worktree).unwrap_err();
    assert!(error.to_string().contains("not UTF-8"), "{error}");
}

/// Each file's row carries its type and callable counts and its namespace, so a summary of a
/// list reads one row per file and no definition rows.
#[test]
fn counts_and_namespace_are_stored() {
    let dir = init("index-counts");
    write(
        &dir,
        "src/a.toy",
        "ns acme.orders\ntype t:A A pub 9\nfn t:A#m m pub 3 m() parent=t:A\n\
         type t:A$In In pub 8 parent=t:A\nfn t:A$In#n n pub 8 n() parent=t:A$In\n\
         fn t:A#o o priv 9 o() parent=t:A\n",
    );
    write(&dir, "src/b.toy", "type t:B B pub 1\n");
    write(&dir, "src/bad.toy", "boom\n");
    commit_all(&dir, "base");
    let at = folder("counts");
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    let rows: Vec<(String, i64, i64, Option<String>)> = raw(&at)
        .prepare(
            "SELECT f.path, b.types, b.callables, b.namespace
             FROM ref_files f JOIN blobs b ON b.blob_id = f.blob_id ORDER BY f.path",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            ("src/a.toy".to_owned(), 2, 3, Some("acme.orders".to_owned())),
            ("src/b.toy".to_owned(), 1, 0, None),
            // A file the pack failed on stores nothing to count.
            ("src/bad.toy".to_owned(), 0, 0, None),
        ]
    );
}

fn list_version(at: &std::path::Path, name: &str) -> i64 {
    raw(at)
        .query_row("SELECT version FROM refs WHERE name = ?1", [name], |r| {
            r.get(0)
        })
        .unwrap()
}

/// A list's version rises whenever its files or its commit change, however close together,
/// and stays when an indexing run changes nothing: what a cache of the list is keyed on.
#[test]
fn list_version_rises_on_every_replace() {
    let dir = init("index-list-version");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("list-version");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let first = list_version(&at, MAIN);

    // Nothing changed: the same version.
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(list_version(&at, MAIN), first);

    // Two changes within the same second each give a new version.
    write(&dir, "a.toy", "type t:A A pub 1\ntype t:A2 A2 pub 2\n");
    commit_all(&dir, "second");
    index(&mut idx, &open(&dir), &branch("main"));
    let second = list_version(&at, MAIN);
    write(&dir, "b.toy", "type t:B B pub 1\n");
    commit_all(&dir, "third");
    index(&mut idx, &open(&dir), &branch("main"));
    let third = list_version(&at, MAIN);
    assert!(first < second && second < third, "{first} {second} {third}");

    // A commit that changes no indexed file still moves the list to a new commit.
    write(&dir, "notes.txt", "not code\n");
    commit_all(&dir, "notes");
    index(&mut idx, &open(&dir), &branch("main"));
    let fourth = list_version(&at, MAIN);
    assert!(third < fourth, "{third} {fourth}");

    // A change larger than one list commit is switched in under a staging name, and rises too.
    let mut small = Index::open_with(
        &at,
        arch_core::index::IndexOptions::default().with_list_commit_paths(1),
    )
    .unwrap();
    write(&dir, "c.toy", "type t:C C pub 1\n");
    write(&dir, "d.toy", "type t:D D pub 1\n");
    commit_all(&dir, "large");
    index(&mut small, &open(&dir), &branch("main"));
    let fifth = list_version(&at, MAIN);
    assert!(fourth < fifth, "{fourth} {fifth}");

    // Versions are not reused across lists either, nor when a list is dropped and indexed
    // again.
    git(&dir, &["branch", "-q", "other"]);
    index(&mut idx, &open(&dir), &branch("other"));
    let other = list_version(&at, "refs/heads/other");
    assert!(other > fifth);
    assert!(idx.drop_list("refs/heads/other").unwrap());
    index(&mut idx, &open(&dir), &branch("other"));
    assert!(list_version(&at, "refs/heads/other") > other);
}

/// A working-tree list holds only the files a pack claims, so it cannot tell whether anything
/// else in the tree changed: its version moves on every run.
#[test]
fn worktree_list_version_rises_on_every_run() {
    let dir = init("index-worktree-version");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("worktree-version");
    let mut idx = Index::open(&at).unwrap();
    let handle = open(&dir);
    let name = list_name(&handle, &Source::Worktree).unwrap();
    index(&mut idx, &handle, &Source::Worktree);
    let first = list_version(&at, &name);
    write(&dir, ".arch/system.json", "{}\n");
    index(&mut idx, &open(&dir), &Source::Worktree);
    let second = list_version(&at, &name);
    assert!(first < second, "{first} {second}");
}

/// The counter that hands out list versions is checked against the versions lists hold: one
/// lost or set back never hands out a version again, and one that is not a number of zero or
/// more is damage.
#[test]
fn list_version_counter_never_goes_back() {
    let dir = init("index-version-counter");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder("version-counter");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let first = list_version(&at, MAIN);
    for (step, change) in [
        "DELETE FROM meta WHERE key = 'list_version'",
        "UPDATE meta SET value = '0' WHERE key = 'list_version'",
    ]
    .into_iter()
    .enumerate()
    {
        let before = list_version(&at, MAIN);
        raw(&at).execute(change, []).unwrap();
        write(
            &dir,
            "a.toy",
            format!("type t:A A pub 1\ntype t:S{step} S pub 2\n"),
        );
        commit_all(&dir, &format!("step {step}"));
        index(&mut idx, &open(&dir), &branch("main"));
        assert!(list_version(&at, MAIN) > before, "{change}");
    }
    assert!(list_version(&at, MAIN) > first);

    raw(&at)
        .execute(
            "UPDATE meta SET value = '-5' WHERE key = 'list_version'",
            [],
        )
        .unwrap();
    write(&dir, "b.toy", "type t:B B pub 1\n");
    commit_all(&dir, "negative");
    let report = idx
        .index_source(
            &open(&dir),
            &branch("main"),
            &PathFilter::all(),
            &registry(),
        )
        .unwrap();
    // Found while writing the list: the index is rebuilt and the run carries on into it.
    assert!(report.rebuilt, "{report:?}");
    assert_eq!(list_version(&at, MAIN), 1);
}

/// The hash an import and the type it names are stored under.
fn node_hash(id: &str, label: &str) -> u64 {
    let mut bytes = Vec::new();
    for text in [id, label] {
        bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
    }
    xxhash_rust::xxh3::xxh3_64(&bytes)
}

/// What is stored of the file at `path` for joining imports: its types with the position of their
/// top-level types, the types and the namespaces it imports, and the imports not told.
type Stored = (Vec<(u64, u32)>, Vec<u64>, Vec<u64>, i64);

fn links(at: &std::path::Path, path: &str) -> Stored {
    let hashes = |bytes: Vec<u8>| -> Vec<u64> {
        let (keys, rest) = bytes.as_chunks::<8>();
        assert!(rest.is_empty());
        keys.iter().map(|k| u64::from_le_bytes(*k)).collect()
    };
    raw(at)
        .query_row(
            "SELECT DISTINCT l.types, l.imports, l.packages, l.not_told
             FROM links l JOIN ref_files f ON f.blob_id = l.blob_id WHERE f.path = ?1",
            [path],
            |r| {
                let types: Vec<u8> = r.get(0)?;
                let (types, rest) = types.as_chunks::<12>();
                assert!(rest.is_empty());
                let types = types.iter().map(|t| {
                    let (hash, top) = t.split_at(8);
                    let hash = u64::from_le_bytes(hash.try_into().unwrap());
                    (hash, u32::from_le_bytes(top.try_into().unwrap()))
                });
                let types = types.collect();
                Ok((types, hashes(r.get(1)?), hashes(r.get(2)?), r.get(3)?))
            },
        )
        .unwrap()
}

#[test]
fn what_a_file_imports_is_stored_with_it() {
    let dir = init("index-links");
    write(
        &dir,
        "a.toy",
        "type t:p.A A pub 9\nfn t:p.A#m m pub 8 m() parent=t:p.A\n\
         type t:p.A$1L L pub 7 parent=t:p.A#m\ntype t:p.B B pub 6\n",
    );
    write(
        &dir,
        "b.toy",
        "import t:p.A\nimport t:p.A.m static\nimport p *\nimport ?x\nimport ?x\nimport t:p.B\n",
    );
    // A pack that says nothing about imports.
    write(&dir, "c.lnk", "import t:p.A\nimport p *\n");
    // Its pack fails, so nothing it imports is known.
    write(&dir, "bad.toy", "import t:p.A\nboom\n");
    commit_all(&dir, "base");
    let at = folder("index-links");
    let mut packs = registry();
    packs
        .register(Box::new(support::link::LinkPack(1)))
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &packs);

    let (a, b) = (node_hash("t:p.A", "A"), node_hash("t:p.B", "B"));
    let local = node_hash("t:p.A$1L", "L");
    let types = vec![(a, 0), (local, 0), (b, 3)];
    assert_eq!(links(&at, "a.toy"), (types, vec![], vec![], 0));
    let mut imports = vec![a, b];
    imports.sort_unstable();
    let package = xxhash_rust::xxh3::xxh3_64(b"p");
    let expected = (vec![], imports, vec![package], 2);
    assert_eq!(links(&at, "b.toy"), expected);
    assert_eq!(links(&at, "c.lnk"), (vec![], vec![], vec![], 2));
    assert_eq!(links(&at, "bad.toy"), (vec![], vec![], vec![], 0));
    assert_eq!(count(&at, "links"), 4);

    // A second list shares the rows, and a row goes when the last list lets go of its file.
    git(&dir, &["branch", "other"]);
    index_with(&mut idx, &open(&dir), &branch("other"), &packs);
    assert_eq!(count(&at, "links"), 4);
    git(&dir, &["rm", "-q", "b.toy", "c.lnk"]);
    commit_all(&dir, "fewer");
    index_with(&mut idx, &open(&dir), &branch("main"), &packs);
    assert_eq!(count(&at, "links"), 4);
    assert!(idx.drop_list("refs/heads/other").unwrap());
    assert_eq!((count(&at, "links"), count(&at, "blobs")), (2, 2));
}

#[test]
fn a_summary_is_stored_before_the_long_columns() {
    // SQLite reads past a long column to reach those after it.
    let dir = init("index-column-order");
    commit_all(&dir, "base");
    let at = folder("column-order");
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    let columns: Vec<String> = raw(&at)
        .prepare("SELECT name FROM pragma_table_info('blobs') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let place = |name: &str| columns.iter().position(|c| c == name).unwrap();
    for read in ["hash", "types", "callables", "namespace", "sck"] {
        assert!(place(read) < place("extras") && place(read) < place("call_names"));
    }
}
