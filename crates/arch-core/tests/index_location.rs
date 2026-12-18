//! Where an index lives: one folder per repository under the cache root, created private, with
//! the schema version in every file name.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::index::{Index, repo_folder};
use support::index::{folder, open};
use support::{commit_all, git, init, write};

#[test]
fn linked_worktrees_share_one_folder() {
    let dir = init("index-location-linked");
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let linked = support::root().join("index-location-linked-wt");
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
    let other = init("index-location-other");
    write(&other, "a.toy", "type t:A A pub 1\n");
    commit_all(&other, "base");

    let root = folder("location-root");
    let main = repo_folder(&root, &open(&dir)).unwrap();
    assert_eq!(main, repo_folder(&root, &open(&linked)).unwrap());
    assert_eq!(main, repo_folder(&root, &open(&dir.join(".git"))).unwrap());
    assert_ne!(main, repo_folder(&root, &open(&other)).unwrap());
    assert_eq!(main.parent(), Some(root.as_path()));
    let name = main.file_name().unwrap().to_str().unwrap();
    assert!(
        name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name}"
    );
}

#[cfg(unix)]
#[test]
fn folders_are_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = folder("location-private");
    let repo = root.join("arch-lens").join("0123456789abcdef");
    drop(Index::open(&repo).unwrap());
    for dir in [root.join("arch-lens"), repo.clone()] {
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", dir.display());
    }
}

#[cfg(unix)]
#[test]
fn a_linked_folder_is_refused() {
    let target = folder("location-link-target");
    std::fs::create_dir_all(&target).unwrap();
    let link = folder("location-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(Index::open(&link).is_err());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

#[test]
fn schema_version_in_file_names() {
    let at = folder("location-names");
    let index = Index::open(&at).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(&at)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "index-v1-g1.lock",
            "index-v1-g1.sqlite",
            "index-v1.current",
            "index-v1.indexing.lock"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(at.join("index-v1.current")).unwrap(),
        "1\n"
    );
    drop(index);
}

#[cfg(unix)]
#[test]
fn a_folder_others_can_use_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;

    let at = folder("location-shared");
    std::fs::create_dir_all(&at).unwrap();
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = Index::open(&at).unwrap_err();
    assert!(error.to_string().contains("others may use it"), "{error}");
    assert_eq!(std::fs::read_dir(&at).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn links_at_lock_and_database_names_are_refused() {
    for name in [
        "index-v1.indexing.lock",
        "index-v1-g1.lock",
        "index-v1-g1.sqlite",
    ] {
        let target = folder(&format!("location-planted-target-{name}"));
        std::fs::create_dir_all(&target).unwrap();
        let at = folder(&format!("location-planted-{name}"));
        support::index::make_private(&at);
        std::os::unix::fs::symlink(target.join("x"), at.join(name)).unwrap();
        assert!(Index::open(&at).is_err(), "{name} was followed");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0, "{name}");
    }
}
