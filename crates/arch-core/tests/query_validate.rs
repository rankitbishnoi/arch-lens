//! Validation: broken flow steps, orphaned annotations and `.arch` files that cannot be used, the
//! new ids a base list gives, and when a missing definition is in doubt rather than gone.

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
    MAX_VALIDATION_BYTES, Problem, Query, QueryCache, QueryError, Renames, Validation,
};
use support::index::{branch, folder, index_with, open, registry};
use support::toy::ToyPack;
use support::{commit_all, git, init, write};

/// A file of a fixture: its path and its text.
type File<'a> = (&'a str, &'a str);

/// Writes `files` and deletes those with no text.
fn lay(dir: &Path, files: &[File<'_>]) {
    for (path, text) in files {
        if text.is_empty() {
            std::fs::remove_file(dir.join(path)).unwrap();
        } else {
            write(dir, path, text);
        }
    }
}

/// A repository with `files` on `main`, indexed.
fn repo(name: &str, files: &[File<'_>]) -> (PathBuf, Index) {
    let dir = init(name);
    lay(&dir, files);
    commit_all(&dir, "files");
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    (dir, idx)
}

/// The same with `base` on the branch `base`, and `changes` made to it on `main`.
fn two(name: &str, base: &[File<'_>], changes: &[File<'_>]) -> (PathBuf, Index) {
    let (dir, mut idx) = repo(name, base);
    git(&dir, &["branch", "base"]);
    lay(&dir, changes);
    commit_all(&dir, "changes");
    for b in ["base", "main"] {
        index_with(&mut idx, &open(&dir), &branch(b), &registry());
    }
    (dir, idx)
}

fn ask(
    dir: &Path,
    idx: &mut Index,
    source: &Source,
    base: Option<&Source>,
) -> Result<Validation, QueryError> {
    let handle = open(dir);
    let mut cache = QueryCache::new();
    Query::new(idx, &handle, &mut cache).validate(source, base)
}

/// The report on `main`.
fn of_main((dir, mut idx): (PathBuf, Index)) -> Validation {
    ask(&dir, &mut idx, &branch("main"), None).unwrap()
}

/// The report on `main` against `base`.
fn against_base((dir, mut idx): (PathBuf, Index)) -> Validation {
    ask(&dir, &mut idx, &branch("main"), Some(&branch("base"))).unwrap()
}

/// The value of `v` as the answer's JSON writes it.
fn word(v: impl serde::Serialize) -> String {
    let v = serde_json::to_value(v).unwrap();
    v.as_str().unwrap().to_owned()
}

/// `<file> <flow> <position> <from or -> <to or ->`, one for each broken step.
fn steps(v: &Validation) -> Vec<String> {
    let end = |e: &Option<String>| e.clone().unwrap_or("-".to_owned());
    v.steps
        .iter()
        .map(|s| {
            let (from, to) = (end(&s.from), end(&s.to));
            format!("{} {} {} {from} {to}", s.file, s.flow, s.position)
        })
        .collect()
}

/// `<id> <- <file>`, one for each orphaned annotation.
fn orphans(v: &Validation) -> Vec<String> {
    let line = |a: &arch_core::query::OrphanedAnnotation| format!("{} <- {}", a.id, a.file);
    v.annotations.iter().map(line).collect()
}

/// `<reason> <file>` for the missing id `id`, or `gone`.
fn doubt(v: &Validation, id: &str) -> String {
    let node = v.missing.get(id).unwrap_or_else(|| panic!("{id}: {v:?}"));
    match &node.doubt {
        Some(d) => format!("{} {}", word(d.reason), d.path),
        None => "gone".to_owned(),
    }
}

/// `<id> in <path> by <link>` for each new id of `id`.
fn renamed(v: &Validation, id: &str) -> Vec<String> {
    let to = &v.missing[id].renamed_to;
    assert_eq!(to.total, to.items.len() as u64);
    let line = |r: &arch_core::query::RenamedTo| {
        format!("{} in {} by {}", r.id, r.path, word(r.linked_by))
    };
    to.items.iter().map(line).collect()
}

/// `<reason> <path>` for each source file nothing could be held against.
fn unread(v: &Validation) -> Vec<String> {
    assert_eq!(v.unread_sources.total, v.unread_sources.items.len() as u64);
    let line = |s: &arch_core::query::UnreadSource| format!("{} {}", word(s.reason), s.path);
    v.unread_sources.items.iter().map(line).collect()
}

/// A flow file with one flow.
fn flow(id: &str, steps: &[(&str, &str)]) -> String {
    let steps: Vec<String> = steps
        .iter()
        .map(|(from, to)| format!(r#"{{ "from": "{from}", "to": "{to}" }}"#))
        .collect();
    let steps = steps.join(", ");
    format!(r#"{{ "flows": [{{ "id": "{id}", "type": "api", "steps": [{steps}] }}] }}"#)
}

/// A module file that annotates `ids`.
fn module(ids: &[&str]) -> String {
    let each: Vec<String> = ids.iter().map(|id| format!(r#""{id}": {{}}"#)).collect();
    format!(
        r#"{{ "module": "m", "annotations": {{ {} }} }}"#,
        each.join(", ")
    )
}

const SYSTEM: &str = r#"{
  "actors": [{ "id": "sys:buyer", "label": "Buyer" }],
  "external": [{ "id": "ext:pay", "label": "Payments" }],
  "containers": [{ "id": "sys:orders", "label": "Orders", "paths": ["src/**"] }],
  "infra": [{ "id": "infra:db", "label": "Database" }]
}"#;

const ORDER: &str = "ns acme\ntype t:acme.Order Order pub 3\n\
                     fn t:acme.Order#place place pub 3 place() parent=t:acme.Order\n";

/// More bytes than the reader takes from one file.
fn huge() -> String {
    "ns acme\n".to_owned() + &"# padding\n".repeat(500_000)
}

#[test]
fn steps_missing_from_to_and_both() {
    let place = "t:acme.Order#place";
    let first = flow(
        "b",
        &[
            ("t:acme.Order", place),
            ("t:gone.A", place),
            (place, "t:gone.B"),
            ("t:gone.A", "t:gone.B"),
            ("t:gone.A", "t:gone.A"),
        ],
    );
    let in_module = r#"{ "module": "m", "flows": [
        { "id": "z", "type": "api", "steps": [{ "from": "t:gone.C", "to": "t:acme.Order" }] },
        { "id": "a", "type": "api", "steps": [{ "from": "t:gone.C", "to": "t:acme.Order" }] }
    ] }"#;
    let files = [
        ("src/Order.toy", ORDER),
        ("src/.arch.json", in_module),
        (".arch/flows/f.arch.json", &first),
        (".arch/system.json", SYSTEM),
    ];
    let (dir, mut idx) = repo("validate-steps", &files);
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    let file = ".arch/flows/f.arch.json";
    assert_eq!(
        steps(&v),
        [
            format!("{file} b 1 t:gone.A -"),
            format!("{file} b 2 - t:gone.B"),
            format!("{file} b 3 t:gone.A t:gone.B"),
            format!("{file} b 4 t:gone.A t:gone.A"),
            "src/.arch.json a 0 t:gone.C -".to_owned(),
            "src/.arch.json z 0 t:gone.C -".to_owned(),
        ]
    );
    assert_eq!((v.summary.steps, v.summary.steps_in_doubt), (6, 0));
    let missing: Vec<&str> = v.missing.keys().map(String::as_str).collect();
    assert_eq!(missing, ["t:gone.A", "t:gone.B", "t:gone.C"]);
    assert_eq!(v.renames, Renames::NoBase);
    assert!(v.complete && v.annotations.is_empty() && v.files.is_empty());
    for _ in 0..5 {
        let again = ask(&dir, &mut idx, &branch("main"), None).unwrap();
        assert_eq!(again, v);
    }
}

#[test]
fn steps_to_system_entries_are_not_broken() {
    let f = flow(
        "f",
        &[
            ("sys:buyer", "sys:orders"),
            ("ext:pay", "infra:db"),
            ("sys:nobody", "infra:db"),
        ],
    );
    let files = [
        ("src/Order.toy", ORDER),
        (".arch/flows/f.arch.json", &f),
        (".arch/system.json", SYSTEM),
    ];
    let v = of_main(repo("validate-system-steps", &files));
    assert_eq!(steps(&v), [".arch/flows/f.arch.json f 2 sys:nobody -"]);
    assert_eq!(doubt(&v, "sys:nobody"), "gone");
}

#[test]
fn steps_to_a_planned_node_name_the_ticket() {
    let ticket = |key: &str| {
        format!(
            r#"{{ "id": "{key}", "kind": "ticket", "title": "T",
                "plan": {{ "nodes": {{ "add": ["t:acme.Refund"] }} }}, "result": null }}"#
        )
    };
    let (one, two) = (ticket("ABC-1"), ticket("ABC-2"));
    let f = flow("f", &[("t:acme.Order", "t:acme.Refund")]);
    let files = [
        ("src/Order.toy", ORDER),
        (".arch/flows/f.arch.json", &f),
        (".arch/tickets/ABC-2.json", &two),
        (".arch/tickets/ABC-1.json", &one),
    ];
    let v = of_main(repo("validate-planned", &files));
    assert_eq!(v.summary.steps, 1);
    let planned = &v.missing["t:acme.Refund"].planned_by;
    assert_eq!(
        (planned.items.join(" "), planned.total),
        ("ABC-1 ABC-2".to_owned(), 2)
    );
}

#[test]
fn nothing_missing_is_a_clean_report() {
    let f = flow("f", &[("sys:buyer", "t:acme.Order#place")]);
    let m = module(&["t:acme.Order", "sys:orders"]);
    let base = [
        ("src/Order.toy", ORDER),
        ("src/Broken.toy", "oops nothing here\n"),
        (".arch/flows/f.arch.json", &f),
        ("src/.arch.json", &m),
        (".arch/system.json", SYSTEM),
    ];
    let v = against_base(two("validate-clean", &base, &[("README.md", "hello\n")]));
    assert_eq!(v.renames, Renames::NotNeeded);
    assert!(v.complete && v.missing.is_empty() && unread(&v).is_empty());
    assert_eq!(v.summary, Default::default());
    assert!(v.snapshots.base.is_some());
}

#[test]
fn annotations_on_missing_ids_are_orphaned() {
    let (a, b) = (
        module(&["t:gone.Z", "t:acme.Order", "sys:orders"]),
        module(&["t:gone.Y", "t:acme.Order#gone()"]),
    );
    let files = [
        ("src/Order.toy", ORDER),
        ("src/.arch.json", &a),
        ("lib/.arch.json", &b),
        (".arch/system.json", SYSTEM),
    ];
    let v = of_main(repo("validate-orphans", &files));
    assert_eq!(
        orphans(&v),
        [
            "t:acme.Order#gone() <- lib/.arch.json",
            "t:gone.Y <- lib/.arch.json",
            "t:gone.Z <- src/.arch.json",
        ]
    );
    assert_eq!((v.summary.annotations, v.summary.steps), (3, 0));
    assert!(v.complete);
}

/// A type with members that say enough to pair it by.
fn class(id: &str, name: &str) -> String {
    format!(
        "ns acme\ntype {id} {name} pub 9 body=c\n\
         fn {id}#a a pub 9 a() parent={id} body=1\n\
         fn {id}#b b pub 9 b() parent={id} body=2\n"
    )
}

#[test]
fn renamed_ids_are_named() {
    let m = module(&["t:acme.Old", "t:acme.Old#a", "t:acme.Never"]);
    let f = flow("f", &[("t:acme.Old#b", "t:acme.Old")]);
    let (old, new) = (class("t:acme.Old", "Old"), class("t:acme.New", "New"));
    let base = [
        ("src/Old.toy", old.as_str()),
        ("src/.arch.json", &m),
        (".arch/flows/f.arch.json", &f),
    ];
    let changes = [("src/Old.toy", ""), ("src/New.toy", new.as_str())];
    let v = against_base(two("validate-renamed", &base, &changes));
    assert_eq!(v.renames, Renames::Compared);
    assert_eq!(
        renamed(&v, "t:acme.Old"),
        ["t:acme.New in src/New.toy by members"]
    );
    assert_eq!(
        renamed(&v, "t:acme.Old#a"),
        ["t:acme.New#a in src/New.toy by parent"]
    );
    assert_eq!(
        renamed(&v, "t:acme.Old#b"),
        ["t:acme.New#b in src/New.toy by parent"]
    );
    // The base never had this one, so nothing is known of it.
    assert!(renamed(&v, "t:acme.Never").is_empty());
    assert_eq!((v.summary.steps, v.summary.annotations), (1, 3));
    for id in v.missing.keys() {
        assert_eq!(doubt(&v, id), "gone");
    }
}

#[test]
fn renamed_at_two_places_lists_both() {
    let file = |name: &str| {
        format!(
            "ns acme\ntype t:{name} {name} pub 9 body=c\nfn t:{name}#m m pub 9 m() parent=t:{name} body=1\n"
        )
    };
    let (x, y) = (file("X"), file("Y"));
    let with =
        |text: &str, name: &str| format!("{text}fn t:shared#{name} {name} pub 9 {name}() body=7\n");
    let (x1, x2) = (with(&x, "old"), with(&x, "one"));
    let (y1, y2) = (with(&y, "old"), with(&y, "two"));
    let m = module(&["t:shared#old"]);
    let base = [
        ("src/X.toy", x1.as_str()),
        ("src/Y.toy", &y1),
        ("src/.arch.json", &m),
    ];
    let v = against_base(two(
        "validate-renamed-twice",
        &base,
        &[("src/X.toy", &x2), ("src/Y.toy", &y2)],
    ));
    assert_eq!(
        renamed(&v, "t:shared#old"),
        [
            "t:shared#one in src/X.toy by file",
            "t:shared#two in src/Y.toy by file",
        ]
    );
}

/// Only the first new ids are listed, with how many there are.
#[test]
fn renamed_at_very_many_places_is_cut() {
    let path = |i: usize| format!("src/X{i:02}.toy");
    let file = |i: usize, name: &str| {
        format!(
            "type t:X{i} X{i} pub 9 body=c{i}\nfn t:shared#{name} {name} pub 9 {name}() body=7\n\
             fn t:X{i}#k k pub 9 k() parent=t:X{i} body=k{i}\n"
        )
    };
    let m = module(&["t:shared#old"]);
    let old: Vec<_> = (0..20).map(|i| (path(i), file(i, "old"))).collect();
    let new: Vec<_> = (0..20)
        .map(|i| (path(i), file(i, &format!("new{i:02}"))))
        .collect();
    fn of(v: &[(String, String)]) -> Vec<File<'_>> {
        v.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }
    let mut base = of(&old);
    base.push(("src/.arch.json", &m));
    let v = against_base(two("validate-renamed-many", &base, &of(&new)));
    let to = &v.missing["t:shared#old"].renamed_to;
    assert_eq!((to.items.len(), to.total), (16, 20));
    assert_eq!(to.items[0].id, "t:shared#new00");
}

#[test]
fn renamed_needs_a_base() {
    let m = module(&["t:acme.Old"]);
    let (old, new) = (class("t:acme.Old", "Old"), class("t:acme.New", "New"));
    let base = [("src/Old.toy", old.as_str()), ("src/.arch.json", &m)];
    let changes = [("src/Old.toy", ""), ("src/New.toy", new.as_str())];
    let (dir, mut idx) = two("validate-no-base", &base, &changes);
    let main = branch("main");
    let v = ask(&dir, &mut idx, &main, None).unwrap();
    assert_eq!(v.renames, Renames::NoBase);
    assert!(renamed(&v, "t:acme.Old").is_empty());
    assert!(v.snapshots.base.is_none());
    // The working tree against the last commit, as for work not committed yet.
    lay(
        &dir,
        &[
            ("src/New.toy", ""),
            ("src/Third.toy", &class("t:acme.Third", "Third")),
        ],
    );
    let m = module(&["t:acme.New"]);
    lay(&dir, &[("src/.arch.json", &m)]);
    index_with(&mut idx, &open(&dir), &Source::Worktree, &registry());
    let v = ask(&dir, &mut idx, &Source::Worktree, Some(&main)).unwrap();
    assert_eq!(
        renamed(&v, "t:acme.New"),
        ["t:acme.Third in src/Third.toy by members"]
    );
    // A base that was not indexed is an error, not a report without new ids.
    git(&dir, &["branch", "other"]);
    let got = ask(&dir, &mut idx, &main, Some(&branch("other")));
    assert!(matches!(&got, Err(QueryError::NotIndexed { list }) if list == "refs/heads/other"));
}

#[test]
fn doubt_from_a_flagged_file() {
    let m = module(&[
        "t:acme.shop.Line",
        "t:acme.shop.Line#sum()",
        "t:acme.other.X",
    ]);
    let broken = "ns acme.shop\ntype t:acme.shop.Order Order pub 2\noops unclosed\n";
    let files = [
        ("src/Order.toy", broken),
        (
            "src/Clean.toy",
            "ns acme.shop\ntype t:acme.shop.Clean Clean pub 2\n",
        ),
        (
            "src/Other.toy",
            "ns acme.other\ntype t:acme.other.Y Y pub 2\n",
        ),
        ("src/.arch.json", &m),
    ];
    let v = of_main(repo("validate-flagged", &files));
    assert_eq!(doubt(&v, "t:acme.shop.Line"), "flagged src/Order.toy");
    assert_eq!(doubt(&v, "t:acme.shop.Line#sum()"), "flagged src/Order.toy");
    assert_eq!(doubt(&v, "t:acme.other.X"), "gone");
    assert_eq!(
        (v.summary.annotations, v.summary.annotations_in_doubt),
        (3, 2)
    );
    // A problem can make a namespace read wrong, so the file is listed whatever it declares.
    assert_eq!(unread(&v), ["flagged src/Order.toy"]);
}

#[test]
fn doubt_from_a_failed_file() {
    let m = module(&["t:acme.Order", "t:acme.Order$Line#x", "t:acme.Else"]);
    let f = flow(
        "f",
        &[
            ("t:acme.Order", "t:acme.Else"),
            ("t:acme.Order", "t:acme.Order"),
        ],
    );
    let files = [
        ("src/Order.toy", "boom\n"),
        ("src/Clean.toy", "ns acme\ntype t:acme.Clean Clean pub 2\n"),
        ("src/.arch.json", &m),
        (".arch/flows/f.arch.json", &f),
    ];
    let v = of_main(repo("validate-failed", &files));
    assert_eq!(doubt(&v, "t:acme.Order"), "pack_failed src/Order.toy");
    assert_eq!(
        doubt(&v, "t:acme.Order$Line#x"),
        "pack_failed src/Order.toy"
    );
    assert_eq!(doubt(&v, "t:acme.Else"), "gone");
    assert_eq!(unread(&v), ["pack_failed src/Order.toy"]);
    // One end is plainly gone, so that step is broken for certain.
    assert_eq!((v.summary.steps, v.summary.steps_in_doubt), (2, 1));
}

#[test]
fn doubt_when_system_json_is_broken() {
    let f = flow("f", &[("sys:buyer", "t:acme.Order")]);
    let files = [
        ("src/Order.toy", ORDER),
        (".arch/flows/f.arch.json", &f),
        (".arch/system.json", r#"{ "actor": [] }"#),
    ];
    let v = of_main(repo("validate-system-broken", &files));
    assert_eq!(doubt(&v, "sys:buyer"), "system_file .arch/system.json");
    assert_eq!((v.summary.steps, v.summary.steps_in_doubt), (1, 1));
    assert_eq!(v.files[0].path, ".arch/system.json");
}

/// A file with a problem says nothing of a package under its own, of one whose name only starts the
/// same, or of a type that is only named as a parameter.
#[test]
fn no_doubt_from_another_namespace() {
    let m = module(&[
        "t:acme.shop.Gone",
        "t:acmex.Gone",
        "t:other.Gone#m(acme.Broken)",
    ]);
    let files = [
        ("src/Broken.toy", "ns acme\noops unclosed\n"),
        ("src/A.toy", "ns acme.shop\ntype t:acme.shop.A A pub 2\n"),
        ("src/.arch.json", &m),
    ];
    let v = of_main(repo("validate-other-namespace", &files));
    for id in v.missing.keys() {
        assert_eq!(doubt(&v, id), "gone", "{id}");
    }
    assert_eq!(v.missing.len(), 3);
    // Once no file declares the package any more, the one above it is the nearest that is known.
    let files = [("src/Broken.toy", files[0].1), ("src/.arch.json", &m)];
    let v = of_main(repo("validate-parent-namespace", &files));
    assert_eq!(doubt(&v, "t:acme.shop.Gone"), "flagged src/Broken.toy");
    assert_eq!(doubt(&v, "t:acmex.Gone"), "gone");
}

/// Only the diff can tell that the base list was stored by another version of the pack.
#[test]
fn doubt_from_the_diff() {
    let m = module(&["t:acme.Order#place", "t:acme.Never"]);
    let base = [("src/Order.toy", ORDER), ("src/.arch.json", &m)];
    let changed = "ns acme\ntype t:acme.Order Order pub 3\n";
    let (dir, mut idx) = two(
        "validate-pack-version",
        &base,
        &[("src/Order.toy", changed)],
    );
    let mut next = PackRegistry::new();
    next.register(Box::new(ToyPack {
        name: "toy",
        version: 2,
        extensions: &["toy"],
    }))
    .unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &next);
    let main = branch("main");
    let v = ask(&dir, &mut idx, &main, Some(&branch("base"))).unwrap();
    assert_eq!(
        doubt(&v, "t:acme.Order#place"),
        "pack_version src/Order.toy"
    );
    assert_eq!(doubt(&v, "t:acme.Never"), "gone");
    let v = ask(&dir, &mut idx, &main, None).unwrap();
    assert_eq!(doubt(&v, "t:acme.Order#place"), "gone");
}

/// Of several reasons the diff's comes before the list's.
#[test]
fn doubt_from_the_diff_comes_first() {
    let m = module(&["t:acme.Order#place"]);
    let base = [
        ("src/Order.toy", ORDER),
        ("lib/Order.toy", "boom\n"),
        ("src/.arch.json", &m),
    ];
    let changed = "ns acme\ntype t:acme.Order Order pub 3\noops x\n";
    let made = two("validate-diff-first", &base, &[("src/Order.toy", changed)]);
    let v = against_base(made);
    assert_eq!(doubt(&v, "t:acme.Order#place"), "flagged src/Order.toy");
}

/// A file that is not in the list leaves no trace there, so the source is listed: without a base,
/// and when it did not change since the base, which a diff does not look at.
#[test]
fn doubt_from_a_file_too_large_to_index() {
    let m = module(&["t:acme.Order", "t:acme.Second"]);
    let huge = huge();
    let base = [
        ("src/Clean.toy", "ns acme\ntype t:acme.Clean Clean pub 2\n"),
        ("src/Order.toy", huge.as_str()),
        ("src/Order.txt", "not code\n"),
        ("src/.arch.json", &m),
    ];
    let (dir, mut idx) = two("validate-too-large", &base, &[("README.md", "hello\n")]);
    let main = branch("main");
    for base in [None, Some(&branch("base"))] {
        let v = ask(&dir, &mut idx, &main, base).unwrap();
        assert_eq!(doubt(&v, "t:acme.Order"), "not_indexed src/Order.toy");
        assert_eq!(unread(&v), ["not_indexed src/Order.toy"]);
        // The one case the ids cannot be held against: a second type in a file under another
        // name that says nothing of its namespace. The file is in the list above.
        assert_eq!(doubt(&v, "t:acme.Second"), "gone");
        assert!(v.complete);
    }
    index_with(&mut idx, &open(&dir), &Source::Worktree, &registry());
    let v = ask(&dir, &mut idx, &Source::Worktree, None).unwrap();
    assert_eq!(doubt(&v, "t:acme.Order"), "not_indexed src/Order.toy");
}

/// When every file of a language is too large, only the base list can tell that it is code.
#[test]
fn doubt_from_the_only_file_of_its_language() {
    let m = module(&["t:acme.Order"]);
    let base = [("src/Order.toy", ORDER), ("src/.arch.json", &m)];
    let huge = huge();
    let v = against_base(two(
        "validate-only-file",
        &base,
        &[("src/Order.toy", &huge)],
    ));
    assert_eq!(doubt(&v, "t:acme.Order"), "not_indexed src/Order.toy");
    assert_eq!(unread(&v), ["not_indexed src/Order.toy"]);
}

#[test]
fn unread_sources_lists_every_file_not_fully_read() {
    let m = module(&["t:acme.Second"]);
    let files = [
        (
            "src/z.toy",
            "type t:Other Other pub 2\noops the package line\n",
        ),
        ("src/b.toy", "boom\n"),
        ("src/c.toy", "type t:Fine Fine pub 2\n"),
        ("src/w.toy", "ns wrong.place\noops the package line\n"),
        ("src/.arch.json", &m),
    ];
    let v = of_main(repo("validate-unread", &files));
    assert_eq!(
        unread(&v),
        [
            "pack_failed src/b.toy",
            "flagged src/w.toy",
            "flagged src/z.toy"
        ]
    );
    assert_eq!(doubt(&v, "t:acme.Second"), "gone");
    assert_eq!((v.unchecked_sources, v.skipped_paths), (0, 0));
}

/// Also in path order when the working tree lost and got files after it was indexed.
#[test]
fn unread_sources_are_in_path_order_after_an_edit() {
    let m = module(&["t:acme.Gone"]);
    let files = [
        ("b1.toy", "boom\n"),
        ("b2.toy", "boom one\n"),
        ("b3.toy", "boom two\n"),
        ("d.toy", "boom\n"),
        (".arch.json", &m),
    ];
    let (dir, mut idx) = repo("validate-order", &files);
    index_with(&mut idx, &open(&dir), &Source::Worktree, &registry());
    lay(&dir, &[("b1.toy", ""), ("b2.toy", ""), ("b3.toy", "")]);
    lay(&dir, &[("a.toy", ORDER), ("c.toy", ORDER)]);
    let v = ask(&dir, &mut idx, &Source::Worktree, None).unwrap();
    assert_eq!(
        unread(&v),
        [
            "not_indexed a.toy",
            "pack_failed b1.toy",
            "pack_failed b2.toy",
            "pack_failed b3.toy",
            "not_indexed c.toy",
            "pack_failed d.toy"
        ]
    );
}

/// Files whose path is not text are never read, and there is no path to list: source or an `.arch`
/// file, also when nothing seems to be missing.
#[test]
fn paths_that_are_not_text_are_counted() {
    use std::io::Write as _;
    use std::process::Stdio;
    let (dir, mut idx) = repo("validate-not-utf8", &[("src/Order.toy", ORDER)]);
    let f = flow("f", &[("t:gone", "t:gone")]);
    write(&dir, "flow", &f);
    let blob = git(&dir, &["hash-object", "-w", "flow"]);
    // Written as bytes, since some systems refuse the name on disk.
    let tree = |lines: Vec<u8>| -> String {
        let mut child = support::git_command(&dir)
            .args(["mktree", "-z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&lines).unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let name = b"o\xff.arch.json\0";
    let flows = tree([format!("100644 blob {blob}\t").as_bytes(), name].concat());
    let arch = tree(format!("040000 tree {flows}\tflows\0").into_bytes());
    let root = tree(format!("040000 tree {arch}\t.arch\0").into_bytes());
    let commit = git(&dir, &["commit-tree", &root, "-m", "not text"]);
    git(&dir, &["branch", "odd", &commit]);
    index_with(&mut idx, &open(&dir), &branch("odd"), &registry());
    let v = ask(&dir, &mut idx, &branch("odd"), None).unwrap();
    assert_eq!((v.skipped_paths, v.complete), (1, false));
    assert!(v.steps.is_empty());

    // Nor is one whose path is a byte too long, while its neighbour is.
    let folder = "d".repeat(4085);
    let m = module(&["t:gone"]);
    let files = |folder: &str| {
        support::commit_beside(&dir, &[(&format!("{folder}/.arch.json"), &m)]);
    };
    files(&folder);
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    assert_eq!((v.skipped_paths, v.complete), (0, true));
    assert_eq!(v.summary.annotations, 1);
    files(&format!("{folder}d"));
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    assert_eq!((v.skipped_paths, v.complete), (1, false));
    assert_eq!(v.summary.annotations, 1);
}

/// A longer namespace, declared by some other file, must not hide a file that may hold the id: it is
/// listed then.
#[test]
fn a_longer_namespace_does_not_hide_an_unread_file() {
    let m = module(&["t:com.acme.Order", "t:com.acme.Order$Line"]);
    let stuff = ("src/Stuff.toy", "ns com.acme\noops unclosed\n");
    let decoy = ("src/Decoy.toy", "ns com.acme.Order\ntype t:X X pub 2\n");
    let v = of_main(repo(
        "validate-decoy-none",
        &[stuff, ("src/.arch.json", &m)],
    ));
    assert_eq!(doubt(&v, "t:com.acme.Order"), "flagged src/Stuff.toy");
    let files = [stuff, decoy, ("src/.arch.json", &m)];
    let v = of_main(repo("validate-decoy", &files));
    assert_eq!(doubt(&v, "t:com.acme.Order"), "gone");
    assert_eq!(unread(&v), ["flagged src/Stuff.toy"]);
}

/// Many findings at a path as long as a path may be, and an id of many words, are answered quickly.
/// A path is compared once for each file, but the limit on a path keeps the time low without that too.
#[test]
fn a_very_long_path_costs_its_length_once() {
    let ids: Vec<String> = (0..20_000).map(|i| format!("t:gone{i}")).collect();
    let mut ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let words = format!("t:A{}", ".A".repeat(100_000));
    ids.push(&words);
    let flows: Vec<String> = (0..10_000)
        .map(|i| format!(r#"{{ "id": "f{i}", "type": "api" }}"#))
        .collect();
    let m = module(&ids);
    let m = m.trim_end().trim_end_matches('}');
    let m = format!(r#"{m}, "flows": [{}] }}"#, flows.join(", "));
    let (dir, mut idx) = repo(
        "validate-long-path",
        &[("a.toy", "ns b\ntype t:b.B B pub 1\n")],
    );
    // As long as a path may be.
    let folder = "d".repeat(4085);
    let (arch, source) = (format!("{folder}/.arch.json"), format!("{folder}/A.toy"));
    assert_eq!(arch.len(), 4096);
    support::commit_beside(&dir, &[(&arch, &m), (&source, "boom\n")]);
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    let started = std::time::Instant::now();
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    let took = started.elapsed();
    assert_eq!((v.summary.files, v.summary.annotations), (0, 20_001));
    assert_eq!(v.summary.annotations_in_doubt, 1);
    assert!(took.as_secs() < 60, "{took:?}");
}

/// Problems repeat ids and paths, so both count towards what a report may hold: the ids alone would
/// fit.
#[test]
fn problems_count_towards_the_reports_size() {
    const ID: usize = 198_000;
    let flow = format!(r#"{{ "id": "{}", "type": "api" }}"#, "f".repeat(ID));
    let m = format!(
        r#"{{ "module": "m", "flows": [{}] }}"#,
        vec![flow; 5].join(", ")
    );
    let (dir, mut idx) = repo("validate-long-problems", &[("a.toy", ORDER)]);
    let paths: Vec<String> = (10..27)
        .map(|i| format!("{}{i}/.arch.json", "d".repeat(4083)))
        .collect();
    let files: Vec<File<'_>> = paths.iter().map(|p| (p.as_str(), m.as_str())).collect();
    support::commit_beside(&dir, &files);
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    // All but the first of the 85 flows, each naming its file and the first one's.
    let each = ID + 2 * 4096;
    assert!(84 * ID < MAX_VALIDATION_BYTES && 84 * each > MAX_VALIDATION_BYTES);
    assert_eq!(v.problems.total, 84);
    assert_eq!(v.problems.items.len(), MAX_VALIDATION_BYTES / each);
    assert_eq!(v.unchecked_flows, 84);
}

/// An error can repeat a key of nearly 1 MiB three times: its text is cut.
#[test]
fn files_errors_are_cut_to_a_length() {
    let key = "é".repeat(400_000);
    let text = format!(r#"{{ "{key}": 1 }}"#);
    let v = of_main(repo("validate-long-error", &[(".arch/config.json", &text)]));
    let e = &v.files[0];
    let texts = [e.pointer.as_ref(), e.field.as_ref(), Some(&e.message)];
    for text in texts.into_iter().flatten() {
        assert!(text.len() <= arch_core::query::MAX_ERROR_TEXT + '…'.len_utf8());
        assert!(text.ends_with('…'), "{}", text.len());
    }
    assert!(e.message.starts_with("unknown field"));
}

/// What a sparse checkout leaves out reads as gone, so the report says so.
#[test]
fn a_sparse_checkout_is_a_problem() {
    let m = module(&["t:acme.Order"]);
    let files = [
        ("src/Order.toy", ORDER),
        ("lib/a.toy", "type t:A A pub 1\n"),
        (".arch.json", &m),
    ];
    let (dir, mut idx) = repo("validate-sparse", &files);
    let sparse = |v: &Validation| {
        let is = |p: &Problem| matches!(p, Problem::WorktreeNotAsCommitted { sparse: true, .. });
        v.problems.items.iter().any(is)
    };
    git(&dir, &["update-index", "--skip-worktree", "src/Order.toy"]);
    std::fs::remove_file(dir.join("src/Order.toy")).unwrap();
    index_with(&mut idx, &open(&dir), &Source::Worktree, &registry());
    let v = ask(&dir, &mut idx, &Source::Worktree, None).unwrap();
    assert_eq!(v.summary.annotations, 1);
    assert!(sparse(&v), "{:?}", v.problems);
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    assert!(!sparse(&v) && v.missing.is_empty());
}

/// `<path> <pointer or -> <field or -> <line or ->`, one for each file that cannot be used.
fn errors(v: &Validation) -> Vec<String> {
    v.files
        .iter()
        .map(|e| {
            let text = |t: &Option<String>| t.clone().unwrap_or("-".to_owned());
            let line = e.line.map_or("-".to_owned(), |l| l.to_string());
            assert_eq!(e.line.is_some(), e.column.is_some());
            assert!(!e.message.is_empty());
            format!("{} {} {} {line}", e.path, text(&e.pointer), text(&e.field))
        })
        .collect()
}

#[test]
fn files_of_all_six_kinds_in_one_report() {
    let files = [
        (
            ".arch/config.json",
            "{\n  \"tickets\": { \"keyPatern\": \"x\" }\n}",
        ),
        (".arch/approvers.json", "{ \"gates\": 3 }"),
        (".arch/system.json", r#"{ "containers": [{ "id": "a" }] }"#),
        (
            ".arch/flows/f.arch.json",
            r#"{ "flows": [{ "id": "f", "type": "nope" }] }"#,
        ),
        (
            "src/.arch.json",
            r#"{ "module": "m", "annotations": { "t:a/b": { "tags": 1 } } }"#,
        ),
        (
            ".arch/tickets/ABC-1.json",
            r#"{ "id": "ABC-1", "kind": "ticket" }"#,
        ),
        (
            ".arch/tickets/ABC-2.json",
            r#"{ "id": "ABC-9", "kind": "ticket", "title": "T", "result": null }"#,
        ),
        ("src/Order.toy", ORDER),
    ];
    let v = of_main(repo("validate-six", &files));
    assert_eq!(
        errors(&v),
        [
            ".arch/approvers.json /gates gates 1",
            ".arch/config.json /tickets/keyPatern keyPatern 2",
            ".arch/flows/f.arch.json /flows/0/type type 1",
            ".arch/system.json /containers/0 label 1",
            ".arch/tickets/ABC-1.json  title 1",
            "src/.arch.json /annotations/t:a~1b/tags tags 1",
        ]
    );
    assert_eq!(v.summary.files, 6);
    assert!(v.complete);
    // A record under another key's name is no schema error, and no broken file is said twice.
    let problems = &v.problems;
    assert!(
        matches!(&problems.items[..], [Problem::File { path, .. }] if path == ".arch/tickets/ABC-2.json"),
        "{problems:?}"
    );
    assert_eq!(problems.total, 1);
}

/// Only validation says what is wrong with the two files that no query uses.
#[test]
fn files_no_query_uses_do_not_change_the_other_answers() {
    let files = [(".arch/config.json", "{"), ("src/Order.toy", ORDER)];
    let (dir, mut idx) = repo("validate-config-only", &files);
    let handle = open(&dir);
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut idx, &handle, &mut cache);
    let main = branch("main");
    assert_eq!(q.level1(&main, None).unwrap().problems.total, 0);
    assert_eq!(q.validate(&main, None).unwrap().summary.files, 1);
}

#[test]
fn files_more_than_a_hundred_are_all_listed() {
    let paths: Vec<String> = (0..150)
        .map(|i| format!(".arch/flows/f{i:03}.arch.json"))
        .collect();
    let files: Vec<File<'_>> = paths.iter().map(|p| (p.as_str(), "{")).collect();
    let v = of_main(repo("validate-many-files", &files));
    let listed: Vec<&String> = v.files.iter().map(|e| &e.path).collect();
    assert_eq!(listed, paths.iter().collect::<Vec<_>>());
    assert_eq!((v.summary.files, v.complete), (150, true));
    assert_eq!(v.problems.total, 0);
}

#[test]
fn files_unreadable_have_no_pointer() {
    let dir = init("validate-unreadable");
    write(&dir, ".arch/config.json", b"{ \"\xff\": 1 }");
    write(&dir, ".arch/tickets/ABC-1.json", b"\xff");
    write(&dir, "src/.arch.json", b"\xff\xfe");
    write(&dir, ".arch/flows/big.arch.json", " ".repeat(1_100_000));
    commit_all(&dir, "files");
    let mut idx = Index::open(folder("validate-unreadable")).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry());
    let v = ask(&dir, &mut idx, &branch("main"), None).unwrap();
    assert_eq!(
        errors(&v),
        [
            ".arch/config.json - - -",
            ".arch/flows/big.arch.json - - -",
            ".arch/tickets/ABC-1.json - - -",
            "src/.arch.json - - -",
        ]
    );
    assert!(v.files[0].message.contains("not UTF-8"));
}

#[test]
fn files_root_errors_have_an_empty_pointer() {
    let files = [
        (".arch/config.json", "[]"),
        (".arch/flows/a.arch.json", "{"),
        (".arch/tickets/ABC-1.json", "3"),
    ];
    let v = of_main(repo("validate-root", &files));
    for e in &v.files {
        assert_eq!(e.pointer.as_deref(), Some(""), "{e:?}");
    }
    assert_eq!(v.files.len(), 3);
}

/// A flow whose id an earlier file has is not checked, and the report says how many there are.
#[test]
fn flows_not_checked_make_the_report_incomplete() {
    let (a, b) = (flow("f", &[]), flow("f", &[("t:gone", "t:gone")]));
    let files = [
        (".arch/flows/a.arch.json", a.as_str()),
        (".arch/flows/b.arch.json", &b),
    ];
    let v = of_main(repo("validate-flow-twice", &files));
    assert_eq!((v.unchecked_flows, v.complete), (1, false));
    assert!(v.steps.is_empty());
    assert!(matches!(
        &v.problems.items[..],
        [Problem::DuplicateFlow { .. }]
    ));
}

#[test]
fn a_list_that_is_not_indexed_is_an_error() {
    let (dir, mut idx) = repo("validate-not-indexed", &[("a.toy", ORDER)]);
    let got = ask(&dir, &mut idx, &Source::Worktree, None);
    assert!(
        matches!(&got, Err(QueryError::NotIndexed { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
}

#[test]
fn validate_json_shape_is_pinned() {
    let m = module(&["t:acme.Old", "t:acme.Broken"]);
    let f = flow("f", &[("t:acme.Old", "t:acme.Plan")]);
    let ticket = r#"{ "id": "ABC-1", "kind": "ticket", "title": "T",
        "plan": { "nodes": { "add": ["t:acme.Plan"] } }, "result": null }"#;
    let (old, new) = (class("t:acme.Old", "Old"), class("t:acme.New", "New"));
    let base = [
        ("src/Old.toy", old.as_str()),
        ("src/Broken.toy", "boom\n"),
        ("src/.arch.json", &m),
        (".arch/flows/f.arch.json", &f),
        (".arch/tickets/ABC-1.json", ticket),
        (".arch/config.json", "{ \"x\": 1 }"),
    ];
    let changes = [("src/Old.toy", ""), ("src/New.toy", new.as_str())];
    let v = against_base(two("validate-shape", &base, &changes));
    let mut json = serde_json::to_value(&v).unwrap();
    let snapshots = json.as_object_mut().unwrap().remove("snapshots").unwrap();
    assert!(snapshots["compare"].is_object() && snapshots["base"].is_object());
    let none = serde_json::json!({ "items": [], "total": 0 });
    assert_eq!(
        json,
        serde_json::json!({
            "summary": {
                "files": 1, "steps": 1, "stepsInDoubt": 0, "annotations": 2, "annotationsInDoubt": 1
            },
            "complete": true,
            "files": [{
                "path": ".arch/config.json", "pointer": "/x", "field": "x", "line": 1, "column": 5,
                "message": v.files[0].message
            }],
            "steps": [{
                "file": ".arch/flows/f.arch.json", "flow": "f", "position": 0,
                "from": "t:acme.Old", "to": "t:acme.Plan"
            }],
            "annotations": [
                { "file": "src/.arch.json", "id": "t:acme.Broken" },
                { "file": "src/.arch.json", "id": "t:acme.Old" }
            ],
            "missing": {
                "t:acme.Broken": {
                    "renamedTo": none, "plannedBy": none,
                    "doubt": { "reason": "pack_failed", "path": "src/Broken.toy" }
                },
                "t:acme.Old": {
                    "renamedTo": {
                        "items": [{ "id": "t:acme.New", "path": "src/New.toy", "linkedBy": "members" }],
                        "total": 1
                    },
                    "plannedBy": none, "doubt": null
                },
                "t:acme.Plan": {
                    "renamedTo": none, "doubt": null,
                    "plannedBy": { "items": ["ABC-1"], "total": 1 }
                }
            },
            "renames": { "state": "compared" },
            "unreadSources": {
                "items": [{ "path": "src/Broken.toy", "reason": "pack_failed" }], "total": 1
            },
            "uncheckedSources": 0, "skippedPaths": 0, "leftOut": 0, "uncheckedFlows": 0,
            "problems": none
        })
    );
    let refused = Renames::NotCompared {
        message: "m".to_owned(),
    };
    assert_eq!(
        serde_json::to_string(&refused).unwrap(),
        r#"{"state":"not_compared","message":"m"}"#
    );
}
