//! The callers of a definition: the files that call its name, found through the stored names,
//! searched a page at a time.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;

use arch_core::extract::PackRegistry;
use arch_core::index::{Callers, CallersAfter, CheckOutcome, FilesCalling, Index, IndexOptions};
use support::index::{branch, folder, index_with, is_rebuilt, open, raw, settled};
use support::link::registry;
use support::{commit_all, git, init, write};

const MAIN: &str = "refs/heads/main";

/// The definitions called: `t:B` with `go` and `stop`.
const CALLEE: &str = "type t:B B pub 3\n\
                      fn t:B#go go pub 3 go() parent=t:B\n\
                      fn t:B#stop stop pub 3 stop() parent=t:B\n";

/// A file with one function, `t:<name>#run`, that makes `calls`.
fn caller(name: &str, calls: &[&str]) -> String {
    let end = calls.len() + 2;
    let mut text = format!(
        "type t:{name} {name} pub {end}\nfn t:{name}#run run pub {end} run() parent=t:{name}\n"
    );
    for call in calls {
        text.push_str(&format!("call 1 {call}\n"));
    }
    text
}

/// `n` files that call `t:B#go`, `f000.lnk` on.
fn many(n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let text = caller(&format!("F{i:03}"), &["go 0 type=t:B"]);
            (format!("f{i:03}.lnk"), text)
        })
        .collect()
}

fn with_callee(mut files: Vec<(String, String)>) -> Vec<(String, String)> {
    files.push(("b.lnk".to_owned(), CALLEE.to_owned()));
    files
}

struct Fixture {
    dir: PathBuf,
    at: PathBuf,
    registry: PackRegistry,
}

/// A repository with `files` on `main`, indexed.
fn fixture(name: &str, files: &[(String, String)]) -> Fixture {
    let dir = init(name);
    for (path, text) in files {
        write(&dir, path, text);
    }
    commit_all(&dir, "base");
    let out = Fixture {
        dir,
        at: folder(name),
        registry: registry(1),
    };
    out.index("main");
    out
}

impl Fixture {
    fn index(&self, name: &str) {
        let mut idx = Index::open(&self.at).unwrap();
        index_with(&mut idx, &open(&self.dir), &branch(name), &self.registry);
    }

    fn open(&self, options: IndexOptions) -> Index {
        Index::open_with(&self.at, options).unwrap()
    }

    fn page(&self, idx: &mut Index, id: &str, after: Option<&CallersAfter>) -> Callers {
        idx.callers(&self.registry, MAIN, id, after)
            .expect("search the callers")
            .expect("the list holds the id")
    }

    /// Every page, up to `most` of them.
    fn pages(&self, idx: &mut Index, id: &str, most: usize) -> Vec<Callers> {
        let mut out = vec![self.page(idx, id, None)];
        while let Some(after) = out.last().unwrap().next.clone() {
            assert!(out.len() < most, "the pages do not end");
            out.push(self.page(idx, id, Some(&after)));
        }
        out
    }
}

/// The paths of the callers, in the order given.
fn paths(callers: &Callers) -> Vec<&str> {
    callers.callers.iter().map(|c| &*c.path).collect()
}

fn files_of(page: &FilesCalling) -> Vec<&str> {
    page.files.iter().map(|f| f.path.as_str()).collect()
}

/// The hash the index stores a label under, read from the only file that has one name.
fn only_hash(at: &std::path::Path, path: &str) -> i64 {
    raw(at)
        .query_row(
            "SELECT n.h FROM call_names n JOIN ref_files f ON f.blob_id = n.blob_id WHERE f.path = ?1",
            [path],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn callers_come_from_every_file_that_calls_it() {
    let f = fixture(
        "callers-all",
        &with_callee(vec![
            (
                "a.lnk".into(),
                caller("A", &["go 0 type=t:B", "stop 0 type=t:B", "go 0 type=t:B"]),
            ),
            ("z/test.lnk".into(), caller("T", &["go 0"])),
            // The name, but not the definition.
            ("other.lnk".into(), caller("O", &["go 0 type=t:Nowhere"])),
            ("quiet.lnk".into(), caller("Q", &["stop 0 type=t:B"])),
            ("broken.lnk".into(), "boom\n".into()),
        ]),
    );
    let mut idx = f.open(IndexOptions::default());
    let found = f.page(&mut idx, "t:B#go", None);
    let seen: Vec<_> = found
        .callers
        .iter()
        .map(|c| {
            let lines = (c.resolved_lines.clone(), c.guessed_lines.clone());
            (&*c.path, c.from.as_str(), lines)
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("a.lnk", "t:A#run", (vec![2, 4], vec![])),
            ("z/test.lnk", "t:T#run", (vec![], vec![2])),
        ]
    );
    assert_eq!((found.files_searched, found.files_cut), (3, 0));
    assert_eq!((found.files_left, found.files_left_or_more), (0, false));
    assert!(found.next.is_none() && !found.not_callable && !found.list_changed);

    let calling = idx.files_calling(MAIN, "go", None).unwrap().unwrap();
    assert_eq!(files_of(&calling), ["a.lnk", "other.lnk", "z/test.lnk"]);
    assert!(calling.next.is_none() && calling.files_left == 0);

    let quiet = f.page(&mut idx, "t:A#run", None);
    assert_eq!((quiet.callers.len(), quiet.files_searched), (0, 0));
    assert!(f.page(&mut idx, "t:B", None).not_callable);
    let mut ask = |list, id| idx.callers(&f.registry, list, id, None).unwrap();
    assert_eq!(ask(MAIN, "t:Nowhere"), None);
    assert_eq!(ask("refs/heads/nope", "t:B#go"), None);
    assert_eq!(
        idx.files_calling("refs/heads/nope", "go", None).unwrap(),
        None
    );
}

#[test]
fn another_lists_files_are_not_searched() {
    let f = fixture("callers-lists", &with_callee(many(2)));
    git(&f.dir, &["checkout", "-q", "-b", "other"]);
    write(
        &f.dir,
        "f000.lnk",
        caller("F000", &["go 0 type=t:B", "idle 0"]),
    );
    write(&f.dir, "g.lnk", caller("G", &["go 0 type=t:B"]));
    commit_all(&f.dir, "other");
    f.index("other");
    let mut idx = f.open(IndexOptions::default());
    let main = f.page(&mut idx, "t:B#go", None);
    assert_eq!(paths(&main), ["f000.lnk", "f001.lnk"]);
    assert_eq!(main.files_searched, 2);
    let other = idx
        .callers(&f.registry, "refs/heads/other", "t:B#go", None)
        .unwrap()
        .unwrap();
    assert_eq!(paths(&other), ["f000.lnk", "f001.lnk", "g.lnk"]);
}

#[test]
fn a_file_at_many_paths_gives_one() {
    let same = caller("A", &["go 0 type=t:B"]);
    let files = ["y.lnk", "x.lnk", "w.lnk"].map(|p| (p.to_owned(), same.clone()));
    let f = fixture("callers-paths", &with_callee(files.to_vec()));
    let mut idx = f.open(IndexOptions::default());
    let found = f.page(&mut idx, "t:B#go", None);
    assert_eq!(paths(&found), ["w.lnk"]);
    assert!(found.callers[0].more_paths);
    let calling = idx.files_calling(MAIN, "go", None).unwrap().unwrap();
    assert_eq!(files_of(&calling), ["w.lnk"]);
    assert!(calling.files[0].more_paths);
}

#[test]
fn a_page_ends_after_its_files() {
    let f = fixture("callers-pages", &with_callee(many(7)));
    let mut idx = f.open(IndexOptions::default().with_page_files(3));
    let pages = f.pages(&mut idx, "t:B#go", 9);
    let shape: Vec<_> = pages
        .iter()
        .map(|p| {
            (
                p.callers.len(),
                p.files_searched,
                p.files_left,
                p.files_left_or_more,
            )
        })
        .collect();
    assert_eq!(
        shape,
        [(3, 3, 4, false), (3, 3, 1, false), (1, 1, 0, false)]
    );
    let all: BTreeSet<&str> = pages.iter().flat_map(paths).collect();
    assert_eq!(all.len(), 7);

    // The same through `files_calling`.
    let mut after = None;
    let mut files = Vec::new();
    for left in [4, 1, 0] {
        let page = idx
            .files_calling(MAIN, "go", after.as_ref())
            .unwrap()
            .unwrap();
        files.extend(page.files.iter().map(|f| f.path.clone()));
        assert_eq!(page.files_left, left);
        after = page.next;
    }
    assert!(after.is_none());
    assert_eq!(
        files.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        all
    );

    // A page that ends with the last file says that nothing is left.
    let mut idx = f.open(IndexOptions::default().with_page_files(7));
    assert!(f.page(&mut idx, "t:B#go", None).next.is_none());
}

#[test]
fn a_page_that_goes_on_from_something_else_is_refused() {
    let f = fixture("callers-changed", &with_callee(many(4)));
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let first = f.page(&mut idx, "t:B#go", None);
    let after = first.next.expect("two files are left");
    // Another id, another list, and a name rather than an id.
    git(&f.dir, &["branch", "same"]);
    f.index("same");
    assert!(f.page(&mut idx, "t:B#stop", Some(&after)).list_changed);
    let same = idx.callers(&f.registry, "refs/heads/same", "t:B#go", Some(&after));
    assert!(same.unwrap().unwrap().list_changed);
    let named = idx.files_calling(MAIN, "t:B#go", Some(&after));
    assert!(named.unwrap().unwrap().list_changed);
    // The list itself, unchanged, goes on.
    f.index("main");
    assert_eq!(f.page(&mut idx, "t:B#go", Some(&after)).callers.len(), 2);
    // Then it changes.
    write(&f.dir, "f003.lnk", caller("F003", &["idle 0"]));
    commit_all(&f.dir, "change");
    f.index("main");
    let changed = f.page(&mut idx, "t:B#go", Some(&after));
    assert!(changed.list_changed && changed.next.is_none() && changed.callers.is_empty());
}

#[test]
fn a_page_from_another_generation_is_refused() {
    let f = fixture("callers-generation", &with_callee(many(4)));
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let after = f.page(&mut idx, "t:B#go", None).next.unwrap();
    drop(idx);
    // The same list at the same version in a new generation.
    raw(&f.at)
        .execute("UPDATE defs SET signature = 'changed'", [])
        .unwrap();
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let result = settled(|| idx.callers(&f.registry, MAIN, "t:B#go", None));
    assert!(is_rebuilt(&result), "{result:?}");
    f.index("main");
    let version: i64 = raw(&f.at)
        .query_row("SELECT version FROM refs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1, "the versions start again");
    assert!(f.page(&mut idx, "t:B#go", Some(&after)).list_changed);
}

#[test]
fn a_page_from_an_index_made_again_is_refused() {
    let f = fixture("callers-made-again", &with_callee(many(4)));
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let after = f.page(&mut idx, "t:B#go", None).next.unwrap();
    let before = idx.generation();
    drop(idx);
    // With its folder removed, generations and versions both start again.
    std::fs::remove_dir_all(&f.at).unwrap();
    write(&f.dir, "f000.lnk", caller("F000", &["idle 0"]));
    commit_all(&f.dir, "change");
    f.index("main");
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    assert_eq!(idx.generation(), before);
    assert!(f.page(&mut idx, "t:B#go", Some(&after)).list_changed);
}

#[test]
fn rows_of_other_lists_are_counted() {
    // 30 files of another list come before the two of `main`.
    let name = "callers-rows";
    let dir = init(name);
    for (path, text) in with_callee(many(30)) {
        write(&dir, &path, text);
    }
    commit_all(&dir, "other");
    git(&dir, &["branch", "-m", "other"]);
    git(&dir, &["checkout", "-q", "--orphan", "main"]);
    git(&dir, &["rm", "-rfq", "."]);
    write(&dir, "b.lnk", CALLEE);
    for n in ["Y", "Z"] {
        write(&dir, &format!("{n}.lnk"), caller(n, &["go 0 type=t:B"]));
    }
    commit_all(&dir, "main");
    let f = Fixture {
        dir,
        at: folder(name),
        registry: registry(1),
    };
    f.index("other");
    f.index("main");
    let mut idx = f.open(IndexOptions::default().with_page_rows(10));
    let pages = f.pages(&mut idx, "t:B#go", 9);
    // Pages move on over rows that are not the list's, and say that more can be left.
    let shape: Vec<_> = pages
        .iter()
        .map(|p| (p.files_searched, p.files_left, p.files_left_or_more))
        .collect();
    assert_eq!(
        shape,
        [(0, 0, true), (0, 0, true), (0, 2, false), (2, 0, false)]
    );
    assert_eq!(paths(&pages[3]), ["Y.lnk", "Z.lnk"]);
    // The same through `files_calling`.
    let first = idx.files_calling(MAIN, "go", None).unwrap().unwrap();
    assert!(first.files.is_empty() && first.files_left_or_more && first.next.is_some());
}

#[test]
fn more_files_than_are_read_at_once_are_all_found() {
    let f = fixture("callers-refill", &with_callee(many(1_100)));
    let mut idx = f.open(IndexOptions::default());
    let pages = f.pages(&mut idx, "t:B#go", 9);
    let shape: Vec<_> = pages
        .iter()
        .map(|p| (p.callers.len(), p.files_left))
        .collect();
    assert_eq!(shape, [(1_000, 100), (100, 0)]);
}

#[test]
fn callers_past_the_budget_end_the_page() {
    let f = fixture("callers-budget", &with_callee(many(5)));
    for options in [
        IndexOptions::default().with_page_callers(2, u64::MAX),
        // About 300 bytes a caller.
        IndexOptions::default().with_page_callers(usize::MAX, 400),
    ] {
        let mut idx = f.open(options);
        let pages = f.pages(&mut idx, "t:B#go", 9);
        let sizes: Vec<_> = pages.iter().map(|p| p.callers.len()).collect();
        assert_eq!(sizes, [2, 2, 1]);
        assert_eq!(pages[0].files_left, 3);
    }
}

#[test]
fn callers_of_an_id_declared_many_times() {
    let declared = |n: usize| {
        let mut files: Vec<(String, String)> = (0..n)
            .map(|i| {
                let text = format!("fn t:x x pub 1 x{i}()\n");
                (format!("d{i:02}.lnk"), text)
            })
            .collect();
        // The rules of the test pack find nothing by a name this many share.
        files.push(("a.lnk".into(), caller("A", &["x 0"])));
        files
    };
    let f = fixture("callers-declared-64", &declared(64));
    let found = f.page(&mut f.open(IndexOptions::default()), "t:x", None);
    assert!(!found.too_many_declarations);
    assert_eq!(found.files_searched, 1);
    let f = fixture("callers-declared-65", &declared(65));
    let found = f.page(&mut f.open(IndexOptions::default()), "t:x", None);
    assert!(found.too_many_declarations && found.next.is_none());
    assert_eq!(found.files_searched, 0);
    // So is reading more text of them than a join may hold.
    let f = fixture("callers-declared-large", &declared(3));
    let mut idx = f.open(IndexOptions::default().with_join_held_bytes(1));
    assert!(f.page(&mut idx, "t:x", None).too_many_declarations);
}

#[test]
fn an_id_with_two_labels_is_found_by_both() {
    let f = fixture(
        "callers-labels",
        &[
            (
                "one.lnk".into(),
                "type t:B B pub 2\nfn t:B#x one pub 2 x() parent=t:B\n".into(),
            ),
            (
                "two.lnk".into(),
                "type t:B B pub 2\nfn t:B#x two pub 2 x() parent=t:B\n".into(),
            ),
            ("a.lnk".into(), caller("A", &["one 0 type=t:B"])),
            ("c.lnk".into(), caller("C", &["two 0 type=t:B"])),
            (
                "e.lnk".into(),
                caller("E", &["two 0 type=t:B", "one 0 type=t:B"]),
            ),
        ],
    );
    let mut idx = f.open(IndexOptions::default());
    let found = f.page(&mut idx, "t:B#x", None);
    assert_eq!(paths(&found), ["a.lnk", "c.lnk", "e.lnk"]);
    assert_eq!(found.files_searched, 3);
}

#[test]
fn a_page_shares_the_join_limits() {
    // Every file looks up `t:B` and its `go`: once for the page, not once a file.
    let mut files = with_callee(many(6));
    // And one that would use up any number of lookups.
    files.push(("spin.lnk".into(), caller("S", &["go 0 type=t:B", "spin 0"])));
    files.push(("f9.lnk".into(), caller("F9", &["spin 0", "go 0 type=t:B"])));
    files.push(("s.lnk".into(), "fn t:spin spin pub 1 spin()\n".into()));
    let f = fixture("callers-shared", &files);
    let mut idx = f.open(IndexOptions::default().with_join_lookups(50));
    let found = f.pages(&mut idx, "t:B#go", 9);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].callers.len(), found[0].files_cut), (8, 0));
    // The two that spin are cut, each on a page of its own, and the pages end.
    let spun = f.pages(&mut idx, "t:spin", 9);
    let shape: Vec<_> = spun
        .iter()
        .map(|p| (p.files_searched, p.files_cut))
        .collect();
    assert_eq!(shape, [(1, 1), (1, 1)]);
}

#[test]
fn a_file_that_does_not_fit_goes_to_the_next_page() {
    // Joining each file works through 5 MB of keys: one fits in 8 MiB, two do not.
    let mut files: Vec<(String, String)> = (0..3)
        .map(|i| {
            (
                format!("f{i}.lnk"),
                caller(&format!("F{i}"), &["longkeys 0"]),
            )
        })
        .collect();
    files.push(("k.lnk".into(), "fn t:k longkeys pub 1 k()\n".into()));
    let f = fixture("callers-next-page", &files);
    let mut idx = f.open(IndexOptions::default().with_join_work_bytes(8 << 20));
    let pages = f.pages(&mut idx, "t:k", 9);
    let shape: Vec<_> = pages
        .iter()
        .map(|p| (p.files_searched, p.files_left, p.files_cut))
        .collect();
    assert_eq!(shape, [(1, 2, 0), (1, 1, 0), (1, 0, 0)]);
}

#[test]
fn candidate_bytes_end_a_page() {
    let long = |i: usize| {
        let mut text = caller(&format!("F{i}"), &["go 0 type=t:B"]);
        text.push_str(&format!("oops {}\n", "x".repeat(100_000)));
        (format!("f{i}.lnk"), text)
    };
    let f = fixture("callers-bytes", &with_callee((0..5).map(long).collect()));
    // Room for two files besides the first of a page.
    let mut idx = f.open(IndexOptions::default().with_join_held_bytes(250_000));
    let pages = f.pages(&mut idx, "t:B#go", 9);
    let shape: Vec<_> = pages
        .iter()
        .map(|p| (p.callers.len(), p.files_searched, p.files_left, p.files_cut))
        .collect();
    assert_eq!(shape, [(3, 3, 2, 0), (2, 2, 0, 0)]);
}

#[test]
fn a_wide_lookup_cuts_only_its_file() {
    let mut wide = String::from("type t:W W pub 100\n");
    for i in 0..70 {
        wide.push_str(&format!("fn t:W#go{i:02} go pub 100 go() parent=t:W\n"));
    }
    let f = fixture(
        "callers-wide",
        &with_callee(vec![
            ("a.lnk".into(), caller("A", &["go 0 type=t:B"])),
            (
                "c.lnk".into(),
                caller("C", &["go 0 type=t:B", "go 0 type=t:W"]),
            ),
            (
                "d.lnk".into(),
                caller("D", &["go 0 type=t:W", "go 0 type=t:B"]),
            ),
            ("e.lnk".into(), caller("E", &["go 0 type=t:B"])),
            ("w.lnk".into(), wide),
        ]),
    );
    let found = f.page(&mut f.open(IndexOptions::default()), "t:B#go", None);
    // What was joined before the lookup is kept, and the files after it are searched.
    assert_eq!(paths(&found), ["a.lnk", "c.lnk", "e.lnk"]);
    assert_eq!((found.files_searched, found.files_cut), (4, 2));
    assert!(found.next.is_none());
}

#[test]
fn calls_of_other_names_are_charged() {
    // 300 calls with names of 10,000 bytes that are not looked for: 3 MB read to say so.
    let idle: Vec<String> = (0..300)
        .map(|i| format!("idle{}{i:04} 0", "n".repeat(10_000)))
        .collect();
    let mut calls: Vec<&str> = idle.iter().map(String::as_str).collect();
    calls.push("go 0 type=t:B");
    let f = fixture(
        "callers-other-names",
        &with_callee(vec![
            ("a.lnk".into(), caller("A", &["go 0 type=t:B"])),
            ("c.lnk".into(), caller("C", &calls)),
        ]),
    );
    let whole = f.page(&mut f.open(IndexOptions::default()), "t:B#go", None);
    assert_eq!((whole.callers.len(), whole.files_cut), (2, 0));
    let mut idx = f.open(IndexOptions::default().with_join_work_bytes(1 << 20));
    let pages = f.pages(&mut idx, "t:B#go", 9);
    let shape: Vec<_> = pages
        .iter()
        .map(|p| (p.callers.len(), p.files_cut))
        .collect();
    assert_eq!(shape, [(1, 0), (0, 1)]);
}

#[test]
fn setting_up_a_linker_is_charged() {
    let mut text = caller("C", &["go 0 type=t:B"]);
    for i in 0..300 {
        text.push_str(&format!("import {}{i} \n", "n".repeat(10_000)));
    }
    let f = fixture("callers-setup", &with_callee(vec![("c.lnk".into(), text)]));
    let mut idx = f.open(IndexOptions::default().with_join_work_bytes(1 << 20));
    let found = f.page(&mut idx, "t:B#go", None);
    assert_eq!((found.callers.len(), found.files_cut), (0, 1));
    assert!(found.next.is_none());
}

#[test]
fn a_file_that_cannot_be_joined_is_said_to_be_cut() {
    // The toy pack stores names and joins nothing; and a newer pack did not store the file.
    let f = fixture(
        "callers-unjoined",
        &with_callee(vec![
            ("a.lnk".into(), caller("A", &["go 0 type=t:B"])),
            ("c.toy".into(), caller("C", &["go 0 type=t:B"])),
        ]),
    );
    let mut idx = f.open(IndexOptions::default());
    let found = f.page(&mut idx, "t:B#go", None);
    assert_eq!(paths(&found), ["a.lnk"]);
    assert_eq!((found.files_searched, found.files_cut), (2, 1));
    let newer = registry(2);
    let found = idx.callers(&newer, MAIN, "t:B#go", None).unwrap().unwrap();
    assert_eq!((found.callers.len(), found.files_cut), (0, 2));
}

/// A file with `n` calls to different names, then one to `t:B#go`.
fn talkative(name: &str, n: usize) -> String {
    let calls: Vec<String> = (0..n).map(|i| format!("idle{i} 0")).collect();
    let mut calls: Vec<&str> = calls.iter().map(String::as_str).collect();
    calls.push("go 0 type=t:B");
    caller(name, &calls)
}

fn name_rows(at: &std::path::Path, path: &str) -> i64 {
    raw(at)
        .query_row(
            "SELECT count(*) FROM call_names n JOIN ref_files f ON f.blob_id = n.blob_id
             WHERE f.path = ?1",
            [path],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_file_calling_many_names_is_always_a_candidate() {
    let mut short = caller("S", &["go 0 type=t:B"]);
    short.push_str("import labels.short\n");
    let f = fixture(
        "callers-many-names",
        &with_callee(vec![
            ("at.lnk".into(), talkative("At", 4_095)),
            ("over.lnk".into(), talkative("Over", 4_096)),
            // A pack that breaks the contract hides nothing either.
            ("short.lnk".into(), short),
        ]),
    );
    assert_eq!(name_rows(&f.at, "at.lnk"), 4_096);
    assert_eq!(name_rows(&f.at, "over.lnk"), 1);
    assert_eq!(only_hash(&f.at, "over.lnk"), 0);
    assert_eq!(only_hash(&f.at, "short.lnk"), 0);
    let mut idx = f.open(IndexOptions::default());
    let found = f.page(&mut idx, "t:B#go", None);
    assert_eq!(paths(&found), ["at.lnk", "over.lnk", "short.lnk"]);
    let found = f.page(&mut idx, "t:B#stop", None);
    assert_eq!((found.callers.len(), found.files_searched), (0, 2));
}

#[test]
fn files_that_call_too_many_names_do_not_stop_paging() {
    let mut files = with_callee(many(3));
    for i in 0..4 {
        let mut text = caller(&format!("A{i}"), &["idle 0"]);
        text.push_str("import labels.short\n");
        files.push((format!("a{i}.lnk"), text));
    }
    let f = fixture("callers-every-name", &files);
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let pages = f.pages(&mut idx, "t:B#go", 9);
    assert_eq!(pages.len(), 4);
    assert_eq!(pages.iter().map(|p| p.callers.len()).sum::<usize>(), 3);
}

#[test]
fn calls_outside_every_definition_store_no_name() {
    let f = fixture(
        "callers-outside",
        &with_callee(vec![("a.lnk".into(), "call - go 0 type=t:B\n".into())]),
    );
    assert_eq!(name_rows(&f.at, "a.lnk"), 0);
    let found = f.page(&mut f.open(IndexOptions::default()), "t:B#go", None);
    assert_eq!(found.files_searched, 0);
}

#[test]
fn deleting_files_deletes_their_names() {
    let f = fixture("callers-deleted", &with_callee(many(3)));
    let rows = || -> i64 {
        raw(&f.at)
            .query_row("SELECT count(*) FROM call_names", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(rows(), 3);
    write(
        &f.dir,
        "f000.lnk",
        caller("F000", &["idle 0", "stop 0 type=t:B"]),
    );
    git(&f.dir, &["rm", "-q", "f001.lnk"]);
    commit_all(&f.dir, "change");
    f.index("main");
    assert_eq!(rows(), 3);
    let mut idx = f.open(IndexOptions::default());
    assert_eq!(paths(&f.page(&mut idx, "t:B#go", None)), ["f002.lnk"]);
    assert_eq!(idx.check().unwrap(), CheckOutcome::Clean);
    assert!(idx.drop_list(MAIN).unwrap());
    assert_eq!(rows(), 0);
}

#[test]
fn a_missing_or_extra_row_fails_the_check() {
    for (name, change) in [
        (
            "callers-row-missing",
            "DELETE FROM call_names WHERE blob_id = 1",
        ),
        (
            "callers-row-moved",
            "UPDATE call_names SET h = 5 WHERE blob_id = 1",
        ),
        (
            "callers-row-extra",
            "INSERT INTO call_names(h, blob_id) VALUES(5, 1)",
        ),
    ] {
        let mut files = many(2);
        files.push(("z.lnk".into(), CALLEE.into()));
        let f = fixture(name, &files);
        assert_eq!(raw(&f.at).execute(change, []).unwrap(), 1);
        let found = f.open(IndexOptions::default()).check().unwrap();
        assert!(
            matches!(&found, CheckOutcome::Rebuilt { damage } if damage.contains("names")),
            "{found:?}"
        );
    }
}

#[test]
fn crafted_call_name_rows_are_damage() {
    let files = with_callee(vec![
        ("a.lnk".into(), caller("A", &["go 0 type=t:B"])),
        ("q.lnk".into(), caller("Q", &["stop 0 type=t:B"])),
    ]);
    // A row for a stored file no list has, or that is not there at all, is skipped.
    let f = fixture("callers-row-nowhere", &files);
    let go = only_hash(&f.at, "a.lnk");
    raw(&f.at)
        .execute(
            "INSERT INTO call_names(h, blob_id) VALUES(?1, 900), (?1, -7)",
            [go],
        )
        .unwrap();
    let found = f.page(&mut f.open(IndexOptions::default()), "t:B#go", None);
    assert_eq!((paths(&found), found.files_searched), (vec!["a.lnk"], 1));

    // The others are damage: a name the file does not call, a file under every name that has
    // few, and a row that is no number.
    for (name, change) in [
        (
            "callers-row-other",
            "INSERT INTO call_names SELECT ?1, blob_id FROM ref_files WHERE path = 'q.lnk'",
        ),
        (
            "callers-row-any",
            "INSERT INTO call_names SELECT 0 * ?1, blob_id FROM ref_files WHERE path = 'q.lnk'",
        ),
        ("callers-row-text", "INSERT INTO call_names VALUES(?1, 'x')"),
    ] {
        let f = fixture(name, &files);
        assert_eq!(raw(&f.at).execute(change, [go]).unwrap(), 1);
        let mut idx = f.open(IndexOptions::default());
        let result = settled(|| idx.callers(&f.registry, MAIN, "t:B#go", None));
        assert!(is_rebuilt(&result), "{name}: {result:?}");
    }
}

/// The bytes of `text` in a row of one name's rows: the row that names stored file `from` is
/// changed to name `to`, where SQL cannot put it.
fn misplace(at: &std::path::Path, from: i64, to: i64) {
    support::index::checkpoint(at);
    let file = support::index::live_file(at);
    let (size, pages) = support::index::leaf_pages(at, "call_names");
    let go = only_hash(at, "f000.lnk").to_be_bytes();
    let mut bytes = std::fs::read(&file).unwrap();
    // A row is its two numbers after a header; ids under 128 take one byte.
    let row = |id: i64| [&go[..], &[id as u8]].concat();
    for page in pages {
        let page = (page as usize - 1) * size..page as usize * size;
        let found = bytes[page.clone()].windows(9).position(|w| w == row(from));
        if let Some(found) = found {
            bytes[page.start + found..][..9].copy_from_slice(&row(to));
            std::fs::write(&file, bytes).unwrap();
            return;
        }
    }
    panic!("no row names stored file {from}");
}

#[test]
fn rows_out_of_order_are_damage() {
    // Trusted, they would give pages that repeat files, or skip some, without an end.
    let f = fixture("callers-row-order", &with_callee(many(6)));
    let ids: Vec<i64> = raw(&f.at)
        .prepare("SELECT blob_id FROM call_names ORDER BY blob_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    misplace(&f.at, ids[4], ids[1]);
    let mut idx = f.open(IndexOptions::default().with_page_files(2));
    let result = settled(|| idx.callers(&f.registry, MAIN, "t:B#go", None));
    assert!(is_rebuilt(&result), "{result:?}");
}

#[test]
fn a_row_for_a_file_that_is_not_stored_yet_is_damage() {
    let f = fixture("callers-row-early", &with_callee(many(1)));
    let go = only_hash(&f.at, "f000.lnk");
    raw(&f.at)
        .execute(
            "INSERT INTO call_names SELECT ?1, seq + 1 FROM sqlite_sequence WHERE name = 'blobs'",
            [go],
        )
        .unwrap();
    write(
        &f.dir,
        "f000.lnk",
        caller("F000", &["go 0 type=t:B", "idle 0"]),
    );
    commit_all(&f.dir, "change");
    // The run rebuilds the index and goes on, rather than fail each time.
    let mut idx = f.open(IndexOptions::default());
    let report = index_with(&mut idx, &open(&f.dir), &branch("main"), &f.registry);
    assert!(report.rebuilt);
    assert_eq!(paths(&f.page(&mut idx, "t:B#go", None)), ["f000.lnk"]);
}

#[test]
fn callers_in_one_file_share_its_path() {
    let mut text = String::new();
    for i in 0..50 {
        text.push_str(&format!(
            "fn t:c{i} c{i} pub 999 c()\ncall {i} go 0 type=t:B\n"
        ));
    }
    let f = fixture(
        "callers-one-path",
        &with_callee(vec![("c.lnk".into(), text)]),
    );
    let found = f.page(&mut f.open(IndexOptions::default()), "t:B#go", None);
    assert_eq!(found.callers.len(), 50);
    let first = &found.callers[0].path;
    assert!(
        found
            .callers
            .iter()
            .all(|c| std::sync::Arc::ptr_eq(first, &c.path))
    );
}
