//! The git reader against real repositories built with the `git` command line.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the reader under test is not"
)]

mod support;

use std::path::Path;

use arch_core::git_reader::{
    BlobId, CommitId, Error, FileChange, GitReader, Head, Hunk, LineChanges, Origin, PathFilter,
    ReadLimits, ReaderHandle, Source,
};
use support::{commit_all, fresh, git, init, write};

fn open(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the fixture")
        .handle()
}

fn commit(hex: &str) -> CommitId {
    hex.parse().expect("a commit id")
}

fn reference(name: &str) -> Source {
    Source::Ref(name.to_owned())
}

fn paths(list: &[arch_core::git_reader::FileEntry]) -> Vec<&str> {
    list.iter().map(|e| e.path()).collect()
}

fn hunk(before: std::ops::Range<u32>, after: std::ops::Range<u32>) -> Hunk {
    Hunk { before, after }
}

// ---------------------------------------------------------------- refs and opening

#[test]
fn refs_lists_local_remote_and_tags() {
    let dir = init("refs_lists");
    write(&dir, "a.txt", "a\n");
    let first = commit_all(&dir, "first");
    git(&dir, &["tag", "-a", "v1", "-m", "annotated"]);
    git(&dir, &["tag", "light"]);
    write(&dir, "a.txt", "b\n");
    let second = commit_all(&dir, "second");
    git(&dir, &["branch", "feature", &first]);
    git(&dir, &["update-ref", "refs/remotes/origin/main", &first]);
    git(&dir, &["pack-refs", "--all"]);
    // A loose ref after packing, so both stores are read.
    git(&dir, &["update-ref", "refs/remotes/origin/loose", &second]);
    git(
        &dir,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );

    let refs = open(&dir).refs().expect("list refs");

    assert_eq!(
        refs.head,
        Head::Branch {
            name: "refs/heads/main".into(),
            target: commit(&second)
        }
    );
    let names = |list: &[arch_core::git_reader::RefInfo]| {
        list.iter()
            .map(|r| (r.short_name.clone(), r.target.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&refs.local),
        [
            ("feature".into(), first.clone()),
            ("main".into(), second.clone())
        ]
    );
    assert_eq!(
        names(&refs.remote),
        [
            ("origin/HEAD".into(), first.clone()),
            ("origin/loose".into(), second.clone()),
            ("origin/main".into(), first.clone()),
        ]
    );
    assert_eq!(
        names(&refs.tags),
        [
            ("light".into(), first.clone()),
            ("v1".into(), first.clone())
        ]
    );
    assert_eq!(refs.local[1].name, "refs/heads/main");
    assert_eq!(refs.skipped, 0);
}

#[test]
fn refs_skips_refs_that_are_not_commits() {
    let dir = init("refs_skips");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let tree = git(&dir, &["rev-parse", "HEAD^{tree}"]);
    git(&dir, &["tag", "on-tree", &tree]);
    git(
        &dir,
        &[
            "symbolic-ref",
            "refs/remotes/origin/gone",
            "refs/remotes/origin/nothing",
        ],
    );

    let refs = open(&dir).refs().expect("listing still succeeds");

    assert!(refs.tags.is_empty(), "{:?}", refs.tags);
    assert!(refs.remote.is_empty(), "{:?}", refs.remote);
    assert_eq!(refs.local.len(), 1);
    assert_eq!(refs.skipped, 2);
}

/// Annotated tags can point at tags. One of over 1 MiB is not read, nor is what it leads to.
#[test]
fn refs_follows_tags_to_their_commit() {
    let dir = init("refs_nested_tags");
    write(&dir, "a.txt", "a\n");
    let commit = commit_all(&dir, "first");
    git(&dir, &["tag", "-a", "-m", "1", "one", "HEAD"]);
    git(&dir, &["tag", "-a", "-m", "2", "two", "one"]);
    git(&dir, &["tag", "-a", "-m", "3", "three", "two"]);
    write(&dir, "message", "m".repeat((1 << 20) + 1));
    git(&dir, &["tag", "-a", "-F", "message", "large", "HEAD"]);
    git(&dir, &["tag", "-a", "-m", "4", "past-large", "large"]);

    let refs = open(&dir).refs().unwrap();

    let found: Vec<_> = refs.tags.iter().map(|t| t.short_name.as_str()).collect();
    assert_eq!(found, ["one", "three", "two"]);
    for tag in &refs.tags {
        assert_eq!(tag.target.to_string(), commit, "{}", tag.name);
    }
    assert_eq!(refs.skipped, 2);
}

/// `git replace` can make two tags lead to each other, and so can a forged object.
#[test]
fn refs_ends_where_tags_lead_in_a_circle() {
    let dir = init("refs_circle");
    write(&dir, "a.txt", "a\n");
    let commit = commit_all(&dir, "first");
    git(&dir, &["tag", "-a", "-m", "1", "one", "HEAD"]);
    git(&dir, &["tag", "-a", "-m", "2", "two", "one"]);
    let one = git(&dir, &["rev-parse", "one"]);
    let two = git(&dir, &["rev-parse", "two"]);
    git(&dir, &["replace", &one, &two]);
    // On a thread, so that a listing that never ends fails the test.
    let list = |dir: &Path| {
        let (send, listed) = std::sync::mpsc::channel();
        let dir = dir.to_owned();
        std::thread::spawn(move || send.send(open(&dir).refs()).is_ok());
        let refs = listed.recv_timeout(std::time::Duration::from_secs(60));
        refs.expect("the listing ends")
    };

    let refs = list(&dir).unwrap();
    assert_eq!((refs.tags.len(), refs.skipped), (0, 2));
    assert_eq!(refs.local[0].target.to_string(), commit);

    std::fs::write(dir.join(".git/HEAD"), format!("{two}\n")).unwrap();
    assert!(matches!(list(&dir), Err(Error::NotACommit { .. })));
}

#[test]
fn reader_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<GitReader>();
}

#[test]
fn open_discovers_from_subdir_and_linked_worktree() {
    let dir = init("open_discovers");
    write(&dir, "src/a.txt", "a\n");
    commit_all(&dir, "first");
    let sub = GitReader::discover(dir.join("src")).expect("discover from a subdirectory");
    let handle = sub.handle();
    assert_eq!(
        handle.path().canonicalize().unwrap(),
        dir.canonicalize().unwrap()
    );

    let linked = dir.parent().unwrap().join("open_discovers_linked");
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
    write(&linked, "only-here.txt", "x\n");
    let reader = GitReader::discover(&linked).expect("discover a linked worktree");
    let handle = reader.handle();
    let files = handle
        .files(&Source::Worktree, &PathFilter::all())
        .expect("list the linked worktree");
    assert_eq!(paths(&files.entries), ["only-here.txt", "src/a.txt"]);
    match handle.refs().unwrap().head {
        Head::Branch { name, .. } => assert_eq!(name, "refs/heads/side"),
        other => panic!("expected the side branch, got {other:?}"),
    }
}

#[test]
fn open_rejects_sha256_repository() {
    let dir = fresh("open_sha256");
    git(
        &dir,
        &["init", "-q", "--object-format=sha256", "-b", "main"],
    );
    let err = GitReader::open_isolated(&dir).expect_err("sha256 is not supported");
    assert!(
        matches!(err, Error::UnsupportedHash { .. }),
        "expected UnsupportedHash, got {err:?}"
    );
}

// ---------------------------------------------------------------- files at a ref

#[test]
fn files_at_ref_return_path_id_and_bytes() {
    let dir = init("files_at_ref_bytes");
    write(&dir, "hello.txt", "hello\n");
    write(&dir, "deep/er/x.txt", "x\n");
    write(&dir, "run.sh", "#!/bin/sh\n");
    support::symlink(&dir, "hello.txt", "link");
    commit_all(&dir, "first");
    support::make_executable(&dir, "run.sh");
    let head = git(&dir, &["rev-parse", "HEAD"]);
    git(
        &dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},sub"),
        ],
    );
    // Commit from the index: `git add -A` would drop the gitlink, which has nothing on disk.
    git(&dir, &["add", "run.sh"]);
    git(&dir, &["commit", "-q", "-m", "exec bit and a submodule"]);
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    assert!(git(&dir, &["ls-tree", &tip, "sub"]).starts_with("160000"));
    assert!(git(&dir, &["ls-tree", &tip, "run.sh"]).starts_with("100755"));
    assert!(git(&dir, &["ls-tree", &tip, "link"]).starts_with("120000"));
    git(&dir, &["repack", "-adq"]);

    let handle = open(&dir);
    let list = handle
        .files(&reference("main"), &PathFilter::all())
        .expect("list files at main");

    assert_eq!(
        paths(&list.entries),
        ["deep/er/x.txt", "hello.txt", "run.sh"]
    );
    assert_eq!(list.skipped, 0);
    let hello = &list.entries[1];
    assert_eq!(
        hello.id(),
        "ce013625030ba8dba906f756967f9e9ca394464a"
            .parse::<BlobId>()
            .unwrap()
    );
    assert_eq!(hello.origin(), Origin::Commit(commit(&tip)));
    let (id, bytes) = handle.read(hello).expect("read from a packfile");
    assert_eq!((id, bytes.as_slice()), (hello.id(), &b"hello\n"[..]));
}

#[test]
fn files_at_ref_filtered_by_glob() {
    let dir = init("files_at_ref_glob");
    for path in [
        "src/A.java",
        "src/generated/G.java",
        "B.java",
        ".arch.json",
        "mod/.arch.json",
        "README.md",
    ] {
        write(&dir, path, path);
    }
    commit_all(&dir, "first");
    let filter = PathFilter::new(&["*.java", ".arch.json"], &["**/generated/**"]).unwrap();

    let list = open(&dir).files(&reference("HEAD"), &filter).unwrap();

    assert_eq!(
        paths(&list.entries),
        [".arch.json", "B.java", "mod/.arch.json", "src/A.java"]
    );
}

#[cfg(unix)]
#[test]
fn files_at_ref_skip_non_utf8_paths_and_count_them() {
    use std::os::unix::ffi::OsStrExt;

    let dir = init("files_at_ref_non_utf8");
    write(&dir, "ok.txt", "ok\n");
    git(&dir, &["add", "ok.txt"]);
    let blob = git(&dir, &["hash-object", "-w", "ok.txt"]);
    let mut spec = format!("100644,{blob},").into_bytes();
    spec.extend_from_slice(b"bad-\xff.txt");
    let args: [&std::ffi::OsStr; 4] = [
        "update-index".as_ref(),
        "--add".as_ref(),
        "--cacheinfo".as_ref(),
        std::ffi::OsStr::from_bytes(&spec),
    ];
    git(&dir, &args);
    git(&dir, &["commit", "-q", "-m", "a bad name"]);

    let list = open(&dir)
        .files(&reference("HEAD"), &PathFilter::all())
        .unwrap();

    assert_eq!(paths(&list.entries), ["ok.txt"]);
    assert_eq!(list.skipped, 1);
}

#[test]
fn read_all_yields_every_entry_with_bytes() {
    let dir = init("read_all");
    write(&dir, "a.txt", "alpha\n");
    write(&dir, "b/c.txt", "gamma\n");
    commit_all(&dir, "first");
    write(&dir, "untracked.txt", "new\n");
    let handle = open(&dir);

    for source in [reference("main"), Source::Worktree] {
        let listed = handle.files(&source, &PathFilter::all()).unwrap().entries;
        let read: Vec<_> = handle
            .read_all(&source, &PathFilter::all())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            read.iter().map(|(e, _)| e.clone()).collect::<Vec<_>>(),
            listed
        );
        for (entry, bytes) in &read {
            let expected = std::fs::read(dir.join(entry.path())).unwrap();
            assert_eq!(bytes, &expected, "{}", entry.path());
        }
    }
}

#[test]
fn resolve_pins_a_snapshot() {
    let dir = init("resolve_pins");
    write(&dir, "a.txt", "a\n");
    let first = commit_all(&dir, "first");
    let handle = open(&dir);
    let pinned = handle.resolve("main").unwrap();
    assert_eq!(pinned, commit(&first));

    write(&dir, "b.txt", "b\n");
    commit_all(&dir, "second");

    let at_pin = handle
        .files(&Source::Commit(pinned), &PathFilter::all())
        .unwrap();
    let at_ref = handle
        .files(&reference("main"), &PathFilter::all())
        .unwrap();
    assert_eq!(paths(&at_pin.entries), ["a.txt"]);
    assert_eq!(paths(&at_ref.entries), ["a.txt", "b.txt"]);
}

#[test]
fn path_filter_rejects_unsupported_patterns() {
    for bad in ["!keep.java", "generated/"] {
        let err = PathFilter::new(&[bad], &[]).expect_err(bad);
        assert!(matches!(err, Error::InvalidPattern { ref pattern } if pattern == bad));
        let err = PathFilter::new(&[], &[bad]).expect_err(bad);
        assert!(matches!(err, Error::InvalidPattern { .. }));
    }
    assert!(PathFilter::new(&["**/generated/**"], &[]).is_ok());
}

#[test]
fn errors_for_unknown_ref_and_non_commit() {
    let dir = init("errors_for_refs");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let tree = git(&dir, &["rev-parse", "HEAD^{tree}"]);
    git(&dir, &["tag", "on-tree", &tree]);
    let handle = open(&dir);

    let err = handle
        .files(&reference("nope"), &PathFilter::all())
        .unwrap_err();
    assert!(
        matches!(err, Error::RefNotFound { ref name, shallow: false } if name == "nope"),
        "{err:?}"
    );
    let err = handle
        .files(&reference("on-tree"), &PathFilter::all())
        .unwrap_err();
    assert!(
        matches!(err, Error::NotACommit { ref name } if name == "on-tree"),
        "{err:?}"
    );
}

#[test]
fn empty_repository_errors_clearly() {
    let dir = init("empty_repository");
    write(&dir, "draft.txt", "not committed\n");
    let handle = open(&dir);

    let refs = handle.refs().expect("refs of an empty repository");
    assert_eq!(
        refs.head,
        Head::Unborn {
            name: "refs/heads/main".into()
        }
    );
    assert!(refs.local.is_empty() && refs.remote.is_empty() && refs.tags.is_empty());

    let err = handle
        .files(&reference("HEAD"), &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::EmptyRepository { .. }), "{err:?}");
    assert!(err.to_string().contains("no commits yet"), "message: {err}");
    assert!(
        err.to_string()
            .contains(dir.file_name().unwrap().to_str().unwrap()),
        "message names the repository: {err}"
    );
    for spec in ["main", "nope"] {
        let err = handle
            .files(&reference(spec), &PathFilter::all())
            .unwrap_err();
        assert!(
            matches!(err, Error::EmptyRepository { .. }),
            "{spec}: {err:?}"
        );
    }
    let err = handle
        .merge_base(&reference("HEAD"), &reference("HEAD"))
        .unwrap_err();
    assert!(matches!(err, Error::EmptyRepository { .. }), "{err:?}");

    let worktree = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&worktree.entries), ["draft.txt"]);
}

#[test]
fn orphan_branch_reports_unborn_head() {
    let dir = init("orphan_branch");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    git(&dir, &["checkout", "-q", "--orphan", "fresh"]);
    let handle = open(&dir);

    assert_eq!(
        handle.refs().unwrap().head,
        Head::Unborn {
            name: "refs/heads/fresh".into()
        }
    );
    let err = handle
        .files(&reference("HEAD"), &PathFilter::all())
        .unwrap_err();
    assert!(
        matches!(err, Error::UnbornHead { ref branch } if branch == "refs/heads/fresh"),
        "{err:?}"
    );
}

// ---------------------------------------------------------------- WORKTREE

#[cfg(unix)]
fn worktree_fixture(name: &str) -> std::path::PathBuf {
    let dir = init(name);
    write(
        &dir,
        ".gitignore",
        "*.log\n!keep.log\nbuild/\nlinkdir/ignored-anyway\n",
    );
    write(&dir, "a.txt", "one\ntwo\n");
    write(&dir, "sub/.gitignore", "local.tmp\n");
    write(&dir, "build/tracked.txt", "tracked in an ignored dir\n");
    write(&dir, "forced.log", "force-added\n");
    git(&dir, &["add", ".gitignore", "a.txt", "sub/.gitignore"]);
    git(&dir, &["add", "-f", "build/tracked.txt", "forced.log"]);
    commit_all(&dir, "first");
    let excludes = dir.join("custom-excludes");
    std::fs::write(&excludes, "*.bak\n").unwrap();
    git(
        &dir,
        &["config", "core.excludesFile", excludes.to_str().unwrap()],
    );
    write(&dir, ".git/info/exclude", "secret.txt\ncustom-excludes\n");

    write(&dir, "a.txt", "one\nTWO\n");
    write(&dir, "new.txt", "untracked\n");
    write(&dir, "newdir/pkg/New.java", "class New {}\n");
    write(&dir, "keep.log", "kept by negation\n");
    write(&dir, "debug.log", "ignored\n");
    write(&dir, "build/out.o", "ignored dir\n");
    write(&dir, "sub/local.tmp", "nested ignore\n");
    write(&dir, "secret.txt", "info/exclude\n");
    write(&dir, "old.bak", "core.excludesFile\n");
    write(&dir, "nested/inner.txt", "inside a nested repo\n");
    git(&dir.join("nested"), &["init", "-q", "--object-format=sha1"]);
    support::symlink(&dir, "a.txt", "link");
    support::symlink(&dir, "sub", "linkdir");
    dir
}

#[cfg(unix)]
#[test]
fn worktree_reads_disk_and_respects_gitignore() {
    let dir = worktree_fixture("worktree_gitignore");
    let handle = open(&dir);

    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    assert_eq!(
        paths(&list.entries),
        [
            ".gitignore",
            "a.txt",
            "build/tracked.txt",
            "forced.log",
            "keep.log",
            "new.txt",
            "newdir/pkg/New.java",
            "sub/.gitignore"
        ]
    );
    assert!(list.entries.iter().all(|e| e.origin() == Origin::Worktree));
    let at_ref = handle
        .files(&reference("HEAD"), &PathFilter::all())
        .unwrap();
    let id_at = |entries: &[arch_core::git_reader::FileEntry], path: &str| {
        entries.iter().find(|e| e.path() == path).unwrap().id()
    };
    assert_eq!(
        id_at(&list.entries, ".gitignore"),
        id_at(&at_ref.entries, ".gitignore")
    );
    assert_ne!(
        id_at(&list.entries, "a.txt"),
        id_at(&at_ref.entries, "a.txt")
    );
    let a = list.entries.iter().find(|e| e.path() == "a.txt").unwrap();
    assert_eq!(handle.read(a).unwrap().1, b"one\nTWO\n");
}

#[test]
fn worktree_read_detects_change_since_listing() {
    let dir = init("worktree_changed");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    write(&dir, "a.txt", "edited after listing\n");

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(
        matches!(err, Error::ChangedSinceListed { ref path } if path == "a.txt"),
        "{err:?}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_read_detects_symlink_swap() {
    let dir = init("worktree_symlink_swap");
    write(&dir, "a.txt", "a\n");
    write(&dir, "b.txt", "a\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    std::fs::remove_file(dir.join("a.txt")).unwrap();
    support::symlink(&dir, "b.txt", "a.txt");

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
}

#[cfg(unix)]
#[test]
fn worktree_entry_confines_and_matches_listing() {
    let dir = worktree_fixture("worktree_entry");
    let handle = open(&dir);
    let listing = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    for bad in [
        "/etc/passwd",
        "../outside.txt",
        "sub/../a.txt",
        "./a.txt",
        ".git/config",
        "sub/.git/x",
        "linkdir/.gitignore",
        "",
        "sub/",
    ] {
        let err = handle.worktree_entry(bad).unwrap_err();
        assert!(matches!(err, Error::InvalidPath { .. }), "{bad:?}: {err:?}");
    }
    for skipped in [
        "missing.txt",
        "debug.log",
        "link",
        "nested/inner.txt",
        "build/out.o",
        "sub",
        "newdir",
        "a.txt/under-a-file.txt",
        "a.txt/deeper/x.txt",
    ] {
        assert_eq!(handle.worktree_entry(skipped).unwrap(), None, "{skipped}");
    }
    for listed in [
        "a.txt",
        "new.txt",
        "build/tracked.txt",
        "keep.log",
        "newdir/pkg/New.java",
    ] {
        let expected = listing.entries.iter().find(|e| e.path() == listed);
        assert_eq!(
            handle.worktree_entry(listed).unwrap().as_ref(),
            expected,
            "{listed}"
        );
    }
}

#[test]
fn worktree_reports_filters_for_autocrlf_and_gitattributes() {
    let plain = init("filters_plain");
    write(&plain, "a.txt", "a\n");
    commit_all(&plain, "first");
    assert!(!open(&plain).worktree_filters_active().unwrap());

    let autocrlf = init("filters_autocrlf");
    git(&autocrlf, &["config", "core.autocrlf", "true"]);
    assert!(open(&autocrlf).worktree_filters_active().unwrap());

    let attributes = init("filters_attributes");
    write(&attributes, "src/.gitattributes", "*.java text eol=crlf\n");
    assert!(open(&attributes).worktree_filters_active().unwrap());

    let lfs = init("filters_lfs");
    write(
        &lfs,
        ".gitattributes",
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    );
    assert!(open(&lfs).worktree_filters_active().unwrap());

    let binary_only = init("filters_binary_only");
    write(&binary_only, ".gitattributes", "*.png -text\n");
    assert!(!open(&binary_only).worktree_filters_active().unwrap());
}

#[test]
fn bare_repo_reads_refs_and_files_but_not_worktree() {
    let src = init("bare_source");
    write(&src, "a.txt", "a\n");
    commit_all(&src, "first");
    let bare = fresh("bare_repo");
    git(
        &src,
        &["clone", "-q", "--bare", ".", bare.to_str().unwrap()],
    );
    let handle = open(&bare);

    assert_eq!(handle.refs().unwrap().local.len(), 1);
    let files = handle
        .files(&reference("main"), &PathFilter::all())
        .unwrap();
    assert_eq!(paths(&files.entries), ["a.txt"]);
    let err = handle
        .files(&Source::Worktree, &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::NoWorktree), "{err:?}");
}

// ---------------------------------------------------------------- merge-base

fn diverged(name: &str) -> (std::path::PathBuf, String) {
    let dir = init(name);
    write(&dir, "f.txt", "a\nb\nc\n");
    let fork = commit_all(&dir, "fork");
    git(&dir, &["checkout", "-q", "-b", "feat"]);
    write(&dir, "f.txt", "a\nB\nc\n");
    commit_all(&dir, "feat");
    git(&dir, &["checkout", "-q", "main"]);
    write(&dir, "g.txt", "g\n");
    commit_all(&dir, "main");
    (dir, fork)
}

#[test]
fn merge_base_of_diverged_branches() {
    let (dir, fork) = diverged("merge_base_diverged");
    let handle = open(&dir);

    let base = handle
        .merge_base(&reference("main"), &reference("feat"))
        .unwrap();

    assert_eq!(base, commit(&fork));
    let files = handle
        .files(&Source::Commit(base), &PathFilter::all())
        .unwrap();
    assert_eq!(paths(&files.entries), ["f.txt"]);
    let err = handle
        .merge_base(&Source::Worktree, &reference("main"))
        .unwrap_err();
    assert!(matches!(err, Error::InvalidSourcePair), "{err:?}");
}

#[test]
fn detached_head_reads_and_finds_merge_base() {
    let (dir, fork) = diverged("detached_head");
    let feat = git(&dir, &["rev-parse", "feat"]);
    git(&dir, &["checkout", "-q", "--detach", &feat]);
    let handle = open(&dir);

    assert_eq!(handle.refs().unwrap().head, Head::Detached(commit(&feat)));
    let files = handle
        .files(&reference("HEAD"), &PathFilter::all())
        .unwrap();
    assert_eq!(paths(&files.entries), ["f.txt"]);
    assert_eq!(
        handle
            .merge_base(&reference("HEAD"), &reference("main"))
            .unwrap(),
        commit(&fork)
    );
}

#[test]
fn shallow_clone_without_merge_base_errors_clearly() {
    let (origin, _) = diverged("shallow_origin");
    let clone = fresh("shallow_clone");
    let url = format!("file://{}", origin.display());
    git(
        &origin,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            "--no-local",
            "--branch",
            "feat",
            &url,
            clone.to_str().unwrap(),
        ],
    );
    git(
        &clone,
        &[
            "fetch",
            "-q",
            "--depth",
            "1",
            "origin",
            "main:refs/remotes/origin/main",
        ],
    );
    let handle = open(&clone);

    let err = handle
        .merge_base(&reference("origin/main"), &reference("HEAD"))
        .unwrap_err();

    assert!(matches!(err, Error::ShallowMergeBase { .. }), "{err:?}");
    assert!(err.to_string().contains("fetch more history"), "{err}");
    let err = handle
        .files(&reference("never-fetched"), &PathFilter::all())
        .unwrap_err();
    assert!(
        matches!(err, Error::RefNotFound { shallow: true, .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("shallow clone"), "{err}");
}

#[test]
fn unrelated_histories_report_no_merge_base() {
    let dir = init("unrelated_histories");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    git(&dir, &["checkout", "-q", "--orphan", "other"]);
    git(&dir, &["rm", "-rfq", "."]);
    write(&dir, "b.txt", "b\n");
    commit_all(&dir, "unrelated");
    let handle = open(&dir);

    let err = handle
        .merge_base(&reference("main"), &reference("other"))
        .unwrap_err();

    assert!(matches!(err, Error::NoMergeBase { .. }), "{err:?}");
}

// ---------------------------------------------------------------- changed files and lines

fn summary(changes: &[FileChange]) -> Vec<String> {
    changes
        .iter()
        .map(|c| match c {
            FileChange::Added(e) => format!("A {}", e.path()),
            FileChange::Deleted(e) => format!("D {}", e.path()),
            FileChange::Modified { old, new } => {
                assert_ne!(old.id(), new.id());
                format!("M {}", new.path())
            }
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn changed_files_between_refs() {
    let dir = init("changed_files_refs");
    write(&dir, "a.txt", "a\n");
    write(&dir, "b.txt", "b\n");
    write(&dir, "c.sh", "echo\n");
    write(&dir, "d.txt", "d\n");
    write(&dir, "e", "a file\n");
    write(&dir, "skip.md", "x\n");
    let base = commit_all(&dir, "base");
    write(&dir, "a.txt", "a2\n");
    std::fs::remove_file(dir.join("b.txt")).unwrap();
    write(&dir, "new.txt", "new\n");
    support::make_executable(&dir, "c.sh");
    std::fs::remove_file(dir.join("d.txt")).unwrap();
    support::symlink(&dir, "a.txt", "d.txt");
    std::fs::remove_file(dir.join("e")).unwrap();
    write(&dir, "e/inner.txt", "now a directory\n");
    write(&dir, "skip.md", "changed but filtered\n");
    let head = commit_all(&dir, "head");
    assert!(
        git(&dir, &["ls-tree", &head, "c.sh"]).starts_with("100755"),
        "the fixture changes the mode"
    );
    let handle = open(&dir);

    let changes = handle
        .changed_files(
            &reference(&base),
            &reference(&head),
            &PathFilter::new(&[], &["*.md"]).unwrap(),
        )
        .unwrap()
        .changes;

    assert_eq!(
        summary(&changes),
        [
            "M a.txt",
            "D b.txt",
            "D d.txt",
            "D e",
            "A e/inner.txt",
            "A new.txt"
        ]
    );
    match &changes[0] {
        FileChange::Modified { old, new } => {
            assert_eq!(old.origin(), Origin::Commit(commit(&base)));
            assert_eq!(new.origin(), Origin::Commit(commit(&head)));
        }
        other => panic!("{other:?}"),
    }
}

fn worktree_change_fixture(name: &str) -> (std::path::PathBuf, String) {
    let dir = init(name);
    write(&dir, "a.txt", "one\ntwo\nthree\n");
    write(&dir, "b.txt", "b\n");
    write(&dir, "same.txt", "same\n");
    let base = commit_all(&dir, "base");
    write(&dir, "a.txt", "one\n2\nthree\n");
    std::fs::remove_file(dir.join("b.txt")).unwrap();
    write(&dir, "new.txt", "x\ny\n");
    (dir, base)
}

#[test]
fn changed_files_and_lines_ref_to_worktree() {
    let (dir, _) = worktree_change_fixture("changed_ref_to_worktree");
    let handle = open(&dir);

    let changes = handle
        .changed_files(&reference("HEAD"), &Source::Worktree, &PathFilter::all())
        .unwrap()
        .changes;

    assert_eq!(summary(&changes), ["M a.txt", "D b.txt", "A new.txt"]);
    assert_eq!(
        handle.changed_lines(&changes[0]).unwrap(),
        LineChanges::Text(vec![hunk(1..2, 1..2)])
    );
    assert_eq!(
        handle.changed_lines(&changes[1]).unwrap(),
        LineChanges::Text(vec![hunk(0..1, 0..0)])
    );
    assert_eq!(
        handle.changed_lines(&changes[2]).unwrap(),
        LineChanges::Text(vec![hunk(0..0, 0..2)])
    );
}

#[test]
fn changed_files_worktree_as_base_and_invalid_pair() {
    let (dir, _) = worktree_change_fixture("changed_worktree_base");
    let handle = open(&dir);
    let forward = handle
        .changed_files(&reference("HEAD"), &Source::Worktree, &PathFilter::all())
        .unwrap()
        .changes;

    let backward = handle
        .changed_files(&Source::Worktree, &reference("HEAD"), &PathFilter::all())
        .unwrap()
        .changes;

    assert_eq!(summary(&backward), ["M a.txt", "A b.txt", "D new.txt"]);
    match (&forward[0], &backward[0]) {
        (FileChange::Modified { old: o1, new: n1 }, FileChange::Modified { old: o2, new: n2 }) => {
            assert_eq!((o1, n1), (n2, o2));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        handle.changed_lines(&backward[0]).unwrap(),
        LineChanges::Text(vec![hunk(1..2, 1..2)])
    );
    let err = handle
        .changed_files(&Source::Worktree, &Source::Worktree, &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::InvalidSourcePair), "{err:?}");
}

#[test]
fn changed_lines_worktree_side_detects_change_since_listing() {
    let (dir, _) = worktree_change_fixture("changed_lines_worktree_changed");
    let handle = open(&dir);
    let changes = handle
        .changed_files(&reference("HEAD"), &Source::Worktree, &PathFilter::all())
        .unwrap()
        .changes;

    write(&dir, "a.txt", "edited again\n");

    let err = handle.changed_lines(&changes[0]).unwrap_err();
    assert!(
        matches!(err, Error::ChangedSinceListed { ref path } if path == "a.txt"),
        "{err:?}"
    );
}

/// Line changes for `old` → `new` through two real commits.
fn lines_between(name: &str, old: &[u8], new: &[u8]) -> LineChanges {
    let dir = init(name);
    write(&dir, "f", old);
    let a = commit_all(&dir, "old");
    write(&dir, "f", new);
    let b = commit_all(&dir, "new");
    let handle = open(&dir);
    let changes = handle
        .changed_files(&reference(&a), &reference(&b), &PathFilter::all())
        .unwrap()
        .changes;
    assert_eq!(changes.len(), 1, "{changes:?}");
    handle.changed_lines(&changes[0]).unwrap()
}

/// Pairs whose hunks are checked exactly, and against git.
const LINE_CASES: &[(&str, &[u8], &[u8])] = &[
    ("middle_edit", b"a\nb\nc\n", b"a\nB\nc\n"),
    ("append", b"a\nb\n", b"a\nb\nc\n"),
    ("delete_line", b"a\nb\nc\n", b"a\nc\n"),
    ("no_trailing_newline", b"a\nb", b"a\nb\n"),
    ("crlf_lines", b"a\r\nb\r\nc\r\n", b"a\r\nB\r\nc\r\n"),
    ("to_empty", b"a\nb\n", b""),
    ("from_empty", b"", b"a\n"),
    (
        "slider_comment",
        b"class A {\n  // c\n  void m1() {\n    x();\n  }\n\n}\n",
        b"class A {\n  // c\n  // c\n  void m1() {\n    x();\n  }\n\n}\n",
    ),
    (
        "slider_two_lines",
        b"class A {\n  // c\n  void m1() {\n    x();\n  }\n  int f2;\n  void m3() {\n  }\n\n}\n",
        b"class A {\n  // c\n\n  // c\n  void m1() {\n    x();\n  }\n  int f2;\n  void m3() {\n  }\n\n}\n",
    ),
    (
        "insert_method",
        b"class A {\n  void a() {\n    x();\n  }\n  void c() {\n    x();\n  }\n}\n",
        b"class A {\n  void a() {\n    x();\n  }\n  void b() {\n    x();\n  }\n  void c() {\n    x();\n  }\n}\n",
    ),
];

#[test]
fn changed_lines_between_refs() {
    let expected: &[(&str, Vec<Hunk>)] = &[
        ("middle_edit", vec![hunk(1..2, 1..2)]),
        ("append", vec![hunk(2..2, 2..3)]),
        ("delete_line", vec![hunk(1..2, 1..1)]),
        ("no_trailing_newline", vec![hunk(1..2, 1..2)]),
        ("crlf_lines", vec![hunk(1..2, 1..2)]),
        ("to_empty", vec![hunk(0..2, 0..0)]),
        ("from_empty", vec![hunk(0..0, 0..1)]),
        ("slider_comment", vec![hunk(1..1, 1..2)]),
        ("slider_two_lines", vec![hunk(1..1, 1..3)]),
        ("insert_method", vec![hunk(4..4, 4..7)]),
    ];
    for (name, hunks) in expected {
        let (_, old, new) = LINE_CASES.iter().find(|c| c.0 == *name).unwrap();
        assert_eq!(
            lines_between(&format!("lines_{name}"), old, new),
            LineChanges::Text(hunks.clone()),
            "{name}"
        );
    }
    assert_eq!(
        lines_between("lines_binary", b"text\n", b"bin\0ary\n"),
        LineChanges::Binary
    );
    // git looks for a NUL in the first 8,000 bytes only.
    let mut late_nul = vec![b'x'; 7999];
    late_nul.push(0);
    assert_eq!(
        lines_between("lines_nul_at_8000", b"text\n", &late_nul),
        LineChanges::Binary
    );
    let mut past_limit = vec![b'x'; 8000];
    past_limit.push(0);
    assert!(matches!(
        lines_between("lines_nul_past_8000", b"text\n", &past_limit),
        LineChanges::Text(_)
    ));
}

#[test]
fn changed_lines_match_git_diff() {
    for (name, old, new) in LINE_CASES {
        let ours = match lines_between(&format!("oracle_{name}"), old, new) {
            LineChanges::Text(hunks) => hunks
                .into_iter()
                .map(|h| (h.before.start, h.before.end, h.after.start, h.after.end))
                .collect::<Vec<_>>(),
            other => panic!("{name} is text: {other:?}"),
        };
        let theirs = support::git_diff_hunks(old, new, &format!("oracle_git_{name}"));
        assert_eq!(ours, theirs, "{name}");
    }
}

/// `count` lines of one random letter each, out of two.
fn one_letter_lines(count: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(2 * count);
    for _ in 0..count {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend([b'A' + (state >> 32) as u8 % 2, b'\n']);
    }
    out
}

fn line_count(bytes: &[u8]) -> u32 {
    bytes.iter().filter(|b| **b == b'\n').count() as u32
}

/// Files under the size ceiling whose line diff would take seconds to a minute.
#[test]
fn changed_lines_of_hostile_files_are_the_whole_file() {
    const MAX: usize = 4 << 20;
    let empty_lines = |b: usize| {
        let mut old = b"b\n".repeat(b);
        old.push(b'\n');
        let mut new = vec![b'\n'; MAX - 2];
        new.extend(b"b\n");
        (old, new)
    };
    let cases = [
        // Refused before the search.
        (
            "random_letters",
            (one_letter_lines(MAX / 2, 11), one_letter_lines(MAX / 2, 77)),
        ),
        ("two_lines_against_empty_ones", empty_lines(1)),
        ("some_lines_against_empty_ones", empty_lines(4750)),
        // The search is short, but it finds a hunk at every other line.
        (
            "every_other_line",
            (b"a\nb\n".repeat(75_000), b"a\n".repeat(150_000)),
        ),
    ];
    for (name, (old, new)) in cases {
        assert!(old.len() <= MAX && new.len() <= MAX, "{name}");
        assert_eq!(
            lines_between(&format!("hostile_{name}"), &old, &new),
            LineChanges::WholeFile(hunk(0..line_count(&old), 0..line_count(&new))),
            "{name}"
        );
    }
}

#[test]
fn changed_lines_of_a_large_file_match_git_diff() {
    let line = |i: usize| format!("    int field{i:06} = calc({i:06}, \"x\");\n");
    let mut old = String::new();
    let mut new = String::new();
    for i in 0..100_000 {
        old.push_str(&line(i));
        match i % 500 {
            100 => new.push_str("    // rewritten\n"),
            200 => {}
            300 => new.push_str(&format!("{}    // added after {i}\n", line(i))),
            _ => new.push_str(&line(i)),
        }
    }
    assert!((4_000_000..4 << 20).contains(&old.len()), "{}", old.len());
    let LineChanges::Text(ours) = lines_between("large_file", old.as_bytes(), new.as_bytes())
    else {
        panic!("a large ordinary file has exact ranges");
    };
    let ours: Vec<_> = ours
        .into_iter()
        .map(|h| (h.before.start, h.before.end, h.after.start, h.after.end))
        .collect();
    assert_eq!(ours.len(), 600);
    assert_eq!(
        ours,
        support::git_diff_hunks(old.as_bytes(), new.as_bytes(), "large_file_git")
    );
}

/// One line replaced at regular places all through a long file: many hunks, and little to do for
/// each.
#[test]
fn changed_lines_of_scattered_edits_are_exact() {
    for (lines, every) in [(160_000, 10), (100_000, 3), (120_000, 4)] {
        let file = |edited: bool| -> String {
            (0..lines)
                .map(|i| {
                    let changed = edited && i % every == 0;
                    format!("  \"k{i}\": {},\n", if changed { i + 1 } else { i })
                })
                .collect()
        };
        let hunks = (0..lines)
            .step_by(every as usize)
            .map(|i| hunk(i..i + 1, i..i + 1))
            .collect();
        let name = format!("scattered_{lines}_{every}");
        assert_eq!(
            lines_between(&name, file(false).as_bytes(), file(true).as_bytes()),
            LineChanges::Text(hunks),
            "{name}"
        );
    }
}

#[test]
fn a_small_change_in_a_huge_file_is_exact() {
    const LINES: u32 = (4 << 20) / 2;
    let old = one_letter_lines(LINES as usize, 11);
    let mut new = old.clone();
    new[2_000_000] = b'z';
    assert_eq!(
        lines_between("huge_one_edit", &old, &new),
        LineChanges::Text(vec![hunk(1_000_000..1_000_001, 1_000_000..1_000_001)])
    );
    assert_eq!(
        lines_between("huge_added", b"", &old),
        LineChanges::Text(vec![hunk(0..0, 0..LINES)])
    );

    // The two edits are as far apart as they can be.
    let mut lines: Vec<String> = (0..120_000).map(|i| format!("line {i}\n")).collect();
    let old = lines.concat();
    lines[0] = "first\n".to_owned();
    lines[119_999] = "last\n".to_owned();
    assert_eq!(
        lines_between("huge_two_edits", old.as_bytes(), lines.concat().as_bytes()),
        LineChanges::Text(vec![
            hunk(0..1, 0..1),
            hunk(119_999..120_000, 119_999..120_000)
        ])
    );
}

// ---------------------------------------------------------------- hardening: links, races, odd shapes

#[cfg(unix)]
#[test]
fn worktree_read_detects_parent_symlink_swap() {
    let dir = init("worktree_parent_swap");
    write(&dir, "d/secret.txt", "same content\n");
    commit_all(&dir, "first");
    // Outside the working tree, a file with identical content.
    let outside = fresh("worktree_parent_swap_outside");
    write(&outside, "secret.txt", "same content\n");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&list.entries), ["d/secret.txt"]);

    std::fs::rename(dir.join("d"), dir.join("d-moved")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("d")).unwrap();

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
    let again = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert!(
        again.entries.iter().all(|e| !e.path().starts_with("d/")),
        "nothing is listed through the symlinked directory: {:?}",
        paths(&again.entries)
    );
}

#[cfg(unix)]
#[test]
fn worktree_read_does_not_block_on_a_fifo() {
    let dir = init("worktree_fifo");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    std::fs::remove_file(dir.join("a.txt")).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(dir.join("a.txt"))
        .status()
        .unwrap();
    assert!(status.success());

    // On a thread, so a read that blocks fails the test instead of hanging the run.
    let entry = list.entries[0].clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(handle.read(&entry)).unwrap());
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("reading a FIFO must not block");
    let err = result.unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
}

#[test]
fn worktree_elsewhere_via_core_worktree_is_refused() {
    let dir = init("core_worktree_repo");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let elsewhere = fresh("core_worktree_elsewhere");
    write(&elsewhere, "private.txt", "not part of the project\n");
    git(
        &dir,
        &["config", "core.worktree", elsewhere.to_str().unwrap()],
    );
    let handle = open(&dir);

    let err = handle
        .files(&Source::Worktree, &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::NoWorktree), "{err:?}");
    assert_eq!(
        handle
            .worktree_entry("private.txt")
            .unwrap_err()
            .to_string(),
        Error::NoWorktree.to_string()
    );
    let at_ref = handle
        .files(&reference("main"), &PathFilter::all())
        .unwrap();
    assert_eq!(paths(&at_ref.entries), ["a.txt"]);
}

#[test]
fn open_reports_not_a_repository_for_a_sha256_named_directory() {
    // `open_isolated` only: `discover` would walk up into the repository these tests live in.
    let dir = fresh("notes-sha256-objectformat-plain");
    let err = GitReader::open_isolated(&dir).unwrap_err();
    assert!(matches!(err, Error::NotARepository { .. }), "{err:?}");
}

#[test]
fn commit_ids_are_checked() {
    let dir = init("commit_ids_checked");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let blob = git(&dir, &["rev-parse", "HEAD:a.txt"]);
    let handle = open(&dir);

    let missing = commit("0123456789012345678901234567890123456789");
    let err = handle
        .files(&Source::Commit(missing), &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::RefNotFound { .. }), "{err:?}");
    let err = handle
        .merge_base(&Source::Commit(commit(&blob)), &reference("main"))
        .unwrap_err();
    assert!(matches!(err, Error::NotACommit { .. }), "{err:?}");
    for bad in ["abc", "zz23456789012345678901234567890123456789"] {
        let err = bad.parse::<CommitId>().unwrap_err();
        assert!(
            matches!(err, Error::InvalidId(ref t) if t == bad),
            "{err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn changed_files_count_non_utf8_paths() {
    use std::os::unix::ffi::OsStrExt;

    let dir = init("changed_non_utf8");
    write(&dir, "ok.txt", "ok\n");
    let base = commit_all(&dir, "base");
    let blob = git(&dir, &["hash-object", "-w", "ok.txt"]);
    let mut spec = format!("100644,{blob},").into_bytes();
    spec.extend_from_slice(b"bad-\xff.txt");
    let args: [&std::ffi::OsStr; 4] = [
        "update-index".as_ref(),
        "--add".as_ref(),
        "--cacheinfo".as_ref(),
        std::ffi::OsStr::from_bytes(&spec),
    ];
    git(&dir, &args);
    git(&dir, &["commit", "-q", "-m", "a bad name"]);
    let handle = open(&dir);

    let list = handle
        .changed_files(&reference(&base), &reference("HEAD"), &PathFilter::all())
        .unwrap();

    assert!(list.changes.is_empty(), "{:?}", list.changes);
    assert_eq!(list.skipped, 1);
    // With WORKTREE on one side the name cannot be compared either; it is counted, not lost.
    for (base, head) in [
        (reference("HEAD"), Source::Worktree),
        (Source::Worktree, reference("HEAD")),
    ] {
        let list = handle
            .changed_files(&base, &head, &PathFilter::all())
            .unwrap();
        assert!(list.changes.is_empty(), "{:?}", list.changes);
        assert_eq!(list.skipped, 1);
    }
}

#[cfg(unix)]
#[test]
fn worktree_entry_on_a_directory_reads_nothing_under_it() {
    use std::os::unix::fs::PermissionsExt;

    let dir = init("worktree_entry_directory");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    write(&dir, "d/locked.txt", "unreadable\n");
    let locked = dir.join("d/locked.txt");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let handle = open(&dir);

    let result = handle.worktree_entry("d");

    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(result.unwrap(), None);
}

#[cfg(unix)]
#[test]
fn worktree_read_detects_parent_replaced_by_a_file() {
    let dir = init("worktree_parent_file");
    write(&dir, "d/e/x.txt", "x\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    std::fs::remove_dir_all(dir.join("d/e")).unwrap();
    write(&dir, "d/e", "now a file\n");

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
}

#[cfg(unix)]
#[test]
fn symlinked_dot_git_still_has_a_worktree() {
    let dir = init("symlinked_dot_git");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let store = fresh("symlinked_dot_git_store").join("repo.git");
    std::fs::rename(dir.join(".git"), &store).unwrap();
    std::os::unix::fs::symlink(&store, dir.join(".git")).unwrap();

    let handle = GitReader::discover(&dir).unwrap().handle();

    let files = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&files.entries), ["a.txt"]);
}

#[test]
fn submodule_has_its_own_worktree() {
    let inner = init("submodule_inner");
    write(&inner, "inner.txt", "inner\n");
    commit_all(&inner, "inner");
    let outer = init("submodule_outer");
    write(&outer, "outer.txt", "outer\n");
    commit_all(&outer, "outer");
    git(
        &outer,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            inner.to_str().unwrap(),
            "sub",
        ],
    );
    commit_all(&outer, "add the submodule");
    assert!(std::fs::metadata(outer.join("sub/.git")).unwrap().is_file());

    let sub = GitReader::discover(outer.join("sub")).unwrap().handle();
    let files = sub.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&files.entries), ["inner.txt"]);
    let parent = open(&outer);
    let files = parent.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&files.entries), [".gitmodules", "outer.txt"]);
}

#[cfg(unix)]
#[test]
fn worktree_path_is_pinned_at_open() {
    let dir = init("pinned_worktree");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let links = fresh("pinned_worktree_links");
    let link = links.join("wt");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    git(&dir, &["config", "core.worktree", link.to_str().unwrap()]);
    let handle = open(&dir);
    assert_eq!(
        paths(
            &handle
                .files(&Source::Worktree, &PathFilter::all())
                .unwrap()
                .entries
        ),
        ["a.txt"]
    );

    // Point the link somewhere else after opening.
    let elsewhere = fresh("pinned_worktree_elsewhere");
    write(&elsewhere, "private.txt", "not part of the project\n");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();

    let files = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&files.entries), ["a.txt"]);
}

#[test]
fn worktree_read_detects_file_replaced_by_a_directory() {
    let dir = init("worktree_file_to_dir");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    std::fs::remove_file(dir.join("a.txt")).unwrap();
    std::fs::create_dir(dir.join("a.txt")).unwrap();

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
}

#[cfg(unix)]
#[test]
fn worktree_read_detects_file_replaced_by_a_socket() {
    // Socket paths are limited to about 100 bytes, so this repository lives in a short
    // temporary directory rather than under the fixture root.
    let dir = std::env::temp_dir().join(format!("al-sock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();

    std::fs::remove_file(dir.join("a.txt")).unwrap();
    let _listener = std::os::unix::net::UnixListener::bind(dir.join("a.txt")).unwrap();

    let result = handle.read(&list.entries[0]);
    drop(_listener);
    let _ = std::fs::remove_dir_all(&dir);
    let err = result.unwrap_err();
    assert!(matches!(err, Error::ChangedSinceListed { .. }), "{err:?}");
}

#[test]
fn worktree_filters_seen_in_common_info_attributes_from_a_linked_worktree() {
    let dir = init("filters_common_info");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    write(&dir, ".git/info/attributes", "* text eol=crlf\n");
    let linked = fresh("filters_common_info_linked");
    std::fs::remove_dir(&linked).unwrap();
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

    let handle = open(&linked);

    assert!(handle.worktree_filters_active().unwrap());
}

#[cfg(unix)]
#[test]
fn worktree_filters_follow_a_symlinked_info_attributes() {
    let dir = init("filters_symlinked_info");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let elsewhere = fresh("filters_symlinked_info_target");
    write(&elsewhere, "attributes", "* text eol=crlf\n");
    std::fs::create_dir_all(dir.join(".git/info")).unwrap();
    let _ = std::fs::remove_file(dir.join(".git/info/attributes"));
    std::os::unix::fs::symlink(
        elsewhere.join("attributes"),
        dir.join(".git/info/attributes"),
    )
    .unwrap();

    assert!(open(&dir).worktree_filters_active().unwrap());
}

/// A path of 4,096 bytes is listed. A longer one is left out of every listing and diff, and counted,
/// but still counts towards the ceiling of the listing.
#[test]
fn a_long_path_is_left_out_and_counted() {
    let dir = init("long_path");
    write(&dir, "a.txt", "a\n");
    let before = commit_all(&dir, "first");
    let folder = "d".repeat(4090);
    let kept = format!("{folder}/a.txt");
    let long = format!("{folder}/ab.txt");
    assert_eq!((kept.len(), long.len()), (4096, 4097));
    let after = support::commit_beside(&dir, &[(&kept, "k\n"), (&long, "l\n")]);
    let changed = support::commit_beside(&dir, &[(&long, "new\n")]);
    let [before, after, changed] = [before, after, changed].map(|c| Source::Commit(commit(&c)));
    let handle = open(&dir);

    let list = handle.files(&after, &PathFilter::all()).unwrap();
    assert_eq!(paths(&list.entries), ["a.txt", &kept]);
    assert_eq!(list.skipped, 1);
    // Counted whatever is asked for, since it could be anything.
    let none = PathFilter::new(&["*.md"], &[]).unwrap();
    let list = handle.files(&after, &none).unwrap();
    assert_eq!((list.entries.len(), list.skipped), (0, 1));

    let diff = |a: &Source, b: &Source| {
        let list = handle.changed_files(a, b, &PathFilter::all()).unwrap();
        let paths: Vec<String> = list.changes.iter().map(|c| c.path().to_owned()).collect();
        (paths, list.skipped)
    };
    let one = || vec![kept.clone()];
    assert_eq!(diff(&before, &after), (one(), 1));
    assert_eq!(diff(&after, &before), (one(), 1));
    assert_eq!(diff(&after, &changed), (vec![], 1));
    assert_eq!(diff(&after, &Source::Worktree), (one(), 1));
    assert_eq!(diff(&Source::Worktree, &after), (one(), 1));

    // `a.txt`, the folder and its two files, each with 28 bytes beside its path.
    let all = (5 + 4090 + 4096 + 4097 + 4 * 28) as u64;
    let listed = |bytes| {
        let limits = ReadLimits::default().with_listing_bytes(bytes);
        let reader = GitReader::open_isolated_with(&dir, limits).unwrap();
        reader.handle().files(&after, &PathFilter::all())
    };
    assert_eq!(listed(all).unwrap().skipped, 1);
    let refused = listed(all - 1);
    assert!(
        matches!(refused, Err(Error::TooLarge { size, .. }) if size == all),
        "{refused:?}"
    );
}

/// Linux only: macOS file systems refuse file names that are not valid UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn worktree_listing_counts_non_utf8_names_on_disk() {
    use std::os::unix::ffi::OsStrExt;

    let dir = init("worktree_non_utf8_disk");
    write(&dir, "ok.txt", "ok\n");
    commit_all(&dir, "base");
    std::fs::write(
        dir.join(std::ffi::OsStr::from_bytes(b"bad-\xff.txt")),
        "x\n",
    )
    .unwrap();
    let handle = open(&dir);

    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&list.entries), ["ok.txt"]);
    assert_eq!(list.skipped, 1);
    let changes = handle
        .changed_files(&reference("HEAD"), &Source::Worktree, &PathFilter::all())
        .unwrap();
    assert!(changes.changes.is_empty(), "{:?}", changes.changes);
    assert_eq!(changes.skipped, 1);
}

#[test]
fn worktree_of_another_repository_via_core_worktree_is_refused() {
    let dir = init("core_worktree_other_repo");
    write(&dir, "a.txt", "a\n");
    commit_all(&dir, "first");
    let other = init("core_worktree_other_repo_target");
    write(&other, "private.txt", "another project\n");
    commit_all(&other, "first");
    git(&dir, &["config", "core.worktree", other.to_str().unwrap()]);
    let handle = open(&dir);

    let err = handle
        .files(&Source::Worktree, &PathFilter::all())
        .unwrap_err();
    assert!(matches!(err, Error::NoWorktree), "{err:?}");
    let err = handle.worktree_entry("private.txt").unwrap_err();
    assert!(matches!(err, Error::NoWorktree), "{err:?}");
}

#[test]
fn worktree_read_detects_file_deleted_after_listing() {
    let dir = init("worktree_deleted_after_listing");
    write(&dir, "a.txt", "a\n");
    write(&dir, "b.txt", "b\n");
    commit_all(&dir, "first");
    let handle = open(&dir);
    let list = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&list.entries), ["a.txt", "b.txt"]);

    std::fs::remove_file(dir.join("a.txt")).unwrap();

    let err = handle.read(&list.entries[0]).unwrap_err();
    assert!(
        matches!(err, Error::ChangedSinceListed { ref path } if path == "a.txt"),
        "{err:?}"
    );
    let again = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(paths(&again.entries), ["b.txt"]);
}
