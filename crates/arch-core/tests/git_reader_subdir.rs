//! `worktree_entry` when the process runs from a subdirectory of the working tree.
//!
//! The process's current directory is global, so this lives in its own test binary with a
//! single test.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the reader under test is not"
)]

mod support;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use support::{commit_all, init, write};

#[test]
fn worktree_entry_from_a_subdirectory() {
    let dir = init("worktree_entry_subdir");
    write(&dir, "a.txt", "root\n");
    write(&dir, "src/a.txt", "nested\n");
    write(&dir, "src/b.txt", "nested b\n");
    commit_all(&dir, "first");
    std::env::set_current_dir(dir.join("src")).unwrap();
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let listing = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    assert_eq!(listing.entries.len(), 3);

    for path in ["a.txt", "src/a.txt", "src/b.txt"] {
        let expected = listing.entries.iter().find(|e| e.path() == path);
        assert!(expected.is_some(), "{path} is listed");
        assert_eq!(
            handle.worktree_entry(path).unwrap().as_ref(),
            expected,
            "{path}"
        );
    }
}
