//! Diffs between two indexed lists: which files and definitions changed, what cannot be
//! compared, and the marks on everything around a change.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::Source;
use arch_core::index::Index;
use arch_core::query::{
    ChangeCounts, DeclaredCounts, Diff, FileCounts, Level1, NodeDiff, NodeKind, NodeSide,
    ParentRef, Problem, Query, QueryCache, QueryError, StepSide,
};
use support::index::{branch, folder, index_with, open, registry};
use support::toy::ToyPack;
use support::{commit_all, git, init, write};

/// A file of a fixture: its path and its text.
type File<'a> = (&'a str, &'a str);

/// A repository with `base` on the branch `base` and `compare` on `main`, checked out.
fn repo(name: &str, base: &[File<'_>], compare: &[File<'_>]) -> PathBuf {
    let dir = init(name);
    lay(&dir, base);
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    lay(&dir, compare);
    commit_all(&dir, "compare");
    dir
}

/// Makes `files` everything in the working tree of `dir`.
fn lay(dir: &Path, files: &[File<'_>]) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == ".git") {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(path).unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
    for (path, text) in files {
        write(dir, path, text);
    }
}

/// The toy pack at another version.
fn next_version() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry
        .register(Box::new(ToyPack {
            name: "toy",
            version: 2,
            extensions: &["toy"],
        }))
        .unwrap();
    registry
}

/// The diff of `source` against `base`, over lists already in `idx`.
fn diff_of(dir: &Path, idx: &mut Index, source: &Source, base: &Source) -> Diff {
    let handle = open(dir);
    let mut cache = QueryCache::new();
    Query::new(idx, &handle, &mut cache)
        .diff(source, base)
        .expect("a diff")
}

/// `main` against `base`, both indexed afresh with the toy pack.
fn diff_branches(name: &str, base: &[File<'_>], compare: &[File<'_>]) -> Diff {
    let dir = repo(name, base, compare);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    for b in ["base", "main"] {
        index_with(&mut idx, &handle, &branch(b), &registry());
    }
    diff_of(&dir, &mut idx, &branch("main"), &branch("base"))
}

/// The value of `v` as the answer's JSON writes it.
fn word(v: impl serde::Serialize) -> String {
    serde_json::to_value(v)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// One line per definition: the change, its id, where it was and is, and what goes with it.
fn line(n: &NodeDiff) -> String {
    let path = |s: &Option<NodeSide>| s.as_ref().map(|s| s.path.clone());
    let id = &n.compare.as_ref().or(n.base.as_ref()).unwrap().id;
    let mut out = format!("{} {id}", word(n.change));
    match (path(&n.base), path(&n.compare)) {
        (Some(b), Some(c)) if b == c => out.push_str(&format!(" {b}")),
        (Some(b), Some(c)) => out.push_str(&format!(" {b} => {c}")),
        (Some(b), None) => out.push_str(&format!(" {b} =>")),
        (None, Some(c)) => out.push_str(&format!(" => {c}")),
        (None, None) => out.push_str(" nowhere"),
    }
    if let Some(link) = n.linked_by {
        let was = &n.base.as_ref().unwrap().id;
        out.push_str(&format!(" was {was} by {}", word(link)));
    }
    for f in &n.fields {
        out.push_str(&format!(" {}", word(f)));
    }
    if let Some(r) = n.reason {
        out.push_str(&format!(" ({})", word(r)));
    }
    if n.still_held {
        out.push_str(" held");
    }
    out
}

fn lines(d: &Diff) -> Vec<String> {
    d.nodes.iter().map(line).collect()
}

/// One line per file: the change, the path, and each side's reasons.
fn files(d: &Diff) -> Vec<String> {
    d.files
        .iter()
        .map(|f| {
            let mut out = format!("{} {}", word(f.change), f.path);
            for (side, gap) in [("base", &f.base), ("compare", &f.compare)] {
                if let Some(gap) = gap {
                    let reasons: Vec<String> = gap.reasons.iter().map(word).collect();
                    out.push_str(&format!(" {side}:{}", reasons.join("+")));
                }
            }
            out
        })
        .collect()
}

/// The counts and the mark of one parent, as `+added ~modified -removed >renamed ?unknown`.
fn mark(d: &Diff, at: &ParentRef) -> Option<(String, bool)> {
    let found: Vec<_> = d.parents.iter().filter(|p| p.at == *at).collect();
    assert!(found.len() <= 1, "{at:?} is listed twice");
    found
        .first()
        .map(|p| (counts(&p.counts), p.contains_changes))
}

fn counts(c: &ChangeCounts) -> String {
    format!(
        "+{} ~{} -{} >{} ?{}",
        c.added, c.modified, c.removed, c.renamed, c.not_comparable
    )
}

/// The files counted in one parent, as `+added ~modified -removed ?unknown`, and its mark.
fn file_mark(d: &Diff, at: &ParentRef) -> Option<(String, bool)> {
    let found = d.parents.iter().find(|p| p.at == *at)?;
    Some((file_counts(&found.files), found.contains_changes))
}

fn file_counts(c: &FileCounts) -> String {
    format!(
        "+{} ~{} -{} ?{}",
        c.added, c.modified, c.removed, c.not_comparable
    )
}

fn group(container: &str, dir: &str) -> ParentRef {
    ParentRef::Group {
        container: container.to_owned(),
        dir: dir.to_owned(),
    }
}

fn node(id: &str, kind: NodeKind, path: &str) -> ParentRef {
    ParentRef::Node {
        id: id.to_owned(),
        kind,
        path: path.to_owned(),
    }
}

fn marked(text: &str) -> Option<(String, bool)> {
    Some((text.to_owned(), true))
}

// ---------------------------------------------------------------------- definitions

const BOTH_BASE: &str = "type t:A A pub 9 body=a\n\
    fn t:A#same same pub 9 same() parent=t:A body=1\n\
    fn t:A#sig sig pub 9 sig(int) parent=t:A body=1\n\
    fn t:A#body body pub 9 body() parent=t:A body=1\n\
    fn t:A#gone gone pub 9 gone() parent=t:A body=1\n";
const BOTH_COMPARE: &str = "type t:A A pub 9 body=a\n\
    fn t:A#same same pub 9 same() parent=t:A body=1\n\
    fn t:A#sig sig pub 9 sig(long) parent=t:A body=1\n\
    fn t:A#body body pub 9 body() parent=t:A body=2\n\
    fn t:A#new new pub 9 new() parent=t:A body=3\n";

#[test]
fn nodes_added_modified_removed_between_two_refs() {
    let same = "type t:Same Same pub 1 body=x\n";
    let d = diff_branches(
        "diff-nodes",
        &[
            ("a.toy", BOTH_BASE),
            ("s.toy", same),
            ("old.toy", "type t:Old Old pub 1 body=o\n"),
        ],
        &[
            ("a.toy", BOTH_COMPARE),
            ("s.toy", same),
            ("new.toy", "type t:New New pub 1 body=n\n"),
        ],
    );
    assert_eq!(
        lines(&d),
        [
            "modified t:A#body a.toy body",
            "removed t:A#gone a.toy =>",
            "added t:A#new => a.toy",
            "modified t:A#sig a.toy signature",
            "added t:New => new.toy",
            "removed t:Old old.toy =>",
        ]
    );
    assert_eq!(
        files(&d),
        ["modified a.toy", "added new.toy", "removed old.toy"]
    );
    assert_eq!(counts(&d.summary.nodes), "+2 ~2 -2 >0 ?0");
    // Each side is whole, with its own lines.
    let gone = d.nodes[1].base.as_ref().unwrap();
    assert_eq!(
        (gone.label.as_str(), gone.pack_kind.as_str()),
        ("gone", "function")
    );
    assert_eq!((gone.kind, gone.lines.clone()), (NodeKind::Callable, 4..9));
    assert_eq!((d.other_files, d.skipped_paths), (Some(0), Some(0)));
    // The lists compared are named.
    assert_eq!(d.snapshots.compare.list, "refs/heads/main");
    assert_eq!(d.snapshots.base.as_ref().unwrap().list, "refs/heads/base");
}

#[test]
fn nodes_signature_only_and_body_only() {
    let one = |sig: &str, body: &str| format!("fn t:f f pub 1 {sig} body={body}\n");
    let fields = |name: &str, compare: String| {
        let d = diff_branches(
            name,
            &[("a.toy", &one("f(int)", "1"))],
            &[("a.toy", &compare)],
        );
        lines(&d)
    };
    assert_eq!(
        fields("diff-sig", one("f(long)", "1")),
        ["modified t:f a.toy signature"]
    );
    assert_eq!(
        fields("diff-body", one("f(int)", "2")),
        ["modified t:f a.toy body"]
    );
    assert_eq!(
        fields("diff-both", one("f(long)", "2")),
        ["modified t:f a.toy signature body"]
    );
    // A body that appears or goes is a changed body.
    assert_eq!(
        fields(
            "diff-abstract",
            "fn t:f f pub 1 f(int) abstract\n".to_owned()
        ),
        ["modified t:f a.toy body"]
    );
}

#[test]
fn nodes_moved_lines_are_not_a_change() {
    let f = "fn t:f f pub 9 f() body=1\n";
    let d = diff_branches(
        "diff-lines",
        &[("a.toy", f)],
        &[("a.toy", &format!("import x.Y\n\n{f}"))],
    );
    assert!(d.nodes.is_empty(), "{:?}", lines(&d));
    // The file still shows, on the folder it is in too, and the summary says so.
    assert_eq!(
        file_mark(&d, &group("unassigned", "")),
        Some(("+0 ~1 -0 ?0".to_owned(), true))
    );
    assert_eq!(files(&d), ["modified a.toy"]);
    assert_eq!(d.summary.files.modified, 1);
}

/// A diff of two lists compares the commits they were indexed from, not where the refs are now.
#[test]
fn nodes_come_from_the_commits_that_were_indexed() {
    let name = "diff-ref-moved";
    let dir = repo(
        name,
        &[("a.toy", "type t:A A pub 1\n")],
        &[("a.toy", "type t:B B pub 1\n")],
    );
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    for b in ["base", "main"] {
        index_with(&mut idx, &handle, &branch(b), &registry());
    }
    write(&dir, "later.toy", "type t:Later Later pub 1\n");
    commit_all(&dir, "later");
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(files(&d), ["modified a.toy"]);
}

#[test]
fn nodes_against_worktree_either_way() {
    let name = "diff-worktree";
    let dir = repo(name, &[("a.toy", BOTH_BASE)], &[("a.toy", BOTH_COMPARE)]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    write(&dir, "a.toy", BOTH_BASE);
    write(&dir, "b.toy", "type t:B B pub 1\n");
    index_with(&mut idx, &handle, &branch("main"), &registry());
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    let forth = diff_of(&dir, &mut idx, &Source::Worktree, &branch("main"));
    assert_eq!(
        lines(&forth),
        [
            "modified t:A#body a.toy body",
            "added t:A#gone => a.toy",
            "removed t:A#new a.toy =>",
            "modified t:A#sig a.toy signature",
            "added t:B => b.toy",
        ]
    );
    assert_eq!((forth.other_files, forth.skipped_paths), (None, None));
    assert_eq!(forth.changed_links, None);
    assert_eq!(forth.snapshots.compare.commit, None);
    let back = diff_of(&dir, &mut idx, &branch("main"), &Source::Worktree);
    assert_eq!(
        lines(&back),
        [
            "modified t:A#body a.toy body",
            "removed t:A#gone a.toy =>",
            "added t:A#new => a.toy",
            "modified t:A#sig a.toy signature",
            "removed t:B b.toy =>",
        ]
    );
    // The working tree against itself: nothing, and no complaint.
    let same = diff_of(&dir, &mut idx, &Source::Worktree, &Source::Worktree);
    assert!(same.files.is_empty() && same.nodes.is_empty());
}

#[test]
fn nodes_same_id_at_another_path_is_a_move() {
    let text = |body: &str| {
        format!("ns p\ntype t:M M pub 9 body=m\nfn t:M#go go pub 9 go() parent=t:M body={body}\n")
    };
    let d = diff_branches(
        "diff-move",
        &[("a/M.toy", &text("1"))],
        &[("b/M.toy", &text("1"))],
    );
    assert_eq!(
        lines(&d),
        [
            "renamed t:M a/M.toy => b/M.toy",
            "renamed t:M#go a/M.toy => b/M.toy"
        ]
    );
    assert_eq!(files(&d), ["removed a/M.toy", "added b/M.toy"]);
    // Moved and edited is modified, with both places.
    let d = diff_branches(
        "diff-move-edit",
        &[("a/M.toy", &text("1"))],
        &[("b/M.toy", &text("2"))],
    );
    assert_eq!(
        lines(&d),
        [
            "renamed t:M a/M.toy => b/M.toy",
            "modified t:M#go a/M.toy => b/M.toy body"
        ]
    );
    // Moved between two files that both stay.
    let a = "type t:A A pub 1\n";
    let b = "type t:B B pub 1\n";
    let both = format!("{a}type t:M M pub 9 body=m\n");
    let d = diff_branches(
        "diff-move-stay",
        &[("a.toy", &both), ("b.toy", b)],
        &[
            ("a.toy", a),
            ("b.toy", &format!("{b}type t:M M pub 9 body=m\n")),
        ],
    );
    assert_eq!(lines(&d), ["renamed t:M a.toy => b.toy"]);
}

/// The same path matches first; a pair is made only when one copy is left on each side.
#[test]
fn nodes_two_copies_to_one_and_back() {
    let m = "type t:M M pub 1 body=m\n";
    let two: &[File<'_>] = &[("a.toy", m), ("b.toy", m)];
    let one: &[File<'_>] = &[("c.toy", m)];
    assert_eq!(
        lines(&diff_branches("diff-two-one", two, one)),
        [
            "removed t:M a.toy => held",
            "removed t:M b.toy => held",
            "added t:M => c.toy held"
        ]
    );
    assert_eq!(
        lines(&diff_branches("diff-one-two", one, two)),
        [
            "added t:M => a.toy held",
            "added t:M => b.toy held",
            "removed t:M c.toy => held"
        ]
    );
    // `a.toy` matches itself, which leaves one copy on each side.
    assert_eq!(
        lines(&diff_branches(
            "diff-two-two",
            two,
            &[("a.toy", m), ("c.toy", m)]
        )),
        ["renamed t:M b.toy => c.toy"]
    );
}

#[test]
fn nodes_still_held_in_an_unchanged_or_a_changed_file() {
    let m = "type t:M M pub 1 body=m\n";
    let other = "type t:O O pub 1 body=o\n";
    // Held in a file that did not change.
    let d = diff_branches("diff-held", &[("a.toy", m), ("b.toy", m)], &[("a.toy", m)]);
    assert_eq!(lines(&d), ["removed t:M b.toy => held"]);
    let d = diff_branches(
        "diff-held-back",
        &[("a.toy", m)],
        &[("a.toy", m), ("b.toy", m)],
    );
    assert_eq!(lines(&d), ["added t:M => b.toy held"]);
    // Held in a file that changed around it.
    let around = format!("{m}{other}");
    let d = diff_branches(
        "diff-held-changed",
        &[("a.toy", m), ("b.toy", m)],
        &[("a.toy", &around)],
    );
    assert_eq!(
        lines(&d),
        ["added t:O => a.toy", "removed t:M b.toy => held"]
    );
    // Gone everywhere.
    let d = diff_branches(
        "diff-gone",
        &[("a.toy", m), ("b.toy", m)],
        &[("a.toy", other)],
    );
    assert_eq!(
        lines(&d),
        [
            "removed t:M a.toy =>",
            "added t:O => a.toy",
            "removed t:M b.toy =>"
        ]
    );
}

// ---------------------------------------------------------------------- which files

/// A toy file over the 4 MiB a file may have: listed by git, and never indexed.
fn huge(first: &str) -> String {
    let mut text = first.to_owned();
    text.push_str(&"#".repeat((4 << 20) + 1));
    text
}

/// The working tree checked out at `main` against `base`, by the two stored lists, says exactly
/// what git says of the two commits: with a pack version between them, files that could not be
/// indexed on one side, a file that became a link, one under a folder that became a link, and
/// an edit to a file no pack claims.
#[cfg(unix)]
#[test]
fn changed_files_by_list_equal_gits() {
    let name = "diff-list-git";
    let dir = init(name);
    let big = huge("type t:Big Big pub 1 body=1\n");
    lay(
        &dir,
        &[
            ("same.toy", "type t:Same Same pub 1 body=1\n"),
            ("edit.toy", "type t:Edit Edit pub 1 body=1\n"),
            ("gone.toy", "type t:Gone Gone pub 1 body=1\n"),
            ("link.toy", "type t:Link Link pub 1 body=1\n"),
            ("sub/in.toy", "type t:In In pub 1 body=1\n"),
            (
                "shrinks.toy",
                &huge("type t:Shrinks Shrinks pub 1 body=1\n"),
            ),
            ("grows.toy", "type t:Grows Grows pub 1 body=1\n"),
            ("deep/er/x.toy", "type t:X X pub 1 body=1\n"),
            ("both.toy", &big),
            ("README.md", "one\n"),
        ],
    );
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    write(&dir, "edit.toy", "type t:Edit Edit pub 1 body=2\n");
    std::fs::remove_file(dir.join("gone.toy")).unwrap();
    std::fs::remove_file(dir.join("link.toy")).unwrap();
    support::symlink(&dir, "same.toy", "link.toy");
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    std::fs::rename(dir.join("sub/in.toy"), dir.join("elsewhere/in.toy")).unwrap();
    std::fs::remove_dir(dir.join("sub")).unwrap();
    support::symlink(&dir, "elsewhere", "sub");
    write(&dir, "shrinks.toy", "type t:Shrinks Shrinks pub 1 body=1\n");
    write(&dir, "grows.toy", huge("type t:Grows Grows pub 1 body=1\n"));
    write(&dir, "new/n.toy", "type t:N N pub 1 body=1\n");
    write(&dir, "README.md", "two\n");
    commit_all(&dir, "compare");

    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &branch("main"), &next_version());
    index_with(&mut idx, &handle, &Source::Worktree, &next_version());
    let by_git = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    let by_list = diff_of(&dir, &mut idx, &Source::Worktree, &branch("base"));
    assert_eq!(
        files(&by_git),
        [
            "modified edit.toy base:pack_version",
            "added elsewhere/in.toy",
            "removed gone.toy",
            "modified grows.toy compare:not_indexed",
            "removed link.toy",
            "added new/n.toy",
            "modified shrinks.toy base:not_indexed",
            "removed sub/in.toy",
        ]
    );
    assert_eq!(by_list.files, by_git.files);
    assert_eq!(by_list.nodes, by_git.nodes);
    assert_eq!(by_list.parents, by_git.parents);
    assert_eq!(by_git.other_files, Some(1), "the README");
    // And the other way round.
    let by_git = diff_of(&dir, &mut idx, &branch("base"), &branch("main"));
    let by_list = diff_of(&dir, &mut idx, &branch("base"), &Source::Worktree);
    assert_eq!(files(&by_git).len(), 8);
    assert_eq!(by_list.files, by_git.files);
    assert_eq!(by_list.nodes, by_git.nodes);
}

/// A changed file in neither list is a README when no indexed file has its extension, and one
/// that could not be read when some do.
#[test]
fn changed_files_in_neither_list() {
    let a = ("a.toy", "type t:A A pub 1\n");
    let big = huge("");
    let d = diff_branches(
        "diff-neither",
        &[a, ("README.md", "one\n"), ("Makefile", "x\n")],
        &[
            a,
            ("README.md", "two\n"),
            ("lib/.toy", "no extension\n"),
            ("lib/big.toy", &big),
        ],
    );
    assert_eq!(files(&d), ["added lib/big.toy compare:not_indexed"]);
    assert_eq!(d.other_files, Some(3));
    assert!(d.nodes.is_empty());
}

/// A file only one list holds is looked up on disk: an ignored one is not part of the working
/// tree, and one that is simply there now was not indexed.
#[test]
fn changed_files_on_disk_but_not_in_the_list() {
    let name = "diff-on-disk";
    let text = |n: &str| format!("type t:{n} {n} pub 1\n");
    let files_: Vec<(String, String)> = ["Ignored", "Back", "Gone"]
        .iter()
        .map(|n| (format!("{n}.toy"), text(n)))
        .collect();
    let base: Vec<File<'_>> = files_
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let dir = repo(name, &base, &[(".gitignore", "Ignored.toy\n")]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    // Since the working tree was indexed, both came back.
    write(&dir, "Ignored.toy", text("Ignored"));
    write(&dir, "Back.toy", text("Back"));
    let d = diff_of(&dir, &mut idx, &Source::Worktree, &branch("base"));
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:Back Back.toy => (not_indexed)",
            "removed t:Gone Gone.toy =>",
            "removed t:Ignored Ignored.toy =>",
        ]
    );
}

/// Past 100 files on disk that the working tree's list does not hold, the rest are taken as not
/// indexed without being looked up: an ignored one among them too.
#[test]
fn changed_files_past_the_lookup_cap_are_not_indexed() {
    let name = "diff-lookup-cap";
    let files_: Vec<(String, String)> = (0..102)
        .map(|i| {
            (
                format!("f{i:03}.toy"),
                format!("type t:F{i:03} F{i:03} pub 1\n"),
            )
        })
        .collect();
    let base: Vec<File<'_>> = files_
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let dir = repo(name, &base, &[(".gitignore", "*.toy\n")]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    for (path, text) in &files_ {
        write(&dir, path, text);
    }
    let d = diff_of(&dir, &mut idx, &Source::Worktree, &branch("base"));
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -100 >0 ?2");
    assert_eq!(
        lines(&d)[101],
        "not_comparable t:F101 f101.toy => (not_indexed)"
    );
}

// ---------------------------------------------------------------------- not comparable

/// The diff both ways between `usable` and `other` at `a.toy`, as lines.
fn both_ways(name: &str, usable: &str, other: &str) -> (Vec<String>, Vec<String>) {
    let forth = diff_branches(name, &[("a.toy", usable)], &[("a.toy", other)]);
    let back = diff_branches(
        &format!("{name}-back"),
        &[("a.toy", other)],
        &[("a.toy", usable)],
    );
    (lines(&forth), lines(&back))
}

const TWO: &str = "type t:A A pub 9 body=1\nfn t:A#m m pub 9 m() parent=t:A body=1\n";

#[test]
fn not_comparable_when_flagged() {
    let (forth, back) = both_ways(
        "diff-flagged",
        TWO,
        "type t:A A pub 9 body=1\nfn t:A#n n pub 9 n() parent=t:A body=1\noops half\n",
    );
    // What the flagged file has, under a name the clean one has not, is new.
    assert_eq!(
        forth,
        [
            "not_comparable t:A#m a.toy => (flagged)",
            "added t:A#n => a.toy"
        ]
    );
    assert_eq!(
        back,
        [
            "not_comparable t:A#m => a.toy (flagged)",
            "removed t:A#n a.toy =>"
        ]
    );
    let d = diff_branches(
        "diff-flagged-file",
        &[("a.toy", TWO)],
        &[("a.toy", "oops half read\n")],
    );
    let gap = d.files[0].compare.as_ref().unwrap();
    assert_eq!(gap.problems.total, 1);
    let problem = &gap.problems.items[0];
    assert_eq!(
        (problem.line, problem.message.as_str()),
        (Some(0), "half read")
    );
}

/// A problem can put a definition under another parent, and so another id. One that only the
/// flagged version has is then not called added while the other version misses one of its name.
#[test]
fn not_comparable_when_a_flagged_file_renames_what_it_has() {
    let clean = "type t:A A pub 9 body=1\ntype t:A$In In pub 9 parent=t:A body=1\n\
                 fn t:A#m m pub 9 m() parent=t:A body=1\n";
    // `m` ended up in `In`, edited; `n` is new.
    let broken = "type t:A A pub 9 body=2\ntype t:A$In In pub 9 parent=t:A body=1\n\
                  fn t:A$In#m m pub 9 m() parent=t:A$In body=2\n\
                  fn t:A$In#n n pub 9 n() parent=t:A$In body=1\noops brace\n";
    let (forth, back) = both_ways("diff-misplaced", clean, broken);
    assert_eq!(
        forth,
        [
            "not_comparable t:A a.toy (flagged)",
            "not_comparable t:A#m a.toy => (flagged)",
            "not_comparable t:A$In#m => a.toy (flagged)",
            "added t:A$In#n => a.toy",
        ]
    );
    assert_eq!(
        back,
        [
            "not_comparable t:A a.toy (flagged)",
            "not_comparable t:A#m => a.toy (flagged)",
            "not_comparable t:A$In#m a.toy => (flagged)",
            "removed t:A$In#n a.toy =>",
        ]
    );
    // The same when the file moved as well.
    let d = diff_branches(
        "diff-misplaced-move",
        &[("a/A.toy", clean)],
        &[("b/A.toy", broken)],
    );
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:A#m a/A.toy => (may_have_moved)",
            "not_comparable t:A a/A.toy => b/A.toy (flagged)",
            "renamed t:A$In a/A.toy => b/A.toy",
            "not_comparable t:A$In#m => b/A.toy (flagged)",
            "added t:A$In#n => b/A.toy",
        ]
    );
}

/// The misplaced one can also take an id that is already there, pushing the real one out. The two
/// are then matched, and a difference between them is no one's change.
#[test]
fn not_comparable_when_a_problem_puts_one_under_anothers_id() {
    let clean = "type t:A A pub 9 body=1\ntype t:A$In In pub 9 parent=t:A body=1\n\
                 fn t:A$In#run run pub 9 run() parent=t:A$In body=in\n\
                 fn t:A#run run pub 9 run() parent=t:A body=out\n\
                 fn t:A#go go pub 9 go() parent=t:A body=1\n";
    let broken = "type t:A A pub 9 body=1\ntype t:A$In In pub 9 parent=t:A body=1\n\
                  fn t:A#run run pub 9 run() parent=t:A body=in\n\
                  fn t:A#go go pub 9 go() parent=t:A body=2\noops brace\n";
    let (forth, back) = both_ways("diff-taken-id", clean, broken);
    assert_eq!(
        forth,
        [
            "modified t:A#go a.toy body",
            "not_comparable t:A#run a.toy (flagged)",
            "not_comparable t:A$In#run a.toy => (flagged)",
        ]
    );
    assert_eq!(
        back,
        [
            "modified t:A#go a.toy body",
            "not_comparable t:A#run a.toy (flagged)",
            "not_comparable t:A$In#run => a.toy (flagged)",
        ]
    );
    for (name, base, compare) in [
        ("diff-taken-id-move", clean, broken),
        ("diff-taken-id-move-back", broken, clean),
    ] {
        let d = diff_branches(name, &[("a/A.toy", base)], &[("b/A.toy", compare)]);
        assert!(
            lines(&d).contains(&"not_comparable t:A#run a/A.toy => b/A.toy (flagged)".to_owned()),
            "{name}: {:?}",
            lines(&d)
        );
        assert_eq!(d.summary.nodes.modified, 1, "{name}: {:?}", lines(&d));
    }
}

/// In a flagged file, a definition that is on both sides is compared, unless its body hash
/// differs while something under it is missing: that text may be what changed the hash.
#[test]
fn not_comparable_around_what_a_flagged_file_lost() {
    let text = |a: u8, inner: u8, m: &str, end: &str| {
        format!(
            "type t:A A pub 9 body={a}\ntype t:A$In In pub 9 parent=t:A body={inner}\n{m}\
             type t:B B pub 9 body={a}\n{end}"
        )
    };
    let m = "fn t:A$In#m m pub 9 m() parent=t:A$In body=1\n";
    let (forth, back) = both_ways(
        "diff-lost",
        &text(1, 1, m, ""),
        &text(2, 2, "", "oops lost m\n"),
    );
    assert_eq!(
        forth,
        [
            "not_comparable t:A a.toy (flagged)",
            "not_comparable t:A$In a.toy (flagged)",
            "not_comparable t:A$In#m a.toy => (flagged)",
            "modified t:B a.toy body",
        ]
    );
    assert_eq!(back.iter().filter(|l| l.contains("(flagged)")).count(), 3);
    assert!(
        back.contains(&"modified t:B a.toy body".to_owned()),
        "{back:?}"
    );
    // Nothing is missing: the change is real. So is one in a file with no problem.
    let (forth, _) = both_ways(
        "diff-lost-none",
        &text(1, 1, m, ""),
        &text(2, 1, m, "oops x\n"),
    );
    assert_eq!(
        forth,
        ["modified t:A a.toy body", "modified t:B a.toy body"]
    );
    let (forth, _) = both_ways("diff-lost-clean", &text(1, 1, m, ""), &text(1, 2, "", ""));
    assert_eq!(
        forth,
        ["modified t:A$In a.toy body", "removed t:A$In#m a.toy =>"]
    );
}

#[test]
fn not_comparable_when_the_pack_failed() {
    let (forth, back) = both_ways("diff-failed", TWO, "boom\n");
    assert_eq!(
        forth,
        [
            "not_comparable t:A a.toy => (pack_failed)",
            "not_comparable t:A#m a.toy => (pack_failed)",
        ]
    );
    assert_eq!(
        back,
        [
            "not_comparable t:A => a.toy (pack_failed)",
            "not_comparable t:A#m => a.toy (pack_failed)",
        ]
    );
}

#[test]
fn not_comparable_when_not_indexed() {
    let big = huge(TWO);
    let want = |arrow: &str| {
        ["t:A", "t:A#m"].map(|id| format!("not_comparable {id} {arrow} (not_indexed)"))
    };
    let (forth, back) = both_ways("diff-unindexed", TWO, &big);
    assert_eq!(forth, want("a.toy =>"));
    assert_eq!(back, want("=> a.toy"));

    // The same with the working tree, whose file is on disk but not in its list.
    let name = "diff-unindexed-worktree";
    let dir = repo(name, &[("a.toy", TWO)], &[("a.toy", &big)]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &branch("main"), &registry());
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    let d = diff_of(&dir, &mut idx, &Source::Worktree, &branch("base"));
    assert_eq!(lines(&d), want("a.toy =>"));
    let d = diff_of(&dir, &mut idx, &branch("base"), &Source::Worktree);
    assert_eq!(lines(&d), want("=> a.toy"));
    // And with the working tree holding the good copy, the commit the unreadable one.
    write(&dir, "a.toy", TWO);
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    let d = diff_of(&dir, &mut idx, &Source::Worktree, &branch("main"));
    assert_eq!(lines(&d), want("=> a.toy"));
}

#[test]
fn not_comparable_when_pack_versions_differ() {
    let name = "diff-versions";
    let base = "type t:A A pub 9 body=1\ntype t:B B pub 9 body=1\ntype t:Gone Gone pub 9 body=1\n";
    let compare = "type t:A A pub 9 body=1\ntype t:B B pub 9 body=2\ntype t:New New pub 9 body=1\n";
    let dir = repo(
        name,
        &[
            ("a.toy", base),
            (
                "m/x.toy",
                "type t:X X pub 1 body=1\ntype t:Y Y pub 1 body=1\n",
            ),
            ("z.toy", "type t:Z Z pub 1\n"),
        ],
        &[
            ("a.toy", compare),
            (
                "n/x.toy",
                "type t:X X pub 1 body=1\ntype t:Y Y pub 1 body=2\n",
            ),
        ],
    );
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &branch("main"), &next_version());
    let want = [
        // `t:A` is the same by both versions. A file that is gone is gone whichever read it.
        "not_comparable t:B a.toy (pack_version)",
        "not_comparable t:Gone a.toy => (pack_version)",
        "not_comparable t:New => a.toy (pack_version)",
        "renamed t:X m/x.toy => n/x.toy",
        "not_comparable t:Y m/x.toy => n/x.toy (pack_version)",
        "removed t:Z z.toy =>",
    ];
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(lines(&d), want);
    // The older side is the one to index again; doing so clears it.
    assert_eq!(files(&d)[0], "modified a.toy base:pack_version");
    index_with(&mut idx, &handle, &branch("base"), &next_version());
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(counts(&d.summary.nodes), "+1 ~2 -2 >1 ?0");
}

/// A file that moved and cannot be read at its new place does not make its definitions removed.
#[test]
fn not_comparable_when_a_moved_file_is_unusable() {
    let text = "ns p\ntype t:M M pub 9 body=1\nfn t:M#m m pub 9 m() parent=t:M body=1\n";
    let want = ["t:M", "t:M#m"];
    for (what, new) in [
        ("flagged", "ns q\noops broken\n".to_owned()),
        ("failed", "boom\n".to_owned()),
        ("unindexed", huge("")),
    ] {
        let d = diff_branches(
            &format!("diff-moved-{what}"),
            &[("a/M.toy", text)],
            &[("b/M.toy", &new)],
        );
        let gone = want.map(|id| format!("not_comparable {id} a/M.toy => (may_have_moved)"));
        assert_eq!(lines(&d), gone, "{what}");
        let d = diff_branches(
            &format!("diff-moved-back-{what}"),
            &[("b/M.toy", &new)],
            &[("a/M.toy", text)],
        );
        let came = want.map(|id| format!("not_comparable {id} => a/M.toy (may_have_moved)"));
        assert_eq!(lines(&d), came, "{what}");
    }
    // By the namespace, under another name.
    let d = diff_branches(
        "diff-moved-ns",
        &[("a/M.toy", text)],
        &[("b/N.toy", "ns p\noops x\n")],
    );
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -0 >0 ?2");
    // Neither: really removed. So is one whose new file reads well, or was there before.
    let other = "ns q\noops x\n";
    let d = diff_branches("diff-moved-no", &[("a/M.toy", text)], &[("b/N.toy", other)]);
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -2 >0 ?0");
    let d = diff_branches(
        "diff-moved-clean",
        &[("a/M.toy", text)],
        &[("b/M.toy", "ns p\n")],
    );
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -2 >0 ?0");
    // Its own file is still there, and says it went.
    let d = diff_branches(
        "diff-moved-file-stays",
        &[("a/M.toy", text)],
        &[("a/M.toy", "ns p\n"), ("b/M.toy", "ns p\noops x\n")],
    );
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -2 >0 ?0");
    let was = "ns p\n";
    let d = diff_branches(
        "diff-moved-before",
        &[("a/M.toy", text), ("b/M.toy", was)],
        &[("b/M.toy", "ns p\noops x\n")],
    );
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -2 >0 ?0");
}

/// A move with a problem in the new file: what is there moved, what is missing may have, and
/// the class around the missing one cannot be compared on its hash.
#[test]
fn not_comparable_parts_of_a_flagged_move() {
    let old = "ns p\ntype t:M M pub 9 body=1\nfn t:M#a a pub 9 a() parent=t:M body=1\n\
               fn t:M#b b pub 9 b() parent=t:M body=1\n";
    let new = "ns p\ntype t:M M pub 9 body=2\nfn t:M#a a pub 9 a() parent=t:M body=1\noops b\n";
    let d = diff_branches(
        "diff-flagged-move",
        &[("a/M.toy", old)],
        &[("b/M.toy", new)],
    );
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:M#b a/M.toy => (may_have_moved)",
            "not_comparable t:M a/M.toy => b/M.toy (flagged)",
            "renamed t:M#a a/M.toy => b/M.toy",
        ]
    );
    let d = diff_branches(
        "diff-flagged-move-back",
        &[("b/M.toy", new)],
        &[("a/M.toy", old)],
    );
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:M b/M.toy => a/M.toy (flagged)",
            "renamed t:M#a b/M.toy => a/M.toy",
            "not_comparable t:M#b => a/M.toy (may_have_moved)",
        ]
    );
}

/// A move says its definition left the old file and was not in the new one before. When either
/// file cannot be trusted on that, no move is claimed.
#[test]
fn not_comparable_places_never_make_a_move() {
    let a = "type t:A A pub 1 body=1\n";
    let m = "type t:M M pub 1 body=1\n";
    let am = format!("{a}{m}");
    let broken = format!("{a}oops x\n");
    let d = diff_branches(
        "diff-no-move-old",
        &[("a.toy", &am)],
        &[("a.toy", &broken), ("b.toy", m)],
    );
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:M a.toy => (flagged) held",
            "added t:M => b.toy held"
        ]
    );
    let d = diff_branches(
        "diff-no-move-new",
        &[("a.toy", &broken), ("b.toy", m)],
        &[("a.toy", &am)],
    );
    assert_eq!(
        lines(&d),
        [
            "not_comparable t:M => a.toy (flagged) held",
            "removed t:M b.toy => held"
        ]
    );
}

#[test]
fn not_comparable_warns_when_the_working_tree_is_not_as_committed() {
    let name = "diff-warn";
    let a = ("a.toy", "type t:A A pub 1\n");
    let dir = repo(
        name,
        &[a, ("b.toy", "type t:B B pub 1\n")],
        &[a, ("c.toy", "type t:C C pub 1\n")],
    );
    let mut idx = Index::open(folder(name)).unwrap();
    let handle = open(&dir);
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &branch("main"), &registry());
    index_with(&mut idx, &handle, &Source::Worktree, &registry());
    let warnings = |idx: &mut Index, base: &str| -> Vec<(bool, bool)> {
        diff_of(&dir, idx, &Source::Worktree, &branch(base))
            .problems
            .items
            .iter()
            .filter_map(|p| match p {
                Problem::WorktreeNotAsCommitted {
                    filters, sparse, ..
                } => Some((*filters, *sparse)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(warnings(&mut idx, "base"), []);
    git(&dir, &["config", "core.autocrlf", "true"]);
    assert_eq!(warnings(&mut idx, "base"), [(true, false)]);
    git(&dir, &["update-index", "--skip-worktree", "c.toy"]);
    assert_eq!(warnings(&mut idx, "base"), [(true, true)]);
    git(&dir, &["config", "--unset", "core.autocrlf"]);
    assert_eq!(warnings(&mut idx, "base"), [(false, true)]);
    // Nothing differs, so there is nothing to doubt; nor between two commits.
    assert_eq!(warnings(&mut idx, "main"), []);
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert!(d.problems.items.is_empty(), "{:?}", d.problems);
}

// ---------------------------------------------------------------------- renames

/// A type with these members, each `(name, body)`; a body of `-` is none.
fn class(name: &str, members: &[(&str, &str)]) -> String {
    let mut out = format!("type t:{name} {name} pub 9 body=c\n");
    for (m, body) in members {
        let body = match *body {
            "-" => "abstract".to_owned(),
            body => format!("body={body}"),
        };
        let label = m.split('(').next().unwrap();
        out.push_str(&format!(
            "fn t:{name}#{m} {label} pub 9 {m} parent=t:{name} {body}\n"
        ));
    }
    out
}

/// The nodes of the diff of these files, and of the diff the other way round, which must say the
/// opposite of every line.
fn renames(name: &str, base: &[File<'_>], compare: &[File<'_>]) -> Vec<String> {
    let forth = diff_branches(name, base, compare);
    let back = diff_branches(&format!("{name}-back"), compare, base);
    let pairs = |d: &Diff, turned: bool| -> Vec<String> {
        let mut out: Vec<String> = d
            .nodes
            .iter()
            .map(|n| {
                let mut ids = [&n.base, &n.compare].map(|s| {
                    s.as_ref()
                        .map_or("-".to_owned(), |s| format!("{}@{}", s.id, s.path))
                });
                if turned {
                    ids.reverse();
                }
                let link = n.linked_by.map(word);
                format!("{ids:?} {:?} {link:?} {:?}", n.fields, n.reason)
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(pairs(&forth, false), pairs(&back, true), "{name}");
    lines(&forth)
}

#[test]
fn renames_pair_and_ambiguous_ones_do_not() {
    let one = |name: &str, base: &[(&str, &str)], compare: &[(&str, &str)]| {
        renames(
            name,
            &[("a.toy", &class("A", base))],
            &[("a.toy", &class("A", compare))],
        )
    };
    assert_eq!(
        one(
            "rename-one",
            &[("old()", "1"), ("x()", "2")],
            &[("new()", "1"), ("x()", "2")]
        ),
        ["renamed t:A#new() a.toy was t:A#old() by parent"]
    );
    // Another parameter type is another id. That is more than a name.
    assert_eq!(
        one("rename-overload", &[("f(int)", "1")], &[("f(long)", "1")]),
        ["renamed t:A#f(long) a.toy was t:A#f(int) by parent signature"]
    );
    // Two candidates on either side, or on both: none.
    for (name, base, compare) in [
        ("rename-two-to-one", &["a()", "b()"][..], &["c()"][..]),
        ("rename-two-to-two", &["a()", "b()"], &["c()", "d()"]),
    ] {
        let members = |names: &[&'static str]| {
            names
                .iter()
                .map(|&n| (n, "1"))
                .collect::<Vec<(&str, &str)>>()
        };
        let got = one(name, &members(base), &members(compare));
        assert_eq!(got.len(), base.len() + compare.len(), "{got:?}");
        assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");
    }
    // Another body, or none at all, is no evidence.
    assert_eq!(
        one("rename-edited", &[("old()", "1")], &[("new()", "2")]),
        ["added t:A#new() => a.toy", "removed t:A#old() a.toy =>"]
    );
    assert_eq!(
        one("rename-abstract", &[("old()", "-")], &[("new()", "-")]),
        ["added t:A#new() => a.toy", "removed t:A#old() a.toy =>"]
    );
}

/// A callable that went to another definition: the same name is enough when both definitions
/// were there before and still are, and the same file is enough whatever the name.
#[test]
fn renames_of_callables_between_definitions() {
    let k = ("k()", "k");
    let get = ("get()", "1");
    assert_eq!(
        renames(
            "rename-by-name",
            &[
                ("a.toy", &class("A", &[k, get])),
                ("b.toy", &class("B", &[k]))
            ],
            &[
                ("a.toy", &class("A", &[k])),
                ("b.toy", &class("B", &[k, get]))
            ],
        ),
        ["renamed t:B#get() a.toy => b.toy was t:A#get() by name"]
    );
    // Moved and renamed.
    assert_eq!(
        renames(
            "rename-by-nothing",
            &[
                ("a.toy", &class("A", &[k, get])),
                ("b.toy", &class("B", &[k]))
            ],
            &[
                ("a.toy", &class("A", &[k])),
                ("b.toy", &class("B", &[k, ("got()", "1")]))
            ],
        ),
        ["removed t:A#get() a.toy =>", "added t:B#got() => b.toy"]
    );
    let both = |a: &[(&str, &str)], b: &[(&str, &str)]| class("A", a) + &class("B", b);
    assert_eq!(
        renames(
            "rename-by-file",
            &[("a.toy", &both(&[k, get], &[k]))],
            &[("a.toy", &both(&[k], &[k, ("got()", "1")]))],
        ),
        ["renamed t:B#got() a.toy was t:A#get() by file"]
    );
    // From a class that was renamed, to one that was there: `A` is not in both lists.
    let more = [k, ("x()", "x"), ("y()", "y")];
    let got = renames(
        "rename-out-of-renamed",
        &[
            (
                "a.toy",
                &(class("A", &more)
                    + "type t:A$In In pub 9 parent=t:A body=i\n\
                fn t:A$In#get() get pub 9 get() parent=t:A$In body=1\n"),
            ),
            ("b.toy", &class("B", &[k])),
        ],
        &[
            (
                "c.toy",
                &(class("C", &more) + "type t:C$In In pub 9 parent=t:C body=i\n"),
            ),
            ("b.toy", &class("B", &[k, get])),
        ],
    );
    assert!(
        got.contains(&"added t:B#get() => b.toy".to_owned()),
        "{got:?}"
    );
    assert!(
        got.contains(&"removed t:A$In#get() a.toy =>".to_owned()),
        "{got:?}"
    );
    // From a class that went, to one that was there: only the name says so.
    assert_eq!(
        renames(
            "rename-from-gone",
            &[("a.toy", &class("A", &[get])), ("b.toy", &class("B", &[k]))],
            &[("b.toy", &class("B", &[k, get]))],
        )
        .iter()
        .filter(|l| l.contains("renamed"))
        .count(),
        0
    );
}

#[test]
fn renames_same_getter_in_unrelated_types_does_not_pair() {
    let of = |name: &str, more: &str| class(name, &[("getId()", "id"), (more, more)]);
    let got = renames(
        "rename-getters",
        &[("Order.toy", &of("Order", "total()"))],
        &[("Customer.toy", &of("Customer", "email()"))],
    );
    assert_eq!(got.len(), 6, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");
}

/// Types with no fields all share one body hash, so their members have to agree.
#[test]
fn renames_types_never_on_the_hash_alone() {
    let none = |name: &str, a: String, b: String| {
        let got = renames(name, &[("old.toy", &a)], &[("new.toy", &b)]);
        assert!(
            !got.iter().any(|l| l.contains("renamed")),
            "{name}: {got:?}"
        );
    };
    none("rename-empty", class("A", &[]), class("B", &[]));
    // In one file too.
    let got = renames(
        "rename-empty-file",
        &[("a.toy", &class("A", &[]))],
        &[("a.toy", &class("B", &[]))],
    );
    assert_eq!(got, ["removed t:A a.toy =>", "added t:B => a.toy"]);
    none(
        "rename-other-members",
        class("A", &[("a()", "1")]),
        class("B", &[("b()", "1")]),
    );
    // One interface's two implementations: the same members, and the same constructor.
    none(
        "rename-handlers",
        class("A", &[("init()", "i"), ("handle()", "1")]),
        class("B", &[("init()", "i"), ("handle()", "2")]),
    );
    // One name in two places, with no member the same.
    let there = |ns: &str, body: &str| {
        format!(
            "type {ns}:M M pub 9 body=c\nfn {ns}:M#run() run pub 9 run() parent={ns}:M body={body}\n"
        )
    };
    none("rename-same-name", there("a", "1"), there("b", "2"));
    // With one the same, it is one type.
    assert_eq!(
        renames(
            "rename-package",
            &[("a/M.toy", &there("a", "1"))],
            &[("b/M.toy", &there("b", "1"))]
        ),
        [
            "renamed b:M a/M.toy => b/M.toy was a:M by members",
            "renamed b:M#run() a/M.toy => b/M.toy was a:M#run() by parent"
        ]
    );
    // With no members at all, the name and the signature are all there is.
    assert_eq!(
        renames(
            "rename-marker",
            &[("a/M.toy", "type a:M M pub 1 body=c\n")],
            &[("b/M.toy", "type b:M M pub 1 body=c\n")]
        ),
        ["renamed b:M a/M.toy => b/M.toy was a:M by name"]
    );
    // And a type is not a callable, whatever they share.
    none(
        "rename-kinds",
        "type t:M M pub 1 body=c\n".to_owned(),
        "fn u:M M pub 1 M() body=c\n".to_owned(),
    );
    // A name settles it before the members do: these two moved together, with the same code.
    let twin = |ns: &str| ["A", "B"].map(|n| class(n, &[("m()", "1")]).replace("t:", ns));
    let ([a, b], [new_a, new_b]) = (twin("a:"), twin("b:"));
    let got = renames(
        "rename-twins",
        &[("a/A.toy", &a), ("a/B.toy", &b)],
        &[("b/A.toy", &new_a), ("b/B.toy", &new_b)],
    );
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(
        got[0].starts_with("renamed b:A ") && got[0].contains(" was a:A by members"),
        "{got:?}"
    );
    // But one name with little in common does not win over another that is the same throughout:
    // both could be it, so neither is.
    let n = |ns: &str, name: &str, m: &[(&str, &str)]| {
        class(name, &[&[("init()", "i")], m].concat()).replace("t:", ns)
    };
    let sums = [("twice()", "2"), ("thrice()", "3")];
    let got = renames(
        "rename-weak-name",
        &[("p/Numbers.toy", &n("p:", "Numbers", &sums))],
        &[
            ("p/Ints.toy", &n("p:", "Ints", &sums)),
            ("z/Numbers.toy", &n("z:", "Numbers", &[("roman()", "r")])),
        ],
    );
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");
    // Two that could be the one: neither is.
    let got = renames(
        "rename-type-twice",
        &[("a.toy", &class("A", &[("m()", "1")]))],
        &[
            ("b.toy", &class("B", &[("m()", "1")])),
            ("c.toy", &class("C", &[("m()", "1")])),
        ],
    );
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");
}

/// What is under a renamed type goes with it by its place there, to any depth, also when its
/// body names the type and so changed.
#[test]
fn renames_members_follow_their_type() {
    let of = |name: &str, copy: &str, inner: &str| {
        format!(
            "type t:{name} {name} pub 9 body=c\n\
             fn t:{name}#a() a pub 9 a() parent=t:{name} body=1\n\
             fn t:{name}#b(int) b pub 9 b(int) parent=t:{name} body=2\n\
             fn t:{name}#c() c pub 9 c() parent=t:{name} body=4\n\
             fn t:{name}#copy({name}) copy pub 9 copy({name}):{name} parent=t:{name} body={copy}\n\
             type t:{name}$In In pub 9 parent=t:{name} body={inner}\n\
             fn t:{name}$In#up({name},In) up pub 9 up({name},In) parent=t:{name}$In body=up_{inner}\n"
        )
    };
    let base = of("Old", "new_Old", "x");
    let compare = of("New", "new_New", "y");
    assert_eq!(
        renames(
            "rename-follow",
            &[("Old.toy", &base)],
            &[("New.toy", &compare)]
        ),
        [
            "renamed t:New Old.toy => New.toy was t:Old by members",
            "renamed t:New#a() Old.toy => New.toy was t:Old#a() by parent",
            "renamed t:New#b(int) Old.toy => New.toy was t:Old#b(int) by parent",
            "renamed t:New#c() Old.toy => New.toy was t:Old#c() by parent",
            "renamed t:New#copy(New) Old.toy => New.toy was t:Old#copy(Old) by parent signature body",
            "renamed t:New$In Old.toy => New.toy was t:Old$In by parent body",
            "renamed t:New$In#up(New,In) Old.toy => New.toy was t:Old$In#up(Old,In) by parent signature body",
        ]
    );
    // One that was renamed inside the renamed type is still found by its body.
    let twice = compare
        .replace("New#a()", "New#z()")
        .replace(" a pub 9 a()", " z pub 9 z()");
    let got = renames(
        "rename-follow-twice",
        &[("a/M.toy", &of("M", "1", "x").replace("t:M", "p:M"))],
        &[(
            "b/M.toy",
            &twice.replace("t:New", "q:M").replace("New", "M"),
        )],
    );
    assert!(
        got.contains(&"renamed q:M#z() a/M.toy => b/M.toy was p:M#a() by parent".to_owned()),
        "{got:?}"
    );
}

/// What cannot be compared, what the other list still has elsewhere, and what two pack versions
/// stored is never paired. The first two still count as candidates.
#[test]
fn renames_leave_not_comparable_alone() {
    let k = ("k()", "k");
    let broken = |text: String| text + "oops x\n";
    let got = renames(
        "rename-flagged",
        &[("a.toy", &class("A", &[k, ("old()", "1")]))],
        &[("a.toy", &broken(class("A", &[k, ("new()", "1")])))],
    );
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");
    // Into a new file with a problem, where nothing says that the file moved.
    let got = renames(
        "rename-flagged-new",
        &[("Old.toy", &class("Old", &[("m()", "1")]))],
        &[("New.toy", &broken(class("New", &[("m()", "1")])))],
    );
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");

    // Its own file is gone and a broken one of its name came, so it may be in that one, however
    // like it another new type is.
    let m = |name: &str| class(name, &[("m()", "1")]);
    let got = renames(
        "rename-may-have-moved",
        &[("a/Old.toy", &m("Old"))],
        &[("b/Old.toy", "oops x\n"), ("c/New.toy", &m("New"))],
    );
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("renamed")), "{got:?}");

    // `t:A#old()` is still at another path, so it was not renamed, and `t:A#new()` may be its
    // copy: so `t:A#gone()` is not paired with that either.
    let a = |m: &[(&str, &str)]| class("A", m);
    let kept = a(&[k, ("old()", "1")]);
    let got = renames(
        "rename-held",
        &[
            ("x/a.toy", &a(&[k, ("old()", "1"), ("gone()", "1")])),
            ("y/a.toy", &kept),
        ],
        &[("x/a.toy", &a(&[k, ("new()", "1")])), ("y/a.toy", &kept)],
    );
    assert_eq!(
        got,
        [
            "removed t:A#gone() x/a.toy =>",
            "added t:A#new() => x/a.toy",
            "removed t:A#old() x/a.toy => held",
        ]
    );
    let got = renames(
        "rename-held-alone",
        &[("x/a.toy", &a(&[k, ("old()", "1")])), ("y/a.toy", &kept)],
        &[("x/a.toy", &a(&[k, ("new()", "1")])), ("y/a.toy", &kept)],
    );
    assert_eq!(got.len(), 2, "{got:?}");

    let name = "rename-versions";
    let dir = repo(
        name,
        &[("Old.toy", &class("Old", &[("m()", "1")]))],
        &[("New.toy", &class("New", &[("m()", "1")]))],
    );
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("base"), &registry());
    index_with(&mut idx, &handle, &branch("main"), &next_version());
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(counts(&d.summary.nodes), "+2 ~0 -2 >0 ?0");
    index_with(&mut idx, &handle, &branch("base"), &next_version());
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -0 >2 ?0");
}

/// More types alike than are told apart: none is paired, however well their members match.
#[test]
fn renames_of_very_many_alike_are_not_made() {
    let files = |ns: &str, n: usize| -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                let id = format!("{ns}{i}:M");
                let text = format!(
                    "type {id} M pub 9 body=c\nfn {id}#m{i}() m{i} pub 9 m{i}() parent={id} body={i}\n"
                );
                (format!("{ns}/{i}.toy"), text)
            })
            .collect()
    };
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    for (n, want) in [(16, 32), (17, 0)] {
        let (base, compare) = (files("a", n), files("b", n));
        let d = diff_branches(&format!("rename-many-{n}"), &of(&base), &of(&compare));
        assert_eq!(d.summary.nodes.renamed, want, "{n}");
    }
    // Any number of names, each once, are no trouble: with no members, and with the same ones.
    for (what, member) in [("empty", false), ("alike", true)] {
        let of_side = |side: &str| -> Vec<(String, String)> {
            (0..20)
                .map(|i| {
                    let id = format!("{side}:C{i}");
                    let mut text = format!("type {id} C{i} pub 9 body=c\n");
                    if member {
                        text.push_str(&format!("fn {id}#m() m pub 9 m() parent={id} body=1\n"));
                    }
                    (format!("{side}/C{i}.toy"), text)
                })
                .collect()
        };
        let (base, compare) = (of_side("a"), of_side("b"));
        let d = diff_branches(&format!("rename-many-{what}"), &of(&base), &of(&compare));
        assert_eq!(
            counts(&d.summary.nodes),
            format!("+0 ~0 -0 >{} ?0", if member { 40 } else { 20 })
        );
    }
}

/// Classes that implement one interface have the same members. When many move and one method of
/// each is edited, their names still tell them apart.
#[test]
fn renames_of_many_edited_classes_with_the_same_members() {
    let of_side = |side: &str, edit: &str| -> Vec<(String, String)> {
        (0..40)
            .map(|i| {
                let id = format!("{side}:H{i}");
                let text = format!(
                    "type {id} H{i} pub 9 body=c\n\
                     fn {id}#name() name pub 9 name() parent={id} body=n{i}\n\
                     fn {id}#handle() handle pub 9 handle() parent={id} body=h{i}{edit}\n"
                );
                (format!("{side}/H{i}.toy"), text)
            })
            .collect()
    };
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let (base, compare) = (of_side("p", ""), of_side("q", "x"));
    let d = diff_branches("rename-many-edited", &of(&base), &of(&compare));
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -0 >120 ?0");
}

/// Many of one name and body on one side only are candidates for nobody: they leave a rename that
/// has one candidate alone.
#[test]
fn renames_beside_many_alike_that_went() {
    let k = ("k()", "k");
    let get = ("get()", "1");
    let names: Vec<String> = (0..20).map(|i| format!("C{i}")).collect();
    let texts =
        |last: (&'static str, &'static str), rest: &[(&str, &str)]| -> Vec<(String, String)> {
            let of = |(i, n): (usize, &String)| {
                let text = if i == 0 {
                    class(n, &[k, last])
                } else {
                    class(n, rest)
                };
                (format!("{n}.toy"), text)
            };
            names.iter().enumerate().map(of).collect()
        };
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let (base, compare) = (texts(get, &[k, get]), texts(("key()", "1"), &[k]));
    let got = renames("rename-beside-many", &of(&base), &of(&compare));
    assert_eq!(got.len(), 20, "{got:?}");
    assert_eq!(got[0], "renamed t:C0#key() C0.toy was t:C0#get() by parent");
}

/// A definition whose type moved and kept its id is under the same parent at both places. One
/// outside any type needs its file to be there on both sides.
#[test]
fn renames_under_what_moved_and_outside_types() {
    let k = ("k()", "k");
    assert_eq!(
        renames(
            "rename-in-moved",
            &[("a/A.toy", &class("A", &[k, ("old()", "1")]))],
            &[("b/A.toy", &class("A", &[k, ("new()", "1")]))],
        ),
        [
            "renamed t:A a/A.toy => b/A.toy",
            "renamed t:A#k() a/A.toy => b/A.toy",
            "renamed t:A#new() a/A.toy => b/A.toy was t:A#old() by parent",
        ]
    );
    let f = |ns: &str| format!("fn {ns}:f f pub 9 f() body=1\n");
    let g = |ns: &str| format!("fn {ns}:g g pub 9 g() body=2\n");
    assert_eq!(
        renames(
            "rename-loose",
            &[("a.toy", &(f("a") + &g("a"))), ("b.toy", &g("b"))],
            &[("a.toy", &g("a")), ("b.toy", &(g("b") + &f("b")))],
        ),
        ["renamed b:f a.toy => b.toy was a:f by name"]
    );
    assert_eq!(
        renames(
            "rename-loose-gone",
            &[("a.toy", &f("a"))],
            &[("b.toy", &f("b"))]
        ),
        ["removed a:f a.toy =>", "added b:f => b.toy"]
    );
}

/// A type inside a renamed one goes with it, even when another place in the file now has one
/// that is more like it.
#[test]
fn renames_take_the_outermost_type_first() {
    let of = |name: &str, body: u8| {
        class(name, &[("a()", "1"), ("b()", "2"), ("c()", "3")])
            + &format!(
                "type t:{name}$In In pub 9 parent=t:{name} body=in\n\
                 fn t:{name}$In#m() m pub 9 m() parent=t:{name}$In body=m{body}\n"
            )
    };
    let other = "type t:Other Other pub 9 body=o\n";
    let gained = format!(
        "{other}type t:Other$In In pub 9 parent=t:Other body=in\n\
         fn t:Other$In#m() m pub 9 m() parent=t:Other$In body=m1\n"
    );
    let got = renames(
        "rename-outermost",
        &[("a.toy", &(of("Old", 1) + other))],
        &[("a.toy", &(of("New", 2) + &gained))],
    );
    for want in [
        "renamed t:New$In a.toy was t:Old$In by parent",
        "renamed t:New$In#m() a.toy was t:Old$In#m() by parent body",
        "added t:Other$In => a.toy",
        "added t:Other$In#m() => a.toy",
    ] {
        assert!(got.contains(&want.to_owned()), "{want}: {got:?}");
    }
}

/// A rename counts once in each parent on either side.
#[test]
fn renames_mark_the_parents_on_both_sides() {
    let of = |name: &str| class(name, &[("m()", "1")]);
    let d = diff_branches(
        "rename-parents",
        &[("x/a.toy", &of("Old"))],
        &[("x/a.toy", &of("New"))],
    );
    assert_eq!(counts(&d.summary.nodes), "+0 ~0 -0 >2 ?0");
    for id in ["t:Old", "t:New"] {
        let at = node(id, NodeKind::Type, "x/a.toy");
        assert_eq!(mark(&d, &at), marked("+0 ~0 -0 >1 ?0"), "{id}");
    }
    let x = group("unassigned", "x");
    assert_eq!(mark(&d, &x), marked("+0 ~0 -0 >2 ?0"));
    assert_eq!(mark(&d, &ParentRef::System), marked("+0 ~0 -0 >2 ?0"));
}

/// Every callable pair is what the rule gives when each removed one is held against each added
/// one, on many small repositories made at random.
#[test]
fn renames_agree_with_trying_every_pair() {
    #[derive(Clone, PartialEq)]
    struct Fun {
        class: usize,
        name: usize,
        body: usize,
    }
    let mut seed = 7_u64;
    let mut roll = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut pairs = 0;
    let mut base: Vec<(String, String)> = Vec::new();
    let mut compare = base.clone();
    let mut want: Vec<String> = Vec::new();
    // Each round is a set of classes of its own, in one repository.
    for round in 0..60 {
        // Six classes, two to a file; each may be on both sides or on one.
        let on: Vec<[bool; 2]> = (0..6)
            .map(|_| [[true, true], [true, true], [true, false], [false, true]][roll(4)])
            .collect();
        let mut funs: [Vec<Fun>; 2] = [Vec::new(), Vec::new()];
        for (side, funs) in funs.iter_mut().enumerate() {
            for (class, on) in on.iter().enumerate() {
                for name in 0..4 {
                    if on[side] && roll(3) == 0 {
                        let body = roll(6);
                        funs.push(Fun { class, name, body });
                    }
                }
            }
        }
        for (side, out) in [&mut base, &mut compare].into_iter().enumerate() {
            for file in 0..3 {
                let mut text = String::new();
                for class in [2 * file, 2 * file + 1] {
                    if on[class][side] {
                        let id = format!("r{round}:C{class}");
                        // No body hash, so no class is taken for another one.
                        text.push_str(&format!("type {id} C{class} pub 9\n"));
                        for f in funs[side].iter().filter(|f| f.class == class) {
                            let (n, b) = (f.name, f.body);
                            text.push_str(&format!(
                                "fn {id}#f{n} f{n} pub 9 f{n}() parent={id} body=r{round}b{b}\n"
                            ));
                        }
                    }
                }
                if !text.is_empty() {
                    out.push((format!("r{round}/{file}.toy"), text));
                }
            }
        }
        let [old, new] = &funs;
        let is_in =
            |f: &Fun, all: &[Fun]| all.iter().any(|g| g.class == f.class && g.name == f.name);
        let gone: Vec<&Fun> = old.iter().filter(|f| !is_in(f, new)).collect();
        let came: Vec<&Fun> = new.iter().filter(|f| !is_in(f, old)).collect();
        let linked = |a: &Fun, b: &Fun| {
            let stay = on[a.class] == [true; 2] && on[b.class] == [true; 2];
            a.body == b.body && (a.class / 2 == b.class / 2 || a.name == b.name && stay)
        };
        for a in &gone {
            let to: Vec<&&Fun> = came.iter().filter(|b| linked(a, b)).collect();
            if let [b] = to[..]
                && gone.iter().filter(|a| linked(a, b)).count() == 1
            {
                pairs += 1;
                want.push(format!(
                    "r{round}:C{}#f{} r{round}:C{}#f{}",
                    a.class, a.name, b.class, b.name
                ));
            }
        }
    }
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let d = diff_branches("rename-all-pairs", &of(&base), &of(&compare));
    let mut got: Vec<String> = d
        .nodes
        .iter()
        .filter(|n| n.linked_by.is_some())
        .map(|n| {
            format!(
                "{} {}",
                n.base.as_ref().unwrap().id,
                n.compare.as_ref().unwrap().id
            )
        })
        .collect();
    got.sort();
    want.sort();
    assert!(pairs > 40, "{pairs}");
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------- parents

const SYSTEM: &str = r#"{ "containers": [
  { "id": "sys:one", "label": "One", "paths": ["one/**"] },
  { "id": "sys:two", "label": "Two", "paths": ["two/**"] }
] }"#;

#[test]
fn parents_marked_up_to_the_system() {
    let text = |body: u8| {
        format!(
            "type t:A A pub 9 body=1\ntype t:A$In In pub 9 parent=t:A body=1\n\
             fn t:A$In#m m pub 9 m() parent=t:A$In body={body}\nfn t:A#n n pub 9 n() parent=t:A body=1\n"
        )
    };
    let system = (".arch/system.json", SYSTEM);
    let u = "type t:U U pub 1 body=u\n";
    let d = diff_branches(
        "diff-parents",
        &[system, ("one/x/y/a.toy", &text(1)), ("lib/u.toy", "")],
        &[system, ("one/x/y/a.toy", &text(2)), ("lib/u.toy", u)],
    );
    assert_eq!(
        lines(&d),
        [
            "added t:U => lib/u.toy",
            "modified t:A$In#m one/x/y/a.toy body"
        ]
    );
    let changed = "+0 ~1 -0 >0 ?0";
    let a = "one/x/y/a.toy";
    assert_eq!(
        mark(&d, &node("t:A$In", NodeKind::Type, a)),
        marked(changed)
    );
    assert_eq!(mark(&d, &node("t:A", NodeKind::Type, a)), marked(changed));
    // The method itself is not its own parent, and its unchanged neighbour is no parent.
    assert_eq!(mark(&d, &node("t:A$In#m", NodeKind::Callable, a)), None);
    for dir in ["one/x/y", "one/x", "one", ""] {
        assert_eq!(mark(&d, &group("sys:one", dir)), marked(changed), "{dir}");
    }
    let container = |id: &str| ParentRef::Container { id: id.to_owned() };
    assert_eq!(mark(&d, &container("sys:one")), marked(changed));
    assert_eq!(mark(&d, &container("sys:two")), None);
    assert_eq!(mark(&d, &container("unassigned")), marked("+1 ~0 -0 >0 ?0"));
    assert_eq!(
        mark(&d, &group("unassigned", "lib")),
        marked("+1 ~0 -0 >0 ?0")
    );
    assert_eq!(mark(&d, &ParentRef::System), marked("+1 ~1 -0 >0 ?0"));
    assert_eq!(d.parents.len(), 1 + 2 + 4 + 2 + 2);
    assert_eq!(
        d.nodes[1].compare.as_ref().unwrap().container.as_deref(),
        Some("sys:one")
    );
    assert_eq!(d.nodes[0].compare.as_ref().unwrap().container, None);
}

/// A move counts under what it left and what it joined, once in what holds both.
#[test]
fn parents_of_a_move_on_both_sides() {
    let system = (".arch/system.json", SYSTEM);
    let m = "type t:M M pub 9 body=1\nfn t:M#m m pub 9 m() parent=t:M body=1\n";
    let d = diff_branches(
        "diff-parents-move",
        &[system, ("one/a/M.toy", m)],
        &[system, ("one/b/M.toy", m)],
    );
    let moved = "+0 ~0 -0 >2 ?0";
    for dir in ["one/a", "one/b", "one", ""] {
        assert_eq!(mark(&d, &group("sys:one", dir)), marked(moved), "{dir}");
    }
    assert_eq!(mark(&d, &ParentRef::System), marked(moved));
    for path in ["one/a/M.toy", "one/b/M.toy"] {
        assert_eq!(
            mark(&d, &node("t:M", NodeKind::Type, path)),
            marked("+0 ~0 -0 >1 ?0"),
            "{path}"
        );
    }
    let d = diff_branches(
        "diff-parents-move-across",
        &[system, ("one/a/M.toy", m)],
        &[system, ("two/a/M.toy", m)],
    );
    for (container, dirs) in [
        ("sys:one", ["one/a", "one", ""]),
        ("sys:two", ["two/a", "two", ""]),
    ] {
        let at = ParentRef::Container {
            id: container.to_owned(),
        };
        assert_eq!(mark(&d, &at), marked(moved));
        for dir in dirs {
            assert_eq!(
                mark(&d, &group(container, dir)),
                marked(moved),
                "{container} {dir}"
            );
        }
    }
    assert_eq!(mark(&d, &ParentRef::System), marked(moved));
}

/// A file whose container changed counts in both containers.
#[test]
fn parents_follow_each_sides_containers() {
    let to_two = SYSTEM
        .replace("one/**", "none/**")
        .replace("two/**", "one/**");
    let d = diff_branches(
        "diff-parents-claims",
        &[
            (".arch/system.json", SYSTEM),
            ("one/a.toy", "type t:A A pub 1 body=1\n"),
        ],
        &[
            (".arch/system.json", &to_two),
            ("one/a.toy", "type t:A A pub 1 body=2\n"),
            ("one/new/b.toy", ""),
        ],
    );
    // One that is on one side only has that side's container only.
    let new = |id| file_mark(&d, &group(id, "one/new"));
    assert_eq!(
        (new("sys:one"), new("sys:two")),
        (None, marked("+1 ~0 -0 ?0"))
    );
    for id in ["sys:one", "sys:two"] {
        let at = ParentRef::Container { id: id.to_owned() };
        assert_eq!(mark(&d, &at), marked("+0 ~1 -0 >0 ?0"), "{id}");
        assert_eq!(
            mark(&d, &group(id, "one")),
            marked("+0 ~1 -0 >0 ?0"),
            "{id}"
        );
        // So does the file, and once in the system.
        let added = u8::from(id == "sys:two");
        assert_eq!(
            file_mark(&d, &at),
            marked(&format!("+{added} ~1 -0 ?0")),
            "{id}"
        );
    }
    assert_eq!(mark(&d, &ParentRef::System), marked("+0 ~1 -0 >0 ?0"));
    assert_eq!(file_mark(&d, &ParentRef::System), marked("+1 ~1 -0 ?0"));
}

/// A type that gained a type around it: a change under it counts in both, once.
#[test]
fn parents_that_differ_between_the_sides_each_count_once() {
    let x = |parent: &str, body: u8| {
        format!("type t:X X pub 9 {parent} body=1\nfn t:X#m m pub 9 m() parent=t:X body={body}\n")
    };
    let nested = format!("type t:A A pub 9 body=1\n{}", x("parent=t:A", 2));
    for (name, base, compare) in [
        ("diff-parents-gained", x("", 1), nested.clone()),
        ("diff-parents-lost", nested, x("", 1)),
    ] {
        let d = diff_branches(name, &[("a.toy", &base)], &[("a.toy", &compare)]);
        assert!(lines(&d).contains(&"modified t:X#m a.toy body".to_owned()));
        for id in ["t:X", "t:A"] {
            let at = node(id, NodeKind::Type, "a.toy");
            assert_eq!(mark(&d, &at), marked("+0 ~1 -0 >0 ?0"), "{name} {id}");
        }
    }
}

/// What cannot be compared is counted, and does not say that something changed in the definition
/// around it. The file did change, so what holds the file is marked.
#[test]
fn parents_of_what_cannot_be_compared_are_marked_for_their_file_only() {
    let d = diff_branches(
        "diff-parents-unknown",
        &[("a.toy", TWO)],
        &[("a.toy", "type t:A A pub 9 body=1\noops x\n")],
    );
    assert_eq!(lines(&d), ["not_comparable t:A#m a.toy => (flagged)"]);
    let unknown = "+0 ~0 -0 >0 ?1".to_owned();
    let a = node("t:A", NodeKind::Type, "a.toy");
    assert_eq!(mark(&d, &a), Some((unknown.clone(), false)));
    assert_eq!(mark(&d, &ParentRef::System), Some((unknown, true)));
    for at in [a, ParentRef::System] {
        assert_eq!(file_mark(&d, &at).unwrap().0, "+0 ~1 -0 ?1", "{at:?}");
    }
}

/// A changed file marks what holds it when no definition says so: a changed import, a file too
/// large to index, and one no container claims. A README marks nothing.
#[test]
fn parents_count_changed_files() {
    let system = (".arch/system.json", SYSTEM);
    let a = "type t:A A pub 1\n";
    let big = huge("type t:Big Big pub 1\n");
    let d = diff_branches(
        "diff-parents-files",
        &[
            system,
            ("one/x/a.toy", &format!("import p.One\n{a}")),
            ("one/x/gone.toy", "import p.One\n"),
            ("two/README.md", "one\n"),
            ("lib/same.toy", a),
        ],
        &[
            system,
            ("one/x/a.toy", &format!("import p.Two\n{a}")),
            ("one/y/big.toy", &big),
            ("two/README.md", "two\n"),
            ("lib/same.toy", a),
            ("lib/half.toy", "oops x\n"),
        ],
    );
    assert!(d.nodes.is_empty(), "{:?}", lines(&d));
    let container = |id: &str| ParentRef::Container { id: id.to_owned() };
    for (at, want) in [
        (ParentRef::System, "+2 ~1 -1 ?2"),
        (container("sys:one"), "+1 ~1 -1 ?1"),
        (container("unassigned"), "+1 ~0 -0 ?1"),
        (group("sys:one", ""), "+1 ~1 -1 ?1"),
        (group("sys:one", "one"), "+1 ~1 -1 ?1"),
        (group("sys:one", "one/x"), "+0 ~1 -1 ?0"),
        (group("sys:one", "one/y"), "+1 ~0 -0 ?1"),
        (group("unassigned", "lib"), "+1 ~0 -0 ?1"),
        (group("unassigned", ""), "+1 ~0 -0 ?1"),
    ] {
        assert_eq!(file_mark(&d, &at), marked(want), "{at:?}");
        assert_eq!(mark(&d, &at), marked("+0 ~0 -0 >0 ?0"), "{at:?}");
    }
    assert_eq!(d.parents.len(), 9);
    assert_eq!(file_counts(&d.summary.files), "+2 ~1 -1 ?2");
}

// ---------------------------------------------------------------------- the answer

fn busy(name: &str) -> (PathBuf, Index) {
    let base: Vec<(String, String)> = (0..150)
        .map(|i| (format!("d{}/f{i:03}.toy", i % 7), format!("type t:C{i:03} C{i:03} pub 9 body=1\nfn t:C{i:03}#m m pub 9 m() parent=t:C{i:03} body=1\n")))
        .collect();
    let compare: Vec<(String, String)> = base
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 5 != 0)
        .map(|(i, (p, t))| match i % 3 {
            0 => (p.replace("d", "e"), t.clone()),
            1 => (p.clone(), t.replace("body=1\nfn", "body=2\nfn")),
            _ => (
                p.clone(),
                format!("{t}oops x\nfn t:new{i} new{i} pub 9 new()\n"),
            ),
        })
        .collect();
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let dir = repo(name, &of(&base), &of(&compare));
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    for b in ["base", "main"] {
        index_with(&mut idx, &handle, &branch(b), &registry());
    }
    (dir, idx)
}

#[test]
fn diff_is_the_same_on_every_run() {
    let (dir, mut idx) = busy("diff-stable");
    let first = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert!(first.nodes.len() > 100, "{}", first.nodes.len());
    let n = &first.summary.nodes;
    assert!(n.added > 0 && n.modified > 0 && n.removed > 0 && n.renamed > 0);
    let text = serde_json::to_string(&first).unwrap();
    for _ in 0..3 {
        // Hash maps start from another seed each time.
        let again = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
        assert_eq!(serde_json::to_string(&again).unwrap(), text);
    }
    // The other way round, every change is its opposite.
    let back = diff_of(&dir, &mut idx, &branch("base"), &branch("main"));
    let b = &back.summary.nodes;
    assert_eq!((b.added, b.removed), (n.removed, n.added));
    assert_eq!(
        (b.modified, b.renamed, b.not_comparable),
        (n.modified, n.renamed, n.not_comparable)
    );
}

#[test]
fn diff_json_shape_is_pinned() {
    let d = diff_branches(
        "diff-json",
        &[(
            "a.toy",
            "type t:A A pub 9 body=1\nfn t:A#m m pub 9 m() parent=t:A body=1\n",
        )],
        &[(
            "a.toy",
            "type t:A A pub 9 body=1\nfn t:A#m m pub 9 m() parent=t:A body=2\noops x\n",
        )],
    );
    let mut json = serde_json::to_value(&d).unwrap();
    let snapshots = json["snapshots"].take();
    assert!(snapshots["compare"]["commit"].is_string() && snapshots["base"]["commit"].is_string());
    let side = serde_json::json!({
        "id": "t:A#m", "label": "m", "kind": "callable", "packKind": "function",
        "path": "a.toy", "lines": { "start": 1, "end": 9 }, "container": null
    });
    let counts = serde_json::json!({
        "added": 0, "modified": 1, "removed": 0, "renamed": 0, "notComparable": 0
    });
    let files = serde_json::json!({ "added": 0, "modified": 1, "removed": 0, "notComparable": 1 });
    let declared = serde_json::json!({
        "added": 0, "modified": 0, "removed": 0, "bookkeeping": 0, "notComparable": 0
    });
    let parent = |at: serde_json::Value| {
        serde_json::json!({
            "at": at, "counts": counts, "files": files, "containsChanges": true
        })
    };
    let want = serde_json::json!({
        "snapshots": null,
        "summary": {
            "nodes": counts,
            "files": files,
            "annotations": declared,
            "flows": declared,
            "flowSteps": { "added": 0, "modified": 0, "removed": 0 },
            "system": declared
        },
        "files": [{
            "path": "a.toy", "change": "modified", "base": null,
            "compare": {
                "reasons": ["flagged"],
                "problems": { "items": [{ "line": 2, "message": "x" }], "total": 1 }
            }
        }],
        "nodes": [{
            "change": "modified", "base": side, "compare": side, "fields": ["body"],
            "linkedBy": null, "reason": null, "stillHeld": false
        }],
        "parents": [
            parent(serde_json::json!({ "parent": "system" })),
            parent(serde_json::json!({ "parent": "container", "id": "unassigned" })),
            parent(serde_json::json!({ "parent": "group", "container": "unassigned", "dir": "" })),
            parent(serde_json::json!({
                "parent": "node", "id": "t:A", "kind": "type", "path": "a.toy"
            })),
        ],
        "annotations": [],
        "flows": [],
        "system": [],
        "otherFiles": 0,
        "skippedPaths": 0,
        "changedLinks": 0,
        "problems": { "items": [], "total": 0 },
        "baseProblems": { "items": [], "total": 0 }
    });
    assert_eq!(json, want);
}

/// Every mark is what counting each change up from both its places gives, one by one: for moves
/// within a container and between two, at several depths, and for definitions around changes.
#[test]
fn parents_agree_with_counting_each_change_by_itself() {
    let class = |i: usize, body: usize| {
        format!(
            "type t:C{i} C{i} pub 9 body=1\ntype t:C{i}$In In pub 9 parent=t:C{i} body=1\n\
             fn t:C{i}$In#m m pub 9 m() parent=t:C{i}$In body={body}\n\
             fn t:C{i}#n n pub 9 n() parent=t:C{i} body={body}\n"
        )
    };
    let dirs = [
        "one/a/b/c",
        "one/a/b",
        "one/a/x",
        "one",
        "two/a",
        "",
        "lib/z",
    ];
    let at = |i: usize, d: usize| match dirs[d % dirs.len()] {
        "" => format!("C{i}.toy"),
        dir => format!("{dir}/C{i}.toy"),
    };
    let base: Vec<(String, String)> = (0..60).map(|i| (at(i, i), class(i, 1))).collect();
    // One in three moves, each to the next few directories in turn; one in two changes.
    let compare: Vec<(String, String)> = (0..60)
        .filter(|i| i % 11 != 0)
        .map(|i| {
            let to = if i % 3 == 0 { i + 1 + i / 7 } else { i };
            (at(i, to), class(i, 1 + i % 2))
        })
        .collect();
    let with_system = |v: &'static str, files: &[(String, String)]| {
        let mut out = vec![(".arch/system.json".to_owned(), v.to_owned())];
        out.extend(files.iter().cloned());
        out
    };
    let (base, compare) = (with_system(SYSTEM, &base), with_system(SYSTEM, &compare));
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let d = diff_branches("diff-parents-all", &of(&base), &of(&compare));
    let n = &d.summary.nodes;
    assert!(n.removed > 0 && n.modified > 0 && n.renamed > 0, "{n:?}");

    // Four counts of definitions, then three of files.
    let mut want: std::collections::BTreeMap<String, [u64; 7]> = Default::default();
    for change in &d.nodes {
        let mut held: std::collections::BTreeSet<String> = Default::default();
        for side in [&change.base, &change.compare].into_iter().flatten() {
            let container = side.container.as_deref().unwrap_or("unassigned");
            held.insert("system".to_owned());
            held.insert(format!("container {container}"));
            let mut dir = side.path.as_str();
            while let Some(i) = dir.rfind('/') {
                dir = &dir[..i];
                held.insert(format!("group {container} {dir}"));
            }
            held.insert(format!("group {container} "));
            let mut id = side.id.as_str();
            while let Some(i) = id.rfind(['#', '$']) {
                id = &id[..i];
                held.insert(format!("node {id} {}", side.path));
            }
        }
        for parent in held {
            let slot = match word(change.change).as_str() {
                "added" => 0,
                "modified" => 1,
                "removed" => 2,
                "renamed" => 3,
                other => panic!("{other}"),
            };
            want.entry(parent).or_default()[slot] += 1;
        }
    }
    for file in &d.files {
        let slot = match word(file.change).as_str() {
            "added" => 4,
            "modified" => 5,
            "removed" => 6,
            other => panic!("{other}"),
        };
        let container = match file.path.split_once('/') {
            Some(("one", _)) => "sys:one",
            Some(("two", _)) => "sys:two",
            _ => "unassigned",
        };
        let mut held = vec!["system".to_owned(), format!("container {container}")];
        let mut dir = file.path.as_str();
        while let Some(i) = dir.rfind('/') {
            dir = &dir[..i];
            held.push(format!("group {container} {dir}"));
        }
        held.push(format!("group {container} "));
        for (parent, counts) in &mut want {
            if held.contains(parent) || parent.ends_with(&format!(" {}", file.path)) {
                counts[slot] += 1;
            }
        }
    }
    let got: std::collections::BTreeMap<String, [u64; 7]> = d
        .parents
        .iter()
        .map(|p| {
            let at = match &p.at {
                ParentRef::System => "system".to_owned(),
                ParentRef::Container { id } => format!("container {id}"),
                ParentRef::Group { container, dir } => format!("group {container} {dir}"),
                ParentRef::Node { id, path, .. } => format!("node {id} {path}"),
                other => panic!("{other:?}"),
            };
            let (c, f) = (&p.counts, &p.files);
            (
                at,
                [
                    c.added, c.modified, c.removed, c.renamed, f.added, f.modified, f.removed,
                ],
            )
        })
        .collect();
    assert_eq!(got.len(), d.parents.len(), "each parent once");
    assert_eq!(got, want);
}

/// Links and submodules are never read, so a changed one is counted: it must not look as if
/// nothing changed. A file that became a link is both.
#[cfg(unix)]
#[test]
fn changed_links_are_counted() {
    let name = "diff-links";
    let a = ("a.toy", "type t:A A pub 1\n");
    let dir = repo(name, &[a], &[a]);
    git(&dir, &["checkout", "-q", "base"]);
    support::symlink(&dir, "docs/a.txt", "Link.toy");
    let id = git(&dir, &["rev-parse", "HEAD"]);
    git(
        &dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{id},sub"),
        ],
    );
    write(&dir, "file.toy", "type t:F F pub 1\n");
    git(&dir, &["add", "Link.toy", "file.toy"]);
    git(&dir, &["commit", "-q", "-m", "links"]);
    git(&dir, &["checkout", "-q", "-B", "main"]);
    std::fs::remove_file(dir.join("Link.toy")).unwrap();
    support::symlink(&dir, "docs/b.txt", "Link.toy");
    git(&dir, &["add", "Link.toy"]);
    git(&dir, &["commit", "-q", "-m", "elsewhere"]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    for b in ["base", "main"] {
        index_with(&mut idx, &handle, &branch(b), &registry());
    }
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert!(d.files.is_empty() && d.nodes.is_empty());
    assert_eq!(d.changed_links, Some(1));
    // The submodule moves, and the file becomes a link.
    let id = git(&dir, &["rev-parse", "HEAD"]);
    git(
        &dir,
        &["update-index", "--cacheinfo", &format!("160000,{id},sub")],
    );
    std::fs::remove_file(dir.join("file.toy")).unwrap();
    support::symlink(&dir, "a.toy", "file.toy");
    git(&dir, &["add", "file.toy"]);
    git(&dir, &["commit", "-q", "-m", "more"]);
    index_with(&mut idx, &handle, &branch("main"), &registry());
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(files(&d), ["removed file.toy"]);
    assert_eq!(d.changed_links, Some(3));
}

/// With the working tree, the two stored lists are all there is to go by: a new file too large to
/// index is in neither, so it is not seen and marks nothing. Between two commits it is.
#[test]
fn a_new_file_too_large_is_not_seen_in_the_working_tree() {
    let name = "diff-worktree-big";
    let a = ("a.toy", "type t:A A pub 1\n");
    let big = huge("");
    let dir = repo(name, &[a], &[a, ("q/big.toy", &big)]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    for source in [&branch("base"), &branch("main"), &Source::Worktree] {
        index_with(&mut idx, &handle, source, &registry());
    }
    let d = diff_of(&dir, &mut idx, &branch("main"), &branch("base"));
    assert_eq!(
        file_mark(&d, &group("unassigned", "q")),
        marked("+1 ~0 -0 ?1")
    );
    let d = diff_of(&dir, &mut idx, &Source::Worktree, &branch("base"));
    assert!(d.files.is_empty() && d.parents.is_empty(), "{:?}", d.files);
}

/// A list that was never indexed is named.
#[test]
fn diff_of_a_list_that_is_not_indexed() {
    let name = "diff-unlisted";
    let dir = repo(name, &[("a.toy", TWO)], &[("a.toy", "")]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &handle, &branch("main"), &registry());
    let mut cache = QueryCache::new();
    let got = Query::new(&mut idx, &handle, &mut cache).diff(&branch("main"), &branch("base"));
    assert!(
        matches!(&got, Err(QueryError::NotIndexed { list }) if list == "refs/heads/base"),
        "{got:?}"
    );
}

// ---------------------------------------------------------------------- the meaning layer

/// One line per flow and per step of it that differs.
fn flow_lines(d: &Diff) -> Vec<String> {
    let mut out = Vec::new();
    for f in &d.flows {
        let mut line = format!("{} {}", word(f.change), f.id);
        for field in &f.fields {
            line.push_str(&format!(" {}", word(field)));
        }
        if f.reordered {
            line.push_str(" reordered");
        }
        if let Some(r) = f.reason {
            line.push_str(&format!(" ({})", word(r)));
        }
        out.push(line);
        for s in &f.steps {
            let side = |s: &Option<StepSide>| {
                s.as_ref().map(|s| {
                    let label = s.label.as_deref().unwrap_or("-");
                    format!("{}:{}>{}:{label}", s.position, s.from, s.to)
                })
            };
            let ends: Vec<String> = [side(&s.base), side(&s.compare)]
                .into_iter()
                .flatten()
                .collect();
            out.push(format!("  {} {}", word(s.change), ends.join(" => ")));
        }
    }
    out
}

/// One line per annotation that differs.
fn annotation_lines(d: &Diff) -> Vec<String> {
    d.annotations
        .iter()
        .map(|a| {
            let mut line = format!("{} {}", word(a.change), a.id);
            if let Some(was) = &a.base_id {
                line.push_str(&format!(" was {was}"));
            }
            for field in &a.fields {
                line.push_str(&format!(" {}", word(field)));
            }
            if let Some(r) = a.reason {
                line.push_str(&format!(" ({})", word(r)));
            }
            line.push_str(&match a.node {
                Some(p) => format!(" in {}", word(p)),
                None => " in none".to_owned(),
            });
            line
        })
        .collect()
}

/// One line per entry of `system.json` that differs.
fn system_lines(d: &Diff) -> Vec<String> {
    d.system
        .iter()
        .map(|s| {
            let at = serde_json::to_value(&s.at).unwrap();
            let name = |k: &str| at[k].as_str().unwrap_or_default().to_owned();
            let id = match at["entry"] == "relation" {
                true => format!("{}-{}-{}", name("from"), name("relation"), name("to")),
                false => name("id"),
            };
            let mut line = format!("{} {} {id}", word(s.change), name("entry"));
            for field in &s.fields {
                line.push_str(&format!(" {}", word(field)));
            }
            if let Some(r) = s.reason {
                line.push_str(&format!(" ({})", word(r)));
            }
            line
        })
        .collect()
}

/// The counts of a declared kind, as `+added ~modified -removed =bookkeeping ?unknown`.
fn declared(c: &DeclaredCounts) -> String {
    format!(
        "+{} ~{} -{} ={} ?{}",
        c.added, c.modified, c.removed, c.bookkeeping, c.not_comparable
    )
}

/// A flow file with one flow `id`, whose other keys are `rest` and whose steps are `steps`, each
/// `from>to` or `from>to:label`.
fn flow(id: &str, rest: &str, steps: &[&str]) -> String {
    format!("{{ \"flows\": [{}] }}", one_flow(id, rest, steps))
}

fn one_flow(id: &str, rest: &str, steps: &[&str]) -> String {
    let steps: Vec<String> = steps
        .iter()
        .map(|s| {
            let (ends, label) = match s.split_once(':') {
                Some((ends, label)) => (ends, format!(", \"label\": \"{label}\"")),
                None => (*s, String::new()),
            };
            let (from, to) = ends.split_once('>').unwrap();
            format!("{{ \"from\": \"{from}\", \"to\": \"{to}\"{label} }}")
        })
        .collect();
    format!(
        "{{ \"id\": \"{id}\", {rest} \"steps\": [{}] }}",
        steps.join(", ")
    )
}

/// A module file with these annotations, each an id and the annotation's JSON.
fn module(annotations: &[(&str, &str)]) -> String {
    let each: Vec<String> = annotations
        .iter()
        .map(|(id, a)| format!("\"{id}\": {a}"))
        .collect();
    format!(
        "{{ \"module\": \"m\", \"annotations\": {{ {} }} }}",
        each.join(", ")
    )
}

const API: &str = "\"type\": \"api\",";
const FLOWS: &str = ".arch/flows/f.arch.json";

#[test]
fn flows_steps_added_relabelled_removed() {
    let old = flow("api:x", API, &["a>b:one", "b>c", "c>d:gone", "a>b:two"]);
    let new = flow("api:x", API, &["a>b:one", "b>c:now", "a>b:two", "d>e"]);
    let d = diff_branches("diff-flow-steps", &[(FLOWS, &old)], &[(FLOWS, &new)]);
    assert_eq!(
        flow_lines(&d),
        [
            "modified api:x steps",
            "  modified 1:b>c:- => 1:b>c:now",
            "  added 3:d>e:-",
            "  removed 2:c>d:gone",
        ]
    );
    assert_eq!(declared(&d.summary.flows), "+0 ~1 -0 =0 ?0");
    let steps = &d.summary.flow_steps;
    assert_eq!((steps.added, steps.modified, steps.removed), (1, 1, 1));
    // A flow is in no box, and its file is not code.
    assert!(d.parents.is_empty() && d.nodes.is_empty() && d.files.is_empty());

    // A whole flow comes or goes with every step it has, also into another file.
    let two = ("svc/.arch.json", {
        let one = one_flow("api:y", API, &["p>q", "q>r"]);
        format!("{{ \"module\": \"m\", \"flows\": [{one}] }}")
    });
    let base = [(FLOWS, old.as_str())];
    let compare = [(two.0, two.1.as_str())];
    let d = diff_branches("diff-flow-whole", &base, &compare);
    assert_eq!(
        flow_lines(&d),
        [
            "removed api:x",
            "  removed 0:a>b:one",
            "  removed 1:b>c:-",
            "  removed 2:c>d:gone",
            "  removed 3:a>b:two",
            "added api:y",
            "  added 0:p>q:-",
            "  added 1:q>r:-",
        ]
    );
    assert_eq!(d.flows[1].compare.as_deref(), Some("svc/.arch.json"));
    assert_eq!((&d.flows[1].base, &d.flows[0].compare), (&None, &None));
}

#[test]
fn flows_reordered_is_modified() {
    let run = |name: &str, old: &[&str], new: &[&str]| {
        let (old, new) = (flow("f", API, old), flow("f", API, new));
        flow_lines(&diff_branches(name, &[(FLOWS, &old)], &[(FLOWS, &new)]))
    };
    assert_eq!(
        run(
            "diff-flow-order",
            &["a>b", "b>c", "c>d"],
            &["b>c", "a>b", "c>d"]
        ),
        ["modified f steps reordered"]
    );
    // A step put in between moves the others along, and is all that is said.
    assert_eq!(
        run("diff-flow-between", &["a>b", "b>c"], &["a>b", "x>y", "b>c"]),
        ["modified f steps", "  added 1:x>y:-"]
    );
    // One of two alike goes: the first stays the first.
    assert_eq!(
        run("diff-flow-alike", &["a>b", "b>c", "a>b"], &["a>b", "b>c"]),
        ["modified f steps", "  removed 2:a>b:-"]
    );
}

/// Each part of a flow besides its steps counts, tickets and approvals only as bookkeeping. One
/// declared in another file is the same flow.
#[test]
fn flows_fields_and_bookkeeping() {
    let approved = "\"approvals\": { \"arch\": { \"status\": \"approved\", \"by\": \"a@b.c\", \"date\": \"2026-01-01\" } },";
    let plain = flow("f", API, &["a>b"]);
    let run = |name: &str, rest: &str| {
        let new = flow("f", rest, &["a>b"]);
        let d = diff_branches(name, &[(FLOWS, &plain)], &[(FLOWS, &new)]);
        (flow_lines(&d), declared(&d.summary.flows))
    };
    let modified = "+0 ~1 -0 =0 ?0".to_owned();
    let bookkeeping = "+0 ~0 -0 =1 ?0".to_owned();
    for (name, rest, line, counts) in [
        (
            "type",
            "\"type\": \"event\",".to_owned(),
            "modified f type",
            &modified,
        ),
        (
            "label",
            format!("{API} \"label\": \"L\","),
            "modified f label",
            &modified,
        ),
        (
            "tags",
            format!("{API} \"tags\": [\"t\"],"),
            "modified f tags",
            &modified,
        ),
        (
            "tickets",
            format!("{API} \"tickets\": [\"AB-1\"],"),
            "bookkeeping f tickets",
            &bookkeeping,
        ),
        (
            "approvals",
            format!("{API} {approved}"),
            "bookkeeping f approvals",
            &bookkeeping,
        ),
        (
            "both",
            format!("{API} \"label\": \"L\", {approved}"),
            "modified f label approvals",
            &modified,
        ),
    ] {
        let got = run(&format!("diff-flow-field-{name}"), &rest);
        assert_eq!(got, (vec![line.to_owned()], counts.clone()), "{name}");
    }
    let elsewhere = [(".arch/flows/g.arch.json", plain.as_str())];
    let d = diff_branches("diff-flow-elsewhere", &[(FLOWS, &plain)], &elsewhere);
    assert_eq!(flow_lines(&d), Vec::<String>::new());
}

const MEANT: &str = "type t:A A pub 9 body=a\nfn t:A#m m pub 9 m() parent=t:A body=1\n\
    fn t:A#n n pub 9 n() parent=t:A body=2\n";
const MODULE: &str = "svc/.arch.json";
const SVC: &str = r#"{ "containers": [{ "id": "c:svc", "label": "Svc", "paths": ["svc/**"] }] }"#;

/// Every part of an annotation but the bookkeeping marks its node, though no code changed, and
/// the node marks everything around it.
#[test]
fn meaning_change_marks_the_node() {
    let code = ("svc/a/x.toy", MEANT);
    let system = (".arch/system.json", SVC);
    let old = module(&[("t:A#m", r#"{ "description": "old" }"#)]);
    for (field, new) in [
        ("description", r#"{ "description": "new" }"#),
        ("tags", r#"{ "description": "old", "tags": ["t"] }"#),
        (
            "lifecycle",
            r#"{ "description": "old", "lifecycle": "live" }"#,
        ),
        (
            "infra",
            r#"{ "description": "old", "infra": ["infra:db"] }"#,
        ),
        (
            "docs",
            r#"{ "description": "old", "links": { "docs": ["d.md"] } }"#,
        ),
    ] {
        let new = module(&[("t:A#m", new)]);
        let d = diff_branches(
            &format!("diff-meaning-{field}"),
            &[code, system, (MODULE, &old)],
            &[code, system, (MODULE, &new)],
        );
        assert_eq!(
            annotation_lines(&d),
            [format!("modified t:A#m {field} in both")]
        );
        assert_eq!(lines(&d), ["modified t:A#m svc/a/x.toy meaning"]);
        assert_eq!(counts(&d.summary.nodes), "+0 ~1 -0 >0 ?0");
        assert_eq!(declared(&d.summary.annotations), "+0 ~1 -0 =0 ?0");
        // No file changed, and still all of these hold a change.
        assert!(d.files.is_empty());
        let one = marked("+0 ~1 -0 >0 ?0");
        for at in [
            ParentRef::System,
            ParentRef::Container {
                id: "c:svc".to_owned(),
            },
            group("c:svc", ""),
            group("c:svc", "svc"),
            group("c:svc", "svc/a"),
            node("t:A", NodeKind::Type, "svc/a/x.toy"),
        ] {
            assert_eq!(mark(&d, &at), one, "{at:?}");
            assert_eq!(file_mark(&d, &at), marked("+0 ~0 -0 ?0"));
        }
        assert_eq!(d.parents.len(), 6);
        // Both sides are whole.
        let n = &d.nodes[0];
        assert_eq!(n.base, n.compare);
        assert_eq!(n.base.as_ref().unwrap().container.as_deref(), Some("c:svc"));
    }
}

/// Approvals, tickets and pull requests are listed and mark nothing, whichever way they change,
/// also in an annotation that holds nothing else.
#[test]
fn meaning_bookkeeping_is_listed_only() {
    let code = ("svc/a/x.toy", MEANT);
    let approval = |status: &str, date: &str| {
        format!(
            r#""approvals": {{ "arch": {{ "status": "{status}", "by": "a@b.c", "date": "{date}" }} }}"#
        )
    };
    let first = format!("{{ {} }}", approval("approved", "2026-01-01"));
    let later = format!("{{ {} }}", approval("approved", "2026-02-02"));
    let refused = format!("{{ {} }}", approval("changes_requested", "2026-01-01"));
    let tickets = r#"{ "links": { "tickets": ["AB-1"] } }"#;
    let prs = r#"{ "links": { "prs": ["https://example.com/1"] } }"#;
    for (name, old, new, fields) in [
        ("first", None, Some(first.as_str()), "approvals"),
        (
            "date",
            Some(first.as_str()),
            Some(later.as_str()),
            "approvals",
        ),
        (
            "status",
            Some(first.as_str()),
            Some(refused.as_str()),
            "approvals",
        ),
        ("gone", Some(first.as_str()), None, "approvals"),
        ("tickets", None, Some(tickets), "tickets"),
        ("prs", Some(tickets), Some(prs), "tickets prs"),
    ] {
        let file =
            |a: Option<&str>| module(&a.map(|a| ("t:A#m", a)).into_iter().collect::<Vec<_>>());
        let (old, new) = (file(old), file(new));
        let d = diff_branches(
            &format!("diff-bookkeeping-{name}"),
            &[code, (MODULE, &old)],
            &[code, (MODULE, &new)],
        );
        assert_eq!(
            annotation_lines(&d),
            [format!("bookkeeping t:A#m {fields} in both")]
        );
        assert_eq!(declared(&d.summary.annotations), "+0 ~0 -0 =1 ?0");
        assert!(d.nodes.is_empty() && d.parents.is_empty(), "{name}");
    }
    // With a description beside it, the node is marked, and the approval is still named.
    let new = module(&[(
        "t:A#m",
        &format!(
            r#"{{ "description": "d", {} }}"#,
            approval("approved", "2026-01-01")
        ),
    )]);
    let none = module(&[]);
    let d = diff_branches(
        "diff-bookkeeping-beside",
        &[code, (MODULE, &none)],
        &[code, (MODULE, &new)],
    );
    assert_eq!(
        annotation_lines(&d),
        ["added t:A#m description approvals in both"]
    );
    assert_eq!(lines(&d), ["modified t:A#m svc/a/x.toy meaning"]);
    // An empty annotation says nothing.
    let empty = module(&[("t:A#m", "{}")]);
    let d = diff_branches(
        "diff-bookkeeping-empty",
        &[code, (MODULE, &none)],
        &[code, (MODULE, &empty)],
    );
    assert!(d.annotations.is_empty() && d.nodes.is_empty());
}

/// What the annotation change adds to a definition whose code changed, moved, was renamed, came
/// or went, or cannot be compared.
#[test]
fn meaning_beside_a_change_in_the_code() {
    let said = |text: &str, ids: &[&str]| {
        let a = format!(r#"{{ "description": "{text}" }}"#);
        module(&ids.iter().map(|id| (*id, a.as_str())).collect::<Vec<_>>())
    };
    let run = |name: &str, old: (&str, &str), new: (&str, &str), ids: [&[&str]; 2]| {
        let (o, n) = (said("old", ids[0]), said("new", ids[1]));
        let d = diff_branches(name, &[old, (MODULE, &o)], &[new, (MODULE, &n)]);
        (lines(&d), annotation_lines(&d))
    };
    // Its body changed too, and one beside it did not.
    let edited = MEANT.replace("body=1", "body=9");
    let (nodes, listed) = run(
        "diff-meaning-body",
        ("a.toy", MEANT),
        ("a.toy", &edited),
        [&["t:A#m", "t:A#n"], &["t:A#m", "t:A#n"]],
    );
    assert_eq!(
        nodes,
        [
            "modified t:A#m a.toy body meaning",
            "modified t:A#n a.toy meaning"
        ]
    );
    assert_eq!(listed.len(), 2);
    // It moved: then more than its place changed. The two that only moved still only moved.
    let (nodes, _) = run(
        "diff-meaning-moved",
        ("a.toy", MEANT),
        ("b.toy", MEANT),
        [&["t:A#m"], &["t:A#m"]],
    );
    assert_eq!(
        nodes,
        [
            "renamed t:A a.toy => b.toy",
            "modified t:A#m a.toy => b.toy meaning",
            "renamed t:A#n a.toy => b.toy",
        ]
    );
    // It came, or went: the annotation came or went with it, which the node says already.
    let without = "type t:A A pub 9 body=a\nfn t:A#n n pub 9 n() parent=t:A body=2\n";
    let (nodes, listed) = run(
        "diff-meaning-added",
        ("a.toy", without),
        ("a.toy", MEANT),
        [&[], &["t:A#m"]],
    );
    assert_eq!(nodes, ["added t:A#m => a.toy"]);
    assert_eq!(listed, ["added t:A#m description in compare"]);
    // Its code cannot be compared, but its annotation can.
    let broken = format!("{}oops x\n", without);
    let (nodes, listed) = run(
        "diff-meaning-flagged",
        ("a.toy", MEANT),
        ("a.toy", &broken),
        [&["t:A#m"], &["t:A#m"]],
    );
    assert_eq!(nodes, ["not_comparable t:A#m a.toy => meaning (flagged)"]);
    assert_eq!(listed, ["modified t:A#m description in base"]);
    let broken = format!("{}oops x\n", without.replace("body=a", "body=b"));
    let (nodes, _) = run(
        "diff-meaning-flagged-both",
        ("a.toy", MEANT),
        ("a.toy", &broken),
        [&["t:A"], &["t:A"]],
    );
    assert_eq!(
        nodes,
        [
            "modified t:A a.toy meaning (flagged)",
            "not_comparable t:A#m a.toy => (flagged)"
        ]
    );
    // About nothing that is there: listed, and marks nothing.
    let (nodes, listed) = run(
        "diff-meaning-orphan",
        ("a.toy", MEANT),
        ("a.toy", MEANT),
        [&["t:Gone"], &["t:Gone"]],
    );
    assert_eq!(nodes, Vec::<String>::new());
    assert_eq!(listed, ["modified t:Gone description in none"]);
}

/// An annotation follows the definition it is about to its new name, and one left behind under
/// the old name is about nothing.
#[test]
fn meaning_follows_a_rename() {
    let before = "type t:A A pub 9 body=a\nfn t:A#m m pub 9 m() parent=t:A body=1\n";
    let after = "type t:A A pub 9 body=a\nfn t:A#z z pub 9 z() parent=t:A body=1\n";
    let run = |name: &str, old: &[(&str, &str)], new: &[(&str, &str)]| {
        let (old, new) = (module(old), module(new));
        let d = diff_branches(
            name,
            &[("a.toy", before), (MODULE, &old)],
            &[("a.toy", after), (MODULE, &new)],
        );
        (lines(&d), annotation_lines(&d))
    };
    let (one, two) = (r#"{ "description": "1" }"#, r#"{ "description": "2" }"#);
    let plain = "renamed t:A#z a.toy was t:A#m by parent";
    let meant = format!("{plain} meaning");
    let got = run("diff-follow-same", &[("t:A#m", one)], &[("t:A#z", one)]);
    assert_eq!(got, (vec![plain.to_owned()], vec![]));
    let got = run("diff-follow-new", &[("t:A#m", one)], &[("t:A#z", two)]);
    let listed = "modified t:A#z was t:A#m description in both";
    assert_eq!(got, (vec![meant.clone()], vec![listed.to_owned()]));
    // It stayed under the old id: the definition has lost it.
    let got = run("diff-follow-left", &[("t:A#m", one)], &[("t:A#m", one)]);
    let listed = "removed t:A#z was t:A#m description in both";
    assert_eq!(got, (vec![meant.clone()], vec![listed.to_owned()]));
    // Written under the new id before the code had it: the definition gains it.
    let got = run("diff-follow-early", &[("t:A#z", one)], &[("t:A#z", one)]);
    let listed = "added t:A#z was t:A#m description in both";
    assert_eq!(got, (vec![meant], vec![listed.to_owned()]));
    // The one left behind changed too, which marks nothing more.
    let got = run(
        "diff-follow-both",
        &[("t:A#m", one)],
        &[("t:A#m", two), ("t:A#z", one)],
    );
    let listed = "modified t:A#m description in base";
    assert_eq!(got, (vec![plain.to_owned()], vec![listed.to_owned()]));
    // The mirror of it: one that was there early, for nothing, is no longer what it says.
    let got = run(
        "diff-follow-over",
        &[("t:A#m", one), ("t:A#z", two)],
        &[("t:A#z", one)],
    );
    let listed = "modified t:A#z description in compare";
    assert_eq!(got, (vec![plain.to_owned()], vec![listed.to_owned()]));
}

/// A definition renamed at two paths still has one annotation, listed once.
#[test]
fn meaning_of_a_rename_at_two_paths_is_listed_once() {
    let file = |t: &str, name: &str| {
        format!("type {t} T pub 9 body=a\nfn t:A#{name} {name} pub 9 {name}() parent={t} body=1\n")
    };
    let (old, new) = (
        module(&[("t:A#m", r#"{ "description": "1" }"#)]),
        module(&[("t:A#z", r#"{ "description": "2" }"#)]),
    );
    let d = diff_branches(
        "diff-follow-twice",
        &[
            ("a.toy", &file("t:P", "m")),
            ("b.toy", &file("t:Q", "m")),
            (MODULE, &old),
        ],
        &[
            ("a.toy", &file("t:P", "z")),
            ("b.toy", &file("t:Q", "z")),
            (MODULE, &new),
        ],
    );
    assert_eq!(
        annotation_lines(&d),
        ["modified t:A#z was t:A#m description in both"]
    );
    assert_eq!(
        lines(&d),
        [
            "renamed t:A#z a.toy was t:A#m by parent meaning",
            "renamed t:A#z b.toy was t:A#m by parent meaning",
        ]
    );
}

/// A definition at several paths is marked at each that has it on both sides.
#[test]
fn meaning_marks_every_place() {
    let (old, new) = (
        module(&[("t:A", r#"{ "tags": ["x"] }"#)]),
        module(&[("t:A", r#"{ "tags": ["y"] }"#)]),
    );
    let d = diff_branches(
        "diff-meaning-places",
        &[
            ("a.toy", MEANT),
            ("b.toy", MEANT),
            ("c.toy", MEANT),
            (MODULE, &old),
        ],
        &[
            ("a.toy", MEANT),
            ("b.toy", &format!("{MEANT}import x\n")),
            ("d.toy", "type t:A A pub 9 body=a\n"),
            (MODULE, &new),
        ],
    );
    let of_a: Vec<String> = lines(&d)
        .into_iter()
        .filter(|l| l.split(' ').nth(1) == Some("t:A"))
        .collect();
    assert_eq!(
        of_a,
        [
            "modified t:A a.toy meaning",
            "modified t:A b.toy meaning",
            "modified t:A c.toy => d.toy meaning",
        ]
    );
}

#[test]
fn meaning_of_the_system_compares_by_id() {
    let old = r#"{
        "actors": [{ "id": "sys:u", "label": "User" }, { "id": "sys:gone", "label": "G" }],
        "external": [{ "id": "ext:p", "label": "Pay" }],
        "containers": [
            { "id": "c:a", "label": "A", "paths": ["a/**"] },
            { "id": "c:b", "label": "B", "kind": "service" },
            { "id": "c:same", "label": "Same" }
        ],
        "infra": [{ "id": "infra:db", "label": "Db", "kind": "database" }],
        "edges": [
            { "from": "c:a", "to": "infra:db", "relation": "reads" },
            { "from": "c:b", "to": "infra:db", "relation": "uses" }
        ]
    }"#;
    let new = r#"{
        "actors": [{ "id": "sys:u", "label": "Buyer" }],
        "external": [{ "id": "ext:p", "label": "Pay" }, { "id": "ext:q", "label": "Q" }],
        "containers": [
            { "id": "c:same", "label": "Same" },
            { "id": "c:a", "label": "A", "paths": ["a/**", "z/**"] },
            { "id": "c:b", "label": "Bee", "kind": "worker" }
        ],
        "infra": [{ "id": "infra:db", "label": "Db", "kind": "cache" }],
        "edges": [
            { "from": "c:b", "to": "infra:db", "relation": "uses" },
            { "from": "c:a", "to": "infra:db", "relation": "writes" }
        ]
    }"#;
    let at = ".arch/system.json";
    let d = diff_branches("diff-system", &[(at, old)], &[(at, new)]);
    assert_eq!(
        system_lines(&d),
        [
            "removed actor sys:gone",
            "modified actor sys:u label",
            "added external ext:q",
            "modified container c:a paths",
            "modified container c:b label kind",
            "modified infra infra:db kind",
            "removed relation c:a-reads-infra:db",
            "added relation c:a-writes-infra:db",
        ]
    );
    assert_eq!(declared(&d.summary.system), "+2 ~4 -2 =0 ?0");
    // The entries are what Level 0 holds.
    assert_eq!(d.parents.len(), 1);
    assert_eq!(mark(&d, &ParentRef::System), marked("+0 ~0 -0 >0 ?0"));
}

/// Two actors with one id both show on Level 0, so a change in the second is one. Of two
/// containers with one id only the first has a box.
#[test]
fn meaning_of_the_system_with_repeated_ids() {
    let system = |second: &str| {
        format!(
            r#"{{
                "actors": [{{ "id": "u", "label": "One" }}, {{ "id": "u", "label": "{second}" }}],
                "containers": [{{ "id": "c", "label": "One" }}, {{ "id": "c", "label": "{second}" }}]
            }}"#
        )
    };
    let at = ".arch/system.json";
    let d = diff_branches(
        "diff-system-repeated",
        &[(at, &system("Two"))],
        &[(at, &system("Three"))],
    );
    assert_eq!(system_lines(&d), ["modified actor u label"]);
    // A change in the first of them is one too.
    let first = |label: &str| {
        format!(
            r#"{{ "actors": [{{ "id": "u", "label": "{label}" }}, {{ "id": "u", "label": "Two" }}] }}"#
        )
    };
    let d = diff_branches(
        "diff-system-repeated-first",
        &[(at, &first("One"))],
        &[(at, &first("Uno"))],
    );
    assert_eq!(system_lines(&d), ["modified actor u label"]);
}

/// What a file that cannot be used on one side declared is not comparable there, in either
/// direction, and marks nothing; what the other files say is still compared.
#[test]
fn meaning_file_unreadable_is_not_comparable() {
    let code = ("a.toy", MEANT);
    let one = |text: &str| format!(r#"{{ "description": "{text}" }}"#);
    let flows = one_flow("f", API, &["a>b"]);
    let whole = format!(
        r#"{{ "module": "m", "annotations": {{ "t:A#m": {} }}, "flows": [{flows}] }}"#,
        one("x")
    );
    let stays = [
        module(&[("t:A#n", &one("old"))]),
        module(&[("t:A#n", &one("new"))]),
    ];
    let broken = whole.replacen("\"module\"", "\"modul\"", 1);
    let system = ".arch/system.json";
    let base = [
        code,
        ("p/.arch.json", whole.as_str()),
        ("q/.arch.json", &stays[0]),
        (system, SVC),
    ];
    let compare = [
        code,
        ("p/.arch.json", broken.as_str()),
        ("q/.arch.json", &stays[1]),
        (system, "{"),
    ];
    for (name, base, compare) in [
        ("diff-unreadable", base, compare),
        ("diff-unreadable-back", compare, base),
    ] {
        let d = diff_branches(name, &base, &compare);
        assert_eq!(
            annotation_lines(&d),
            [
                "not_comparable t:A#m (unreadable) in both",
                "modified t:A#n description in both"
            ]
        );
        assert_eq!(flow_lines(&d), ["not_comparable f (unreadable)"]);
        assert_eq!(
            system_lines(&d),
            ["not_comparable container c:svc (unreadable)"]
        );
        assert_eq!(lines(&d), ["modified t:A#n a.toy meaning"]);
        assert_eq!(declared(&d.summary.annotations), "+0 ~1 -0 =0 ?1");
        assert_eq!(declared(&d.summary.system), "+0 ~0 -0 =0 ?1");
        // Each side names its own broken files.
        let broken_side = [&d.problems, &d.base_problems];
        let named = broken_side.map(|problems| {
            let file =
                |p: &Problem| matches!(p, Problem::File { path, .. } if path == "p/.arch.json");
            (problems.total, problems.items.iter().any(file))
        });
        let want = [(2, true), (0, false)];
        assert_eq!(
            named,
            if name == "diff-unreadable" {
                want
            } else {
                [want[1], want[0]]
            }
        );
    }
    // The same file broken on both sides: nothing is known of it, and nothing is said.
    let both = [code, ("p/.arch.json", broken.as_str())];
    let d = diff_branches("diff-unreadable-both", &both, &both);
    assert!(d.annotations.is_empty() && d.flows.is_empty());
}

/// What moved into a file that cannot be read is not said to be removed. A file that neither side
/// can read casts no doubt on the rest.
#[test]
fn meaning_that_may_have_moved_is_not_comparable() {
    let code = ("a.toy", MEANT);
    let said = module(&[("t:A#m", r#"{ "description": "x" }"#)]);
    let d = diff_branches(
        "diff-meaning-may-move",
        &[code, ("p/.arch.json", &said)],
        &[code, ("q/.arch.json", "{")],
    );
    assert_eq!(
        annotation_lines(&d),
        ["not_comparable t:A#m (may_have_moved) in both"]
    );
    assert!(d.nodes.is_empty());
    let d = diff_branches(
        "diff-meaning-old-doubt",
        &[code, ("p/.arch.json", &said), ("q/.arch.json", "{")],
        &[code, ("q/.arch.json", "{")],
    );
    assert_eq!(annotation_lines(&d), ["removed t:A#m description in both"]);
    // An annotation cannot be in a flow file, so a broken one is no reason to doubt.
    let d = diff_branches(
        "diff-meaning-flow-doubt",
        &[code, ("p/.arch.json", &said)],
        &[code, (FLOWS, "{")],
    );
    assert_eq!(annotation_lines(&d), ["removed t:A#m description in both"]);
    // Two files annotate one node. The first counts, and once it cannot be read the second does,
    // which says nothing of the first.
    let other = module(&[("t:A#m", r#"{ "description": "second" }"#)]);
    let d = diff_branches(
        "diff-meaning-second",
        &[code, ("p/.arch.json", &said), ("q/.arch.json", &other)],
        &[code, ("p/.arch.json", "{"), ("q/.arch.json", &other)],
    );
    assert_eq!(
        annotation_lines(&d),
        ["not_comparable t:A#m (unreadable) in both"]
    );
}

/// The working tree's meaning is what was on disk, on either side.
#[test]
fn meaning_against_worktree_either_way() {
    let old = module(&[("t:A#m", r#"{ "description": "old" }"#)]);
    let files = [("a.toy", MEANT), (MODULE, old.as_str())];
    let dir = repo("diff-meaning-worktree", &files, &files);
    let new = module(&[("t:A#m", r#"{ "description": "new" }"#)]);
    write(&dir, MODULE, &new);
    let handle = open(&dir);
    let mut idx = Index::open(folder("diff-meaning-worktree")).unwrap();
    let main = branch("main");
    for source in [&main, &Source::Worktree] {
        index_with(&mut idx, &handle, source, &registry());
    }
    for (source, base) in [(&Source::Worktree, &main), (&main, &Source::Worktree)] {
        let d = diff_of(&dir, &mut idx, source, base);
        assert_eq!(lines(&d), ["modified t:A#m a.toy meaning"]);
        assert_eq!(annotation_lines(&d), ["modified t:A#m description in both"]);
    }
}

// ---------------------------------------------------------------------- Level 1

/// `main` with counts against `base`, both indexed afresh, and the diff of the two.
fn level1_of(name: &str, base: &[File<'_>], compare: &[File<'_>]) -> (Level1, Diff) {
    let d = diff_branches(name, base, compare);
    let handle = open(&support::root().join(name));
    let mut idx = Index::open(folder(name)).unwrap();
    let (main, base) = (branch("main"), branch("base"));
    for source in [&main, &base] {
        index_with(&mut idx, &handle, source, &registry());
    }
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut idx, &handle, &mut cache);
    let with = q.level1_with_changes(&main, &base).unwrap();
    // Without the counts, it is the plain answer, which has none.
    let plain = q.level1(&main, Some(&base)).unwrap();
    let text = serde_json::to_string(&plain).unwrap();
    assert!(!text.contains("changes"), "{text}");
    let mut without = with.clone();
    without.changes = None;
    without.more.iter_mut().for_each(|m| m.changes = None);
    without.containers.iter_mut().for_each(|c| c.changes = None);
    assert_eq!(without, plain);
    (with, d)
}

/// Every box has the counts its parent in the diff has, the folded ones theirs added up, and the
/// whole answer the summary.
#[test]
fn level1_badges_match_the_diff() {
    let system = |label: &str| {
        let each: Vec<String> = (0..34)
            .map(|i| {
                let label = if i == 3 { label } else { "C" };
                format!(r#"{{ "id": "c:{i:02}", "label": "{label}", "paths": ["d{i:02}/**"] }}"#)
            })
            .collect();
        format!(r#"{{ "containers": [{}] }}"#, each.join(", "))
    };
    // Containers 0 to 32 hold fewer types each, so the last ones fold; 33 holds nothing.
    let files = |edit: bool| -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = (0..33)
            .map(|i| {
                let types: Vec<String> = (0..40 - i)
                    .map(|n| {
                        let body = if edit && n == 0 && i % 2 == 0 {
                            "new"
                        } else {
                            "old"
                        };
                        format!("type t:T{i}x{n} T{i}x{n} pub 1 body={body}")
                    })
                    .collect();
                (format!("d{i:02}/f.toy"), types.join("\n") + "\n")
            })
            .collect();
        let free = if edit { "1" } else { "2" };
        out.push((
            "free.toy".to_owned(),
            format!("type t:F F pub 1 body={free}\n"),
        ));
        out.push((
            ".arch/system.json".to_owned(),
            system(if edit { "New" } else { "Old" }),
        ));
        out
    };
    let (old, new) = (files(false), files(true));
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let (l, d) = level1_of("diff-level1", &of(&old), &of(&new));
    assert_eq!(l.changes, Some(d.summary));
    assert_eq!(counts(&d.summary.nodes), "+0 ~18 -0 >0 ?0");
    let of_container = |id: &str| {
        let at = ParentRef::Container { id: id.to_owned() };
        d.parents.iter().find(|p| p.at == at)
    };
    assert_eq!(l.containers.len(), 30);
    let mut left = d.summary.nodes.modified;
    let mut left_files = d.summary.files.modified;
    for b in &l.containers {
        let c = b.changes.as_ref().expect("counts on every box");
        match of_container(&b.id) {
            Some(p) => {
                assert_eq!((c.nodes, c.files), (p.counts, p.files), "{}", b.id);
                assert!(c.contains_changes);
            }
            None => {
                assert_eq!((c.nodes, c.files), Default::default(), "{}", b.id);
                assert!(!c.contains_changes);
            }
        }
        let own = (b.id == "c:03").then_some("modified".to_owned());
        assert_eq!(c.entry.map(word), own, "{}", b.id);
        left -= c.nodes.modified;
        left_files -= c.files.modified;
    }
    assert!(l.containers.iter().any(|b| b.unassigned));
    let more = l.more.as_ref().unwrap();
    let folded = more.changes.as_ref().unwrap();
    assert!(left > 0 && folded.contains_changes, "{folded:?}");
    assert_eq!(
        (folded.nodes.modified, folded.files.modified),
        (left, left_files)
    );

    // Nothing changed: the counts are there, and all zero.
    let (l, _) = level1_of("diff-level1-same", &of(&old), &of(&old));
    assert_eq!(l.changes, Some(Default::default()));
    for b in &l.containers {
        assert_eq!(b.changes, Some(Default::default()));
    }
    let json = serde_json::to_value(&l.containers[0]).unwrap();
    assert_eq!(
        json["changes"],
        serde_json::json!({
            "nodes": { "added": 0, "modified": 0, "removed": 0, "renamed": 0, "notComparable": 0 },
            "files": { "added": 0, "modified": 0, "removed": 0, "notComparable": 0 },
            "containsChanges": false,
            "entry": null
        })
    );
}

/// A changed file no container claims, which could not be indexed and is the only one of its kind,
/// has no box to be on: it is in the whole answer, and not taken for a folded container's.
#[test]
fn level1_unclaimed_file_without_a_box_is_in_the_summary_only() {
    let each: Vec<String> = (0..31)
        .map(|i| format!(r#"{{ "id": "c:{i:02}", "label": "C", "paths": ["d{i:02}/**"] }}"#))
        .collect();
    let system = format!(r#"{{ "containers": [{}] }}"#, each.join(", "));
    let files = [
        (".arch/system.json", system.as_str()),
        ("d00/a.toy", "type t:A A pub 1\n"),
    ];
    let big = huge("type t:B B pub 1\n");
    let (l, d) = level1_of(
        "diff-level1-no-box",
        &files,
        &[files[0], files[1], ("free.toy", &big)],
    );
    assert_eq!(file_counts(&d.summary.files), "+1 ~0 -0 ?1");
    assert_eq!(l.changes, Some(d.summary));
    assert!(l.containers.iter().all(|b| !b.unassigned));
    assert_eq!(l.more.unwrap().changes, Some(Default::default()));
}

/// A container that takes the Unassigned box's id has no box, and its change is not that box's.
#[test]
fn level1_unassigned_box_is_not_a_containers_entry() {
    let system = |label: &str| {
        format!(r#"{{ "containers": [{{ "id": "unassigned", "label": "{label}" }}] }}"#)
    };
    let (old, new) = (system("Old"), system("New"));
    let code = ("a.toy", "type t:A A pub 1\n");
    let (l, d) = level1_of(
        "diff-level1-reserved",
        &[code, (".arch/system.json", &old)],
        &[code, (".arch/system.json", &new)],
    );
    assert_eq!(system_lines(&d), ["modified container unassigned label"]);
    assert!(l.containers[0].unassigned);
    assert_eq!(l.containers[0].changes, Some(Default::default()));
}
