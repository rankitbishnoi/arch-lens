//! What the watcher does when Linux lets it watch too few folders. The limit is for the whole machine, so
//! this test runs by itself, after someone has lowered it: `make test-watch-limit`.

mod support;

use arch_cli::watcher::Event;
use support::{Watched, git, repository, write};

const FOLDERS: usize = 400;

/// How many folders this user may watch; `None` where there is no such limit.
fn limit() -> Option<usize> {
    // The same number as `fs.inotify.max_user_watches`, or the lower one of a user namespace.
    let limit = std::fs::read_to_string("/proc/sys/user/max_inotify_watches").ok()?;
    limit.trim().parse().ok()
}

#[test]
#[ignore = "needs a low fs.inotify.max_user_watches: make test-watch-limit"]
fn falls_back_at_a_low_limit() {
    let Some(limit) = limit() else {
        eprintln!("skipped: only Linux limits how many folders are watched");
        return;
    };
    assert!(
        limit < FOLDERS,
        "the limit is {limit}: lower it with sudo sysctl -w fs.inotify.max_user_watches=128"
    );
    let files: Vec<_> = (0..FOLDERS).map(|n| format!("d{n}/A.java")).collect();
    let files: Vec<_> = files.iter().map(String::as_str).collect();
    let dir = repository("limit", &files);
    write(&dir, ".arch/config.json", "{}");
    let mut watched = Watched::begin(&dir);
    let reason = loop {
        match watched.next() {
            Event::Limited { reason } => break reason,
            Event::RefsChanged(_) => {}
            other => panic!("unexpected: {other:?}"),
        }
    };
    println!("{reason}");
    assert!(reason.contains("fs.inotify.max_user_watches"), "{reason}");
    // From here on, the support fails on a second `Limited`.
    assert_eq!(watched.next_refresh(), ["*"]);
    assert_eq!(watched.class("d399/A.java").unwrap(), "First");

    // An edit is noticed when it is staged, and `.arch` at once.
    write(&dir, "d399/A.java", "class Edited {}");
    git(&dir, &["add", "-A"]);
    watched.until("d399/A.java", Some("Edited"));
    write(&dir, ".arch/config.json", "{ }");
    while watched.next_refresh() != [".arch/config.json"] {}
    write(&dir, ".arch/flows/f.json", "{}");
    while !watched.next_refresh().concat().contains(".arch/flows") {}
    git(&dir, &["commit", "-q", "-m", "two"]);
    let head = watched.next_refs().head;
    assert!(format!("{head:?}").contains("refs/heads/main"), "{head:?}");
}
