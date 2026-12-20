//! Which revisions the reader accepts: `HEAD`, branch, tag and remote-branch names, and commit
//! ids. The fixture holds what most refused forms would lead to (a reflog, a staged file, a
//! stash ref, a commit message to search), and the first test checks with git that the main ones
//! resolve there, so a refusal is the reader's and not a missing object.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the reader under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::git_reader::{Error, GitReader, PathFilter, ReaderHandle, Source};
use arch_core::index::{IndexError, list_name};
use support::{commit_all, git, init, write};

fn open(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the fixture")
        .handle()
}

/// A repository holding what the refused forms below would lead to in git:
///
/// - `main` has two commits (so `main~1`, `main^` and the reflog `@{1}` exist), the first
///   with the message `x marks the spot` (for `:/x` and `main^{/x}`);
/// - `path` is committed and staged (for `main:path` and `:path`);
/// - `feat` is a second branch (for `main..feat` and `@{-1}`);
/// - `refs/stash`, `refs/notes/commits`, `FETCH_HEAD` and `ORIG_HEAD` lead to commits;
/// - tag `v1` and remote branch `origin/main` are the allowed non-branch names.
struct Fixture {
    dir: PathBuf,
    first: String,
    second: String,
}

fn fixture(name: &str) -> Fixture {
    let dir = init(name);
    write(&dir, "path", "one\n");
    let first = commit_all(&dir, "x marks the spot");
    write(&dir, "path", "two\n");
    let second = commit_all(&dir, "second");
    git(&dir, &["branch", "feat", &first]);
    git(&dir, &["checkout", "-q", "feat"]);
    git(&dir, &["checkout", "-q", "main"]);
    git(&dir, &["tag", "v1", &first]);
    git(&dir, &["update-ref", "refs/remotes/origin/main", &first]);
    git(&dir, &["update-ref", "refs/stash", &first]);
    git(&dir, &["update-ref", "refs/notes/commits", &first]);
    git(&dir, &["update-ref", "ORIG_HEAD", &first]);
    std::fs::write(
        dir.join(".git/FETCH_HEAD"),
        format!("{first}\t\tbranch 'main' of example\n"),
    )
    .expect("write FETCH_HEAD");
    Fixture { dir, first, second }
}

/// Forms the reader must refuse; git resolves most of them in the fixture.
const EXPRESSIONS: &[&str] = &[
    ":/x",
    "main^{/x}",
    "@{1}",
    "main@{1}",
    "main@{0}",
    "@{-1}",
    "@{upstream}",
    ":path",
    "main:path",
    "main..feat",
    "main...feat",
    "main~1",
    "HEAD~1",
    "main^",
    "main^{commit}",
    "@",
];

/// Full names outside branches, tags and remote branches: refused from their text.
const OUTSIDE: &[&str] = &["refs/stash", "refs/notes/commits"];

/// Short names that git would find outside those namespaces, or as a file in `.git`: the reader
/// never looks there, so they name nothing.
const NOT_LOOKED_UP: &[&str] = &[
    "stash",
    "notes/commits",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "COMMIT_EDITMSG",
    "CONFIG",
    "INDEX",
    "DESCRIPTION",
];

fn assert_refused(result: Result<impl std::fmt::Debug, Error>, spec: &str) {
    match result {
        Err(Error::RevisionNotAllowed { revision }) => assert_eq!(revision, spec),
        other => panic!("{spec:?}: expected RevisionNotAllowed, got {other:?}"),
    }
}

#[test]
fn revision_expressions_are_refused() {
    let f = fixture("rev_expressions");
    // Git resolves each of these here, so the fixture is not what refuses them.
    for spec in ["HEAD~1", "main^", ":/x", "main:path", ":path", "@{1}"] {
        git(&f.dir, &["rev-parse", "--verify", "-q", spec]);
    }
    let handle = open(&f.dir);
    for spec in EXPRESSIONS {
        assert_refused(handle.resolve(spec), spec);
        assert_refused(
            handle.files(&Source::Ref((*spec).to_owned()), &PathFilter::all()),
            spec,
        );
    }
}

#[test]
fn refs_outside_branches_tags_and_remotes_are_refused() {
    let f = fixture("rev_outside");
    let handle = open(&f.dir);
    for spec in OUTSIDE {
        assert_refused(handle.resolve(spec), spec);
        assert_refused(
            handle.files(&Source::Ref((*spec).to_owned()), &PathFilter::all()),
            spec,
        );
    }
}

/// Nothing outside the allowed namespaces is used, so no error can carry a `.git` file's
/// content, and the answer does not tell whether such a ref exists.
#[test]
fn names_outside_the_namespaces_are_not_looked_up() {
    let f = fixture("rev_not_looked_up");
    git(
        &f.dir,
        &[
            "config",
            "remote.origin.url",
            "https://secret@example.com/r",
        ],
    );
    let handle = open(&f.dir);
    for spec in NOT_LOOKED_UP {
        let err = handle.resolve(spec).unwrap_err();
        assert!(
            matches!(err, Error::RefNotFound { ref name, .. } if name == spec),
            "{spec}: {err:?}"
        );
    }
    // An empty FETCH_HEAD, which gix cannot parse, is not read either.
    std::fs::write(f.dir.join(".git/FETCH_HEAD"), "").unwrap();
    let err = open(&f.dir).resolve("FETCH_HEAD").unwrap_err();
    assert!(matches!(err, Error::RefNotFound { .. }), "{err:?}");
}

#[test]
fn symbolic_refs_may_only_lead_into_the_namespaces() {
    let f = fixture("rev_symbolic");
    git(&f.dir, &["symbolic-ref", "refs/heads/sneaky", "refs/stash"]);
    git(
        &f.dir,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/feat"],
    );
    git(
        &f.dir,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let handle = open(&f.dir);
    assert_refused(handle.resolve("sneaky"), "sneaky");
    assert_refused(handle.resolve("refs/heads/sneaky"), "refs/heads/sneaky");
    assert_eq!(handle.resolve("alias").unwrap().to_string(), f.first);
    assert_eq!(handle.resolve("origin").unwrap().to_string(), f.first);

    // HEAD on a ref outside them.
    git(&f.dir, &["update-ref", "refs/custom/x", &f.second]);
    git(&f.dir, &["symbolic-ref", "HEAD", "refs/custom/x"]);
    let handle = open(&f.dir);
    assert_refused(handle.resolve("HEAD"), "HEAD");
    assert!(matches!(
        list_name(&handle, &Source::Ref("HEAD".to_owned())),
        Err(IndexError::Reader(Error::RevisionNotAllowed { .. }))
    ));
}

#[test]
fn a_detached_head_on_a_tree_is_not_a_commit() {
    let f = fixture("rev_head_tree");
    let tree = git(&f.dir, &["rev-parse", "main^{tree}"]);
    std::fs::write(f.dir.join(".git/HEAD"), format!("{tree}\n")).unwrap();
    let err = open(&f.dir).resolve("HEAD").unwrap_err();
    assert!(
        matches!(err, Error::NotACommit { ref name } if name == "HEAD"),
        "{err:?}"
    );
}

#[test]
fn branch_tag_remote_head_and_ids_resolve() {
    let f = fixture("rev_allowed");
    let handle = open(&f.dir);
    for (spec, expected) in [
        ("main", &f.second),
        ("refs/heads/main", &f.second),
        ("heads/main", &f.second),
        ("feat", &f.first),
        ("v1", &f.first),
        ("refs/tags/v1", &f.first),
        ("origin/main", &f.first),
        ("refs/remotes/origin/main", &f.first),
        ("HEAD", &f.second),
        (f.first.as_str(), &f.first),
        (&f.first[..7], &f.first),
        (&f.first[..4], &f.first),
    ] {
        let got = handle
            .resolve(spec)
            .unwrap_or_else(|e| panic!("{spec}: {e}"));
        assert_eq!(&got.to_string(), expected, "{spec}");
    }
}

#[test]
fn missing_names_keep_their_errors() {
    let f = fixture("rev_missing");
    let handle = open(&f.dir);
    for spec in ["nope", "refs/heads/nope", "0000000"] {
        let err = handle.resolve(spec).unwrap_err();
        assert!(
            matches!(err, Error::RefNotFound { ref name, .. } if name == spec),
            "{spec}: {err:?}"
        );
    }
}

#[test]
fn a_ref_named_like_a_commit_id_does_not_shadow_it() {
    let f = fixture("rev_hex_ref");
    // A branch whose name is the full id of the first commit, pointing at the second.
    git(&f.dir, &["branch", &f.first, &f.second]);
    let handle = open(&f.dir);
    assert_eq!(handle.resolve(&f.first).unwrap().to_string(), f.first);
    assert_eq!(
        list_name(&handle, &Source::Ref(f.first.clone())).unwrap(),
        format!("commit:{}", f.first)
    );
}

#[test]
fn an_id_is_never_looked_up_as_a_ref_name() {
    let f = fixture("rev_hex_only_ref");
    // A ref directly under refs/ named like an id no object has.
    let unknown = "0123456789abcdef0123456789abcdef01234567";
    git(
        &f.dir,
        &["update-ref", &format!("refs/{unknown}"), &f.first],
    );
    let handle = open(&f.dir);
    let err = handle.resolve(unknown).unwrap_err();
    assert!(matches!(err, Error::RefNotFound { .. }), "{err:?}");
}

#[test]
fn a_full_name_is_looked_up_exactly() {
    let f = fixture("rev_exact");
    // After a miss on refs/heads/ghost, gix also reads .git/heads/refs/heads/ghost.
    let stray = f.dir.join(".git/heads/refs/heads");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join("ghost"), format!("{}\n", f.first)).unwrap();
    let handle = open(&f.dir);
    for spec in ["ghost", "refs/heads/ghost"] {
        let err = handle.resolve(spec).unwrap_err();
        assert!(matches!(err, Error::RefNotFound { .. }), "{spec}: {err:?}");
        assert!(list_name(&handle, &Source::Ref(spec.to_owned())).is_err());
    }
}

/// Writes `content` as the loose ref `name` under `.git`.
fn loose_ref(dir: &Path, name: &str, content: &str) {
    let path = dir.join(".git").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn symbolic_ref_chains_are_bounded() {
    let f = fixture("rev_chains");
    // Five symbolic hops to main resolve; six are refused.
    for i in 0..6 {
        loose_ref(
            &f.dir,
            &format!("refs/heads/c{i}"),
            &format!("ref: refs/heads/c{}\n", i + 1),
        );
    }
    loose_ref(&f.dir, "refs/heads/c6", "ref: refs/heads/main\n");
    loose_ref(&f.dir, "refs/heads/self", "ref: refs/heads/self\n");
    loose_ref(&f.dir, "refs/heads/ping", "ref: refs/heads/pong\n");
    loose_ref(&f.dir, "refs/heads/pong", "ref: refs/heads/ping\n");
    let handle = open(&f.dir);
    assert_eq!(handle.resolve("c2").unwrap().to_string(), f.second);
    assert_eq!(
        list_name(&handle, &Source::Ref("c2".to_owned())).unwrap(),
        "refs/heads/c2"
    );
    for spec in ["c1", "self", "ping"] {
        assert_refused(handle.resolve(spec), spec);
    }
}

#[test]
fn an_unreadable_ref_names_nothing_and_quotes_nothing() {
    let f = fixture("rev_garbage");
    loose_ref(&f.dir, "refs/heads/bad", "SECRET-CONTENT is not a ref\n");
    let handle = open(&f.dir);
    let err = handle.resolve("bad").unwrap_err();
    assert!(matches!(err, Error::RefNotFound { .. }), "{err:?}");
    assert!(!format!("{err:?}").contains("SECRET"), "{err:?}");
}

#[test]
fn a_branch_on_a_tree_keeps_its_list_name() {
    let f = fixture("rev_branch_tree");
    let tree = git(&f.dir, &["rev-parse", "main^{tree}"]);
    // git refuses to point a branch at a tree, so the ref file is written directly.
    loose_ref(&f.dir, "refs/heads/treeish", &format!("{tree}\n"));
    let handle = open(&f.dir);
    let err = handle.resolve("treeish").unwrap_err();
    assert!(matches!(err, Error::NotACommit { .. }), "{err:?}");
    // The ref exists, so the index must not take its list for gone.
    assert_eq!(
        list_name(&handle, &Source::Ref("treeish".to_owned())).unwrap(),
        "refs/heads/treeish"
    );
}

#[test]
fn a_stash_branch_is_found_beside_the_stash() {
    let f = fixture("rev_stash_branch");
    git(&f.dir, &["branch", "stash", &f.second]);
    let handle = open(&f.dir);
    assert_eq!(handle.resolve("stash").unwrap().to_string(), f.second);
}

#[test]
fn a_short_hex_branch_name_is_found_before_an_id() {
    let f = fixture("rev_short_hex_branch");
    // A branch named like a prefix of the second commit's id, pointing at the first.
    let prefix = &f.second[..7];
    git(&f.dir, &["branch", prefix, &f.first]);
    let handle = open(&f.dir);
    assert_eq!(handle.resolve(prefix).unwrap().to_string(), f.first);
    assert_eq!(
        list_name(&handle, &Source::Ref(prefix.to_owned())).unwrap(),
        format!("refs/heads/{prefix}")
    );
}

#[test]
fn list_names_follow_the_allowlist() {
    let f = fixture("rev_list_names");
    let handle = open(&f.dir);
    assert_eq!(
        list_name(&handle, &Source::Ref("stash".to_owned()))
            .unwrap_err()
            .to_string(),
        IndexError::Reader(Error::RefNotFound {
            name: "stash".to_owned(),
            shallow: false
        })
        .to_string()
    );
    assert_eq!(
        list_name(&handle, &Source::Ref("origin/main".to_owned())).unwrap(),
        "refs/remotes/origin/main"
    );
}

#[test]
fn an_overlong_revision_is_refused() {
    let f = fixture("rev_long");
    let handle = open(&f.dir);
    let long = "a/".repeat(600) + "b";
    let result = handle.resolve(&long);
    // The message quotes only the start of it.
    let message = result.as_ref().unwrap_err().to_string();
    assert!(message.len() < 300, "{} bytes", message.len());
    assert_refused(result, &long);
}

#[test]
fn a_dangling_symbolic_ref_is_skipped() {
    let f = fixture("rev_dangling");
    // git ignores the dangling symbolic tag and resolves the branch of the same name.
    git(&f.dir, &["branch", "x", &f.second]);
    loose_ref(&f.dir, "refs/tags/x", "ref: refs/heads/missing\n");
    let handle = open(&f.dir);
    assert_eq!(handle.resolve("x").unwrap().to_string(), f.second);
}

#[test]
fn an_unreadable_packed_ref_keeps_its_list_name() {
    let f = fixture("rev_packed_damaged");
    git(&f.dir, &["pack-refs", "--all"]);
    std::fs::write(
        f.dir.join(".git/packed-refs"),
        "SECRET-CONTENT not packed refs\n",
    )
    .unwrap();
    let handle = open(&f.dir);
    let err = handle.resolve("refs/heads/main").unwrap_err();
    assert!(matches!(err, Error::RefNotFound { .. }), "{err:?}");
    assert!(!format!("{err:?}").contains("SECRET"), "{err:?}");
    // The ref may still exist, so the index must not take its list for gone.
    assert_eq!(
        list_name(&handle, &Source::Ref("refs/heads/main".to_owned())).unwrap(),
        "refs/heads/main"
    );
}

#[test]
fn a_branch_name_over_the_limit_is_not_a_list_name() {
    let f = fixture("rev_long_branch");
    // A full name over 1,024 bytes in components under 255, held in packed-refs.
    let long = format!("refs/heads/{}", vec!["b".repeat(200); 6].join("/"));
    assert!(long.len() > 1024);
    std::fs::write(
        f.dir.join(".git/packed-refs"),
        format!(
            "# pack-refs with: peeled fully-peeled sorted\n{} {long}\n",
            f.first
        ),
    )
    .unwrap();
    loose_ref(&f.dir, "HEAD", &format!("ref: {long}\n"));
    let handle = open(&f.dir);
    let name = list_name(&handle, &Source::Ref("HEAD".to_owned()));
    if cfg!(target_os = "linux") {
        // The list is named by the commit, so a later run can look it up again.
        assert_eq!(name.unwrap(), format!("commit:{}", f.first));
    } else {
        // macOS cannot even open a path that long, so HEAD does not resolve.
        assert!(name.is_err(), "{name:?}");
    }
}

#[test]
fn a_long_path_is_quoted_short() {
    let long = "a\\".repeat(1000);
    let message = arch_core::scope::Error::InvalidPath { path: long }.to_string();
    assert!(message.len() < 300, "{} bytes", message.len());
}
