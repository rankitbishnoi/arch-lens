//! The snapshot guard and the cache, which only the query layer's own types can reach.

#![allow(
    clippy::disallowed_methods,
    reason = "the fixture is built with the git command line; the queries under test are not"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use super::*;
use crate::extract::PackRegistry;
use crate::git_reader::{GitReader, PathFilter};

fn assert_send<T: Send>() {}

#[test]
fn the_cache_can_move_between_threads() {
    assert_send::<QueryCache>();
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

const FLOW: &str =
    r#"{ "flows": [{ "id": "f", "type": "api", "steps": [{ "from": "a", "to": "b" }] }] }"#;
const TICKET: &str = r#"{ "id": "T-1", "kind": "ticket", "title": "t", "plan": { "nodes": { "add": ["a"] } }, "result": null }"#;

/// A repository with a flow and a ticket record, committed on `main`, and an index folder.
fn fixture(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir()
        .join(format!("arch-core-query-{}", std::process::id()))
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("repo");
    std::fs::create_dir_all(dir.join(".arch/flows")).unwrap();
    std::fs::create_dir_all(dir.join(".arch/tickets")).unwrap();
    std::fs::write(dir.join(".arch/flows/f.arch.json"), FLOW).unwrap();
    std::fs::write(dir.join(".arch/tickets/T-1.json"), TICKET).unwrap();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    (dir, root.join("index"))
}

/// Commits one more file, so `main`'s list changes when indexed again.
fn change(dir: &Path, n: usize) {
    std::fs::write(dir.join(format!("n{n}.txt")), "n\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "more"]);
}

fn main_branch() -> Source {
    Source::Ref("main".to_owned())
}

fn reindex(q: &mut Query<'_>, source: &Source) {
    q.index
        .index_source(q.handle, source, &PathFilter::all(), &PackRegistry::new())
        .unwrap();
}

/// Each view, given a call prepared before its list was replaced, asks to start again.
#[test]
fn a_view_over_a_replaced_list_starts_again() {
    let (dir, at) = fixture("replaced");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let source = main_branch();
    reindex(&mut q, &source);
    let list = list_name(q.handle, &source).unwrap();

    let p = q.prepare(&list).unwrap();
    // Unchanged, every view answers.
    assert!(views::level1(&mut q, &p).unwrap().is_some());
    assert!(views::flow(&mut q, &p, "f").unwrap().is_some());
    assert!(views::ticket(&mut q, &p, "T-1").unwrap().is_some());
    assert!(views::search(&mut q, &p, "x").unwrap().is_some());

    change(&dir, 1);
    reindex(&mut q, &source);
    assert!(views::level1(&mut q, &p).unwrap().is_none());
    assert!(views::flow(&mut q, &p, "f").unwrap().is_none());
    assert!(views::ticket(&mut q, &p, "T-1").unwrap().is_none());
    assert!(views::search(&mut q, &p, "x").unwrap().is_none());

    // Prepared again, the call answers from the new list.
    let again = q.level1(&source).unwrap();
    assert!(again.snapshot.version > p.state.version);
}

/// A list replaced during every attempt gives `Changing`; one replaced once is answered.
#[test]
fn a_list_replaced_every_time_is_changing() {
    let (dir, at) = fixture("changing");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let source = Source::Worktree;
    reindex(&mut q, &source);

    let runs = std::cell::Cell::new(0);
    let got = q.answer(&source, |q, p| {
        runs.set(runs.get() + 1);
        // A working-tree list gets a new version on every run.
        reindex(q, &Source::Worktree);
        views::level1(q, p)
    });
    assert!(
        matches!(&got, Err(QueryError::Changing { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
    assert_eq!(runs.get(), ATTEMPTS);

    let runs = std::cell::Cell::new(0);
    let got = q.answer(&source, |q, p| {
        runs.set(runs.get() + 1);
        if runs.get() == 1 {
            reindex(q, &Source::Worktree);
        }
        views::level1(q, p)
    });
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(runs.get(), 2);
}

fn meaning(bytes: usize) -> Arc<Meaning> {
    Arc::new(Meaning {
        bytes,
        ..Meaning::default()
    })
}

fn commit(n: usize) -> MeaningKey {
    MeaningKey::Commit(format!("{n:040x}"))
}

fn cached(cache: &QueryCache) -> Vec<MeaningKey> {
    cache.meaning.iter().map(|(k, _)| k.clone()).collect()
}

#[test]
fn the_cache_keeps_the_four_most_recently_used() {
    let mut cache = QueryCache::new();
    for n in 0..4 {
        cache.keep_meaning(commit(n), meaning(1));
    }
    // Using the oldest makes it the newest, so the next one in line goes instead.
    assert!(cache.meaning(&commit(0)).is_some());
    cache.keep_meaning(commit(4), meaning(1));
    assert_eq!(cached(&cache), [commit(2), commit(3), commit(0), commit(4)]);
    assert!(cache.meaning(&commit(1)).is_none());
}

#[test]
fn the_cache_drops_the_oldest_past_its_byte_limit_but_keeps_the_newest() {
    let mut cache = QueryCache::new();
    cache.keep_meaning(commit(0), meaning(CACHED_MEANING_BYTES / 2));
    cache.keep_meaning(commit(1), meaning(CACHED_MEANING_BYTES / 2));
    assert_eq!(cached(&cache), [commit(0), commit(1)]);
    cache.keep_meaning(commit(2), meaning(1));
    assert_eq!(cached(&cache), [commit(1), commit(2)]);
    cache.keep_meaning(commit(3), meaning(CACHED_MEANING_BYTES * 2));
    assert_eq!(cached(&cache), [commit(3)]);
}

fn claims_key(version: i64) -> ClaimsKey {
    ClaimsKey {
        generation: 1,
        list: "refs/heads/main".to_owned(),
        version,
        meaning: commit(0),
    }
}

#[test]
fn the_claims_cache_keeps_four() {
    let mut cache = QueryCache::new();
    let claims = Arc::new(Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
    });
    for v in 0..5 {
        cache.keep_claims(claims_key(v), Arc::clone(&claims));
    }
    assert!(cache.claims(&claims_key(0)).is_none());
    for v in 1..5 {
        assert!(cache.claims(&claims_key(v)).is_some(), "{v}");
    }
}

/// One file's path is held once, however much the file declares, and counts in the meaning's
/// bytes with the file's text; a ticket id is held once, however often its plan names a node.
#[test]
fn meaning_holds_each_path_and_ticket_id_once() {
    let (dir, _) = fixture("meaning-shared");
    let module = r#"{ "module": "m", "annotations": { "x": {}, "y": {} },
        "flows": [{ "id": "g", "type": "api", "steps": [] }] }"#;
    std::fs::create_dir_all(dir.join("m")).unwrap();
    std::fs::write(dir.join("m/.arch.json"), module).unwrap();
    let ticket = r#"{ "id": "T-2", "kind": "ticket", "title": "t",
        "plan": { "nodes": { "add": ["a", "b", "a", "a"] } }, "result": null }"#;
    std::fs::write(dir.join(".arch/tickets/T-2.json"), ticket).unwrap();
    // A second record with the same id, in a file named for another: the first one stands.
    let again = r#"{ "id": "T-2", "kind": "ticket", "title": "again",
        "plan": { "nodes": { "add": ["a", "c"] } }, "result": null }"#;
    std::fs::write(dir.join(".arch/tickets/T-3.json"), again).unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "more"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let m = Meaning::load(&handle, &main_branch()).unwrap();

    let (x, _) = &m.annotations["x"];
    let (y, _) = &m.annotations["y"];
    let (g, _) = &m.flows["g"];
    assert_eq!(&**x, "m/.arch.json");
    assert!(
        Arc::ptr_eq(x, y) && Arc::ptr_eq(x, g),
        "one copy of the path"
    );

    // Flow and module files keep their path; ticket records do not.
    let kept = [(".arch/flows/f.arch.json", FLOW), ("m/.arch.json", module)];
    let bytes: usize = kept.iter().map(|(p, t)| p.len() + t.len()).sum();
    assert_eq!(m.bytes, bytes + TICKET.len() + ticket.len() + again.len());

    let a = &m.planned["a"];
    let names: Vec<&str> = a.iter().map(|t| &**t).collect();
    assert_eq!(names, ["T-1", "T-2"], "each ticket once per node");
    assert!(Arc::ptr_eq(&a[1], &m.planned["b"][0]), "one copy of the id");
    assert!(!m.planned.contains_key("c"), "{:?}", m.planned);
    assert_eq!(m.tickets["T-2"].title, "t");
}
