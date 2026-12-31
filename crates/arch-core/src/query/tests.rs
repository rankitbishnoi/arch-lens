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
use crate::git_reader::ReaderHandle;
use crate::git_reader::{GitReader, Oversized, PathFilter, ReadLimits};

fn assert_send<T: Send>() {}

#[test]
fn the_cache_can_move_between_threads() {
    assert_send::<QueryCache>();
}

fn git_command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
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
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com");
    command
}

fn git(dir: &Path, args: &[&str]) {
    let out = git_command(dir, args).output().unwrap();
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

    let pair = Pair {
        compare: q.prepare(&list).unwrap(),
        base: None,
    };
    let p = &pair.compare;
    // Unchanged, every view answers.
    assert!(screens::level1(&mut q, &pair).unwrap().is_some());
    assert!(
        screens::group(&mut q, &pair, UNASSIGNED, None)
            .unwrap()
            .is_some()
    );
    assert!(
        screens::members(&mut q, &pair, "x").is_err(),
        "no such node"
    );
    assert!(views::flow(&mut q, p, "f").unwrap().is_some());
    assert!(views::ticket(&mut q, p, "T-1").unwrap().is_some());
    assert!(views::search(&mut q, p, "x").unwrap().is_some());

    change(&dir, 1);
    reindex(&mut q, &source);
    assert!(screens::level1(&mut q, &pair).unwrap().is_none());
    assert!(
        screens::group(&mut q, &pair, UNASSIGNED, None)
            .unwrap()
            .is_none()
    );
    assert!(screens::members(&mut q, &pair, "x").unwrap().is_none());
    assert!(views::flow(&mut q, p, "f").unwrap().is_none());
    assert!(views::ticket(&mut q, p, "T-1").unwrap().is_none());
    assert!(views::search(&mut q, p, "x").unwrap().is_none());

    // Prepared again, the call answers from the new list.
    let again = q.level1(&source, None).unwrap();
    assert!(again.snapshots.compare.version > pair.compare.state.version);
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
        views::flow(q, p, "f")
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
        views::flow(q, p, "f")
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
        system_digest: String::new(),
    }
}

#[test]
fn the_claims_cache_keeps_four() {
    let mut cache = QueryCache::new();
    let claims = Arc::new(Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files: Vec::new(),
        meaning: meaning(0),
        bytes: 0,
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
    // But a record whose id is not its file name is kept apart, with both.
    let apart = ".arch/tickets/T-3.json".len() + "T-2".len();
    assert_eq!(
        m.bytes,
        bytes + TICKET.len() + ticket.len() + again.len() + apart
    );

    let a = &m.planned["a"];
    let names: Vec<&str> = a.iter().map(|t| &**t).collect();
    assert_eq!(names, ["T-1", "T-2"], "each ticket once per node");
    assert!(Arc::ptr_eq(&a[1], &m.planned["b"][0]), "one copy of the id");
    assert!(!m.planned.contains_key("c"), "{:?}", m.planned);
    assert_eq!(m.tickets["T-2"].title, "t");
}

/// Each of these problems names its file twice, and the cache counts none of their text. So what the
/// cache holds is bounded only because a path is.
#[test]
fn a_crafted_path_does_not_grow_the_cache() {
    let (dir, at) = fixture("crafted-path");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let flows = vec![r#"{ "id": "g", "type": "api" }"#; 101].join(", ");
    for (length, problems) in [(1 << 20, 0), (4096, 100)] {
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let folder = "d".repeat(length - "/.arch.json".len());
        for n in 0..4 {
            let module = format!(r#"{{ "module": "m{n}", "flows": [{flows}] }}"#);
            let source = commit_beside(&dir, &format!("{folder}/.arch.json"), &module);
            reindex(&mut q, &source);
            q.level1(&source, None).unwrap();
        }
        assert_eq!(cache.meaning.len(), 4);
        let mut held = 0;
        for (_, m) in &cache.meaning {
            assert_eq!(m.problems.items.len(), problems);
            assert_eq!(m.skipped_paths, u64::from(problems == 0));
            let all = m.problems.items.iter().chain(&m.other_problems.items);
            let text = |p: &Arc<Problem>| serde_json::to_string(&**p).unwrap().len();
            held += m.bytes + all.map(text).sum::<usize>();
        }
        assert!(held < CACHED_MEANING_BYTES, "{held}");
    }
}

/// A commit with one file more than `main`, at a path that can be longer than the disk allows.
fn commit_beside(dir: &Path, path: &str, text: &str) -> Source {
    use std::io::Write as _;
    use std::process::Stdio;

    let git = |args: &[&str], input: &str| {
        let mut child = git_command(dir, args)
            .env("GIT_INDEX_FILE", dir.join(".git/index-beside"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let blob = git(&["hash-object", "-w", "--stdin"], text);
    git(&["read-tree", "main"], "");
    git(
        &["update-index", "--index-info"],
        &format!("100644 {blob}\t{path}\n"),
    );
    let tree = git(&["write-tree"], "");
    let commit = git(&["commit-tree", &tree, "-p", "main", "-m", "beside"], "");
    Source::Commit(commit.parse().unwrap())
}

/// A pack for `.mini` files: each line is `type <id> [<parent>]` or `fn <id> [<parent>]`, `ns <name>`
/// or `oops`, a problem.
struct Mini;

impl crate::extract::LanguagePack for Mini {
    fn name(&self) -> &'static str {
        "mini"
    }

    fn version(&self) -> u32 {
        1
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["mini"]
    }

    fn extract(
        &self,
        bytes: &[u8],
    ) -> Result<crate::extract::FileExtraction, crate::extract::PackError> {
        use crate::extract::{Definition, DefinitionKind, FileExtraction, Visibility};
        let mut out = FileExtraction::new();
        for line in String::from_utf8_lossy(bytes).lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words[..] {
                ["ns", name] => out.namespace = Some(name.to_owned()),
                ["oops"] => out.problems.push(crate::extract::Problem::new("oops")),
                _ => {}
            }
            let kind = match words.first() {
                Some(&"type") => DefinitionKind::Type,
                Some(&"fn") => DefinitionKind::Callable,
                _ => continue,
            };
            // `<kind> <id> [<parent>] [label=<l>] [body=<b>] [sig=<s>] [end=<e>]`
            let opt = |key: &str| words.iter().find_map(|w| w.strip_prefix(key));
            let label = opt("label=").unwrap_or(words[1]);
            let sig = opt("sig=").unwrap_or("");
            let end = opt("end=").map_or(1, |e| e.parse().unwrap());
            let mut d =
                Definition::new(words[1], kind, "k", label, 0..end, sig, Visibility::Public);
            if let Some(parent) = words.get(2).filter(|w| !w.contains('=')) {
                d = d.with_parent(*parent);
            }
            if let Some(body) = opt("body=") {
                d = d.with_body_hash(crate::extract::BodyHash::of(body.as_bytes()));
            }
            out.definitions.push(d);
        }
        Ok(out)
    }
}

fn mini() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(Mini)).unwrap();
    registry
}

/// A repository with `files` (path, text) and `system`, committed on `main`; and an index
/// folder.
fn mini_repo(name: &str, files: &[(String, String)], system: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir()
        .join(format!("arch-core-query-{}", std::process::id()))
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("repo");
    std::fs::create_dir_all(dir.join(".arch")).unwrap();
    std::fs::write(dir.join(".arch/system.json"), system).unwrap();
    for (path, text) in files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    (dir, root.join("index"))
}

fn index_mini(index: &mut Index, handle: &ReaderHandle, source: &Source) {
    index
        .index_source(handle, source, &PathFilter::all(), &mini())
        .unwrap();
}

/// `n` files in `folder`, each one type.
fn one_type_each(folder: &str, n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            (
                format!("{folder}/f{i:03}.mini"),
                format!("type t:{folder}{i:03}\n"),
            )
        })
        .collect()
}

const ALL: &str = r#"{ "containers": [{ "id": "sys:all", "label": "All", "paths": ["**"] }] }"#;

fn narrow_reads() -> usize {
    crate::index::query::counters::NARROW_READS.with(std::cell::Cell::get)
}

fn tree_loads() -> usize {
    crate::index::query::counters::TREE_LOADS.with(std::cell::Cell::get)
}

fn group_ref(dir: &str) -> ScreenRef {
    ScreenRef::Group {
        container: "sys:all".to_owned(),
        dir: Some(dir.to_owned()),
    }
}

/// A screen reads the rows of its direct files once; paging through it reads none again, and
/// loads whole only the files of the boxes on the page.
#[test]
fn more_does_not_read_rows_again() {
    let (dir, at) = mini_repo("more-no-rows", &one_type_each("big", 40), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let main = main_branch();
    index_mini(q.index, &handle, &main);

    let (reads, loads) = (narrow_reads(), tree_loads());
    let screen = q.group(&main, "sys:all", Some("big"), None).unwrap();
    assert_eq!(narrow_reads() - reads, 40);
    assert_eq!(tree_loads() - loads, MAX_BOXES);
    let (reads, loads) = (narrow_reads(), tree_loads());
    let page = q
        .more(&main, None, &screen.snapshots, &group_ref("big"), 0)
        .unwrap();
    assert_eq!(page.boxes.len(), 10);
    assert_eq!(narrow_reads() - reads, 0, "paging reads no rows again");
    assert_eq!(tree_loads() - loads, 10);
    let (reads, _) = (narrow_reads(), tree_loads());
    q.group(&main, "sys:all", Some("big"), None).unwrap();
    assert_eq!(narrow_reads() - reads, 0, "the screen again reads none");
}

/// A group reads the rows of the files directly in it, and of no other.
#[test]
fn group_reads_only_its_direct_files() {
    let files: Vec<(String, String)> = [
        ("x/a.mini", "type t:A\nfn t:A#m t:A\n"),
        ("x/b.mini", "fn t:free\n"),
        ("x/sub/c.mini", "type t:C\n"),
        ("y/d.mini", "type t:D\n"),
    ]
    .iter()
    .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
    .collect();
    let (dir, at) = mini_repo("direct-files", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let main = main_branch();
    index_mini(q.index, &handle, &main);
    let (reads, loads) = (narrow_reads(), tree_loads());
    let x = q.group(&main, "sys:all", Some("x"), None).unwrap();
    assert_eq!(x.boxes.len(), 3, "{:?}", x.boxes);
    assert_eq!(narrow_reads() - reads, 2);
    // `a.mini` for its type and `b.mini` for its file box.
    assert_eq!(tree_loads() - loads, 2);
    let (reads, loads) = (narrow_reads(), tree_loads());
    let top = q.group(&main, "sys:all", None, None).unwrap();
    assert_eq!(top.id, "");
    assert_eq!((narrow_reads() - reads, tree_loads() - loads), (0, 0));
}

/// Shown files are loaded whole, each once, however many boxes they hold; folded ones are not.
#[test]
fn group_loads_only_shown_files() {
    let mut files = one_type_each("big", 40);
    files.push((
        "big/two.mini".to_owned(),
        "type t:T1\ntype t:T2\n".to_owned(),
    ));
    let (dir, at) = mini_repo("shown-files", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let main = main_branch();
    index_mini(q.index, &handle, &main);
    let loads = tree_loads();
    let screen = q.group(&main, "sys:all", Some("big"), None).unwrap();
    assert_eq!(screen.boxes.len(), MAX_BOXES);
    // Every box is size 1, so labels decide: `t:T1` and `t:T2` (`T` sorts before `b`) come
    // first, both from one file.
    assert_eq!(&ids_of(&screen.boxes)[..2], ["t:T1", "t:T2"]);
    assert_eq!(tree_loads() - loads, MAX_BOXES - 1);
}

fn ids_of(boxes: &[ScreenBox]) -> Vec<String> {
    boxes
        .iter()
        .filter_map(|b| match b {
            ScreenBox::Node { id, .. }
            | ScreenBox::Group { id, .. }
            | ScreenBox::File { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

/// A container's tree is built once per claims, whichever of its screens is asked for, and
/// again for a new list.
#[test]
fn group_tree_is_built_once_per_claims() {
    let mut files = one_type_each("x", 3);
    files.extend(one_type_each("x/sub", 2));
    let (dir, at) = mini_repo("tree-once", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let main = main_branch();
    index_mini(q.index, &handle, &main);
    q.group(&main, "sys:all", None, None).unwrap();
    q.group(&main, "sys:all", Some("x/sub"), None).unwrap();
    q.level1(&main, None).unwrap();
    assert_eq!(q.cache.trees.len(), 1);
    let first = Arc::clone(&q.cache.trees[0].1);
    change(&dir, 7);
    index_mini(q.index, &handle, &main);
    q.group(&main, "sys:all", Some("x/sub"), None).unwrap();
    assert_eq!(q.cache.trees.len(), 2);
    assert!(!Arc::ptr_eq(&first, &q.cache.trees[1].1));
}

/// Folding: down while a directory holds no files and one child; a directory with files stops
/// it. Each directory's tally counts everything under it, in each list.
#[test]
fn tree_folds_and_tallies() {
    let file = |path: &str, blob_id, types, callables| claims::ClaimedFile {
        path: path.to_owned(),
        blob_id,
        owner: claims::UNCLAIMED,
        types,
        callables,
    };
    let claims_of = |files: Vec<claims::ClaimedFile>| Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files,
        meaning: meaning(0),
        bytes: 0,
    };
    let here = claims_of(vec![
        file("a/b/c/d/x.k", 1, 1, 2),
        file("a/b/c/e/y.k", 2, 1, 0),
        file("a/b/z.k", 3, 0, 1),
    ]);
    let there = claims_of(vec![file("a/b/c/d/x.k", 4, 2, 2), file("q/r.k", 5, 1, 0)]);
    let tree = Tree::build([Some((&here, claims::UNCLAIMED)), None]).unwrap();
    let path = |d: usize| tree.path_of(d);
    // `a` holds no files and one child: the top is `a/b`, which holds `z.k`.
    let top = tree.top.unwrap();
    assert_eq!(path(top), "a/b");
    assert_eq!(tree.screen("a").map(path).as_deref(), Some("a/b"));
    // `a/b/c` holds no files but two children: not folded.
    assert_eq!(tree.screen("a/b/c").map(path).as_deref(), Some("a/b/c"));
    assert_eq!(tree.screen(""), Some(top));
    assert_eq!(tree.screen("a/b/c/"), None);
    assert_eq!(tree.screen("nowhere"), None);
    let c = tree.screen("a/b/c").unwrap();
    assert_eq!(tree.dirs[c].tally[0].files, 2);
    assert_eq!(tree.dirs[top].tally[0].size(), 5);
    assert_eq!(tree.crumbs(c), ["a/b", "c"]);

    let both = Tree::build([
        Some((&here, claims::UNCLAIMED)),
        Some((&there, claims::UNCLAIMED)),
    ])
    .unwrap();
    // With `q` from the base list, the root has two children and is the top.
    assert_eq!(both.path_of(both.top.unwrap()), "");
    let x = both
        .files
        .iter()
        .find(|f| &*f.path == "a/b/c/d/x.k")
        .unwrap();
    assert_eq!(
        (x.sides[0].map(|s| s.blob_id), x.sides[1].map(|s| s.blob_id)),
        (Some(1), Some(4))
    );
    let d = both.screen("a/b/c/d").unwrap();
    assert_eq!(
        (both.dirs[d].tally[0].size(), both.dirs[d].tally[1].size()),
        (3, 4)
    );
    assert_eq!(both.dirs[d].presence(), Presence::Both);
    let q = both.screen("q").unwrap();
    assert_eq!(both.dirs[q].presence(), Presence::Base);
}

/// Claims and trees past the byte cap go, oldest first; the last one used stays whatever its
/// size.
#[test]
fn claims_cache_keeps_to_its_byte_cap() {
    let big = |bytes| {
        Arc::new(Claims {
            containers: Vec::new(),
            unassigned: claims::Tally::default(),
            twice: Capped::new(),
            files: Vec::new(),
            meaning: meaning(0),
            bytes,
        })
    };
    let mut cache = QueryCache::new();
    cache.keep_claims(claims_key(0), big(CACHED_SCREEN_BYTES / 2));
    cache.keep_claims(claims_key(1), big(CACHED_SCREEN_BYTES / 2));
    assert_eq!(cache.claims.len(), 2);
    // Using the first makes the second the oldest.
    assert!(cache.claims(&claims_key(0)).is_some());
    cache.keep_claims(claims_key(2), big(1));
    let kept: Vec<i64> = cache.claims.iter().map(|e| e.0.version).collect();
    assert_eq!(kept, [0, 2]);
    cache.keep_claims(claims_key(3), big(CACHED_SCREEN_BYTES * 2));
    let kept: Vec<i64> = cache.claims.iter().map(|e| e.0.version).collect();
    assert_eq!(kept, [3]);
    // A tree counts too, and grows as its groups are ordered.
    let tree = Arc::new(Tree::build([None, None]).unwrap());
    cache.keep_tree(
        TreeKey {
            container: "c".to_owned(),
            compare: claims_key(3),
            base: None,
        },
        Arc::clone(&tree),
    );
    assert_eq!((cache.claims.len(), cache.trees.len()), (0, 1));
}

/// A working tree's `system.json` edited after its list was indexed, and its meaning read again
/// (the meaning cache let it go, the claims cache did not): the cached claims are still read
/// with the meaning they were worked out from, and a page asked for with a fresh cache, which
/// works claims out from the new file, is stale.
#[test]
fn worktree_system_json_edit_is_stale_not_misclaimed() {
    let two = r#"{ "containers": [
        { "id": "sys:x", "label": "X", "paths": ["x/**"] },
        { "id": "sys:y", "label": "Y", "paths": ["y/**"] }
    ] }"#;
    let mut files = one_type_each("x", 3);
    files.extend(one_type_each("y", 1));
    let (dir, at) = mini_repo("worktree-system-edit", &files, two);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let wt = Source::Worktree;
    let boxes = |l: &Level1| -> Vec<(String, u64)> {
        l.containers
            .iter()
            .map(|c| (c.id.clone(), c.files))
            .collect()
    };
    let (before, snapshots) = {
        let mut q = Query::new(&mut index, &handle, &mut cache);
        index_mini(q.index, &handle, &wt);
        let l = q.level1(&wt, None).unwrap();
        (boxes(&l), l.snapshots)
    };
    assert_eq!(before, [("sys:x".to_owned(), 3), ("sys:y".to_owned(), 1)]);
    std::fs::write(
        dir.join(".arch/system.json"),
        r#"{ "containers": [{ "id": "sys:y", "label": "Y", "paths": ["y/**"] }] }"#,
    )
    .unwrap();
    // The meaning cache let it go: it is read again from disk, under the same key.
    cache.meaning.clear();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let again = q.level1(&wt, None).unwrap();
    // The cached claims were worked out from the old file and are kept under its digest, so
    // they are not read against the new rules (which would give `sys:y` the 3 files of `x`):
    // the claims are worked out again.
    assert_eq!(
        boxes(&again),
        [(UNASSIGNED.to_owned(), 3), ("sys:y".to_owned(), 1)]
    );
    assert_ne!(again.snapshots, snapshots);
    let got = q.more(&wt, None, &snapshots, &ScreenRef::Level1, 0);
    assert!(matches!(&got, Err(QueryError::Stale { .. })), "{got:?}");

    let mut fresh = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut fresh);
    let got = q.more(&wt, None, &snapshots, &ScreenRef::Level1, 0);
    assert!(
        matches!(&got, Err(QueryError::Stale { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
    let now = q.level1(&wt, None).unwrap();
    assert_ne!(
        now.snapshots.compare.system_digest,
        snapshots.compare.system_digest
    );
}

/// The same for a group screen: its directory tree, cached apart from the claims, never meets
/// claims worked out from another `system.json`.
#[test]
fn worktree_system_json_edit_rebuilds_the_group_tree() {
    let before = r#"{ "containers": [{ "id": "sys:a", "label": "A", "paths": ["x/**"] }] }"#;
    let mut files = one_type_each("x", 3);
    files.extend(one_type_each("y", 2));
    let (dir, at) = mini_repo("worktree-system-edit-tree", &files, before);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let wt = Source::Worktree;
    {
        let mut q = Query::new(&mut index, &handle, &mut cache);
        index_mini(q.index, &handle, &wt);
        let a = q.group(&wt, "sys:a", None, None).unwrap();
        assert_eq!(a.id, "x");
    }
    std::fs::write(
        dir.join(".arch/system.json"),
        r#"{ "containers": [{ "id": "sys:a", "label": "A", "paths": ["y/**"] }] }"#,
    )
    .unwrap();
    // Claims and meaning go; the tree stays.
    cache.meaning.clear();
    cache.claims.clear();
    assert_eq!(cache.trees.len(), 1);
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let a = q.group(&wt, "sys:a", None, None).unwrap();
    assert_eq!(a.id, "y", "the tree follows the new rules");
    assert_eq!(ids_of(&a.boxes), ["t:y000", "t:y001"]);
}

/// The base list moving under a call is retried; moving on every attempt is `Changing`, naming
/// the base list.
#[test]
fn a_moving_base_list_is_retried_then_named() {
    let (dir, at) = mini_repo("answer-pair-base", &one_type_each("x", 2), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let main = main_branch();
    let wt = Source::Worktree;
    index_mini(q.index, &handle, &main);
    index_mini(q.index, &handle, &wt);

    let runs = std::cell::Cell::new(0);
    let got = q.answer_pair(&main, Some(&wt), |q, pair| {
        runs.set(runs.get() + 1);
        if runs.get() == 1 {
            // A working-tree list gets a new version on every run.
            index_mini(q.index, q.handle, &Source::Worktree);
        }
        screens::level1(q, pair)
    });
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(runs.get(), 2);

    let runs = std::cell::Cell::new(0);
    let got = q.answer_pair(&main, Some(&wt), |q, pair| {
        runs.set(runs.get() + 1);
        index_mini(q.index, q.handle, &Source::Worktree);
        screens::level1(q, pair)
    });
    assert!(
        matches!(&got, Err(QueryError::Changing { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
    assert_eq!(runs.get(), ATTEMPTS);

    // The list asked about moving is named when it moves.
    let got = q.answer_pair(&wt, Some(&main), |q, pair| {
        index_mini(q.index, q.handle, &Source::Worktree);
        screens::level1(q, pair)
    });
    assert!(
        matches!(&got, Err(QueryError::Changing { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
}

/// What the running call uses is not dropped while it runs, however far past the byte cap; it
/// goes once a later call needs the room.
#[test]
fn the_cache_keeps_what_a_call_uses_until_it_ends() {
    let big = |bytes| {
        Arc::new(Claims {
            containers: Vec::new(),
            unassigned: claims::Tally::default(),
            twice: Capped::new(),
            files: Vec::new(),
            meaning: meaning(0),
            bytes,
        })
    };
    let mut cache = QueryCache::new();
    cache.keep_claims(claims_key(0), big(1));
    cache.start_call();
    cache.keep_claims(claims_key(1), big(CACHED_SCREEN_BYTES));
    let tree = Arc::new(Tree::build([None, None]).unwrap());
    let key = TreeKey {
        container: "c".to_owned(),
        compare: claims_key(1),
        base: None,
    };
    cache.keep_tree(key.clone(), Arc::clone(&tree));
    cache.keep_claims(claims_key(2), big(CACHED_SCREEN_BYTES));
    // Within the call: the old entry goes, nothing the call used does.
    let kept: Vec<i64> = cache.claims.iter().map(|e| e.0.version).collect();
    assert_eq!(kept, [1, 2]);
    assert!(cache.tree(&key).is_some());
    cache.end_call();
    // At its end, everything it used stays, so its next page finds it all.
    let kept: Vec<i64> = cache.claims.iter().map(|e| e.0.version).collect();
    assert_eq!(kept, [1, 2]);
    assert_eq!(cache.trees.len(), 1);
    // The next call that needs the room lets the last call's entries go, oldest first.
    cache.start_call();
    cache.keep_claims(claims_key(3), big(1));
    cache.end_call();
    let kept: Vec<i64> = cache.claims.iter().map(|e| e.0.version).collect();
    assert_eq!(kept, [3]);
    // The tree, small and used last, is under the cap with the new claims and stays.
    assert_eq!(cache.trees.len(), 1);
    assert!(
        cache.bytes() <= CACHED_SCREEN_BYTES + 1,
        "{}",
        cache.bytes()
    );
}

/// A chain of directories thousands deep builds its tree on a small stack, and costs its length,
/// not its square: each directory keeps its name.
#[test]
fn a_deep_chain_of_directories_needs_no_stack() {
    let deep: String = (0..20_000).map(|_| "d/").collect::<String>() + "f.k";
    let claims = Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files: vec![claims::ClaimedFile {
            path: deep,
            blob_id: 1,
            owner: claims::UNCLAIMED,
            types: 1,
            callables: 0,
        }],
        meaning: meaning(0),
        bytes: 0,
    };
    let built = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            let tree = Tree::build([Some((&claims, claims::UNCLAIMED)), None]).unwrap();
            let names: usize = tree.dirs.iter().map(|d| d.name.len()).sum();
            (
                tree.dirs.len(),
                tree.top.map(|t| tree.path_of(t).len()),
                names,
                tree.bytes(),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(built.0, 20_001);
    assert_eq!(built.1, Some(20_000 * 2 - 1));
    // One byte of name per directory, not 40 KB of path each.
    assert_eq!(built.2, 20_000);
    assert!(built.3 < 4 << 20, "{} bytes", built.3);
    // Every directory is counted.
    assert!(
        built.3 >= 20_000 * std::mem::size_of::<tree::Dir>(),
        "{}",
        built.3
    );
}

/// Sets this thread's tree budget for one test.
fn with_tree_budget<T>(bytes: Option<usize>, f: impl FnOnce() -> T) -> T {
    tree::tests::TREE_BUDGET.with(|b| b.set(bytes));
    let out = f();
    tree::tests::TREE_BUDGET.with(|b| b.set(None));
    out
}

/// A container whose tree would pass its budget is refused with `ScreenTooLarge` before the
/// tree is kept; exactly the budget still builds.
#[test]
fn a_tree_past_its_budget_is_too_large() {
    let files: Vec<claims::ClaimedFile> = (0..500)
        .map(|i| claims::ClaimedFile {
            path: format!("d{:03}/{}/f.k", i, "x".repeat(200)),
            blob_id: i,
            owner: claims::UNCLAIMED,
            types: 1,
            callables: 0,
        })
        .collect();
    let claims = Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files,
        meaning: meaning(0),
        bytes: 0,
    };
    let full = Tree::build([Some((&claims, claims::UNCLAIMED)), None]).unwrap();
    let spend = full.bytes();
    assert!(with_tree_budget(Some(spend), || {
        Tree::build([Some((&claims, claims::UNCLAIMED)), None]).is_ok()
    }));
    assert!(with_tree_budget(Some(spend - 1), || {
        Tree::build([Some((&claims, claims::UNCLAIMED)), None]).is_err()
    }));
    // Through a query: refused, and nothing is cached.
    let (dir, at) = mini_repo("tree-budget", &one_type_each("x", 40), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let main = main_branch();
    index_mini(&mut index, &handle, &main);
    let mut cache = QueryCache::new();
    let got = with_tree_budget(Some(1_000), || {
        Query::new(&mut index, &handle, &mut cache).group(&main, "sys:all", None, None)
    });
    assert!(
        matches!(&got, Err(QueryError::ScreenTooLarge { limit: 1_000 })),
        "{got:?}"
    );
    assert!(cache.trees.is_empty());
    assert_eq!(MAX_TREE_BYTES, 256 << 20);
}

/// Sets this thread's screen budget for one test.
fn with_budget<T>(bytes: Option<usize>, f: impl FnOnce() -> T) -> T {
    screens::tests::BUDGET.with(|b| b.set(bytes));
    let out = f();
    screens::tests::BUDGET.with(|b| b.set(None));
    out
}

/// One stored file of `types` top-level types, at `paths` paths in folder `x`.
fn one_blob_at_many_paths(name: &str, types: usize, paths: usize) -> (PathBuf, PathBuf) {
    let text: String = (0..types).map(|t| format!("type t:T{t:03}\n")).collect();
    let files: Vec<(String, String)> = (0..paths)
        .map(|p| (format!("x/p{p:04}.mini"), text.clone()))
        .collect();
    mini_repo(name, &files, ALL)
}

/// What the budget counted for the last screen worked out on this thread.
fn last_spend() -> usize {
    screens::tests::LAST_SPEND.with(std::cell::Cell::get)
}

/// The budget a group screen counts, worked out with a fresh cache and no budget.
fn group_spend(
    index: &mut Index,
    handle: &ReaderHandle,
    dir: Option<&str>,
    base: Option<&Source>,
) -> usize {
    let mut cache = QueryCache::new();
    Query::new(index, handle, &mut cache)
        .group(&main_branch(), "sys:all", dir, base)
        .unwrap();
    last_spend()
}

/// One blob held at many paths of one directory: its rows are read once, every path's boxes
/// count against the budget, and one byte past the budget is `ScreenTooLarge`, while exactly
/// the budget still answers.
#[test]
fn a_blob_at_many_paths_is_bounded_by_the_screen_budget() {
    let (dir, at) = one_blob_at_many_paths("budget-many-paths", 20, 200);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let main = main_branch();
    index_mini(&mut index, &handle, &main);

    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let reads = narrow_reads();
    let screen = q.group(&main, "sys:all", Some("x"), None).unwrap();
    assert_eq!(narrow_reads() - reads, 1, "one stored file, read once");
    assert_eq!(screen.more.as_ref().map(|m| m.boxes), Some(4_000 - 30));
    let spend = group_spend(&mut index, &handle, Some("x"), None);
    // 4,000 boxes over 200 paths: far more than one copy of each path.
    assert!(spend > 4_000 * std::mem::size_of::<screens::Entry>());

    let mut answer = |budget: usize| {
        let mut cache = QueryCache::new();
        with_budget(Some(budget), || {
            Query::new(&mut index, &handle, &mut cache).group(&main, "sys:all", Some("x"), None)
        })
    };
    assert!(answer(spend).is_ok(), "exactly the budget answers");
    let got = answer(spend - 1);
    assert!(
        matches!(&got, Err(QueryError::ScreenTooLarge { limit }) if *limit == (spend - 1) as u64),
        "{got:?}"
    );
    // Paging the same screen past the budget is refused too.
    let mut cache = QueryCache::new();
    let got = with_budget(Some(spend - 1), || {
        Query::new(&mut index, &handle, &mut cache).more(
            &main,
            None,
            &screen.snapshots,
            &group_ref("x"),
            0,
        )
    });
    assert!(
        matches!(got, Err(QueryError::ScreenTooLarge { .. })),
        "{got:?}"
    );
}

/// A definition with very many children is bounded the same way.
#[test]
fn members_past_the_screen_budget_are_too_large() {
    let mut text = "type t:Wide\n".to_owned();
    for c in 0..50 {
        text.push_str(&format!("fn t:Wide#m{c:02} t:Wide\n"));
    }
    let files = vec![("w/wide.mini".to_owned(), text)];
    let (dir, at) = mini_repo("budget-members", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let main = main_branch();
    index_mini(&mut index, &handle, &main);
    // The file's path once, and each of the 50 boxes: its id twice (the box and its join key)
    // and its label, which this pack makes the id.
    let spend = "w/wide.mini".len()
        + (0..50)
            .map(|c| std::mem::size_of::<screens::Entry>() + 3 * format!("t:Wide#m{c:02}").len())
            .sum::<usize>();
    let mut answer = |budget: usize| {
        let mut cache = QueryCache::new();
        with_budget(Some(budget), || {
            Query::new(&mut index, &handle, &mut cache).members(&main, "t:Wide", None)
        })
    };
    let wide = answer(spend).unwrap();
    assert_eq!(wide.more.map(|m| m.boxes), Some(20));
    let got = answer(spend - 1);
    assert!(
        matches!(got, Err(QueryError::ScreenTooLarge { .. })),
        "{got:?}"
    );
}

thread_local! {
    /// A smaller cache byte cap for this thread's tests.
    pub(super) static CACHE_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Each kind of box a group screen makes is charged to the budget: child groups, file boxes, and
/// the base list's side.
#[test]
fn every_kind_of_group_box_is_charged() {
    let size = std::mem::size_of::<screens::Entry>();
    // 40 child folders under `x`; then 40 files of top-level functions.
    let mut files: Vec<(String, String)> = (0..40)
        .map(|i| (format!("x/sub{i:02}/f.mini"), "type t:S\n".to_owned()))
        .collect();
    let (dir, at) = mini_repo("charge-children", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    let children = group_spend(&mut index, &handle, Some("x"), None);
    assert!(children >= 40 * size, "{children}");

    files = (0..40)
        .map(|i| (format!("y/f{i:02}.mini"), format!("fn t:f{i}\nfn t:g{i}\n")))
        .collect();
    let (dir, at) = mini_repo("charge-file-boxes", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    let file_boxes = group_spend(&mut index, &handle, Some("y"), None);
    assert!(file_boxes >= 40 * size, "{file_boxes}");

    // The base list's own boxes are charged as well: 40 types only in the base list.
    let (dir, at) = mini_repo("charge-base", &one_type_each("z", 40), ALL);
    git(&dir, &["branch", "base"]);
    for i in 0..40 {
        std::fs::write(
            dir.join(format!("z/f{i:03}.mini")),
            format!("type t:other{i:03}\n"),
        )
        .unwrap();
    }
    git(&dir, &["commit", "-q", "-am", "other"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    let base = Source::Ref("base".to_owned());
    index_mini(&mut index, &handle, &base);
    let alone = group_spend(&mut index, &handle, Some("z"), None);
    let with_base = group_spend(&mut index, &handle, Some("z"), Some(&base));
    assert!(with_base >= alone + 40 * size, "{alone} {with_base}");

    // And a definition's screen with a base list charges both sides.
    let wide = |n: usize, tag: &str| -> String {
        let mut text = "type t:W\n".to_owned();
        for c in 0..n {
            text.push_str(&format!("fn t:W#{tag}{c:02} t:W\n"));
        }
        text
    };
    let (dir, at) = mini_repo(
        "charge-members-base",
        &[("w/w.mini".to_owned(), wide(30, "a"))],
        ALL,
    );
    git(&dir, &["branch", "base"]);
    std::fs::write(dir.join("w/w.mini"), wide(30, "b")).unwrap();
    git(&dir, &["commit", "-q", "-am", "other"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    index_mini(&mut index, &handle, &base);
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    q.members(&main_branch(), "t:W", None).unwrap();
    let alone = last_spend();
    q.members(&main_branch(), "t:W", Some(&base)).unwrap();
    let with_base = last_spend();
    assert!(with_base >= alone + 30 * size, "{alone} {with_base}");
}

/// A file with no definitions is not read at all.
#[test]
fn a_file_with_no_definitions_is_not_read() {
    let mut files = one_type_each("x", 2);
    files.push(("x/empty.mini".to_owned(), "nothing here\n".to_owned()));
    let (dir, at) = mini_repo("no-read-empty", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    let reads = narrow_reads();
    let mut cache = QueryCache::new();
    let x = Query::new(&mut index, &handle, &mut cache)
        .group(&main_branch(), "sys:all", Some("x"), None)
        .unwrap();
    assert_eq!(x.boxes.len(), 2);
    assert_eq!(narrow_reads() - reads, 2);
}

/// Claims count the meaning they keep alive; a tree grows as its groups are ordered.
#[test]
fn claims_and_trees_count_what_they_hold() {
    let (dir, at) = mini_repo("count-held", &one_type_each("x", 5), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    index_mini(q.index, &handle, &main_branch());
    q.group(&main_branch(), "sys:all", None, None).unwrap();
    let claims = Arc::clone(&q.cache.claims[0].1);
    assert!(claims.meaning.bytes > 0);
    let files: usize = claims
        .files
        .iter()
        .map(|f| std::mem::size_of::<claims::ClaimedFile>() + f.path.len())
        .sum();
    assert_eq!(claims.files.len(), 5);
    assert_eq!(claims.bytes, claims.meaning.bytes + files);
    // The top was ordered by the call above; ordering another group grows the tree.
    let tree = Arc::clone(&q.cache.trees[0].1);
    let entries = tree.ordered(tree.top.unwrap()).unwrap();
    assert!(!entries.is_empty());
    let grown = Tree::build([Some((&claims, claims.owner_of(UNASSIGNED).unwrap())), None]).unwrap();
    let start = grown.bytes();
    grown.keep_ordered(0, Arc::clone(&entries));
    assert!(grown.bytes() > start);
}

/// A page whose boxes come from more stored files than are kept loaded at once still answers,
/// holding at most 64 at a time.
#[test]
fn a_page_over_many_files_holds_at_most_64() {
    let (dir, at) = mini_repo("files-cap", &one_type_each("big", 130), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    index_mini(q.index, &handle, &main_branch());
    let screen = q
        .group(&main_branch(), "sys:all", Some("big"), None)
        .unwrap();
    screens::tests::FILES_PEAK.with(|n| n.set(0));
    let loads = tree_loads();
    let page = q
        .more(
            &main_branch(),
            None,
            &screen.snapshots,
            &group_ref("big"),
            0,
        )
        .unwrap();
    assert_eq!(page.boxes.len(), 100);
    assert_eq!(tree_loads() - loads, 100);
    assert!(screens::tests::FILES_PEAK.with(std::cell::Cell::get) <= 64);
    let want: Vec<String> = (30..130).map(|i| format!("t:big{i:03}")).collect();
    assert_eq!(ids_of(&page.boxes), want);
}

/// Past the cache's byte cap, a group's next page still finds its claims and tree: it reads no
/// rows and builds no claims again.
#[test]
fn a_page_past_the_cache_cap_reads_no_rows_again() {
    let (dir, at) = mini_repo("cache-cap-page", &one_type_each("big", 60), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    index_mini(q.index, &handle, &main_branch());
    CACHE_BYTES.with(|b| b.set(Some(1)));
    let screen = q
        .group(&main_branch(), "sys:all", Some("big"), None)
        .unwrap();
    let claims = Arc::clone(&q.cache.claims[0].1);
    let reads = narrow_reads();
    let page = q.more(
        &main_branch(),
        None,
        &screen.snapshots,
        &group_ref("big"),
        0,
    );
    CACHE_BYTES.with(|b| b.set(None));
    assert_eq!(page.unwrap().boxes.len(), 30);
    assert_eq!(narrow_reads() - reads, 0, "the ordered boxes were kept");
    assert!(
        Arc::ptr_eq(&claims, &q.cache.claims[0].1),
        "the claims were kept"
    );
}

/// Browsing many screens of one container keeps the orders kept with its tree within one
/// screen budget: older orders are dropped, and a page of a dropped screen works its order out
/// again, the same as before.
#[test]
fn browsing_many_screens_keeps_orders_within_one_budget() {
    // Ten folders of 40 types each.
    let mut files = Vec::new();
    for d in 0..10 {
        files.extend(one_type_each(&format!("d{d}"), 40));
    }
    let (dir, at) = mini_repo("orders-bounded", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    index_mini(q.index, &handle, &main_branch());
    // A budget that holds about two screens' orders.
    let first = q
        .group(&main_branch(), "sys:all", Some("d0"), None)
        .unwrap();
    let tree = Arc::clone(&q.cache.trees[0].1);
    let built =
        tree.bytes() - tree::ordered_bytes(&tree.ordered(tree.screen("d0").unwrap()).unwrap());
    let one = last_spend();
    let budget = 2 * one + one / 2;
    let pages = with_budget(Some(budget), || {
        for d in 1..10 {
            q.group(&main_branch(), "sys:all", Some(&format!("d{d}")), None)
                .unwrap();
            assert!(
                tree.bytes() <= built + budget,
                "{} > {}",
                tree.bytes(),
                built + budget
            );
        }
        // d0's order was dropped long ago: its page works it out again, the same.
        let reads = narrow_reads();
        let page = q
            .more(&main_branch(), None, &first.snapshots, &group_ref("d0"), 0)
            .unwrap();
        (narrow_reads() - reads, page)
    });
    assert_eq!(pages.0, 40, "the order was worked out again");
    let want: Vec<String> = (30..40).map(|i| format!("t:d0{i:03}")).collect();
    assert_eq!(ids_of(&pages.1.boxes), want);
}

/// The build relies on each list's files coming in path order; out of order is refused. In
/// order, siblings such as `b` and `b.c` (which sorts first: `.` is before `/`), root files and
/// a path in both lists build one directory each.
#[test]
fn tree_needs_path_order_and_keeps_siblings_apart() {
    let file = |path: &str, blob_id| claims::ClaimedFile {
        path: path.to_owned(),
        blob_id,
        owner: claims::UNCLAIMED,
        types: 1,
        callables: 0,
    };
    let claims_of = |files: Vec<claims::ClaimedFile>| Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files,
        meaning: meaning(0),
        bytes: 0,
    };
    let here = claims_of(vec![
        file("a.k", 1),
        file("b.c/y.k", 2),
        file("b/x.k", 3),
        file("b/z.k", 4),
        file("c.k", 5),
    ]);
    let there = claims_of(vec![file("b/x.k", 6), file("b/zz/w.k", 7)]);
    let tree = Tree::build([
        Some((&here, claims::UNCLAIMED)),
        Some((&there, claims::UNCLAIMED)),
    ])
    .unwrap();
    let names: Vec<String> = (0..tree.dirs.len()).map(|d| tree.path_of(d)).collect();
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "no directory twice: {names:?}");
    let b = tree.screen("b").unwrap();
    let bc = tree.screen("b.c").unwrap();
    assert_ne!(b, bc);
    assert_eq!(tree.path_of(b), "b");
    assert_eq!(tree.path_of(bc), "b.c");
    // `b` holds x (both lists), z, and zz/w (base only).
    assert_eq!(
        (tree.dirs[b].tally[0].files, tree.dirs[b].tally[1].files),
        (2, 2)
    );
    let root = tree.screen("").unwrap();
    assert_eq!(tree.dirs[root].files.len(), 2, "a.k and c.k");
    assert_eq!(tree.files.len(), 6, "b/x.k once, from both lists");

    let shuffled = claims_of(vec![file("b/x.k", 1), file("b.c/y.k", 2)]);
    assert_eq!(
        Tree::build([Some((&shuffled, claims::UNCLAIMED)), None]).unwrap_err(),
        tree::TreeTooLarge::OutOfOrder
    );
    let twice = claims_of(vec![file("a.k", 1), file("a.k", 2)]);
    assert!(Tree::build([Some((&twice, claims::UNCLAIMED)), None]).is_err());
}

/// The tree counts exactly each file and its path, and each directory and its name.
#[test]
fn the_tree_counts_paths_and_names_exactly() {
    let paths = ["a.k", "dir/sub/y.k", "dir/x.k", "long-name-here/z.k"];
    let files: Vec<claims::ClaimedFile> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| claims::ClaimedFile {
            path: (*p).to_owned(),
            blob_id: i as i64,
            owner: claims::UNCLAIMED,
            types: 1,
            callables: 0,
        })
        .collect();
    let claims = Claims {
        containers: Vec::new(),
        unassigned: claims::Tally::default(),
        twice: Capped::new(),
        files,
        meaning: meaning(0),
        bytes: 0,
    };
    let tree = Tree::build([Some((&claims, claims::UNCLAIMED)), None]).unwrap();
    // Root, dir, dir/sub, long-name-here.
    let names = ["", "dir", "sub", "long-name-here"];
    let want = paths
        .iter()
        .map(|p| tree::FILE_BYTES + p.len())
        .sum::<usize>()
        + names
            .iter()
            .map(|n| tree::DIR_BYTES + n.len())
            .sum::<usize>();
    assert_eq!(tree.dirs.len(), 4);
    assert_eq!(tree.bytes(), want);
}

/// A group screen's budget, worked out independently: every child group, type box and file box
/// of both lists, each file's path once, and each stored file's top-level types once.
#[test]
fn a_group_screen_counts_exactly_what_it_makes() {
    let files: Vec<(String, String)> = [
        ("g/sub/a.mini", "type t:Sub\n"),
        ("g/t.mini", "type t:A\ntype t:B\n"),
        ("g/f.mini", "fn t:x\nfn t:y\n"),
    ]
    .iter()
    .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
    .collect();
    let (dir, at) = mini_repo("exact-group", &files, ALL);
    git(&dir, &["branch", "base"]);
    std::fs::write(dir.join("g/t.mini"), "type t:A\ntype t:Cee\n").unwrap();
    git(&dir, &["commit", "-q", "-am", "other"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    index_mini(&mut index, &handle, &main_branch());
    index_mini(&mut index, &handle, &base);

    let entry = std::mem::size_of::<screens::Entry>();
    let tops = |types: &[&str]| -> usize {
        std::mem::size_of::<(i64, Arc<screens::BlobTops>)>()
            + std::mem::size_of::<screens::BlobTops>()
            + types
                .iter()
                .map(|t| {
                    std::mem::size_of::<(crate::index::query::TopDefinition, (String, u32))>()
                        + 3 * t.len()
                })
                .sum::<usize>()
    };
    let node = |id: &str| entry + 2 * id.len();
    // The child group `g/sub`: its id and its own path, and its label `sub`.
    let child = entry + 2 * "g/sub".len() + "sub".len();
    // `g/f.mini`: one file box (id and path are the path, label the name), path once, and its
    // stored file's types (none) once.
    let file_box = |paths_once: usize| entry + "g/f.mini".len() + "f.mini".len() + paths_once;
    // The list asked about holds `t:A` and `t:Cee`; the base list, `t:A` and `t:B`.
    let alone = child
        + file_box("g/f.mini".len())
        + tops(&[])
        + "g/t.mini".len()
        + node("t:A")
        + node("t:Cee")
        + tops(&["t:A", "t:Cee"]);
    assert_eq!(group_spend(&mut index, &handle, Some("g"), None), alone);
    // With the base list: f.mini is the same stored file (read once, its box made for each
    // list, its path once); t.mini differs (both read, each type box made).
    let with_base = child
        + file_box("g/f.mini".len())
        + file_box(0)
        + tops(&[])
        + "g/t.mini".len()
        + node("t:A")
        + node("t:Cee")
        + tops(&["t:A", "t:Cee"])
        + node("t:A")
        + node("t:B")
        + tops(&["t:A", "t:B"]);
    assert_eq!(
        group_spend(&mut index, &handle, Some("g"), Some(&base)),
        with_base
    );
}

fn id_lookups() -> usize {
    crate::index::query::counters::ID_LOOKUPS.with(std::cell::Cell::get)
}

/// Writes `files` over the repository at `dir`, removes `gone`, and commits.
fn commit_files(dir: &Path, files: &[(String, String)], gone: &[&str]) {
    for path in gone {
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    for (path, text) in files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "more"]);
}

/// A diff loads the changed files and no other, and looks up only the ids left on one side:
/// the same however many files did not change, between commits and with the working tree.
#[test]
fn diff_loads_only_changed_files() {
    let counts = |unchanged: usize| {
        let mut files = one_type_each("same", unchanged);
        files.push((
            "x/edit.mini".to_owned(),
            "type t:E\nfn t:E#a t:E\n".to_owned(),
        ));
        files.push(("x/gone.mini".to_owned(), "type t:G\n".to_owned()));
        // `t:C` stays in a file that does not change, and its other copy goes.
        files.push(("y/kept.mini".to_owned(), "type t:C\n".to_owned()));
        files.push(("y/copy.mini".to_owned(), "type t:C\n".to_owned()));
        let (dir, at) = mini_repo(&format!("diff-loads-{unchanged}"), &files, ALL);
        git(&dir, &["branch", "base"]);
        let edit = "type t:E\nfn t:E#b t:E\n".to_owned();
        let new = "type t:N\n".to_owned();
        commit_files(
            &dir,
            &[
                ("x/edit.mini".to_owned(), edit),
                ("x/new.mini".to_owned(), new),
            ],
            &["x/gone.mini", "y/copy.mini"],
        );
        let handle = GitReader::open_isolated(&dir).unwrap().handle();
        let mut index = Index::open(&at).unwrap();
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let base = Source::Ref("base".to_owned());
        for source in [&base, &main_branch(), &Source::Worktree] {
            index_mini(q.index, &handle, source);
        }
        [main_branch(), Source::Worktree].map(|source| {
            let (loads, reads, lookups) = (tree_loads(), narrow_reads(), id_lookups());
            let d = q.diff(&source, &base).unwrap();
            assert_eq!(d.nodes.len(), 5, "{:?}", d.nodes);
            assert_eq!(d.nodes.iter().filter(|n| n.still_held).count(), 1);
            (
                tree_loads() - loads,
                narrow_reads() - reads,
                id_lookups() - lookups,
            )
        })
    };
    // The edited file twice, and the new, the gone and the copied one once each.
    let few = counts(10);
    assert_eq!(few, [(5, 0, 5), (5, 0, 5)]);
    assert_eq!(counts(1_000), few);
}

/// Runs `f` with `hook` run after each batch of files a diff compares.
fn after_each_batch<T>(hook: impl FnMut() + 'static, f: impl FnOnce() -> T) -> T {
    diff::tests::AFTER_BATCH.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    let out = f();
    diff::tests::AFTER_BATCH.with(|h| *h.borrow_mut() = None);
    out
}

/// A list replaced between two batches of one diff starts the diff again; one replaced every
/// time is `Changing`. No answer mixes two states of a list.
#[test]
fn diff_starts_again_when_a_list_moves_between_batches() {
    let (dir, at) = mini_repo("diff-moves", &[], ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, &one_type_each("x", 100), &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    index_mini(&mut index, &handle, &base);
    index_mini(&mut index, &handle, &Source::Worktree);
    let mut run = |replace_until: usize| {
        let batches = std::rc::Rc::new(std::cell::Cell::new(0));
        let (seen, dir, at) = (std::rc::Rc::clone(&batches), dir.clone(), at.clone());
        let hook = move || {
            seen.set(seen.get() + 1);
            if seen.get() > replace_until {
                return;
            }
            // Another process edits one file and indexes the working tree again.
            std::fs::write(
                dir.join("x/f099.mini"),
                format!("type t:new{}\n", seen.get()),
            )
            .unwrap();
            let handle = GitReader::open_isolated(&dir).unwrap().handle();
            index_mini(&mut Index::open(&at).unwrap(), &handle, &Source::Worktree);
        };
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let got = after_each_batch(hook, || q.diff(&Source::Worktree, &base));
        (got, batches.get())
    };
    // Two batches: the first attempt stops after one, the second runs through.
    let (got, batches) = run(1);
    let d = got.unwrap();
    assert_eq!((batches, d.nodes.len()), (3, 100));
    assert!(
        d.nodes
            .iter()
            .any(|n| n.compare.as_ref().unwrap().id == "t:new1")
    );
    let (got, batches) = run(usize::MAX);
    assert!(
        matches!(&got, Err(QueryError::Changing { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
    assert_eq!(batches, ATTEMPTS);
}

/// A list replaced after the files were compared, or before they were looked for, is noticed by
/// each later read too: the one for files neither list holds, and the one for ids held elsewhere.
#[test]
fn diff_starts_again_when_a_list_moves_around_the_batches() {
    let mut files = one_type_each("x", 2);
    files.push(("README.md".to_owned(), "one\n".to_owned()));
    let (dir, at) = mini_repo("diff-moves-late", &files, ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, &[], &["x/f000.mini"]);
    // `readme` differs from `base` in the README alone: no definition to look up.
    git(&dir, &["checkout", "-q", "-b", "readme", "base"]);
    commit_files(&dir, &[("README.md".to_owned(), "two\n".to_owned())], &[]);
    git(&dir, &["checkout", "-q", "main"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let named = |name: &str| Source::Ref(name.to_owned());
    for source in [
        named("base"),
        named("main"),
        named("readme"),
        Source::Worktree,
    ] {
        index_mini(&mut index, &handle, &source);
    }
    // Rewrites one list's version, as another indexing run would.
    let bump = move |list: String| {
        let file = std::fs::read_dir(&at)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
            .unwrap();
        let conn = rusqlite::Connection::open(file).unwrap();
        let sql = "UPDATE refs SET version = version + 100 WHERE name = ?1";
        assert_eq!(conn.execute(sql, [list]).unwrap(), 1);
    };
    for source in [Source::Worktree, named("main"), named("readme")] {
        let list = list_name(&handle, &source).unwrap();
        let prepare = |q: &mut Query<'_>| Pair {
            compare: q.prepare(&list).unwrap(),
            base: Some(q.prepare("refs/heads/base").unwrap()),
        };
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        // Nothing moved: an answer.
        let pair = prepare(&mut q);
        assert!(diff::diff(&mut q, &pair).unwrap().is_some(), "{list}");
        // Moved after the only batch.
        let (late, name) = (bump.clone(), list.clone());
        let got = after_each_batch(move || late(name.clone()), || diff::diff(&mut q, &pair));
        assert!(got.unwrap().is_none(), "{list}");
        // Moved before the first read. With the working tree and no change left to compare,
        // only the read of the two lists can tell.
        let itself = Pair {
            compare: q.prepare(&list).unwrap(),
            base: Some(q.prepare(&list).unwrap()),
        };
        bump(list.clone());
        if source == Source::Worktree {
            assert!(diff::diff(&mut q, &itself).unwrap().is_none());
        }
    }
}

/// Sets this thread's diff budget for one test.
fn with_diff_budget<T>(bytes: Option<usize>, f: impl FnOnce() -> T) -> T {
    diff::tests::BUDGET.with(|b| b.set(bytes));
    let out = f();
    diff::tests::BUDGET.with(|b| b.set(None));
    out
}

/// A diff past its budget is refused, wherever it passes it, and never cut short; exactly the
/// budget still answers.
#[test]
fn a_diff_past_its_budget_is_refused_whole() {
    let nested = |n: usize| -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                (
                    format!("x/sub{i:02}/f.mini"),
                    format!("type t:T{i}\nfn t:T{i}#m t:T{i}\n"),
                )
            })
            .collect()
    };
    let (dir, at) = mini_repo("diff-budget", &nested(20), ALL);
    git(&dir, &["branch", "base"]);
    git(&dir, &["mv", "x", "moved"]);
    git(&dir, &["commit", "-q", "-m", "moved"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    for source in [&base, &main_branch(), &Source::Worktree] {
        index_mini(&mut index, &handle, source);
    }
    for source in [main_branch(), Source::Worktree] {
        let mut run = |bytes| {
            let mut cache = QueryCache::new();
            with_diff_budget(bytes, || {
                Query::new(&mut index, &handle, &mut cache).diff(&source, &base)
            })
        };
        let whole = run(None).unwrap();
        assert_eq!(whole.summary.nodes.renamed, 40);
        let spend = diff::tests::LAST_SPEND.with(std::cell::Cell::get);
        assert_eq!(run(Some(spend)).unwrap(), whole);
        for bytes in (0..spend).step_by(spend / 40).chain([spend - 1]) {
            let got = run(Some(bytes));
            assert!(
                matches!(&got, Err(QueryError::DiffTooLarge { limit }) if *limit == bytes as u64),
                "{bytes} of {spend}: {got:?}"
            );
        }
    }
    assert_eq!(MAX_DIFF_BYTES, 64 << 20);
}

/// A stored file is read once for each path that holds it, and all of that counts: a diff that
/// would read too much is refused, though its answer is small.
#[test]
fn a_diff_that_reads_too_much_is_refused() {
    let text = "type t:T\nfn t:f\n";
    let at_paths = |n: usize, note: &str| -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("x/p{i:02}.mini"), format!("{text}{note}\n")))
            .collect()
    };
    let (dir, at) = mini_repo("diff-reads", &at_paths(40, "one"), ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, &at_paths(40, "two"), &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    for source in [&base, &main_branch()] {
        index_mini(&mut index, &handle, source);
    }
    let mut run = |bytes| {
        diff::tests::READ_BUDGET.with(|b| b.set(bytes));
        let mut cache = QueryCache::new();
        let got = Query::new(&mut index, &handle, &mut cache).diff(&main_branch(), &base);
        diff::tests::READ_BUDGET.with(|b| b.set(None));
        got
    };
    let whole = run(None).unwrap();
    assert_eq!((whole.files.len(), whole.nodes.len()), (40, 0));
    let read = diff::tests::LAST_READ.with(std::cell::Cell::get);
    // Two definitions a side, at every path.
    assert!(read >= 40 * 2 * 2 * 100, "{read}");
    assert_eq!(run(Some(read)).unwrap(), whole);
    let got = run(Some(read - 1));
    assert!(
        matches!(&got, Err(QueryError::DiffTooLarge { limit }) if *limit == read as u64 - 1),
        "{got:?}"
    );
    assert_eq!(MAX_DIFF_READ_BYTES, 2 << 30);
}

/// An id that many files have is looked up once, not once per file.
#[test]
fn diff_looks_an_id_up_once_however_many_files_have_it() {
    let (dir, at) = mini_repo("diff-one-id", &one_type_each("y", 1), ALL);
    git(&dir, &["branch", "base"]);
    let same: Vec<(String, String)> = (0..50)
        .map(|i| (format!("x{i}/Main.mini"), "type t:Main\n".to_owned()))
        .chain([("x/y.mini".to_owned(), "type t:y000\n".to_owned())])
        .collect();
    commit_files(&dir, &same, &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    for source in [&base, &main_branch()] {
        index_mini(&mut index, &handle, source);
    }
    let mut cache = QueryCache::new();
    let before = id_lookups();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&main_branch(), &base)
        .unwrap();
    assert_eq!(id_lookups() - before, 2);
    assert_eq!(d.nodes.len(), 51);
    for n in &d.nodes {
        let id = &n.compare.as_ref().unwrap().id;
        assert_eq!(n.still_held, id == "t:y000", "{id}");
    }
}

/// The diff of one file, `base` against `compare`, and how many ids it looked up to mark parents and
/// how many names it held words against.
fn counted_diff(name: &str, base: String, compare: String) -> (Diff, usize, usize) {
    let (dir, at) = mini_repo(name, &[("x.mini".to_owned(), base)], ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, &[("x.mini".to_owned(), compare)], &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    for source in [&base, &main_branch()] {
        index_mini(&mut index, &handle, source);
    }
    diff::tests::IDS_COUNTED.with(|n| n.set(0));
    diff::tests::NAMES_TRIED.with(|n| n.set(0));
    diff::tests::TEXT_READ.with(|n| n.set(0));
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&main_branch(), &base)
        .unwrap();
    let ids = diff::tests::IDS_COUNTED.with(std::cell::Cell::get);
    let names = diff::tests::NAMES_TRIED.with(std::cell::Cell::get);
    (d, ids, names)
}

/// A type called `name` with two methods, `depth` types inside each other in it, and the id of the
/// innermost.
fn nested_types(name: &str, depth: usize) -> (String, String) {
    let mut id = format!("t:{name}");
    let mut text = format!(
        "type {id} label={name} body=c\nfn {id}#k {id} label=k body=k\nfn {id}#l {id} label=l body=l\n"
    );
    for i in 0..depth {
        let inner = format!("{id}$I{i}");
        text.push_str(&format!("type {inner} {id} label=I{i} body=c\n"));
        id = inner;
    }
    (text, id)
}

/// A renamed type puts another chain of parents around everything in it. Marking them takes each
/// id once, not once for every change under it.
#[test]
fn a_renamed_chain_is_looked_up_once_however_many_changes_are_in_it() {
    const DEPTH: usize = 60;
    const SIBLINGS: usize = 80;
    let of = |name: &str| {
        let (mut text, id) = nested_types(name, DEPTH);
        for i in 0..SIBLINGS {
            text.push_str(&format!(
                "type {id}$S{i} {id} label=S{i} body=c\nfn {id}$S{i}#m {id}$S{i} label=m body=m\n"
            ));
        }
        text
    };
    let (d, ids, _) = counted_diff("diff-chain", of("Old"), of("New"));
    let nodes = 3 + DEPTH + 2 * SIBLINGS;
    assert_eq!(d.summary.nodes.renamed, nodes as u64);
    // Every change is under the outermost type, on either side; its own is not.
    for id in ["t:Old", "t:New"] {
        let at = |p: &&ParentDiff| matches!(&p.at, ParentRef::Node { id: i, .. } if i == id);
        let counts = d.parents.iter().find(at).unwrap().counts;
        assert_eq!(counts.renamed, nodes as u64 - 1, "{id}");
    }
    // Each type around a change, on two sides: to number it, and to add it up.
    assert_eq!(ids, 2 * 2 * (1 + DEPTH + SIBLINGS));
}

/// The signature of each of many types that may be one is read once or twice, not once for every
/// other one.
#[test]
fn a_signature_is_not_read_again_for_every_candidate() {
    const WORDS: usize = 1_000;
    let many = vec!["x"; WORDS].join(",");
    let of = |name: &str| -> String {
        (0..16)
            .map(|i| {
                let id = format!("t:{name}{i}");
                // Another signature in each, so that no two are one; their members say that any two are.
                format!(
                    "type {id} label={name}{i} body=c sig=@{many},end{name}{i}\nfn {id}#m {id} label=m body=m\n"
                )
            })
            .collect()
    };
    let (d, _, _) = counted_diff("diff-signatures", of("Old"), of("New"));
    assert_eq!((d.summary.nodes.removed, d.summary.nodes.added), (32, 32));
    let read = diff::tests::TEXT_READ.with(std::cell::Cell::get);
    let signatures = 2 * 16 * 2 * WORDS;
    assert!((signatures..3 * signatures).contains(&read), "{read}");
}

/// Each word of an id is held against the nearest renamed names around it, not all of them, and
/// each of a signature against none.
#[test]
fn a_word_is_held_against_a_bounded_number_of_names() {
    const WORDS: usize = 500;
    let of = |name: &str, depth: usize| {
        let (text, id) = nested_types(name, depth);
        let many = vec!["x"; WORDS].join(",");
        format!("{text}fn {id}#m({many}) {id} label=m body=m sig=m({many})\n")
    };
    let run = |depth: usize| {
        let name = format!("diff-names-{depth}");
        let (d, _, names) = counted_diff(&name, of("Old", depth), of("New", depth));
        assert_eq!(d.summary.nodes.renamed, 4 + depth as u64);
        names
    };
    // On two sides: `m` and each `x`, and the one name of everything else.
    let deep = run(100);
    assert!(deep >= 2 * 16 * WORDS, "{deep}");
    assert!(deep <= 2 * 16 * (1 + WORDS + 2 + 100), "{deep}");
    assert!(run(3) < deep / 3);
}

/// The budget counts at least what the answer holds: every node, file and parent with its text.
/// Here the directories are most of it, each path longer than the last.
#[test]
fn a_diff_counts_what_its_answer_holds() {
    let deep = vec!["folder"; 120].join("/");
    let files = [(
        format!("{deep}/f.mini"),
        "type t:A\nfn t:A#m t:A\n".to_owned(),
    )];
    let (dir, at) = mini_repo("diff-counted", &[], ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, &files, &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let base = Source::Ref("base".to_owned());
    for source in [&base, &main_branch()] {
        index_mini(&mut index, &handle, source);
    }
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&main_branch(), &base)
        .unwrap();
    let spend = diff::tests::LAST_SPEND.with(std::cell::Cell::get);
    let text = |at: &ParentRef| match at {
        ParentRef::System => 0,
        ParentRef::Container { id } => id.len(),
        ParentRef::Group { container, dir } => container.len() + dir.len(),
        ParentRef::Node { id, path, .. } => id.len() + path.len(),
    };
    let parents: usize = d
        .parents
        .iter()
        .map(|p| std::mem::size_of::<ParentDiff>() + text(&p.at))
        .sum();
    let nodes: usize = d
        .nodes
        .iter()
        .map(|n| {
            let side = n.compare.as_ref().unwrap();
            std::mem::size_of::<NodeDiff>() + side.id.len() + side.path.len()
        })
        .sum();
    assert_eq!((d.nodes.len(), d.parents.len()), (2, 1 + 1 + 121 + 1));
    assert!(parents > 50_000, "{parents}");
    assert!(spend >= parents + nodes, "{spend} for {parents} + {nodes}");
}

/// When the tree of a commit can no longer be read, a file its list does not hold counts as
/// there: nothing is called added on a guess.
#[test]
fn a_diff_never_guesses_that_a_file_was_not_there() {
    let (dir, at) = mini_repo("diff-no-tree", &one_type_each("x", 1), ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let main = main_branch();
    index_mini(&mut index, &handle, &main);
    std::fs::write(dir.join("x/new.mini"), "type t:New\n").unwrap();
    index_mini(&mut index, &handle, &Source::Worktree);
    // The meaning is read, and kept, while the tree is still there.
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&Source::Worktree, &main)
        .unwrap();
    assert_eq!(d.nodes[0].change, NodeChange::Added);
    remove_tree(&dir, "HEAD:x");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&Source::Worktree, &main)
        .unwrap();
    assert_eq!(d.nodes.len(), 1);
    assert_eq!(d.nodes[0].reason, Some(NotComparable::NotIndexed));
}

/// The id of the object `rev` names in the repository at `dir`.
fn object_id(dir: &Path, rev: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Deletes the loose object `rev` names in the repository at `dir`.
fn remove_tree(dir: &Path, rev: &str) {
    let id = object_id(dir, rev);
    std::fs::remove_file(dir.join(".git/objects").join(&id[..2]).join(&id[2..])).unwrap();
}

/// Whether a commit holds a file is answered for each path in one walk: links, folders and
/// submodules are not files, and a tree that cannot be read is not an answer.
#[test]
fn tree_holds_answers_each_path() {
    let files: Vec<(String, String)> = ["b/x/y.t", "b/x/z.t", "b.c", "b-d/x.t", "top"]
        .iter()
        .map(|p| ((*p).to_owned(), "1\n".to_owned()))
        .collect();
    let (dir, _) = mini_repo("tree-holds", &files, ALL);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("top", dir.join("link")).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "link"]);
    }
    let asked = [
        "top",
        "b/x/z.t",
        "b",
        "b/x",
        "b.c",
        "link",
        "b/x/y.t",
        "b/x/none.t",
        "top/under",
        "no/such",
        "b-d/x.t",
        "",
    ];
    let reader = GitReader::open_isolated(&dir).unwrap();
    let handle = reader.handle();
    let commit = handle.commit_of(&main_branch()).unwrap();
    let held = handle.tree_holds(commit, &asked);
    let yes = ["top", "b/x/z.t", "b.c", "b/x/y.t", "b-d/x.t"];
    for (path, held) in asked.iter().zip(held) {
        assert_eq!(held, Some(yes.contains(path)), "{path:?}");
    }
    assert!(handle.tree_holds(commit, &[]).is_empty());

    // A crafted tree that names `b` many times: nothing is copied for each, and what the first
    // one does not hold is unknown rather than missing.
    let commit_tree = |tree: &[u8]| -> crate::git_reader::CommitId {
        std::fs::write(dir.join(".git/raw"), tree).unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "user.name=F", "-c", "user.email=f@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let id = run(&["hash-object", "-t", "tree", "--literally", "-w", ".git/raw"]);
        run(&["commit-tree", "-m", "crafted", &id]).parse().unwrap()
    };
    let raw_id = |rev: &str| -> Vec<u8> {
        let hex = object_id(&dir, rev);
        (0..20)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    };
    let entry = [&b"40000 b\0"[..], &raw_id("HEAD:b")].concat();
    let many = commit_tree(&entry.repeat(20_000));
    let paths: Vec<String> = (0..20_000).map(|i| format!("b/x/n{i:05}.t")).collect();
    let mut asked: Vec<&str> = paths.iter().map(String::as_str).collect();
    asked.push("b/x/y.t");
    let held = handle.tree_holds(many, &asked);
    assert_eq!(held.last(), Some(&Some(true)));
    assert!(held[..20_000].iter().all(Option::is_none));

    // One path named twice in a crafted tree is one changed file.
    let blob = [&b"100644 z.mini\0"[..], &raw_id("HEAD:top")].concat();
    let other = [&b"100644 z.mini\0"[..], &raw_id("HEAD:.arch/system.json")].concat();
    let twice = commit_tree(&[blob, other].concat());
    let at = dir.parent().unwrap().join("twice");
    let mut index = Index::open(&at).unwrap();
    let sources = [Source::Commit(twice), Source::Commit(commit)];
    for source in &sources {
        index_mini(&mut index, &handle, source);
    }
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&sources[0], &sources[1])
        .unwrap();
    let paths: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["z.mini"]);

    // The tree of `b/x` is gone from the object store: only what is under it is unknown.
    remove_tree(&dir, "HEAD:b/x");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    assert_eq!(
        handle.tree_holds(commit, &["b.c", "b/x/y.t", "b/x/none.t", "b/no"]),
        [Some(true), None, None, Some(false)]
    );
}

/// A module file that annotates each of `ids` with the description `text`.
fn described(ids: &[&str], text: &str) -> (String, String) {
    let each: Vec<String> = ids
        .iter()
        .map(|id| format!(r#""{id}": {{ "description": "{text}" }}"#))
        .collect();
    let file = format!(
        r#"{{ "module": "m", "annotations": {{ {} }} }}"#,
        each.join(", ")
    );
    ("x/.arch.json".to_owned(), file)
}

/// `files` on `base`, and the same with `changed` written over them on `main`, both indexed.
fn two_branches(
    name: &str,
    files: &[(String, String)],
    changed: &[(String, String)],
) -> (PathBuf, PathBuf, Index, ReaderHandle) {
    let (dir, at) = mini_repo(name, files, ALL);
    git(&dir, &["branch", "base"]);
    commit_files(&dir, changed, &[]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    for source in [Source::Ref("base".to_owned()), main_branch()] {
        index_mini(&mut index, &handle, &source);
    }
    (dir, at, index, handle)
}

/// A changed annotation reads the stored file of the definition it is about, once however many
/// of its definitions are annotated anew, and no other file.
#[test]
fn a_changed_annotation_loads_only_the_file_it_is_about() {
    let counts = |unchanged: usize| {
        let mut files = one_type_each("same", unchanged);
        files.push(("x/a.mini".to_owned(), "type t:A\nfn t:A#a t:A\n".to_owned()));
        files.push(described(&["t:A", "t:A#a", "t:same001", "t:gone"], "old"));
        let new = [described(&["t:A", "t:A#a", "t:same001", "t:gone"], "new")];
        let name = format!("diff-meaning-loads-{unchanged}");
        let (_dir, _at, mut index, handle) = two_branches(&name, &files, &new);
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let (loads, lookups) = (tree_loads(), id_lookups());
        let d = q
            .diff(&main_branch(), &Source::Ref("base".to_owned()))
            .unwrap();
        assert_eq!((d.nodes.len(), d.annotations.len()), (3, 4));
        assert!(d.files.is_empty());
        (tree_loads() - loads, id_lookups() - lookups)
    };
    let few = counts(10);
    // Two files, the same on both sides; four ids in each list.
    assert_eq!(few, (2, 8));
    assert_eq!(counts(1_000), few);
}

/// Past its budget a diff is refused wherever it is, the meaning layer's lists included; and what
/// is read to mark annotated definitions counts as read.
#[test]
fn the_meaning_layer_counts_in_a_diffs_budgets() {
    let flows = |n: usize| {
        let steps: Vec<String> = (0..n)
            .map(|i| format!(r#"{{ "from": "a{i}", "to": "b" }}"#))
            .collect();
        let text = format!(
            r#"{{ "flows": [{{ "id": "f", "type": "api", "steps": [{}] }}] }}"#,
            steps.join(", ")
        );
        (".arch/flows/f.arch.json".to_owned(), text)
    };
    let actor = r#"{ "actors": [{ "id": "sys:u", "label": "U" }] }"#;
    let files = [
        ("x/a.mini".to_owned(), "type t:A\nfn t:A#a t:A\n".to_owned()),
        described(&["t:A#a"], "old"),
        flows(0),
    ];
    let new = [
        described(&["t:A#a"], "new"),
        flows(10),
        (".arch/system.json".to_owned(), actor.to_owned()),
    ];
    let (_dir, _at, mut index, handle) = two_branches("diff-meaning-budget", &files, &new);
    let base = Source::Ref("base".to_owned());
    let mut run = |bytes, read| {
        let mut cache = QueryCache::new();
        diff::tests::READ_BUDGET.with(|b| b.set(read));
        let got = with_diff_budget(bytes, || {
            Query::new(&mut index, &handle, &mut cache).diff(&main_branch(), &base)
        });
        diff::tests::READ_BUDGET.with(|b| b.set(None));
        got
    };
    let whole = run(None, None).unwrap();
    assert_eq!((whole.nodes.len(), whole.flows[0].steps.len()), (1, 10));
    assert_eq!(whole.system.len(), 2);
    let spend = diff::tests::LAST_SPEND.with(std::cell::Cell::get);
    let read = diff::tests::LAST_READ.with(std::cell::Cell::get);
    let holds = 10 * std::mem::size_of::<StepDiff>()
        + std::mem::size_of::<FlowDiff>()
        + std::mem::size_of::<AnnotationDiff>()
        + 2 * std::mem::size_of::<SystemDiff>()
        + std::mem::size_of::<NodeDiff>();
    assert!(spend >= holds, "{spend} for {holds}");
    assert_eq!(run(Some(spend), Some(read)).unwrap(), whole);
    for bytes in (0..spend).step_by(7).chain([spend - 1]) {
        let got = run(Some(bytes), None);
        assert!(
            matches!(&got, Err(QueryError::DiffTooLarge { limit }) if *limit == bytes as u64),
            "{bytes} of {spend}: {got:?}"
        );
    }
    let got = run(None, Some(read - 1));
    assert!(
        matches!(got, Err(QueryError::DiffTooLarge { .. })),
        "{read}"
    );
}

/// A list replaced while the annotated definitions are looked for starts the diff again.
#[test]
fn a_diff_notices_a_list_that_moves_while_it_reads_annotated_files() {
    let files = [
        ("x/a.mini".to_owned(), "type t:A\n".to_owned()),
        described(&["t:A"], "old"),
    ];
    let new = [described(&["t:A"], "new")];
    let (_dir, at, mut index, handle) = two_branches("diff-meaning-moves", &files, &new);
    let bump = move || {
        let file = std::fs::read_dir(&at)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
            .unwrap();
        let conn = rusqlite::Connection::open(file).unwrap();
        let sql = "UPDATE refs SET version = version + 100 WHERE name = 'refs/heads/main'";
        assert_eq!(conn.execute(sql, []).unwrap(), 1);
    };
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let prepare = |q: &mut Query<'_>| Pair {
        compare: q.prepare("refs/heads/main").unwrap(),
        base: Some(q.prepare("refs/heads/base").unwrap()),
    };
    let pair = prepare(&mut q);
    assert!(diff::diff(&mut q, &pair).unwrap().is_some());
    // Between looking up where they are and reading the files there: the second batch, after
    // the one of changed files, which holds the module file.
    let (move_list, mut batch) = (bump.clone(), 0);
    let late = move || {
        batch += 1;
        if batch == 2 {
            move_list();
        }
    };
    let got = after_each_batch(late, || diff::diff(&mut q, &pair));
    assert!(got.unwrap().is_none());
    // Before the first read.
    let pair = prepare(&mut q);
    bump();
    assert!(diff::diff(&mut q, &pair).unwrap().is_none());
}

/// Level 1 without counts never works out a diff, and with them only once for the same lists
/// and the same meaning.
#[test]
fn level1_keeps_the_counts_and_plain_level1_makes_none() {
    let files = one_type_each("x", 3);
    let new = [("x/f000.mini".to_owned(), "type t:new\n".to_owned())];
    let (dir, _at, mut index, handle) = two_branches("level1-kept", &files, &new);
    let base = Source::Ref("base".to_owned());
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let before = tree_loads();
    q.level1(&main_branch(), Some(&base)).unwrap();
    assert_eq!((tree_loads(), q.cache.changes.len()), (before, 0));
    let held = q.cache.bytes();
    let first = q.level1_with_changes(&main_branch(), &base).unwrap();
    let nodes = first.changes.unwrap().nodes;
    assert_eq!((nodes.added, nodes.removed), (1, 1));
    assert_eq!(tree_loads(), before + 2);
    let kept = q.cache.bytes() - held;
    assert!(
        kept > std::mem::size_of::<BoxChanges>() && kept < 2_000,
        "{kept}"
    );
    let again = q.level1_with_changes(&main_branch(), &base).unwrap();
    assert_eq!((again, tree_loads()), (first, before + 2));
    // The other way round is another diff.
    let back = q.level1_with_changes(&base, &main_branch()).unwrap();
    assert_eq!(back.changes.unwrap().nodes, nodes);
    assert_eq!((tree_loads(), q.cache.changes.len()), (before + 4, 2));
    // A list that is indexed again with other files is another list.
    commit_files(&dir, &[("x/f000.mini".to_owned(), files[0].1.clone())], &[]);
    index_mini(q.index, &handle, &main_branch());
    let same = q.level1_with_changes(&main_branch(), &base).unwrap();
    assert_eq!(same.changes, Some(DiffSummary::default()));
    // Four are kept, whatever is asked.
    for n in 0..6 {
        let text = format!("type t:n{n}\n");
        commit_files(&dir, &[("x/f000.mini".to_owned(), text)], &[]);
        index_mini(q.index, &handle, &main_branch());
        q.level1_with_changes(&main_branch(), &base).unwrap();
        assert!(q.cache.changes.len() <= CACHED);
    }
}

/// The counts follow an annotation edited on disk: once the working tree is indexed again, and
/// also when only its meaning is read again, for the same list.
#[test]
fn level1_badges_follow_an_annotation_edited_on_disk() {
    let files = [
        ("x/a.mini".to_owned(), "type t:A\n".to_owned()),
        described(&["t:A"], "old"),
    ];
    let (dir, at) = mini_repo("level1-edited", &files, ALL);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let (wt, main) = (Source::Worktree, main_branch());
    for source in [&wt, &main] {
        index_mini(q.index, &handle, source);
    }
    let modified = |q: &mut Query<'_>| {
        let l = q.level1_with_changes(&wt, &main).unwrap();
        let on_box = l.containers[0].changes.unwrap().nodes.modified;
        assert_eq!(l.changes.unwrap().nodes.modified, on_box);
        // As the diff itself says at that moment.
        let d = q.diff(&wt, &main).unwrap();
        assert_eq!(d.summary.nodes.modified, on_box);
        on_box
    };
    let write = |text: &str| {
        let (path, text) = described(&["t:A"], text);
        std::fs::write(dir.join(path), text).unwrap();
    };
    assert_eq!(modified(&mut q), 0);
    write("new");
    index_mini(q.index, &handle, &wt);
    assert_eq!(modified(&mut q), 1);
    write("old");
    // The meaning cache lets it go; the list, and so its key, stays the same.
    q.cache.meaning.clear();
    assert_eq!(modified(&mut q), 0);
    // A file that can no longer be read declares nothing.
    std::fs::write(dir.join("x/.arch.json"), "{").unwrap();
    q.cache.meaning.clear();
    let l = q.level1_with_changes(&wt, &main).unwrap();
    assert_eq!(l.changes.unwrap().annotations.not_comparable, 1);
}

/// A diff past a limit leaves Level 1 without counts, and says why; it is not tried again for the
/// same lists. An index error is still one.
#[test]
fn level1_answers_when_the_diff_is_refused() {
    let files = one_type_each("x", 3);
    let new = [("x/f000.mini".to_owned(), "type t:new\n".to_owned())];
    let (dir, _at, mut index, handle) = two_branches("level1-refused", &files, &new);
    let base = Source::Ref("base".to_owned());
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let refused = with_diff_budget(Some(200), || {
        assert!(matches!(
            q.diff(&main_branch(), &base),
            Err(QueryError::DiffTooLarge { limit: 200 })
        ));
        q.level1_with_changes(&main_branch(), &base).unwrap()
    });
    let plain = q.level1(&main_branch(), Some(&base)).unwrap();
    assert_eq!(refused.containers, plain.containers);
    assert_eq!((refused.changes, refused.problems.total), (None, 1));
    let why = &refused.problems.items[0];
    assert!(
        matches!(why, Problem::ChangesNotCounted { message } if message.contains("200 bytes")),
        "{why:?}"
    );
    let before = tree_loads();
    let again = q.level1_with_changes(&main_branch(), &base).unwrap();
    assert_eq!((again, tree_loads()), (refused, before));

    // Git cannot read a tree the diff needs and Level 1 does not. That may pass, so it is tried
    // again.
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    q.level1(&main_branch(), Some(&base)).unwrap();
    remove_tree(&dir, "main:x");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut q = Query::new(q.index, &handle, q.cache);
    let l = q.level1_with_changes(&main_branch(), &base).unwrap();
    assert!(l.changes.is_none());
    assert!(matches!(
        l.problems.items[0],
        Problem::ChangesNotCounted { .. }
    ));
    assert!(q.cache.changes.is_empty());
}

/// Git's refusal to load more directories refuses the whole diff, and leaves Level 1 without
/// counts: neither shows the part it got to.
#[test]
fn a_diff_git_refuses_is_never_a_part_of_one() {
    let mut files = one_type_each("x", 20);
    files.extend(one_type_each("y", 20));
    let new = ["x", "y"].map(|d| (format!("{d}/f000.mini"), "type t:new\n".to_owned()));
    let (dir, _at, mut index, handle) = two_branches("diff-git-refuses", &files, &new);
    let base = Source::Ref("base".to_owned());
    // The `.arch` files are listed and read once, before the ceiling is lowered: a commit that
    // cannot be listed is refused there, and never reaches the diff.
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    q.level1(&main_branch(), Some(&base)).unwrap();
    // Each directory has 20 entries of a 9-byte name and 28 bytes, so one fits and two do not.
    let limits = ReadLimits::default().with_listing_bytes(1_000);
    let low = GitReader::open_isolated_with(&dir, limits)
        .unwrap()
        .handle();
    let mut q = Query::new(q.index, &low, q.cache);
    let refused = q.diff(&main_branch(), &base);
    assert!(
        matches!(
            &refused,
            Err(QueryError::Git(crate::git_reader::Error::TooLarge {
                what: Oversized::Listing,
                size: 1_480,
                limit: 1_000,
                ..
            }))
        ),
        "{refused:?}"
    );
    let l = q.level1_with_changes(&main_branch(), &base).unwrap();
    assert!(l.changes.is_none() && l.containers.iter().all(|b| b.changes.is_none()));
    assert!(matches!(
        &l.problems.items[0],
        Problem::ChangesNotCounted { message } if message.contains("1480 bytes")
    ));

    let mut q = Query::new(q.index, &handle, q.cache);
    let d = q.diff(&main_branch(), &base).unwrap();
    assert_eq!(d.files.len(), 2);
}

thread_local! {
    /// Fewer meaning files read for one snapshot, for this thread's tests.
    pub(super) static MEANING_FILES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Module and flow files past what one snapshot reads are left out, and what they declare is then
/// not comparable; which file was the first of them is part of what was read.
#[test]
fn a_diff_knows_which_meaning_files_were_left_out() {
    let annotated = |file: &str, id: &str| {
        let (_, text) = described(&[id], "d");
        (file.to_owned(), text)
    };
    let flow = |file: &str, id: &str| {
        let text = format!(r#"{{ "flows": [{{ "id": "{id}", "type": "api" }}] }}"#);
        (format!(".arch/flows/{file}.arch.json"), text)
    };
    let files = [
        flow("b", "fb"),
        flow("c", "fc"),
        annotated("x/.arch.json", "t:x"),
        annotated("y/.arch.json", "t:y"),
    ];
    // One more of each, which comes before those.
    let new = [flow("a", "fa"), annotated("w/.arch.json", "t:w")];
    let (_dir, _at, mut index, handle) = two_branches("diff-left-out", &files, &new);
    let base = Source::Ref("base".to_owned());
    let mut run = |limit: usize| {
        MEANING_FILES.with(|n| n.set(Some(limit)));
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let d = q.diff(&main_branch(), &base).unwrap();
        let digest = q.prepare("refs/heads/main").unwrap().meaning.digest;
        MEANING_FILES.with(|n| n.set(None));
        let flows = d.flows.iter().map(|f| (f.id.clone(), f.reason));
        let annotations = d.annotations.iter().map(|a| (a.id.clone(), a.reason));
        let all: Vec<(String, Option<DeclaredGap>)> = flows.chain(annotations).collect();
        (all, digest)
    };
    let own = |list: &[(&str, Option<DeclaredGap>)]| -> Vec<(String, Option<DeclaredGap>)> {
        list.iter().map(|(id, r)| ((*id).to_owned(), *r)).collect()
    };
    let out = Some(DeclaredGap::LeftOut);
    let (all, whole) = run(100);
    assert_eq!(all, own(&[("fa", None), ("t:w", None)]));
    // `system.json` is one. The base reads it, both flows and `x`; main reads up to `w`.
    let (all, _) = run(5);
    assert_eq!(
        all,
        own(&[("fa", None), ("t:w", None), ("t:x", out), ("t:y", out)])
    );
    // The base reads up to flow `c`; main stops there, and so before every module file.
    let (all, shorter) = run(3);
    assert_eq!(all, own(&[("fa", None), ("fc", out)]));
    assert_ne!(whole, shorter);
}

/// Level 1 says that the working tree's files may not be as committed, as the diff its counts come
/// from does, also when the counts were kept.
#[test]
fn level1_with_changes_warns_as_the_diff_does() {
    let (dir, at) = mini_repo("level1-warns", &one_type_each("x", 2), ALL);
    git(&dir, &["config", "core.autocrlf", "input"]);
    std::fs::write(dir.join("x/f000.mini"), "type t:new\n").unwrap();
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    for source in [Source::Worktree, main_branch()] {
        index_mini(q.index, &handle, &source);
    }
    let warned = |problems: &Capped<Problem>| {
        let warns = |p: &&Problem| matches!(p, Problem::WorktreeNotAsCommitted { .. });
        problems.items.iter().filter(warns).count()
    };
    let d = q.diff(&Source::Worktree, &main_branch()).unwrap();
    assert_eq!(warned(&d.problems), 1);
    for _ in 0..2 {
        let l = q
            .level1_with_changes(&Source::Worktree, &main_branch())
            .unwrap();
        assert_eq!(warned(&l.problems), 1);
    }
    let plain = q.level1(&Source::Worktree, Some(&main_branch())).unwrap();
    assert_eq!(warned(&plain.problems), 0);
}

/// Ids are looked up in batches; each is still marked as itself.
#[test]
fn more_annotated_definitions_than_one_batch_are_all_marked() {
    let ids: Vec<String> = (0..2_100).map(|i| format!("t:n{i:04}")).collect();
    let names: Vec<&str> = ids.iter().map(String::as_str).collect();
    // One file each for some, so that the files take more than one batch too.
    let mut files: Vec<(String, String)> = ids[..200]
        .iter()
        .enumerate()
        .map(|(i, id)| (format!("x/f{i:03}.mini"), format!("type {id}\n")))
        .collect();
    let rest: String = ids[200..].iter().map(|id| format!("type {id}\n")).collect();
    files.push(("x/rest.mini".to_owned(), rest));
    files.push(described(&names, "old"));
    let new = [described(&names, "new")];
    let (_dir, _at, mut index, handle) = two_branches("diff-many-annotated", &files, &new);
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&main_branch(), &Source::Ref("base".to_owned()))
        .unwrap();
    let mut marked: Vec<&str> = d
        .nodes
        .iter()
        .map(|n| n.compare.as_ref().unwrap().id.as_str())
        .collect();
    marked.sort_unstable();
    assert_eq!(marked, names);
}

thread_local! {
    /// Fewer findings listed, fewer bytes of them, and less read for doubts, for this thread's
    /// tests.
    pub(super) static FINDINGS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(super) static VALIDATION_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(super) static VALIDATION_READ: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// Less work for the line diffs of one check, and fewer bytes of stored files loaded after them.
    pub(super) static LINE_WORK: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(super) static LINE_READ: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with `limit` set to `to`.
fn limited<T>(
    limit: &'static std::thread::LocalKey<std::cell::Cell<Option<usize>>>,
    to: usize,
    f: impl FnOnce() -> T,
) -> T {
    limit.with(|l| l.set(Some(to)));
    let out = f();
    limit.with(|l| l.set(None));
    out
}

/// A repository of `files`, indexed, with a call that validates `main`.
fn validating(name: &str, files: &[(String, String)]) -> impl FnMut() -> Validation + use<> {
    let (dir, at) = mini_repo(name, files, "{}");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(&at).unwrap();
    index_mini(&mut index, &handle, &main_branch());
    let mut cache = QueryCache::new();
    move || {
        Query::new(&mut index, &handle, &mut cache)
            .validate(&main_branch(), None)
            .unwrap()
    }
}

/// Ten of each kind of finding: broken files, broken steps, and orphaned annotations, all on ids of
/// their own; and a source file whose name is in every id but the annotations'.
fn ten_of_each() -> Vec<(String, String)> {
    let steps: Vec<String> = (0..10)
        .map(|i| format!(r#"{{ "from": "t:Lost.s{i}", "to": "t:Lost.s{i}" }}"#))
        .collect();
    let flow = format!(
        r#"{{ "flows": [{{ "id": "f", "type": "api", "steps": [{}] }}] }}"#,
        steps.join(", ")
    );
    let ids: Vec<String> = (0..10).map(|i| format!("t:Lost.a{i}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut files: Vec<(String, String)> = (0..10)
        .map(|i| (format!(".arch/flows/bad{i}.arch.json"), "{".to_owned()))
        .collect();
    files.push((".arch/flows/f.arch.json".to_owned(), flow));
    files.push(described(&ids, "d"));
    files.push(("x/a.mini".to_owned(), "type t:A\n".to_owned()));
    // Too large to read, so it is not in the list.
    files.push(("x/Lost.mini".to_owned(), "#".repeat(5 << 20)));
    files
}

fn lengths(v: &Validation) -> [usize; 4] {
    [
        v.files.len(),
        v.steps.len(),
        v.annotations.len(),
        v.missing.len(),
    ]
}

#[test]
fn validate_lists_stop_with_exact_totals() {
    let mut run = validating("validate-cut", &ten_of_each());
    let whole = run();
    assert_eq!(lengths(&whole), [10, 10, 10, 20]);
    assert!(whole.complete);
    let cut = limited(&FINDINGS, 4, &mut run);
    assert_eq!(lengths(&cut), [4, 4, 4, 8]);
    assert_eq!(cut.summary, whole.summary);
    assert_eq!((cut.summary.files, cut.summary.steps), (10, 10));
    assert_eq!(
        (cut.summary.annotations, cut.summary.steps_in_doubt),
        (10, 10)
    );
    assert!(!cut.complete);
    // A list that is exactly full is not cut.
    assert!(limited(&FINDINGS, 10, &mut run).complete);
    // What is listed is the start of the whole list.
    assert_eq!(cut.steps[..], whole.steps[..4]);
    assert_eq!(cut.annotations[..], whole.annotations[..4]);
}

/// What `v` holds by its own strings, as the bound counts them.
fn listed_bytes(v: &Validation) -> usize {
    use std::mem::size_of;
    let string = size_of::<String>();
    let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
    let files = v.files.iter().map(|e| size_of::<FileError>() + e.bytes());
    let steps = v.steps.iter().map(|s| {
        size_of::<BrokenStep>() + s.file.len() + s.flow.len() + text(&s.from) + text(&s.to)
    });
    let annotations = v
        .annotations
        .iter()
        .map(|a| size_of::<OrphanedAnnotation>() + a.file.len() + a.id.len());
    let missing = v.missing.iter().map(|(id, n)| {
        let renamed = n.renamed_to.items.iter();
        let planned = n.planned_by.items.iter();
        string
            + id.len()
            + size_of::<MissingNode>()
            + n.doubt.as_ref().map_or(0, |d| d.path.len())
            + renamed
                .map(|r| size_of::<RenamedTo>() + r.id.len() + r.path.len())
                .sum::<usize>()
            + planned.map(|t| string + t.len()).sum::<usize>()
    });
    let unread = v.unread_sources.items.iter();
    files
        .chain(steps)
        .chain(annotations)
        .chain(missing)
        .sum::<usize>()
        + unread
            .map(|s| size_of::<UnreadSource>() + s.path.len())
            .sum::<usize>()
}

/// The bound counts every string of the report: with exactly what the report holds, all of it is
/// listed, and with one byte less, the last of it is not.
#[test]
fn validate_counts_every_string() {
    let mut files = ten_of_each();
    let plan = r#"{ "id": "T-1", "kind": "ticket", "title": "t", "plan": { "nodes": { "add": ["t:Lost.a3"] } }, "result": null }"#;
    files.push((".arch/tickets/T-1.json".to_owned(), plan.to_owned()));
    let mut run = validating("validate-bytes", &files);
    let whole = run();
    let holds = listed_bytes(&whole);
    assert_eq!(whole.unread_sources.items.len(), 1);
    assert_eq!(limited(&VALIDATION_BYTES, holds, &mut run), whole);
    // The one that is left out is the last, a source file.
    let less = limited(&VALIDATION_BYTES, holds - 1, &mut run);
    assert_eq!(lengths(&less), lengths(&whole));
    let unread = &less.unread_sources;
    assert_eq!((unread.items.len(), unread.total), (0, 1));
}

/// Wherever the bytes run out, a finding is listed with what is known of its ids, or not at all.
#[test]
fn validate_a_cut_keeps_each_findings_doubt() {
    let mut run = validating("validate-cut-doubt", &ten_of_each());
    let whole = run();
    let holds = listed_bytes(&whole);
    let (mut before, mut most) = (0, 0);
    for bytes in (0..holds).step_by(97) {
        let v = limited(&VALIDATION_BYTES, bytes, &mut run);
        assert!(listed_bytes(&v) <= bytes);
        assert_eq!(v.summary, whole.summary);
        let ids = v.steps.iter().flat_map(|s| [&s.from, &s.to]).flatten();
        let ids: Vec<&String> = ids.chain(v.annotations.iter().map(|a| &a.id)).collect();
        for id in &ids {
            assert_eq!(v.missing[*id], whole.missing[*id]);
            assert!(v.missing[*id].doubt.is_some());
        }
        assert_eq!(v.missing.len(), v.steps.len() + v.annotations.len());
        let listed = v.files.len() + ids.len();
        assert!(v.files.len() >= before);
        let sources = v.unread_sources.items.len() as u64 == v.unread_sources.total;
        assert_eq!(v.complete, sources && lengths(&v) == lengths(&whole));
        before = v.files.len();
        most = most.max(listed);
    }
    assert!(most > whole.files.len());
}

/// Broken files take at most half of the room, so that they never hide every step.
#[test]
fn validate_broken_files_leave_room_for_the_rest() {
    let mut files = ten_of_each();
    let bad = (0..300).map(|i| (format!(".arch/flows/more{i:03}.arch.json"), "{".to_owned()));
    files.extend(bad);
    let mut run = validating("validate-half", &files);
    let v = limited(&VALIDATION_BYTES, 40_000, &mut run);
    let held: usize = v
        .files
        .iter()
        .map(|e| std::mem::size_of::<FileError>() + e.bytes())
        .sum();
    assert!(v.files.len() > 50 && held <= 20_000, "{held}");
    assert_eq!(
        (v.summary.files, v.steps.len(), v.annotations.len()),
        (310, 10, 10)
    );
}

#[test]
fn validate_says_when_files_were_left_out() {
    let flow = |id: &str| format!(r#"{{ "flows": [{{ "id": "{id}", "type": "api" }}] }}"#);
    let files = [
        (".arch/flows/a.arch.json".to_owned(), flow("a")),
        (".arch/flows/b.arch.json".to_owned(), flow("b")),
        described(&["t:gone"], "d"),
        (".arch/config.json".to_owned(), "{".to_owned()),
    ];
    let mut run = validating("validate-left-out", &files);
    assert_eq!(run().left_out, 0);
    let mut run = validating("validate-left-out", &files);
    let v = limited(&MEANING_FILES, 2, &mut run);
    assert_eq!((v.left_out, v.complete), (2, false));
    assert!(v.annotations.is_empty());
    // `config.json` is outside that budget.
    assert_eq!(v.summary.files, 1);
    assert!(matches!(
        v.problems.items[0],
        Problem::TooManyFiles { ignored: 2, .. }
    ));
}

/// Past the reading limit, an id that a file not looked at may hold is in doubt, and those files are
/// counted; the ones that match an id are looked at first.
#[test]
fn validate_past_the_reading_budget_is_not_checked() {
    let mut files = one_type_each("same", 200);
    files.push(("z/Lost.mini".to_owned(), "type t:Kept\n".to_owned()));
    files.push(described(&["t:Lost", "t:Gone"], "d"));
    let mut run = validating("validate-reading", &files);
    let doubt = |v: &Validation, id: &str| v.missing[id].doubt.as_ref().map(|d| d.reason);
    let v = run();
    assert_eq!((v.unchecked_sources, v.complete), (0, true));
    assert_eq!((doubt(&v, "t:Lost"), doubt(&v, "t:Gone")), (None, None));
    // One file is enough to pass one byte: the one whose name is in an id.
    let v = limited(&VALIDATION_READ, 1, &mut run);
    assert_eq!((v.unchecked_sources, v.complete), (200, false));
    assert_eq!((doubt(&v, "t:Lost"), doubt(&v, "t:Gone")), (None, None));
    let v = limited(&VALIDATION_READ, 0, &mut run);
    assert_eq!(v.unchecked_sources, 201);
    assert_eq!(doubt(&v, "t:Lost"), Some(DoubtReason::NotChecked));
    assert_eq!(doubt(&v, "t:Gone"), None);
    assert_eq!(v.summary.annotations_in_doubt, 1);
}

/// The same for a file that shares the id's namespace. One that was looked at says more than one that
/// was not, whichever of the two links it is by.
#[test]
fn validate_past_the_reading_budget_doubts_the_namespace() {
    let files = [
        ("x/a.mini".to_owned(), "ns acme\ntype t:acme.A\n".to_owned()),
        described(&["t:acme.Gone"], "d"),
    ];
    let mut run = validating("validate-reading-space", &files);
    let doubt = |v: &Validation| {
        v.missing["t:acme.Gone"]
            .doubt
            .clone()
            .map(|d| (d.reason, d.path))
    };
    assert_eq!(doubt(&run()), None);
    let v = limited(&VALIDATION_READ, 0, &mut run);
    let not_checked = Some((DoubtReason::NotChecked, "x/a.mini".to_owned()));
    assert_eq!(doubt(&v), not_checked);
    let files = [
        ("x/a.mini".to_owned(), "ns acme\noops\n".to_owned()),
        ("y/Gone.mini".to_owned(), "type t:B\n".to_owned()),
        described(&["t:acme.Gone"], "d"),
    ];
    let mut run = validating("validate-reading-both", &files);
    let v = limited(&VALIDATION_READ, 1, &mut run);
    assert_eq!(v.unchecked_sources, 1);
    assert_eq!(
        doubt(&v),
        Some((DoubtReason::Flagged, "x/a.mini".to_owned()))
    );
    // Of those that match nothing, one with no namespace is looked at first.
    let files = [
        ("x/a.mini".to_owned(), "ns other\noops\n".to_owned()),
        ("y/b.mini".to_owned(), "oops\n".to_owned()),
        described(&["t:acme.Gone"], "d"),
    ];
    let mut run = validating("validate-reading-order", &files);
    let v = limited(&VALIDATION_READ, 1, &mut run);
    let unread: Vec<&str> = v.unread_sources.items.iter().map(|f| &*f.path).collect();
    assert_eq!((unread, v.unchecked_sources), (vec!["y/b.mini"], 1));
}

/// A diff that is refused leaves the report without new ids, and it says why.
#[test]
fn renamed_not_compared_when_the_diff_is_refused() {
    let class = |id: &str| format!("type {id} label=T body=c\nfn {id}#m {id} label=m body=m\n");
    let files = [
        ("x/a.mini".to_owned(), class("t:Old")),
        described(&["t:Old"], "d"),
    ];
    let new = [("x/a.mini".to_owned(), class("t:New"))];
    let (_dir, _at, mut index, handle) = two_branches("validate-refused", &files, &new);
    let base = Source::Ref("base".to_owned());
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let whole = q.validate(&main_branch(), Some(&base)).unwrap();
    assert_eq!(whole.renames, Renames::Compared);
    assert_eq!(whole.missing["t:Old"].renamed_to.items[0].id, "t:New");
    let v = with_diff_budget(Some(10), || q.validate(&main_branch(), Some(&base))).unwrap();
    let Renames::NotCompared { message } = &v.renames else {
        panic!("{:?}", v.renames);
    };
    assert!(message.contains("10 bytes"), "{message}");
    assert_eq!(v.summary, whole.summary);
    assert_eq!(v.missing["t:Old"].renamed_to.total, 0);
}

/// Each part of a validation notices a list replaced since the call was prepared.
#[test]
fn a_validation_over_a_replaced_list_starts_again() {
    let files = [
        ("x/a.mini".to_owned(), "type t:A\n".to_owned()),
        described(&["t:Gone"], "d"),
    ];
    let (dir, _at, mut index, handle) =
        two_branches("validate-replaced", &files, &one_type_each("more", 1));
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut index, &handle, &mut cache);
    let pair = Pair {
        compare: q.prepare("refs/heads/main").unwrap(),
        base: None,
    };
    let missing = validate::Missing::find(&mut q, &pair).unwrap().unwrap();
    assert!(validate::validate(&mut q, &pair).unwrap().is_some());
    change(&dir, 1);
    index_mini(q.index, &handle, &main_branch());
    assert!(validate::validate(&mut q, &pair).unwrap().is_none());
    // Also when it moves after the ids were looked up.
    let got = validate::doubt::Doubts::find(&mut q, &pair, &missing.ids);
    assert!(got.unwrap().is_none());
    let inputs = check_inputs(&handle, &main_branch(), None, None).unwrap();
    assert!(check::check(&mut q, &pair, &inputs).unwrap().is_none());
}

/// Each missing id is looked up once however many steps name it, and each stored file is loaded
/// once however many paths hold it.
#[test]
fn a_validation_costs_what_is_there_once() {
    let steps = vec![r#"{ "from": "t:Gone", "to": "t:Also" }"#; 500].join(", ");
    let flow = format!(r#"{{ "flows": [{{ "id": "f", "type": "api", "steps": [{steps}] }}] }}"#);
    let mut files: Vec<(String, String)> = (0..300)
        .map(|i| (format!("p{i}/a.mini"), "type t:A\n".to_owned()))
        .collect();
    files.push((".arch/flows/f.arch.json".to_owned(), flow));
    let mut run = validating("validate-once", &files);
    let loads = || crate::index::query::counters::LOADS.with(std::cell::Cell::get);
    let (ids, files) = (id_lookups(), loads());
    let v = run();
    assert_eq!(v.summary.steps, 500);
    assert_eq!((id_lookups() - ids, loads() - files), (2, 1));
}

thread_local! {
    /// Run once after the walk that looks for files that may hold a missing id.
    static AFTER_WALK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn after_walk() {
    if let Some(f) = AFTER_WALK.with(|f| f.borrow_mut().take()) {
        f();
    }
}

/// A list that moves while the files are looked at starts the call again: the one asked about, and
/// the base, which is only asked for its extensions.
#[test]
fn a_validation_notices_a_list_that_moves_while_it_looks_for_doubts() {
    let files = [
        ("x/a.mini".to_owned(), "type t:A\n".to_owned()),
        ("README.md".to_owned(), "read me\n".to_owned()),
        described(&["t:Gone"], "d"),
    ];
    let (_dir, at, mut index, handle) =
        two_branches("validate-moves", &files, &one_type_each("more", 1));
    let base = Source::Ref("base".to_owned());
    let file = std::fs::read_dir(&at)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
        .unwrap();
    for moved in ["refs/heads/main", "refs/heads/base"] {
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut index, &handle, &mut cache);
        let pair = Pair {
            compare: q.prepare("refs/heads/main").unwrap(),
            base: Some(q.prepare("refs/heads/base").unwrap()),
        };
        let missing = validate::Missing::find(&mut q, &pair).unwrap().unwrap();
        let mut report = || {
            validate::doubt::Doubts::find(&mut q, &pair, &missing.ids)
                .unwrap()
                .is_some()
        };
        assert!(report(), "{moved}");
        let file = file.clone();
        let bump = move || {
            let conn = rusqlite::Connection::open(file).unwrap();
            let sql = "UPDATE refs SET version = version + 100 WHERE name = ?1";
            assert_eq!(conn.execute(sql, [moved]).unwrap(), 1);
        };
        AFTER_WALK.with(|f| *f.borrow_mut() = Some(Box::new(bump)));
        assert!(!report(), "{moved}");
    }
    assert!(
        Query::new(&mut index, &handle, &mut QueryCache::new())
            .validate(&main_branch(), Some(&base))
            .is_ok()
    );
}

/// Each list that is cut makes the report incomplete by itself.
#[test]
fn validate_is_incomplete_when_any_one_list_is_cut() {
    let bad = |n: usize| (format!(".arch/flows/bad{n}.arch.json"), "{".to_owned());
    let steps = |n: usize| {
        let steps = vec![r#"{ "from": "t:x", "to": "t:x" }"#; n].join(", ");
        let text =
            format!(r#"{{ "flows": [{{ "id": "f", "type": "api", "steps": [{steps}] }}] }}"#);
        (".arch/flows/f.arch.json".to_owned(), text)
    };
    let sets = [
        ("files", vec![bad(0), bad(1), bad(2)]),
        ("steps", vec![steps(3)]),
        ("annotations", vec![described(&["t:x", "t:y", "t:z"], "d")]),
    ];
    for (what, files) in sets {
        let mut run = validating(&format!("validate-one-cut-{what}"), &files);
        assert!(limited(&FINDINGS, 3, &mut run).complete, "{what}");
        assert!(!limited(&FINDINGS, 2, &mut run).complete, "{what}");
    }
    // Too large to read, and one more of them than are listed.
    let huge = "#".repeat(5 << 20);
    let mut files = vec![described(&["t:x"], "d")];
    files.extend(one_type_each("x", 1));
    files.extend((0..=MAX_UNREAD_SOURCES).map(|i| (format!("y/f{i:03}.mini"), huge.clone())));
    let v = validating("validate-unread-cut", &files)();
    let unread = &v.unread_sources;
    assert_eq!(unread.items.len(), MAX_UNREAD_SOURCES);
    assert_eq!(
        (unread.total, v.complete),
        (MAX_UNREAD_SOURCES as u64 + 1, false)
    );
}

/// Checks `main` of a repository with ten new types in ten files, none of which its plan names, and
/// ten planned ones that are not there.
fn checking(name: &str) -> impl FnMut() -> Check + use<> {
    let ids: Vec<String> = (0..10).map(|i| format!("\"t:Lost{i}\"")).collect();
    let record = format!(
        r#"{{ "id": "T-1", "kind": "ticket", "title": "t", "result": null,
            "plan": {{ "nodes": {{ "add": [{}] }} }} }}"#,
        ids.join(", ")
    );
    let files = [("a.mini".to_owned(), "type t:A\n".to_owned())];
    let (dir, at) = mini_repo(name, &files, "{}");
    git(&dir, &["branch", "base"]);
    std::fs::create_dir_all(dir.join(".arch/tickets")).unwrap();
    std::fs::write(dir.join(".arch/tickets/T-1.json"), record).unwrap();
    for i in 0..10 {
        std::fs::write(dir.join(format!("n{i}.mini")), format!("type t:N{i}\n")).unwrap();
    }
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "ten"]);
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let inputs = check_inputs(&handle, &main_branch(), Some("base"), Some("T-1")).unwrap();
    let BaseCommit::Found { commit } = &inputs.base else {
        panic!("{inputs:?}")
    };
    let mut index = Index::open(&at).unwrap();
    index_mini(
        &mut index,
        &handle,
        &Source::Commit(commit.parse().unwrap()),
    );
    index_mini(&mut index, &handle, &main_branch());
    let mut cache = QueryCache::new();
    move || {
        Query::new(&mut index, &handle, &mut cache)
            .check(&main_branch(), &inputs)
            .unwrap()
    }
}

#[test]
fn check_lists_stop_with_exact_totals() {
    let mut run = checking("check-cut");
    let whole = run();
    assert!(whole.complete, "{whole:?}");
    assert_eq!((whole.summary.not_built, whole.summary.unplanned), (10, 10));
    let cut = limited(&FINDINGS, 4, &mut run);
    assert_eq!((cut.plan.items.len(), cut.unplanned.items.len()), (4, 4));
    assert_eq!(cut.summary, whole.summary);
    assert_eq!((cut.plan.total, cut.unplanned.total), (10, 10));
    assert!(!cut.complete);
    assert_eq!(cut.plan.items[..], whole.plan.items[..4]);
    // The plan comes first when there is no room for everything.
    let entry = std::mem::size_of::<PlanEntry>() + "t:Lost0".len();
    let tight = limited(&VALIDATION_BYTES, 10 * entry, &mut run);
    assert_eq!(tight.plan.items.len(), 10);
    assert!(tight.unplanned.items.is_empty() && !tight.complete);
    assert_eq!(tight.summary, whole.summary);
}

/// Nothing is known of what changed, so no entry is built or not built, and nothing reads as clean.
#[test]
fn check_with_a_refused_diff_is_not_clean() {
    let mut run = checking("check-refused");
    let refused = limited(&diff::tests::BUDGET, 1, &mut run);
    assert!(
        matches!(&refused.comparison, Comparison::NotCompared { message } if message.contains("diff")),
        "{:?}",
        refused.comparison
    );
    assert_eq!((refused.summary.unsure, refused.plan.total), (10, 10));
    assert_eq!((refused.unplanned.total, refused.unassigned), (0, None));
    assert!(!refused.complete);
}

/// A record past what one snapshot reads is not said to be missing.
#[test]
fn check_with_a_record_that_was_not_read_says_so() {
    let c = limited(&MEANING_FILES, 0, || checking("check-not-read")());
    assert_eq!((c.ticket, c.complete), (TicketState::NotRead, false));
    // `system.json` too.
    assert_eq!(c.validation.left_out, 2);
}

/// A planned id that nothing has is not known to be nowhere when a file was not looked at.
#[test]
fn check_that_did_not_look_at_every_file_is_not_complete() {
    let mut run = checking("check-unchecked");
    let c = limited(&VALIDATION_READ, 0, &mut run);
    assert_eq!((c.unchecked_sources, c.complete), (11, false));
    assert_eq!(c.summary, run().summary);
}

/// Checks a branch that made each of `files` (path, text) into the text after it.
fn line_check(name: &str, files: &[(String, String, String)]) -> impl FnMut() -> Check + use<> {
    let side = |new: bool| -> Vec<(String, String)> {
        let text = |(path, a, b): &(String, String, String)| {
            (path.clone(), if new { b } else { a }.clone())
        };
        files.iter().map(text).collect()
    };
    let (_dir, _at, mut index, handle) = two_branches(name, &side(false), &side(true));
    let inputs = check_inputs(&handle, &main_branch(), Some("base"), None).unwrap();
    let BaseCommit::Found { commit } = &inputs.base else {
        panic!("{inputs:?}")
    };
    let base = Source::Commit(commit.parse().unwrap());
    index_mini(&mut index, &handle, &base);
    let mut cache = QueryCache::new();
    move || {
        Query::new(&mut index, &handle, &mut cache)
            .check(&main_branch(), &inputs)
            .unwrap()
    }
}

/// A file with one type whose line is edited, and one whose code changes.
fn edited(path: &str) -> (String, String, String) {
    let text = |edit: &str, body: &str| {
        format!("type t:{path}.Same edit={edit}\n\n\nfn t:{path}.code body={body}\n")
    };
    (format!("{path}.mini"), text("1", "1"), text("2", "2"))
}

/// The files whose lines were not compared, with why.
fn left_out(c: &Check) -> Vec<(&str, LineGap)> {
    let files = c.not_by_line.items.iter();
    files.map(|f| (f.path.as_str(), f.reason)).collect()
}

/// Work for `n` files such as [`edited`] makes: each takes a little over 75,000.
fn work_for(n: usize) -> usize {
    n * 75_000 + 10_000
}

/// What the lists say of code that changed, and not of lines.
fn code_changes(c: &Check) -> Vec<&NodeDiff> {
    let each = c.unplanned.items.iter().filter_map(|u| match &u.changed {
        Changed::Node { node, .. } => Some(&**node),
        _ => None,
    });
    each.collect()
}

#[test]
fn check_work_limit_lists_the_files_left_out() {
    let files: Vec<_> = ["a", "b", "c", "d"].map(edited).into();
    let mut run = line_check("lines-limit", &files);
    let whole = run();
    assert_eq!((whole.lines, whole.complete), (LineCheck::Compared, true));
    assert_eq!(whole.summary.unplanned_touched, 4);
    let c = limited(&LINE_WORK, work_for(2), &mut run);
    let reason = LineGap::WorkLimit;
    assert_eq!(left_out(&c), [("c.mini", reason), ("d.mini", reason)]);
    assert_eq!((c.lines, c.complete), (LineCheck::Partly, false));
    assert_eq!((c.summary.not_by_line, c.not_by_line.total), (2, 2));
    assert_eq!(c.summary.unplanned_touched, 2);
    // No change to the code is lost.
    assert_eq!(code_changes(&whole).len(), 4);
    assert_eq!(code_changes(&c), code_changes(&whole));
    let none = limited(&LINE_WORK, 0, &mut run);
    assert_eq!(
        (none.summary.not_by_line, none.lines),
        (4, LineCheck::Partly)
    );
    assert_eq!(code_changes(&none), code_changes(&whole));
}

/// One file that does not fit does not keep the next from being compared.
#[test]
fn check_work_limit_costly_file_does_not_stop_the_next() {
    let mut files = vec![edited("a"), edited("b"), edited("c")];
    let padding = "# padding\n".repeat(5_000);
    files[1].1 += &padding;
    files[1].2 += &padding;
    // Reading `b` alone takes 200,000.
    let mut run = line_check("lines-limit-costly", &files);
    let c = limited(&LINE_WORK, work_for(3), &mut run);
    assert_eq!(left_out(&c), [("b.mini", LineGap::WorkLimit)]);
    assert_eq!(c.summary.unplanned_touched, 2);
}

/// Each stage is paid for: what fits for reading does not have to for the search, nor what fits for
/// that for moving the hunks.
#[test]
fn check_work_limit_counts_each_stage() {
    // 300 lines on each side, every third one edited: 600 bytes a side to read, 600 lines from the first
    // edit to the last to search, and 100 hunks to move.
    let text = |edit: &str| format!("{edit}\n\n\n").repeat(100);
    let files = [("a.mini".to_owned(), text("a"), text("b"))];
    let mut run = line_check("lines-limit-stages", &files);
    let reading = 75_000 + 2 * 2 * text("a").len();
    let numbering = 25 * 600 + 20 * 400;
    let search = 256 * (298 + 298);
    let tidy = 100 * 600 / 16;
    let enough = reading + numbering + search + tidy;
    assert!(limited(&LINE_WORK, enough, &mut run).complete);
    for less in [
        enough - 1,
        enough - tidy - 1,
        reading + numbering - 1,
        reading - 1,
    ] {
        let c = limited(&LINE_WORK, less, &mut run);
        assert_eq!(left_out(&c), [("a.mini", LineGap::WorkLimit)], "{less}");
    }
}

/// Files the limit for one file refuses do not use up what the others need.
#[test]
fn check_work_limit_is_not_used_up_by_a_refused_file() {
    // A million lines between the first edit and the last: more than one line diff may search.
    let long = |edit: &str| format!("{edit}{}{edit}", "\n".repeat(500_000));
    let costly = |path: &str| (format!("{path}.mini"), long("a"), long("b"));
    let mut files: Vec<_> = ["a", "b", "c"].map(costly).into();
    files.push(edited("d"));
    let mut run = line_check("lines-limit-refused", &files);
    let c = limited(&LINE_WORK, 3 * 47_100_000 + work_for(1), &mut run);
    let reason = LineGap::TooCostly;
    let want = [("a.mini", reason), ("b.mini", reason), ("c.mini", reason)];
    assert_eq!(left_out(&c), want);
    assert_eq!((c.summary.unplanned_touched, c.complete), (1, false));
}

/// One large file at many paths is read for each, and paid for each time.
#[test]
fn check_work_limit_many_names_of_one_file() {
    let big = "# padding\n".repeat(2_000);
    let name = |i: usize| (format!("f{i:02}.mini"), big.clone(), format!("{big}#\n"));
    let files: Vec<_> = (0..20).map(name).collect();
    let mut run = line_check("lines-limit-names", &files);
    // Each takes 75,000, twice its 40,002 bytes and 25 times its 4,001 lines, and nothing to search.
    let c = limited(&LINE_WORK, 5 * 256_000, &mut run);
    assert_eq!(c.summary.not_by_line, 15);
}

/// The stored files loaded to find whose lines they are have a limit too.
#[test]
fn check_stops_loading_stored_files_for_lines() {
    let files: Vec<_> = ["a", "b", "c"].map(edited).into();
    let mut run = line_check("lines-read", &files);
    let whole = run();
    let c = limited(&LINE_READ, 1, &mut run);
    let reason = LineGap::WorkLimit;
    assert_eq!(left_out(&c), [("b.mini", reason), ("c.mini", reason)]);
    assert_eq!((c.lines, c.complete), (LineCheck::Partly, false));
    assert_eq!(code_changes(&c), code_changes(&whole));
}

/// However many comments were edited, they never take the place of a change to the code.
#[test]
fn check_lists_touched_definitions_last() {
    let files: Vec<_> = ["a", "b", "c", "d"].map(edited).into();
    let mut run = line_check("lines-last", &files);
    let whole = run();
    assert_eq!((whole.unplanned.total, whole.summary.unplanned), (8, 8));
    let cut = limited(&FINDINGS, 5, &mut run);
    assert_eq!(cut.unplanned.items[..], whole.unplanned.items[..5]);
    assert_eq!(code_changes(&cut).len(), 4);
    assert_eq!((cut.summary, cut.complete), (whole.summary, false));
    let few = limited(&FINDINGS, 3, &mut run);
    assert_eq!(few.unplanned.items[..], whole.unplanned.items[..3]);
    assert_eq!((few.unplanned.total, few.summary), (8, whole.summary));
    // Nor where one would still fit and the next change to the code does not.
    for bytes in (0..4_000).step_by(100) {
        let cut = limited(&VALIDATION_BYTES, bytes, &mut run);
        let listed = &cut.unplanned.items[..];
        assert_eq!(listed, &whole.unplanned.items[..listed.len()], "{bytes}");
    }
}

/// Files are taken 64 at a time: none past the first is forgotten, and what is left to load is one
/// amount for all of them.
#[test]
fn check_compares_more_files_than_one_batch() {
    let files: Vec<_> = (0..130).map(|i| edited(&format!("f{i:03}"))).collect();
    let mut run = line_check("lines-batches", &files);
    let whole = run();
    assert_eq!((whole.lines, whole.complete), (LineCheck::Compared, true));
    assert_eq!(whole.summary.unplanned_touched, 130);
    let c = limited(&LINE_READ, 1, &mut run);
    assert_eq!(
        (c.summary.unplanned_touched, c.summary.not_by_line),
        (1, 129)
    );
}

/// Blank lines cost more than their size says, as the library reads them many times.
#[test]
fn check_work_limit_counts_blank_bytes() {
    let text = |line: &str| format!("{}\n", line.repeat(1_000)).repeat(3);
    let file = |line: &str| [("a.mini".to_owned(), text(line), text(line) + "x\n")];
    let limit = 75_000 + 2 * 6_008 + 25 * 7;
    for (name, line, blank) in [
        ("lines-limit-plain", "#", 0),
        ("lines-limit-feeds", "\u{c}", 6_006),
        ("lines-limit-returns", "\r", 6_006),
        ("lines-limit-spaces", " ", 6_006),
        ("lines-limit-tabs", "\t", 6_006),
    ] {
        let mut run = line_check(name, &file(line));
        let enough = limit + 20 * blank;
        assert!(limited(&LINE_WORK, enough, &mut run).complete, "{name}");
        assert!(
            !limited(&LINE_WORK, enough - 1, &mut run).complete,
            "{name}"
        );
    }
}

/// Many edits deep inside many definitions: each step out from one is counted.
#[test]
fn check_counts_the_steps_out_of_nested_definitions() {
    let nested = |path: &str| {
        let mut text = String::from("type t:0 end=900\n");
        for i in 1..100 {
            text += &format!("type t:{i} t:{} end=900\n", i - 1);
        }
        let edits = |edit: &str| text.clone() + &format!("# {edit}\n#\n").repeat(100);
        (format!("{path}.mini"), edits("a"), edits("b"))
    };
    let mut run = line_check("lines-steps", &[nested("a"), edited("b")]);
    assert!(run().complete);
    // 100 edits, two sides, 99 steps each: 158,400 bytes, far more than the files.
    let c = limited(&LINE_READ, 150_000, &mut run);
    assert_eq!(left_out(&c), [("b.mini", LineGap::WorkLimit)]);
    assert!(limited(&LINE_READ, 400_000, &mut run).complete);
}
