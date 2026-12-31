//! Updating the working tree's list for only what changed. After the same edits the list must be
//! the one a full run makes, and the work must stay within its bounds.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{Error, PathFilter, ReaderHandle, Source};
use arch_core::index::{
    CheckOutcome, Index, IndexError, IndexOptions, MayRead, UpdateReport, WorktreeChange, list_name,
};
use support::index::{branch, folder, index, index_with, many_files, open, raw, rebuild_often};
use support::link::LinkPack;
use support::{commit_all, git, init, write};

/// The toy packs, and the one that joins calls.
fn registry() -> PackRegistry {
    let mut registry = support::index::registry();
    registry.register(Box::new(LinkPack(1))).unwrap();
    registry
}

fn paths(paths: &[&str]) -> WorktreeChange {
    WorktreeChange::Paths(paths.iter().map(|p| (*p).to_owned()).collect())
}

fn names(paths: &[&str]) -> WorktreeChange {
    WorktreeChange::PathsAndNames(paths.iter().map(|p| (*p).to_owned()).collect())
}

fn try_update(
    index: &mut Index,
    handle: &ReaderHandle,
    change: &WorktreeChange,
) -> Result<UpdateReport, IndexError> {
    index.update_worktree(handle, change, &PathFilter::all(), &registry(), &mut || {
        MayRead::Yes
    })
}

fn update(index: &mut Index, handle: &ReaderHandle, change: &WorktreeChange) -> UpdateReport {
    let report = try_update(index, handle, change).expect("update the list");
    assert!(!report.stopped);
    report
}

/// The rows of the working tree's list: each path with its blob id and pack.
fn rows(index: &Index, handle: &ReaderHandle) -> Vec<(String, String)> {
    let list = list_name(handle, &Source::Worktree).unwrap();
    raw(index.folder())
        .prepare(
            "SELECT f.path, lower(hex(b.hash)) || ' ' || b.pack || '@' || b.pack_version
             FROM refs r JOIN ref_files f ON f.ref_id = r.ref_id JOIN blobs b ON b.blob_id = f.blob_id
             WHERE r.name = ?1 ORDER BY f.path",
        )
        .unwrap()
        .query_map([list], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn listed(index: &Index, handle: &ReaderHandle) -> Vec<String> {
    rows(index, handle)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

fn stored_files(index: &Index) -> i64 {
    raw(index.folder())
        .query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))
        .unwrap()
}

fn version(index: &Index) -> i64 {
    raw(index.folder())
        .query_row("SELECT max(version) FROM refs", [], |r| r.get(0))
        .unwrap()
}

/// A repository with `files`, committed, its working tree indexed.
fn fixture(name: &str, files: &[&str], options: IndexOptions) -> (PathBuf, ReaderHandle, Index) {
    let dir = init(&format!("update-{name}"));
    for path in files {
        write(&dir, path, toy(path));
    }
    commit_all(&dir, "one");
    let handle = open(&dir);
    let mut index = Index::open_with(folder(&format!("update-{name}")), options).unwrap();
    let report = update(&mut index, &handle, &WorktreeChange::Everything);
    assert!(report.whole_tree);
    (dir, handle, index)
}

/// A toy file that declares one type, named after `seed`.
fn toy(seed: impl std::fmt::Display) -> String {
    format!("type t:{seed} L pub 1\n")
}

#[test]
fn only_the_changed_file_is_parsed() {
    let (dir, handle, mut index) = fixture(
        "one",
        &["a/x.toy", "a/y.toy", "b/z.alt", "readme.txt"],
        IndexOptions::default(),
    );
    assert_eq!(listed(&index, &handle), ["a/x.toy", "a/y.toy", "b/z.alt"]);
    let before = version(&index);

    write(&dir, "a/x.toy", toy("new"));
    write(&dir, "a/y.toy", toy("not told"));
    let report = update(&mut index, &handle, &paths(&["a/x.toy"]));
    assert_eq!((report.index.listed, report.index.parsed), (1, 1));
    // The version it replaced is gone, with no full sweep.
    assert_eq!((report.index.deleted, stored_files(&index)), (1, 3));
    // `a` and the file, then the `.gitignore` of the root and of `a`; then the root, `a` and the
    // file are opened.
    assert_eq!((report.walks, report.looked_at, report.opened), (1, 4, 3));
    let list = report.index.list;
    let found = index.symbol_by_id(&list, "t:new", 9).unwrap();
    assert_eq!(found.len(), 1);
    assert!(
        index
            .symbol_by_id(&list, "t:not told", 9)
            .unwrap()
            .is_empty()
    );
    assert_eq!(version(&index), before + 1);

    // An edit to a file no pack claims reads nothing and still moves the version.
    let report = update(&mut index, &handle, &paths(&["readme.txt"]));
    assert_eq!((report.index.listed, report.opened), (0, 0));
    assert_eq!(version(&index), before + 2);
    let report = update(&mut index, &handle, &paths(&[]));
    assert_eq!((report.walks, report.looked_at, report.opened), (0, 0, 0));
    assert_eq!(version(&index), before + 3);
}

#[test]
fn a_replaced_version_that_another_list_uses_stays() {
    let (dir, handle, mut index) = fixture("shared", &["x.toy"], IndexOptions::default());
    support::index::index(&mut index, &handle, &branch("main"));
    write(&dir, "x.toy", toy("new"));
    let report = update(&mut index, &handle, &paths(&["x.toy"]));
    assert_eq!((report.index.deleted, stored_files(&index)), (0, 2));
    // Back to the committed content: nothing to parse.
    write(&dir, "x.toy", toy("x.toy"));
    let report = update(&mut index, &handle, &paths(&["x.toy"]));
    assert_eq!((report.index.parsed, report.index.reused), (0, 1));
    assert_eq!((report.index.deleted, stored_files(&index)), (1, 1));
}

#[test]
fn a_folder_given_stands_for_all_under_it() {
    let (dir, handle, mut index) = fixture(
        "folders",
        &["a/x.toy", "a/b/y.toy", "a-b/z.toy", "c/w.toy"],
        IndexOptions::default(),
    );
    // Two folders swapped: the same names with other content.
    std::fs::rename(dir.join("a"), dir.join("t")).unwrap();
    std::fs::rename(dir.join("c"), dir.join("a")).unwrap();
    std::fs::rename(dir.join("t"), dir.join("c")).unwrap();
    let report = update(&mut index, &handle, &paths(&["a", "c", "t", "a/b/y.toy"]));
    assert_eq!((report.walks, report.index.parsed), (1, 0));
    assert_eq!(
        listed(&index, &handle),
        ["a-b/z.toy", "a/w.toy", "c/b/y.toy", "c/x.toy"]
    );

    // Only a file under it is named, but the folder is a file now: all under it goes.
    std::fs::remove_dir_all(dir.join("c")).unwrap();
    write(&dir, "c", "a file");
    update(&mut index, &handle, &paths(&["c/x.toy"]));
    assert_eq!(listed(&index, &handle), ["a-b/z.toy", "a/w.toy"]);
    // The root stands for everything.
    write(&dir, "new.toy", toy("new"));
    assert!(update(&mut index, &handle, &paths(&[""])).whole_tree);
    assert_eq!(listed(&index, &handle), ["a-b/z.toy", "a/w.toy", "new.toy"]);
}

#[test]
fn an_ignore_rule_lists_names_again_and_reads_only_new_ones() {
    let files = ["a/x.toy", "b/y.toy", "b/z.toy"];
    let (dir, handle, mut index) = fixture("rules", &files, IndexOptions::default());
    write(&dir, "b/new.toy", toy("new"));
    write(&dir, "gen/g.toy", toy("g"));
    update(&mut index, &handle, &paths(&["b/new.toy", "gen"]));

    write(&dir, ".gitignore", "gen/\nnew.toy\n");
    let report = update(&mut index, &handle, &paths(&[".gitignore"]));
    assert_eq!((report.walks, report.opened), (1, 0));
    assert_eq!(listed(&index, &handle), files);
    // Looked up under an ignored folder, it goes no further in than the root.
    let report = update(&mut index, &handle, &paths(&["gen"]));
    assert_eq!((report.looked_at, report.opened), (2, 0));

    // git tracks one of them: no file changed, so only the caller can tell.
    git(&dir, &["add", "-f", "gen/g.toy"]);
    let handle = open(&dir);
    let report = update(&mut index, &handle, &names(&[]));
    assert_eq!((report.index.listed, report.index.parsed), (1, 1));
    assert_eq!(
        listed(&index, &handle),
        ["a/x.toy", "b/y.toy", "b/z.toy", "gen/g.toy"]
    );

    // A folder that becomes another repository.
    git(&dir, &["init", "-q", "--object-format=sha1", "a"]);
    git(&dir, &["rm", "-q", "--cached", "a/x.toy"]);
    let handle = open(&dir);
    let without_a = ["b/y.toy", "b/z.toy", "gen/g.toy"];
    update(&mut index, &handle, &paths(&["a/.git"]));
    assert_eq!(listed(&index, &handle), without_a);
    // Told of the folder before git had filled it: its `HEAD` tells the rest.
    std::fs::rename(dir.join("a/.git/HEAD"), dir.join("a/.git/later")).unwrap();
    update(&mut index, &handle, &paths(&["a/.git"]));
    assert_eq!(listed(&index, &handle).len(), 4);
    std::fs::rename(dir.join("a/.git/later"), dir.join("a/.git/HEAD")).unwrap();
    update(&mut index, &handle, &paths(&["a/.git/HEAD"]));
    assert_eq!(listed(&index, &handle), without_a);
}

/// Past 200 paths one listing of all names replaces the lookups, and never one walk per path.
#[test]
fn many_paths_take_one_walk() {
    let (dir, handle, mut index) = fixture("many", &["x.toy"], IndexOptions::default());
    for (n, word) in [(200, "first"), (201, "second")] {
        many_files(&dir, "many", n, word);
        let changed: Vec<String> = (0..n).map(|i| format!("many/f{i:03}.toy")).collect();
        let report = update(&mut index, &handle, &WorktreeChange::Paths(changed));
        assert_eq!((report.walks, report.index.parsed), (1, n));
        // The root and the folder are opened twice at most: once for every 200 files.
        assert!(report.opened <= n + 4, "{report:?}");
        assert_eq!(listed(&index, &handle).len(), n + 1);
    }
}

/// One run stops at its bound and says what is left, and enough runs finish, also for one folder
/// that holds more than a run may open.
#[test]
fn a_run_past_its_bound_leaves_the_rest() {
    let options = IndexOptions::default().with_update_steps(20);
    let (dir, handle, mut index) = fixture("bound", &["big/f000.toy"], options);
    many_files(&dir, "big", 50, "new");
    let mut change = paths(&["big"]);
    let mut left = Vec::new();
    while left.len() < 10 {
        let report = update(&mut index, &handle, &change);
        assert!((1..=20).contains(&report.opened), "{report:?}");
        match report.left_over {
            Some(more) => change = more,
            None => break,
        }
        let WorktreeChange::Paths(paths) = &change else {
            panic!("{change:?}");
        };
        left.push(paths.len());
    }
    // The root and the folder take two of the 20.
    assert_eq!(left, [32, 14]);
    let full = full_run("update-bound-full", &handle);
    assert_eq!(rows(&index, &handle), full);

    // What is far down takes several runs to look at, and no longer.
    let deep = |i: usize| format!("d{i}/{}f.toy", "d/".repeat(18));
    for i in 0..5 {
        write(&dir, &deep(i), toy(i));
    }
    let mut change = WorktreeChange::Paths((0..5).map(deep).collect());
    let mut runs = 0;
    loop {
        runs += 1;
        let report = update(&mut index, &handle, &change);
        assert!(report.opened <= 21 && report.looked_at <= 80, "{report:?}");
        match report.left_over {
            Some(more) => change = more,
            None => break,
        }
    }
    assert_eq!(runs, 5);
    assert_eq!(listed(&index, &handle).len(), 55);
}

/// The working tree's rows after a full run into a new index.
fn full_run(name: &str, handle: &ReaderHandle) -> Vec<(String, String)> {
    let mut full = Index::open(folder(name)).unwrap();
    index(&mut full, handle, &Source::Worktree);
    rows(&full, handle)
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_left_over() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, handle, mut index) =
        fixture("unreadable", &["a.toy", "b.toy"], IndexOptions::default());
    let before = rows(&index, &handle);
    for path in ["a.toy", "b.toy", "new.toy"] {
        write(&dir, path, toy("new"));
    }
    let lock = |mode| {
        for path in ["a.toy", "new.toy"] {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(dir.join(path), mode).unwrap();
        }
    };
    lock(0o000);
    if std::fs::read(dir.join("a.toy")).is_ok() {
        // Root reads it anyway; there is nothing to prove there.
        return;
    }
    let change = paths(&["a.toy", "b.toy", "new.toy"]);
    for change in [change, names(&[]), WorktreeChange::Everything] {
        let report = update(&mut index, &handle, &change);
        let missed: &[&str] = match change {
            WorktreeChange::PathsAndNames(_) => &["new.toy"],
            _ => &["a.toy", "new.toy"],
        };
        assert_eq!(report.unreadable, missed);
        assert_eq!(report.index.unreadable, missed.len());
        // The one listed before keeps its row; the other has none yet.
        let now = rows(&index, &handle);
        assert_eq!(now.len(), 2);
        assert_eq!(now[0], before[0]);
        assert_ne!(now[1], before[1]);
    }
    lock(0o644);
    update(&mut index, &handle, &paths(&["a.toy", "new.toy"]));
    assert_eq!(
        rows(&index, &handle),
        full_run("update-unreadable-full", &handle)
    );
}

/// A file too large to read has no place in the list, as after a full run, and is not hashed.
#[test]
fn a_file_over_the_ceiling_leaves_the_list() {
    let (dir, handle, mut index) = fixture("large", &["a.toy", "b.toy"], IndexOptions::default());
    write(&dir, "a.toy", vec![b' '; (4 << 20) + 1]);
    for change in [
        paths(&["a.toy"]),
        names(&["a.toy"]),
        WorktreeChange::Everything,
    ] {
        let report = update(&mut index, &handle, &change);
        assert_eq!(report.too_large, ["a.toy"]);
        assert_eq!((report.unreadable.len(), report.index.unreadable), (0, 1));
        let full = full_run("update-large-full", &handle);
        assert_eq!(rows(&index, &handle), full);
        assert_eq!(listed(&index, &handle), ["b.toy"]);
    }
    write(&dir, "a.toy", toy("small"));
    update(&mut index, &handle, &paths(&["a.toy"]));
    assert_eq!(listed(&index, &handle), ["a.toy", "b.toy"]);
}

/// Answers from a script, then always yes, and counts the questions.
struct Script {
    answers: Vec<MayRead>,
    asked: usize,
}

impl Script {
    fn run(
        &mut self,
        index: &mut Index,
        handle: &ReaderHandle,
        change: &WorktreeChange,
    ) -> UpdateReport {
        index
            .update_worktree(handle, change, &PathFilter::all(), &registry(), &mut || {
                self.asked += 1;
                let answer = self.answers.get(self.asked - 1);
                answer.copied().unwrap_or(MayRead::Yes)
            })
            .unwrap()
    }
}

#[test]
fn a_walk_that_met_the_lock_is_repeated() {
    use MayRead::{Stop, Wait, Yes};

    let options = IndexOptions::default().with_update_wait(Duration::from_millis(100));
    let (dir, handle, mut index) = fixture("lock", &["x.toy"], options);
    let change = paths(&["x.toy"]);
    let mut seed = 0;
    let mut run = |answers: &[MayRead], change: &WorktreeChange| {
        seed += 1;
        write(&dir, "x.toy", toy(seed));
        let before = (rows(&index, &handle), version(&index));
        let mut script = Script {
            answers: answers.to_vec(),
            asked: 0,
        };
        let report = script.run(&mut index, &handle, change);
        let after = (rows(&index, &handle), version(&index));
        assert_eq!(report.stopped, before == after);
        assert_eq!(report.stopped, before.1 == after.1);
        (report, script.asked)
    };

    // Before the walk, after it, before hashing, before parsing, before writing.
    let (report, asked) = run(&[], &change);
    assert_eq!((report.walks, asked), (1, 5));
    // A wait before the walk only waits; one after it means the walk met git.
    let (report, asked) = run(&[Wait, Wait, Yes], &change);
    assert_eq!((report.walks, report.stopped, asked), (1, false, 7));
    let (report, _) = run(&[Yes, Wait, Wait, Yes, Yes], &change);
    assert_eq!((report.walks, report.stopped), (2, false));
    let (report, _) = run(&[Yes, Wait, Yes, Wait, Yes, Wait], &names(&["x.toy"]));
    assert_eq!((report.walks, report.stopped), (3, true));
    // While hashing and parsing and before writing, it waits and goes on, each time for as long.
    let mut answers = vec![Yes, Yes];
    for _ in 0..3 {
        answers.extend([Wait, Wait, Wait, Yes]);
    }
    let (report, _) = run(&answers, &change);
    assert_eq!((report.walks, report.stopped), (1, false));

    // It gives up when git keeps writing, or at once when told to, and hands everything back.
    for change in [change, names(&["x.toy"]), WorktreeChange::Everything] {
        for before in 0..5 {
            for answer in [Wait, Stop] {
                let mut answers = vec![Yes; before];
                answers.extend([answer; 200]);
                let (report, asked) = run(&answers, &change);
                assert!(report.stopped, "{change:?} {before} {answer:?}");
                assert_eq!(report.left_over.as_ref(), Some(&change));
                if answer == Stop {
                    assert!(asked <= before + 2, "{asked}");
                }
            }
        }
    }
    let (report, _) = run(&[], &paths(&["x.toy"]));
    assert!(!report.stopped && report.left_over.is_none());
}

/// Files that can never be listed, more of them than one run opens and read first, must not keep
/// the others from their turn.
#[test]
fn files_that_cannot_be_read_do_not_use_up_every_run() {
    let options = IndexOptions::default().with_update_steps(20);
    let (dir, handle, mut index) = fixture("starved", &["z/f000.toy"], options);
    for i in 0..60 {
        let file = std::fs::File::create(dir.join(format!("large{i}.toy"))).unwrap();
        file.set_len((4 << 20) + 1).unwrap();
    }
    many_files(&dir, "z", 250, "new");
    let changed: Vec<String> = (0..250).map(|i| format!("z/f{i:03}.toy")).collect();
    for (change, most) in [
        (WorktreeChange::Paths(changed.clone()), 14),
        (WorktreeChange::PathsAndNames(changed), 18),
    ] {
        let mut change = change;
        let mut runs = 0;
        loop {
            runs += 1;
            assert!(runs <= most, "{runs} runs");
            let report = update(&mut index, &handle, &change);
            match report.left_over {
                Some(more) => change = more,
                None => break,
            }
        }
        assert_eq!(listed(&index, &handle).len(), 250);
        // Each path was given, so each was read again; the next round starts from no rows.
        many_files(&dir, "z", 250, "newer");
    }
}

/// Many waits, each short enough, must not hold the index for long.
#[test]
fn a_run_waits_only_so_long_in_all() {
    let options = IndexOptions::default().with_update_wait(Duration::from_millis(100));
    let (dir, handle, mut index) = fixture("waits", &["many/f000.toy"], options);
    many_files(&dir, "many", 900, "new");
    // 80 ms before each answer; the run asks eleven times or more, and 600 ms is the most.
    let answers = [[MayRead::Wait; 4].as_slice(), &[MayRead::Yes]].concat();
    let mut script = Script {
        answers: vec![MayRead::Yes; 2],
        asked: 0,
    };
    script.answers.extend(answers.repeat(20));
    let report = script.run(&mut index, &handle, &paths(&["many"]));
    assert!(report.stopped, "{report:?}");
    assert_eq!(listed(&index, &handle).len(), 1);
}

/// Past its bound a run asks nothing more, so what it hashed cannot be lost.
#[test]
fn a_run_past_its_bound_asks_no_more() {
    let options = IndexOptions::default()
        .with_update_steps(10)
        .with_update_wait(Duration::ZERO);
    let (dir, handle, mut index) = fixture("bound-asks", &["big/f000.toy"], options);
    many_files(&dir, "big", 900, "new");
    let mut script = Script {
        answers: vec![MayRead::Yes; 5],
        asked: 0,
    };
    script.answers.extend([MayRead::Wait; 20]);
    let report = script.run(&mut index, &handle, &paths(&["big"]));
    assert!(!report.stopped, "{report:?}");
    assert_eq!((script.asked, report.index.parsed), (5, 8));
}

/// A file that changes after it was hashed keeps its row and is reported; what was parsed before
/// a stop stays stored.
#[test]
fn a_file_that_changes_before_it_is_parsed_is_reported() {
    let (dir, handle, mut index) =
        fixture("changing", &["a.toy", "b.toy"], IndexOptions::default());
    let before = rows(&index, &handle);
    write(&dir, "a.toy", toy("new a"));
    write(&dir, "b.toy", toy("new b"));
    let run = |index: &mut Index, act_at: usize, act: &dyn Fn() -> MayRead| {
        let mut asked = 0;
        let mut ask = || {
            asked += 1;
            if asked == act_at { act() } else { MayRead::Yes }
        };
        let change = paths(&["a.toy", "b.toy"]);
        index
            .update_worktree(&handle, &change, &PathFilter::all(), &registry(), &mut ask)
            .unwrap()
    };
    // The fourth question comes between hashing and parsing.
    let report = run(&mut index, 4, &|| {
        write(&dir, "a.toy", toy("newer a"));
        MayRead::Yes
    });
    assert_eq!(report.unreadable, ["a.toy"]);
    assert_eq!((report.index.unreadable, report.index.parsed), (1, 1));
    let now = rows(&index, &handle);
    assert_eq!(now[0], before[0]);
    assert_ne!(now[1], before[1]);

    // Stopped at the last question, and run again.
    let report = run(&mut index, 5, &|| MayRead::Stop);
    assert_eq!((report.stopped, report.index.parsed), (true, 1));
    let report = run(&mut index, 0, &|| MayRead::Yes);
    assert_eq!((report.index.parsed, report.index.reused), (0, 2));
}

/// gix opens a `.gitignore` in a way that waits for a writer.
#[cfg(unix)]
#[test]
fn a_fifo_for_a_gitignore_is_refused() {
    #[allow(clippy::disallowed_methods, reason = "std cannot make a FIFO")]
    fn fifo(at: &Path) {
        let made = std::process::Command::new("mkfifo").arg(at).status();
        assert!(made.unwrap().success());
    }
    let (dir, handle, mut index) = fixture("fifo", &["a/x.toy"], IndexOptions::default());
    fifo(&dir.join("a/.gitignore"));
    for change in [paths(&["a/x.toy"]), names(&[]), WorktreeChange::Everything] {
        match try_update(&mut index, &handle, &change) {
            Err(IndexError::Reader(Error::Io { path, .. })) => {
                assert!(path.ends_with("a/.gitignore"), "{path:?}");
            }
            other => panic!("{change:?}: {other:?}"),
        }
    }
    assert!(handle.watch_plan().is_err());
}

#[test]
fn an_oversized_gitignore_refuses_the_run() {
    let (dir, handle, mut index) = fixture(
        "gitignore",
        &[
            "big/a/x.toy",
            "big/a/w*.toy",
            "small/y.toy",
            "small/*/[z].toy",
        ],
        IndexOptions::default(),
    );
    let before = rows(&index, &handle);
    write(&dir, "big/.gitignore", vec![b'#'; (1 << 20) + 1]);
    git(&dir, &["add", "big/.gitignore"]);
    let handle = open(&dir);
    for change in [
        paths(&["big/a/x.toy"]),
        paths(&["small/y.toy", "big/a/w*.toy"]),
        paths(&["big"]),
        names(&[]),
        WorktreeChange::Everything,
    ] {
        match try_update(&mut index, &handle, &change) {
            Err(IndexError::Reader(Error::TooLarge { path, .. })) => {
                assert_eq!(path, "big/.gitignore");
            }
            other => panic!("{change:?}: {other:?}"),
        }
        assert_eq!(rows(&index, &handle), before);
    }
    // Elsewhere nothing reads it. gix would go into every folder for a name with a wildcard.
    write(&dir, "small/*/[z].toy", toy("new"));
    let report = update(
        &mut index,
        &handle,
        &paths(&["small/y.toy", "small/*/[z].toy"]),
    );
    assert_eq!((report.walks, report.index.parsed), (1, 1));
}

#[test]
fn a_change_too_large_for_one_commit_is_whole() {
    let options = IndexOptions::default().with_list_commit_paths(3);
    let (dir, handle, mut index) = fixture("commits", &["keep.toy", "old.toy"], options);
    many_files(&dir, "many", 10, "new");
    std::fs::remove_file(dir.join("old.toy")).unwrap();
    update(&mut index, &handle, &paths(&["many", "old.toy"]));
    assert_eq!(
        rows(&index, &handle),
        full_run("update-commits-full", &handle)
    );
    assert_eq!(index.lists().unwrap().len(), 1);
}

#[test]
fn a_damaged_or_missing_list_reads_everything() {
    let (dir, handle, mut index) = fixture("damage", &["a.toy", "b.toy"], rebuild_often());
    write(&dir, "a.toy", toy("new"));
    raw(index.folder())
        .execute_batch("UPDATE ref_files SET blob_id = 'not a number'")
        .unwrap();
    let report = update(&mut index, &handle, &paths(&["a.toy"]));
    assert!(report.whole_tree && report.index.rebuilt, "{report:?}");
    assert_eq!(report.index.parsed, 2);

    let list = report.index.list;
    assert!(index.drop_list(&list).unwrap());
    let report = update(&mut index, &handle, &paths(&["a.toy"]));
    assert!(report.whole_tree && !report.index.rebuilt, "{report:?}");
    assert_eq!(
        rows(&index, &handle),
        full_run("update-damage-full", &handle)
    );
}

#[test]
fn paths_that_name_nothing_in_the_tree() {
    let (dir, handle, mut index) = fixture("paths", &["a/x.toy"], IndexOptions::default());
    for bad in [
        "/a/x.toy", "a//x.toy", "a/", "../x.toy", "./a", "a/..", "a\0b",
    ] {
        match try_update(&mut index, &handle, &paths(&["a/x.toy", bad])) {
            Err(IndexError::Reader(Error::InvalidPath { path })) => assert_eq!(path, bad),
            other => panic!("{bad:?}: {other:?}"),
        }
    }
    // Never listed, whatever is there; and names that only look like `.git` are.
    write(&dir, ".git/x.toy", toy("x"));
    write(&dir, "git~1/x.toy", toy("y"));
    let long = "a/".repeat(4096) + "x.toy";
    let report = update(
        &mut index,
        &handle,
        &paths(&[".git", ".git/x.toy", "git~1/x.toy", &long]),
    );
    assert_eq!((report.index.listed, report.index.skipped), (1, 0));
    assert_eq!(
        rows(&index, &handle),
        full_run("update-paths-full", &handle)
    );
    assert_eq!(listed(&index, &handle), ["a/x.toy", "git~1/x.toy"]);
}

/// A name that is not UTF-8 is left out as a path that is too long is, which no disk can hold. Each
/// update tells how many its own walk left out, and lists what a full run does.
#[cfg(target_os = "linux")]
#[test]
fn what_is_left_out_is_counted() {
    use std::os::unix::ffi::OsStrExt as _;

    use MayRead::{Wait, Yes};

    let (dir, handle, mut index) = fixture("left-out", &["a/x.toy", "b/x.toy"], rebuild_often());
    std::fs::write(
        dir.join(std::ffi::OsStr::from_bytes(b"b/\xff.toy")),
        toy("odd"),
    )
    .unwrap();
    for (change, skipped) in [
        (paths(&["a"]), 0),
        (paths(&["a", "b"]), 1),
        (paths(&["b/gone.toy"]), 0),
        (names(&["a"]), 1),
        (WorktreeChange::Everything, 1),
    ] {
        // Once as it is, and once with a walk that met git, which is made again.
        for (answers, walks) in [(vec![], 1), (vec![Yes, Wait, Yes, Yes], 2)] {
            let mut script = Script { answers, asked: 0 };
            let report = script.run(&mut index, &handle, &change);
            let walks = if change == paths(&["b/gone.toy"]) {
                0
            } else {
                walks
            };
            assert_eq!(
                (report.index.skipped, report.walks, report.stopped),
                (skipped, walks, false),
                "{change:?}"
            );
            assert_eq!(listed(&index, &handle), ["a/x.toy", "b/x.toy"]);
        }
    }
    let mut full = Index::open(folder("update-left-out-full")).unwrap();
    let report = support::index::index(&mut full, &handle, &Source::Worktree);
    assert_eq!((report.listed, report.skipped), (2, 1));
}

/// On macOS an event can name a file in a spelling that the list does not use.
#[cfg(target_os = "macos")]
#[test]
fn decomposed_and_recased_names() {
    let (dir, handle, mut index) = fixture(
        "spelling",
        &["src/x.toy", "e\u{301}/y.toy"],
        IndexOptions::default(),
    );
    assert_eq!(listed(&index, &handle), ["src/x.toy", "\u{e9}/y.toy"]);
    write(&dir, "e\u{301}/y.toy", toy("new"));
    let report = update(&mut index, &handle, &paths(&["e\u{301}/y.toy"]));
    assert_eq!((report.index.parsed, report.index.deleted), (1, 1));
    assert_eq!(listed(&index, &handle), ["src/x.toy", "\u{e9}/y.toy"]);

    // Renamed in case only: the old name still leads to the file.
    for (from, to, told) in [
        ("src/x.toy", "src/X.toy", "src/x.toy"),
        ("src/X.toy", "src/x.toy", "src/x.toy"),
        ("src", "Src", "src"),
        ("Src", "src", "src"),
        // Told in a case that is on disk nowhere, which no pack claims.
        ("src/x.toy", "src/y.toy", "SRC"),
        ("src/y.toy", "src/x.toy", "SRC"),
        ("src/x.toy", "src/x.toy", "SRC/X.TOY"),
    ] {
        std::fs::rename(dir.join(from), dir.join(to)).unwrap();
        update(&mut index, &handle, &paths(&[told]));
        let full = full_run("update-spelling-full", &handle);
        assert_eq!(rows(&index, &handle), full, "{from} to {to}");
        assert_eq!(full.len(), 2);
    }
}

/// xorshift64: the same edits on every run and machine.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % n
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }

    fn folder(&mut self) -> String {
        let depth = self.below(4);
        let names = ["a", "b", "a-b", "a.toy", "[c]", "A", " "];
        let names: Vec<&str> = (0..depth).map(|_| self.pick(&names)).collect();
        names.join("/")
    }

    fn path(&mut self) -> String {
        let name = self.pick(&[
            "x.toy", "y.toy", "z.alt", "n.txt", "a", " ", "X.toy", "l.lnk", "m.lnk",
        ]);
        let folder = self.folder();
        if folder.is_empty() {
            name.to_owned()
        } else {
            format!("{folder}/{name}")
        }
    }
}

/// Removes whatever is at `path`, never through a link.
fn remove(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path).unwrap(),
        Ok(_) => std::fs::remove_file(path).unwrap(),
        Err(_) => {}
    }
}

/// Makes room for something new at `path`: removes a file or link above it, and what is there.
/// Adds to `changed` what a watcher would report of that.
fn make_room(dir: &Path, path: &str, changed: &mut Vec<String>) {
    for (i, _) in path.match_indices('/') {
        let above = dir.join(&path[..i]);
        let is_folder = std::fs::symlink_metadata(&above).is_ok_and(|m| m.is_dir());
        if !is_folder {
            remove(&above);
            std::fs::create_dir(&above).unwrap();
            changed.push(path[..i].to_owned());
        }
    }
    remove(&dir.join(path));
    changed.push(path.to_owned());
}

/// One edit, with the paths a watcher would report. True when git's index or the set of nested
/// repositories changed too, which needs names listed again.
#[cfg(unix)]
fn edit(random: &mut Random, dir: &Path, changed: &mut Vec<String>) -> bool {
    let path = random.path();
    match random.below(16) {
        0..=5 => {
            make_room(dir, &path, changed);
            let n = random.below(6);
            let text = if path.ends_with(".lnk") {
                let calls = (n + 1) % 6;
                format!(
                    "type t:T{n} T{n} pub 3\nfn t:T{n}#go go pub 3 go() parent=t:T{n}\n\
                     call 1 go 0 type=t:T{calls}\n"
                )
            } else {
                // From `n`, not drawn: one more draw would change every edit after it.
                let import = (n + 1) % 6;
                format!("{}import t:T{import}\nimport p{import} *\n", toy(n))
            };
            write(dir, &path, text);
        }
        6 | 7 => {
            remove(&dir.join(&path));
            changed.push(path);
        }
        8 => {
            let folder = random.folder();
            if !folder.is_empty() {
                remove(&dir.join(&folder));
                changed.push(folder);
            }
        }
        9 | 10 => {
            let (from, to) = (random.folder(), random.folder());
            let inside = |a: &str, b: &str| {
                let (a, b) = (a.to_lowercase(), b.to_lowercase());
                a == b || b.starts_with(&format!("{a}/"))
            };
            let there = std::fs::symlink_metadata(dir.join(&from)).is_ok();
            if there
                && !from.is_empty()
                && !to.is_empty()
                && !inside(&from, &to)
                && !inside(&to, &from)
            {
                make_room(dir, &to, changed);
                if std::fs::rename(dir.join(&from), dir.join(&to)).is_ok() {
                    changed.push(from);
                }
            }
        }
        11 => {
            make_room(dir, &path, changed);
            let target = random.pick(&["a", "x.toy", "..", "nowhere"]);
            std::os::unix::fs::symlink(target, dir.join(&path)).unwrap();
        }
        12 | 13 => {
            let folder = random.folder();
            let rules = if folder.is_empty() {
                ".gitignore".to_owned()
            } else {
                format!("{folder}/.gitignore")
            };
            make_room(dir, &rules, changed);
            let rule = random.pick(&["x.toy\n", "a/\n", "*.toy\n!y.toy\n", "/b\n", "*\n", "\n"]);
            write(dir, &rules, rule);
        }
        14 => {
            // Fails for a path that is not there or is in another repository: nothing changes.
            let verb = [&["add", "-f"][..], &["rm", "-q", "-r", "--cached"]][random.below(2)];
            let mut git = support::git_command(dir);
            git.args(verb).arg("--").arg(format!(":(literal){path}"));
            return git.output().unwrap().status.success();
        }
        _ => {
            let folder = random.folder();
            if !folder.is_empty() && dir.join(&folder).is_dir() {
                let at = dir.join(&folder).join(".git");
                if at.exists() {
                    remove(&at);
                } else if std::fs::symlink_metadata(dir.join(&folder))
                    .unwrap()
                    .is_dir()
                {
                    git(dir, &["init", "-q", "--object-format=sha1", &folder]);
                }
                changed.push(format!("{folder}/.git"));
            }
        }
    }
    false
}

/// Whether two indexes hold the same files, with the same checksums, names called and imports, and give
/// the same callers of each type's method. Returns how many callers there were.
fn same_calls(a: &mut Index, b: &mut Index, handle: &ReaderHandle, what: &str) -> usize {
    // Every toy file but the first one written has both kinds of import.
    let imports = "SELECT count(*) FROM links l JOIN blobs b ON b.blob_id = l.blob_id
                   WHERE b.pack = 'toy' AND length(l.imports) = 8 AND length(l.packages) = 8";
    let count = |sql| -> i64 { raw(a.folder()).query_row(sql, [], |r| r.get(0)).unwrap() };
    let toys = "SELECT count(*) FROM blobs WHERE pack = 'toy' AND def_count = 1";
    assert!(count(imports) >= count(toys) - 1, "{what}");
    let stored = |index: &Index| -> Vec<String> {
        let db = raw(index.folder());
        let mut rows = Vec::new();
        for sql in [
            "SELECT hex(hash) || pack || ' ' || ck || ' ' || hex(call_names) FROM blobs ORDER BY 1",
            "SELECT hex(b.hash) || b.pack || ' calls ' || n.h
             FROM call_names n LEFT JOIN blobs b ON b.blob_id = n.blob_id ORDER BY 1",
            // Its own checksum covers the stored file's id, which differs between the two.
            "SELECT hex(b.hash) || b.pack || ' imports ' || hex(l.types) || ' ' || hex(l.imports)
                    || ' ' || hex(l.packages) || ' ' || l.not_told
             FROM links l LEFT JOIN blobs b ON b.blob_id = l.blob_id ORDER BY 1",
        ] {
            let mut stmt = db.prepare(sql).unwrap();
            let found = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.extend(found.map(Result::unwrap));
        }
        rows
    };
    assert_eq!(stored(a), stored(b), "{what}");
    assert_eq!(a.check().unwrap(), CheckOutcome::Clean, "{what}");
    let list = list_name(handle, &Source::Worktree).unwrap();
    let mut calls = 0;
    for n in 0..6 {
        let callers = |index: &mut Index| {
            let id = format!("t:T{n}#go");
            let page = index.callers(&registry(), &list, &id, None).unwrap();
            page.map(|p| (p.callers, p.files_searched, p.files_cut, p.next.is_none()))
        };
        let found = callers(a);
        assert_eq!(found, callers(b), "{what}");
        calls += found.map_or(0, |(callers, ..)| callers.len());
    }
    calls
}

/// Random edits, told as a watcher would tell them, a few at a time: the list must be the one a
/// full run makes. Set `ARCH_LENS_UPDATE_SEEDS` to try more than the usual seeds.
#[cfg(unix)]
#[test]
fn equals_a_full_run() {
    let seeds = std::env::var("ARCH_LENS_UPDATE_SEEDS").ok();
    let seeds: u64 = seeds.map_or(6, |n| n.parse().expect("a number of seeds"));
    let (mut most, mut runs, mut calls) = (0, 0, 0);
    for seed in 1..=seeds {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let dir = init("update-random");
        write(&dir, "a/x.toy", toy(0));
        commit_all(&dir, "one");
        // Every other seed with bounds so low that a run rarely finishes, and staged lists.
        let mut options = IndexOptions::default().with_workers(2);
        if seed % 2 == 0 {
            options = options.with_update_steps(4).with_list_commit_paths(3);
        }
        let mut index = Index::open_with(folder("update-random"), options).unwrap();
        let mut full = Index::open(folder("update-random-full")).unwrap();
        // One for the whole run, as a watcher has: it must see git's index change.
        let handle = open(&dir);
        for step in 0..25 {
            let mut changed = Vec::new();
            let mut relist = false;
            for _ in 0..=random.below(5) {
                relist |= edit(&mut random, &dir, &mut changed);
            }
            let given = changed.clone();
            let mut change = if relist {
                WorktreeChange::PathsAndNames(changed)
            } else {
                WorktreeChange::Paths(changed)
            };
            for _ in 0..200 {
                runs += 1;
                match update(&mut index, &handle, &change).left_over {
                    Some(left) => change = left,
                    None => break,
                }
            }
            index_with(&mut full, &handle, &Source::Worktree, &registry());
            let expected = rows(&full, &handle);
            let plan = handle.watch_plan().unwrap();
            for (path, _) in &expected {
                let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
                let watched = plan.folders.binary_search_by(|f| f.as_str().cmp(folder));
                assert!(watched.is_ok(), "{path} is not watched: {plan:?}");
            }
            assert_eq!(
                rows(&index, &handle),
                expected,
                "seed {seed}, step {step}, given {given:?}, names listed again: {relist}"
            );
            assert_eq!(
                stored_files(&index),
                stored_files(&full),
                "seed {seed}, step {step}"
            );
            let what = format!("seed {seed}, step {step}");
            calls += same_calls(&mut index, &mut full, &handle, &what);
            most = most.max(expected.len());
        }
    }
    assert!(
        most >= 8 && runs > 100 && calls > 50,
        "too little happened: {most} files, {runs} runs, {calls} callers"
    );
}
