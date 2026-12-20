//! The scope used the way an MCP tool or a web route uses it: through the public API only.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the scope under test is not"
)]

mod support;

use arch_core::git_reader::{Error as ReaderError, PathFilter, Source};
use arch_core::scope::{Error, LocalOrigin, RepoScope, RequestHeaders};
use support::{commit_all, git, init, write};

#[test]
fn a_tool_reads_through_the_scope() {
    let dir = init("scope_tool");
    write(&dir, "src/A.java", "class A {}\n");
    let first = commit_all(&dir, "first");
    git(&dir, &["update-ref", "refs/stash", &first]);
    git(&dir, &["symbolic-ref", "refs/heads/sneaky", "refs/stash"]);

    let scope = RepoScope::open(&dir).expect("open the repository");
    assert_eq!(scope.worktree().unwrap(), dir.canonicalize().unwrap());

    // A caller's path, checked, then joined onto the working tree.
    let path = scope.path("src/A.java").unwrap();
    let on_disk = path
        .parts()
        .fold(scope.worktree().unwrap().to_path_buf(), |p, part| {
            p.join(part)
        });
    assert!(on_disk.is_file());
    assert!(matches!(
        scope.path("../outside"),
        Err(Error::InvalidPath { .. })
    ));

    // A caller's revision, checked, then read through a handle.
    let handle = scope.reader().handle();
    let source = scope.revision("main").unwrap();
    let files = handle.files(&source, &PathFilter::all()).unwrap();
    assert_eq!(files.entries.len(), 1);
    assert_eq!(files.entries[0].path(), path.as_str());
    assert!(handle.files(&Source::Worktree, &PathFilter::all()).is_ok());

    // A branch name passes the text check; that it leads to the stash is found on read.
    let stash = scope.revision("sneaky").unwrap();
    let err = handle.files(&stash, &PathFilter::all()).unwrap_err();
    assert!(
        matches!(err, ReaderError::RevisionNotAllowed { .. }),
        "{err:?}"
    );
    let err = scope.revision(":/first").unwrap_err();
    assert!(
        matches!(err, Error::Reader(ReaderError::RevisionNotAllowed { .. })),
        "{err:?}"
    );
}

#[test]
fn a_route_checks_its_request_headers() {
    let check = LocalOrigin::new(8123);
    let ok = RequestHeaders::new(b"POST")
        .with_host(Some(b"127.0.0.1:8123"))
        .with_origin(Some(b"http://127.0.0.1:8123"))
        .with_sec_fetch_site(Some(b"same-origin"));
    assert!(check.check(&ok).is_ok());
    let rebound = ok.with_host(Some(b"attacker.example:8123"));
    assert!(matches!(check.check(&rebound), Err(Error::BadHost)));
}
