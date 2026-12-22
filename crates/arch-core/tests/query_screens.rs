//! Screens past Level 1: a container's directory groups with single-child chains folded, a
//! group's types and file boxes, a definition's members, paging past the cap in the one order,
//! and every screen against a base list.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::git_reader::Source;
use arch_core::index::Index;
use arch_core::query::{
    GroupScreen, MAX_BOXES, NodeKind, PAGE_BOXES, Presence, Query, QueryCache, QueryError,
    ScreenBox, ScreenRef, UNASSIGNED,
};
use support::index::{branch, folder, index, open, raw};
use support::meaning::with_query;
use support::{commit_all, git, init, write};

const ARTICLES: &str = "services/articles/src/main/java/com/acme/articles";
const TESTS: &str = "services/articles/src/test/java/com/acme/articles";

const SYSTEM: &str = r#"{ "containers": [
  { "id": "sys:svc", "label": "Articles", "paths": ["services/articles/**"] },
  { "id": "sys:docs", "label": "Docs" }
] }"#;

/// Articles: `Article` (2 types, 3 callables, a nested type), `Store` (a method holding a local
/// class), a `util` folder of free functions, and a test folder; unclaimed code under `lib`.
fn write_screens(dir: &Path) {
    write(dir, ".arch/system.json", SYSTEM);
    write(
        dir,
        &format!("{ARTICLES}/Article.toy"),
        "type t:Article Article pub 20\n\
         fn t:Article#title title pub 3 title() parent=t:Article\n\
         fn t:Article#body body pub 4 body() parent=t:Article\n\
         type t:Article$Meta Meta pub 10 parent=t:Article\n\
         fn t:Article$Meta#at at pub 9 at() parent=t:Article$Meta\n",
    );
    write(
        dir,
        &format!("{ARTICLES}/Store.toy"),
        "type t:Store Store pub 5\n\
         fn t:Store#save save pub 4 save() parent=t:Store\n\
         type t:Store#save$Local Local pub 3 parent=t:Store#save\n",
    );
    write(
        dir,
        &format!("{ARTICLES}/util/helpers.toy"),
        "fn t:helpers#a a pub 1 a()\nfn t:helpers#b b pub 2 b()\n",
    );
    write(
        dir,
        &format!("{TESTS}/ArticleTest.toy"),
        "type t:ArticleTest ArticleTest pub 3\n",
    );
    write(dir, "lib/u.toy", "type t:Util Util pub 1\n");
    write(dir, "lib/deep/x/y.toy", "type t:Y Y pub 1\n");
    write(
        dir,
        "services/articles/.arch.json",
        r#"{ "module": "articles", "annotations": {
            "t:Article": { "description": "An article" },
            "t:Article#title": { "description": "Its title" },
            "t:Store": { "description": "Keeps them" }
        } }"#,
    );
}

/// The fixture committed on `main` and indexed: (repository, index folder, index).
fn screens(name: &str) -> (PathBuf, PathBuf, Index) {
    let dir = init(name);
    write_screens(&dir);
    commit_all(&dir, "base");
    let at = folder(name);
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    (dir, at, idx)
}

fn group(dir: &Path, idx: &mut Index, container: &str, at: Option<&str>) -> GroupScreen {
    with_query(dir, idx, |q| q.group(&branch("main"), container, at, None)).unwrap()
}

/// (kind of box, id, label, size) of each box.
fn shown(boxes: &[ScreenBox]) -> Vec<(&'static str, String, String, u64)> {
    boxes
        .iter()
        .map(|b| match b {
            ScreenBox::Group {
                id, label, size, ..
            } => ("group", id.clone(), label.clone(), *size),
            ScreenBox::Node {
                id, label, size, ..
            } => ("node", id.clone(), label.clone(), *size),
            ScreenBox::File {
                id, label, size, ..
            } => ("file", id.clone(), label.clone(), *size),
            ScreenBox::Container(c) => ("container", c.id.clone(), c.label.clone(), 0),
            _ => ("other", String::new(), String::new(), 0),
        })
        .collect()
}

fn ids(boxes: &[ScreenBox]) -> Vec<String> {
    shown(boxes).into_iter().map(|b| b.1).collect()
}

fn presences(boxes: &[ScreenBox]) -> Vec<(String, Presence)> {
    boxes
        .iter()
        .filter_map(|b| match b {
            ScreenBox::Group { id, presence, .. }
            | ScreenBox::Node { id, presence, .. }
            | ScreenBox::File { id, presence, .. } => Some((id.clone(), *presence)),
            ScreenBox::Container(c) => Some((c.id.clone(), c.presence)),
            _ => None,
        })
        .collect()
}

fn row(
    kind: &'static str,
    id: &str,
    label: &str,
    size: u64,
) -> (&'static str, String, String, u64) {
    (kind, id.to_owned(), label.to_owned(), size)
}

#[test]
fn container_lists_groups_and_types() {
    let (dir, _, mut idx) = screens("query-screens-container");
    let top = group(&dir, &mut idx, "sys:svc", None);
    assert_eq!(top.container, "sys:svc");
    assert_eq!(top.id, "services/articles/src");
    assert_eq!(
        shown(&top.boxes),
        [
            row("group", ARTICLES, "main/java/com/acme/articles", 10),
            row("group", TESTS, "test/java/com/acme/articles", 1),
        ]
    );
    assert!(top.more.is_none());
    let main = group(&dir, &mut idx, "sys:svc", Some(ARTICLES));
    assert_eq!(
        shown(&main.boxes),
        [
            row("node", "t:Article", "Article", 5),
            row("node", "t:Store", "Store", 3),
            row("group", &format!("{ARTICLES}/util"), "util", 2),
        ]
    );
    let ScreenBox::Node {
        kind,
        pack_kind,
        path,
        also_in,
        presence,
        ..
    } = &main.boxes[0]
    else {
        panic!("{:?}", main.boxes[0]);
    };
    assert_eq!(*kind, NodeKind::Type);
    assert_eq!(pack_kind, "type");
    assert_eq!(path, &format!("{ARTICLES}/Article.toy"));
    assert!(also_in.is_empty());
    assert_eq!(*presence, Presence::Compare);
    // The shown types' annotations, once by id.
    let annotated: Vec<&str> = main.annotations.keys().map(String::as_str).collect();
    assert_eq!(annotated, ["t:Article", "t:Store"]);
}

#[test]
fn single_child_chain_is_one_step() {
    let (dir, _, mut idx) = screens("query-screens-chain");
    let top = group(&dir, &mut idx, "sys:svc", None);
    let ScreenBox::Group {
        id,
        label,
        files,
        types,
        callables,
        ..
    } = &top.boxes[0]
    else {
        panic!("{:?}", top.boxes[0]);
    };
    assert_eq!(
        (id.as_str(), label.as_str()),
        (ARTICLES, "main/java/com/acme/articles")
    );
    assert_eq!((*files, *types, *callables), (3, 4, 6));
    // Any directory along the chain opens the same screen.
    let mid = group(
        &dir,
        &mut idx,
        "sys:svc",
        Some("services/articles/src/main/java"),
    );
    assert_eq!(mid.id, ARTICLES);
    let root = group(&dir, &mut idx, "sys:svc", Some("services"));
    assert_eq!(root.id, "services/articles/src");
}

#[test]
fn a_directory_with_files_is_not_folded_past() {
    let dir = init("query-screens-not-past");
    write_screens(&dir);
    write(
        &dir,
        "services/articles/src/main/java/com/Top.toy",
        "type t:Top Top pub 1\n",
    );
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-screens-not-past")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let top = group(&dir, &mut idx, "sys:svc", None);
    assert_eq!(
        shown(&top.boxes)[0],
        row(
            "group",
            "services/articles/src/main/java/com",
            "main/java/com",
            11
        )
    );
    let com = group(
        &dir,
        &mut idx,
        "sys:svc",
        Some("services/articles/src/main/java/com"),
    );
    assert_eq!(
        shown(&com.boxes),
        [
            row("group", ARTICLES, "acme/articles", 10),
            row("node", "t:Top", "Top", 1),
        ]
    );
}

#[test]
fn group_id_is_its_directory_with_breadcrumbs() {
    let (dir, _, mut idx) = screens("query-screens-crumbs");
    let util = format!("{ARTICLES}/util");
    let screen = group(&dir, &mut idx, "sys:svc", Some(&util));
    assert_eq!(screen.id, util);
    let crumbs: Vec<&str> = screen.crumbs.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(
        crumbs,
        [
            "Articles",
            "services/articles/src",
            "main/java/com/acme/articles",
            "util"
        ]
    );
    // Crumb n's group id is the labels after the container's, joined.
    assert_eq!(crumbs[1..].join("/"), util);
    assert_eq!(
        shown(&screen.boxes),
        [row(
            "file",
            &format!("{util}/helpers.toy"),
            "helpers.toy",
            2
        )]
    );
}

#[test]
fn unassigned_has_group_screens() {
    let (dir, _, mut idx) = screens("query-screens-unassigned");
    let top = group(&dir, &mut idx, UNASSIGNED, None);
    assert_eq!(top.id, "lib");
    assert_eq!(top.crumbs[0].label, "Unassigned");
    assert_eq!(
        shown(&top.boxes),
        // Same size: by label, and `U` sorts before `d`.
        [
            row("node", "t:Util", "Util", 1),
            row("group", "lib/deep/x", "deep/x", 1),
        ]
    );
}

#[test]
fn a_container_with_no_files_has_an_empty_screen() {
    let (dir, _, mut idx) = screens("query-screens-empty-container");
    let docs = group(&dir, &mut idx, "sys:docs", None);
    assert_eq!((docs.id.as_str(), docs.boxes.len()), ("", 0));
    assert_eq!(docs.crumbs.len(), 1);
}

#[test]
fn type_lists_its_members_with_annotations() {
    let (dir, _, mut idx) = screens("query-screens-members");
    let m = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article", None)
    })
    .unwrap();
    assert_eq!((m.id.as_str(), m.label.as_str()), ("t:Article", "Article"));
    assert_eq!(m.kind, NodeKind::Type);
    assert_eq!(m.path, format!("{ARTICLES}/Article.toy"));
    assert_eq!(m.container.as_deref(), Some("sys:svc"));
    assert_eq!(
        shown(&m.boxes),
        [
            row("node", "t:Article$Meta", "Meta", 2),
            row("node", "t:Article#body", "body", 1),
            row("node", "t:Article#title", "title", 1),
        ]
    );
    let ScreenBox::Node {
        kind, pack_kind, ..
    } = &m.boxes[1]
    else {
        panic!();
    };
    assert_eq!(
        (*kind, pack_kind.as_str()),
        (NodeKind::Callable, "function")
    );
    let annotated: Vec<(&str, Option<&str>)> = m
        .annotations
        .iter()
        .map(|(id, a)| (id.as_str(), a.description.as_deref()))
        .collect();
    assert_eq!(
        annotated,
        [
            ("t:Article", Some("An article")),
            ("t:Article#title", Some("Its title"))
        ]
    );
    // A callable with nothing under it answers an empty screen.
    let leaf = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article#body", None)
    })
    .unwrap();
    assert!(leaf.boxes.is_empty() && leaf.more.is_none());
}

#[test]
fn nested_type_shows_on_its_outer_type() {
    let (dir, _, mut idx) = screens("query-screens-nested");
    let main = group(&dir, &mut idx, "sys:svc", Some(ARTICLES));
    assert!(!ids(&main.boxes).contains(&"t:Article$Meta".to_owned()));
    let meta = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article$Meta", None)
    })
    .unwrap();
    assert_eq!(ids(&meta.boxes), ["t:Article$Meta#at"]);
}

#[test]
fn local_class_is_reached_from_its_method() {
    let (dir, _, mut idx) = screens("query-screens-local");
    let store = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Store", None)
    })
    .unwrap();
    assert_eq!(
        shown(&store.boxes),
        [row("node", "t:Store#save", "save", 2)]
    );
    let save = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Store#save", None)
    })
    .unwrap();
    assert_eq!(
        shown(&save.boxes),
        [row("node", "t:Store#save$Local", "Local", 1)]
    );
}

#[test]
fn file_with_top_level_callables_is_one_file_box() {
    let (dir, _, mut idx) = screens("query-screens-file-box");
    let util = group(&dir, &mut idx, "sys:svc", Some(&format!("{ARTICLES}/util")));
    let [
        ScreenBox::File {
            id,
            label,
            callables,
            size,
            ..
        },
    ] = &util.boxes[..]
    else {
        panic!("{:?}", util.boxes);
    };
    assert_eq!(id, &format!("{ARTICLES}/util/helpers.toy"));
    assert_eq!((label.as_str(), *callables, *size), ("helpers.toy", 2, 2));
}

#[test]
fn unknown_container_or_directory_is_no_such_group() {
    let (dir, _, mut idx) = screens("query-screens-no-group");
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:none", None, None)
    });
    assert!(
        matches!(&got, Err(QueryError::NoSuchGroup { container, dir: None }) if container == "sys:none"),
        "{got:?}"
    );
    // A directory that holds none of the container's files, though it holds others'.
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:svc", Some("lib"), None)
    });
    assert!(
        matches!(&got, Err(QueryError::NoSuchGroup { dir: Some(d), .. }) if d == "lib"),
        "{got:?}"
    );
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:docs", Some("services"), None)
    });
    assert!(
        matches!(got, Err(QueryError::NoSuchGroup { .. })),
        "{got:?}"
    );
}

#[test]
fn unknown_id_is_no_such_node() {
    let (dir, _, mut idx) = screens("query-screens-no-node");
    let got = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Nope", None)
    });
    assert!(
        matches!(&got, Err(QueryError::NoSuchNode { id }) if id == "t:Nope"),
        "{got:?}"
    );
}

#[test]
fn long_dir_is_cut_in_the_error() {
    let (dir, _, mut idx) = screens("query-screens-long-dir");
    let long = "d".repeat(5_000);
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), &long, Some(&long), None)
    });
    let Err(QueryError::NoSuchGroup { container, .. }) = &got else {
        panic!("{got:?}");
    };
    assert_eq!(container.len(), 100);
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:svc", Some(&long), None)
    });
    let Err(QueryError::NoSuchGroup { dir: Some(d), .. }) = &got else {
        panic!("{got:?}");
    };
    assert_eq!(d.len(), 100);
    let got = with_query(&dir, &mut idx, |q| q.members(&branch("main"), &long, None));
    let Err(QueryError::NoSuchNode { id }) = &got else {
        panic!("{got:?}");
    };
    assert_eq!(id.len(), 100);
    assert!(got.unwrap_err().to_string().len() < 200);
}

/// `n` files in `folder`, file `i` declaring type `t:<tag><i>` with `i % modulo` callables.
fn many_types(dir: &Path, folder: &str, tag: &str, n: usize, modulo: usize) {
    for i in 0..n {
        let mut text = format!("type t:{tag}{i:03} {tag}{i:03} pub 99\n");
        for c in 0..i % modulo {
            text.push_str(&format!(
                "fn t:{tag}{i:03}#m{c} m{c} pub 98 m() parent=t:{tag}{i:03}\n"
            ));
        }
        write(dir, &format!("{folder}/f{i:03}.toy"), text);
    }
}

#[test]
fn group_folds_past_30_in_the_one_order() {
    let (dir, _, mut idx) = screens("query-screens-group-fold");
    many_types(&dir, "services/articles/big", "B", 40, 40);
    // Two of the same size: label, then id, decides.
    write(
        &dir,
        "services/articles/big/tie1.toy",
        "type t:Tie2 Tie pub 1\n",
    );
    write(
        &dir,
        "services/articles/big/tie2.toy",
        "type t:Tie1 Tie pub 1\n",
    );
    commit_all(&dir, "big");
    index(&mut idx, &open(&dir), &branch("main"));
    let big = group(&dir, &mut idx, "sys:svc", Some("services/articles/big"));
    assert_eq!(big.boxes.len(), MAX_BOXES);
    let got = ids(&big.boxes);
    let want: Vec<String> = (10..40).rev().map(|i| format!("t:B{i:03}")).collect();
    assert_eq!(got, want);
    let more = big.more.expect("twelve fold");
    // B000 to B009 (sizes 1 to 10) and the two ties.
    assert_eq!((more.boxes, more.types, more.callables), (12, 12, 45));
    let page = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            None,
            &big.snapshots,
            &ScreenRef::Group {
                container: "sys:svc".to_owned(),
                dir: Some("services/articles/big".to_owned()),
            },
            0,
        )
    })
    .unwrap();
    let tail: Vec<String> = ids(&page.boxes);
    let mut want: Vec<String> = (1..10).rev().map(|i| format!("t:B{i:03}")).collect();
    // Size 1: B000, then the ties by label (`B000` < `Tie`), then by id.
    want.extend(["t:B000", "t:Tie1", "t:Tie2"].map(str::to_owned));
    assert_eq!(tail, want);
    assert_eq!(page.total, 12);
}

#[test]
fn members_fold_past_30_in_the_one_order() {
    let dir = init("query-screens-members-fold");
    write_screens(&dir);
    let mut text = "type t:Wide Wide pub 99\n".to_owned();
    for c in (0..40).rev() {
        text.push_str(&format!(
            "fn t:Wide#m{c:02} m{c:02} pub 98 m() parent=t:Wide\n"
        ));
    }
    write(&dir, "lib/wide.toy", text);
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-screens-members-fold")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let wide = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Wide", None)
    })
    .unwrap();
    let want: Vec<String> = (0..30).map(|c| format!("t:Wide#m{c:02}")).collect();
    assert_eq!(ids(&wide.boxes), want);
    let more = wide.more.expect("ten fold");
    assert_eq!((more.boxes, more.callables), (10, 10));
    let page = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            None,
            &wide.snapshots,
            &ScreenRef::Members {
                id: "t:Wide".to_owned(),
            },
            4,
        )
    })
    .unwrap();
    let want: Vec<String> = (34..40).map(|c| format!("t:Wide#m{c:02}")).collect();
    assert_eq!(ids(&page.boxes), want);
    assert_eq!((page.offset, page.total), (4, 10));
}

#[test]
fn more_pages_in_the_same_order() {
    let (dir, _, mut idx) = screens("query-screens-pages");
    many_types(&dir, "services/articles/big", "P", 160, 7);
    commit_all(&dir, "big");
    index(&mut idx, &open(&dir), &branch("main"));
    let screen = ScreenRef::Group {
        container: "sys:svc".to_owned(),
        dir: Some("services/articles/big".to_owned()),
    };
    let handle = open(&dir);
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut idx, &handle, &mut cache);
    let big = q
        .group(
            &branch("main"),
            "sys:svc",
            Some("services/articles/big"),
            None,
        )
        .unwrap();
    let first = q
        .more(&branch("main"), None, &big.snapshots, &screen, 0)
        .unwrap();
    let second = q
        .more(
            &branch("main"),
            None,
            &big.snapshots,
            &screen,
            PAGE_BOXES as u64,
        )
        .unwrap();
    assert_eq!((first.boxes.len(), second.boxes.len()), (100, 30));
    assert_eq!((first.total, second.total), (130, 130));
    let mut all = shown(&big.boxes);
    all.extend(shown(&first.boxes));
    all.extend(shown(&second.boxes));
    assert_eq!(all.len(), 160);
    let mut sorted = all.clone();
    sorted.sort_by(|a, b| {
        b.3.cmp(&a.3)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.1.cmp(&b.1))
    });
    assert_eq!(all, sorted, "the screen and its pages are one order");
    sorted.dedup();
    assert_eq!(sorted.len(), 160);
}

#[test]
fn level1_more_pages() {
    let dir = init("query-screens-level1-more");
    let mut containers = Vec::new();
    for c in 0..35 {
        for f in 0..=c {
            write(
                &dir,
                &format!("d{c:02}/f{f}.toy"),
                format!("type t:D{c}F{f} X pub 1\n"),
            );
        }
        containers.push(format!(
            r#"{{ "id": "sys:d{c:02}", "label": "d{c:02}", "paths": ["d{c:02}/**"] }}"#
        ));
    }
    write(
        &dir,
        ".arch/system.json",
        format!(r#"{{ "containers": [{}] }}"#, containers.join(", ")),
    );
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-screens-level1-more")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let (l, page) = with_query(&dir, &mut idx, |q| {
        let l = q.level1(&branch("main"), None).unwrap();
        let page = q
            .more(&branch("main"), None, &l.snapshots, &ScreenRef::Level1, 0)
            .unwrap();
        (l, page)
    });
    assert_eq!(l.containers.len(), 30);
    assert_eq!(page.total, 5);
    assert_eq!(
        ids(&page.boxes),
        ["sys:d04", "sys:d03", "sys:d02", "sys:d01", "sys:d00"]
    );
}

#[test]
fn offset_past_the_end_is_an_empty_page() {
    let (dir, _, mut idx) = screens("query-screens-past-end");
    let page = with_query(&dir, &mut idx, |q| {
        let top = q.group(&branch("main"), "sys:svc", None, None).unwrap();
        q.more(
            &branch("main"),
            None,
            &top.snapshots,
            &ScreenRef::Group {
                container: "sys:svc".to_owned(),
                dir: None,
            },
            u64::MAX,
        )
    })
    .unwrap();
    assert!(page.boxes.is_empty());
    assert_eq!((page.total, page.offset), (0, u64::MAX));
}

#[test]
fn more_after_a_replace_is_stale() {
    let (dir, _, mut idx) = screens("query-screens-stale");
    let top = group(&dir, &mut idx, "sys:svc", None);
    write(&dir, "services/articles/new.toy", "type t:New New pub 1\n");
    commit_all(&dir, "more");
    index(&mut idx, &open(&dir), &branch("main"));
    let got = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            None,
            &top.snapshots,
            &ScreenRef::Group {
                container: "sys:svc".to_owned(),
                dir: None,
            },
            0,
        )
    });
    assert!(
        matches!(&got, Err(QueryError::Stale { list }) if list == "refs/heads/main"),
        "{got:?}"
    );
}

#[test]
fn group_child_groups_read_no_definition_rows() {
    let (dir, at, mut idx) = screens("query-screens-no-defs");
    let before = shown(&group(&dir, &mut idx, "sys:svc", None).boxes);
    // The top holds no files of its own: with every definition row gone, its screen is the same.
    raw(&at).execute_batch("DELETE FROM defs;").unwrap();
    let mut fresh = Index::open(&at).unwrap();
    assert_eq!(
        shown(&group(&dir, &mut fresh, "sys:svc", None).boxes),
        before
    );
}

#[test]
fn type_at_two_paths_shows_in_both_groups_with_also_in() {
    let dir = init("query-screens-two-paths");
    write_screens(&dir);
    let dup = "type t:Dup Dup pub 1\n";
    write(&dir, &format!("{ARTICLES}/Dup.toy"), dup);
    write(&dir, "lib/Dup.toy", dup);
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-screens-two-paths")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let also = |screen: &GroupScreen| -> Vec<(String, Vec<String>)> {
        screen
            .boxes
            .iter()
            .filter_map(|b| match b {
                ScreenBox::Node {
                    id, path, also_in, ..
                } if id == "t:Dup" => Some((path.clone(), also_in.clone())),
                _ => None,
            })
            .collect()
    };
    let svc = group(&dir, &mut idx, "sys:svc", Some(ARTICLES));
    assert_eq!(
        also(&svc),
        [(format!("{ARTICLES}/Dup.toy"), vec![UNASSIGNED.to_owned()])]
    );
    let lib = group(&dir, &mut idx, UNASSIGNED, None);
    assert_eq!(
        also(&lib),
        [("lib/Dup.toy".to_owned(), vec!["sys:svc".to_owned()])]
    );
}

/// The fixture on `base`, then on `main` with the `util` folder gone, `Store` grown and an
/// `extra` folder added; both indexed.
fn with_base(name: &str) -> (PathBuf, Index) {
    let dir = init(name);
    write_screens(&dir);
    write(
        &dir,
        "services/articles/old/Gone.toy",
        "type t:Gone Gone pub 9\nfn t:Gone#a a pub 2 a() parent=t:Gone\nfn t:Gone#b b pub 3 b() parent=t:Gone\n",
    );
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    std::fs::remove_dir_all(dir.join("services/articles/old")).unwrap();
    std::fs::remove_dir_all(dir.join(format!("{ARTICLES}/util"))).unwrap();
    write(
        &dir,
        "services/articles/extra/New.toy",
        "type t:New New pub 1\n",
    );
    commit_all(&dir, "main");
    let mut idx = Index::open(folder(name)).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    index(&mut idx, &open(&dir), &branch("base"));
    (dir, idx)
}

fn group_with_base(dir: &Path, idx: &mut Index, at: Option<&str>) -> GroupScreen {
    with_query(dir, idx, |q| {
        q.group(&branch("main"), "sys:svc", at, Some(&branch("base")))
    })
    .unwrap()
}

#[test]
fn box_only_in_base_keeps_its_place() {
    let (dir, mut idx) = with_base("query-screens-base-only");
    let top = group_with_base(&dir, &mut idx, None);
    assert_eq!(top.id, "services/articles");
    assert_eq!(
        shown(&top.boxes),
        [
            row("group", "services/articles/src", "src", 11),
            row("group", "services/articles/old", "old", 3),
            row("group", "services/articles/extra", "extra", 1),
        ]
    );
    assert_eq!(
        presences(&top.boxes),
        [
            ("services/articles/src".to_owned(), Presence::Both),
            ("services/articles/old".to_owned(), Presence::Base),
            ("services/articles/extra".to_owned(), Presence::Compare),
        ]
    );
    // A box only in the base list has the base list's counts.
    let ScreenBox::Group { files, types, .. } = &top.boxes[1] else {
        panic!();
    };
    assert_eq!((*files, *types), (1, 1));
    let main = group_with_base(&dir, &mut idx, Some(ARTICLES));
    assert_eq!(
        presences(&main.boxes),
        [
            ("t:Article".to_owned(), Presence::Both),
            ("t:Store".to_owned(), Presence::Both),
            (format!("{ARTICLES}/util"), Presence::Base),
        ]
    );
    assert!(top.snapshots.base.is_some());
}

#[test]
fn fold_order_uses_both_lists() {
    let (dir, mut idx) = with_base("query-screens-base-order");
    // `src` is 11 in the base list and 9 in the one asked about: it is ordered by 11, and
    // shows the counts of the list asked about.
    let top = group_with_base(&dir, &mut idx, None);
    let ScreenBox::Group {
        size,
        types,
        callables,
        ..
    } = &top.boxes[0]
    else {
        panic!();
    };
    assert_eq!((*size, *types, *callables), (11, 5, 4));
    // Without the base, `old` is gone and `src` is 9.
    let alone = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:svc", None, None)
    })
    .unwrap();
    assert_eq!(alone.id, "services/articles");
    assert_eq!(
        shown(&alone.boxes),
        [
            row("group", "services/articles/src", "src", 9),
            row("group", "services/articles/extra", "extra", 1),
        ]
    );
    // Level 1 too: the container is as large as its larger list.
    let l = with_query(&dir, &mut idx, |q| {
        q.level1(&branch("main"), Some(&branch("base")))
    })
    .unwrap();
    let svc = &l.containers[0];
    assert_eq!((svc.id.as_str(), svc.presence), ("sys:svc", Presence::Both));
    assert_eq!((svc.types, svc.callables), (6, 4));
    let unassigned = l.containers.iter().find(|c| c.unassigned).unwrap();
    assert_eq!(unassigned.presence, Presence::Both);
}

#[test]
fn members_with_base_join_by_id() {
    let dir = init("query-screens-base-members");
    write_screens(&dir);
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    write(
        &dir,
        &format!("{ARTICLES}/Article.toy"),
        "type t:Article Article pub 20\n\
         fn t:Article#title title pub 3 title() parent=t:Article\n\
         fn t:Article#lead lead pub 4 lead() parent=t:Article\n\
         type t:Article$Meta Meta pub 10 parent=t:Article\n",
    );
    commit_all(&dir, "main");
    let mut idx = Index::open(folder("query-screens-base-members")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    index(&mut idx, &open(&dir), &branch("base"));
    let m = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article", Some(&branch("base")))
    })
    .unwrap();
    assert_eq!(m.presence, Presence::Both);
    assert_eq!(
        presences(&m.boxes),
        [
            ("t:Article$Meta".to_owned(), Presence::Both),
            ("t:Article#body".to_owned(), Presence::Base),
            ("t:Article#lead".to_owned(), Presence::Compare),
            ("t:Article#title".to_owned(), Presence::Both),
        ]
    );
    // `Meta` is 1 here and 2 in the base list: its size is the larger.
    let ScreenBox::Node { size, .. } = &m.boxes[0] else {
        panic!("{:?}", m.boxes[0]);
    };
    assert_eq!(*size, 2);
    let meta = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article$Meta", Some(&branch("base")))
    })
    .unwrap();
    assert_eq!(meta.presence, Presence::Both);
    assert_eq!(
        presences(&meta.boxes),
        [("t:Article$Meta#at".to_owned(), Presence::Base)]
    );
    let gone = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article#body", Some(&branch("base")))
    })
    .unwrap();
    assert_eq!(gone.presence, Presence::Base);
}

#[test]
fn stale_when_the_base_moves() {
    let (dir, mut idx) = with_base("query-screens-base-stale");
    let top = group_with_base(&dir, &mut idx, None);
    git(&dir, &["checkout", "-q", "base"]);
    write(
        &dir,
        "services/articles/later.toy",
        "type t:Later Later pub 1\n",
    );
    commit_all(&dir, "later");
    git(&dir, &["checkout", "-q", "main"]);
    index(&mut idx, &open(&dir), &branch("base"));
    let got = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            Some(&branch("base")),
            &top.snapshots,
            &ScreenRef::Group {
                container: "sys:svc".to_owned(),
                dir: None,
            },
            0,
        )
    });
    assert!(
        matches!(&got, Err(QueryError::Stale { list }) if list == "refs/heads/base"),
        "{got:?}"
    );
}

#[test]
fn more_with_base_pages_the_merged_order() {
    let dir = init("query-screens-base-more");
    write_screens(&dir);
    many_types(&dir, "services/articles/big", "A", 20, 20);
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    std::fs::remove_dir_all(dir.join("services/articles/big")).unwrap();
    many_types(&dir, "services/articles/big", "Z", 20, 20);
    commit_all(&dir, "main");
    let mut idx = Index::open(folder("query-screens-base-more")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    index(&mut idx, &open(&dir), &branch("base"));
    let big = "services/articles/big";
    let (screen, page) = with_query(&dir, &mut idx, |q| {
        let screen = q
            .group(&branch("main"), "sys:svc", Some(big), Some(&branch("base")))
            .unwrap();
        let page = q
            .more(
                &branch("main"),
                Some(&branch("base")),
                &screen.snapshots,
                &ScreenRef::Group {
                    container: "sys:svc".to_owned(),
                    dir: Some(big.to_owned()),
                },
                0,
            )
            .unwrap();
        (screen, page)
    });
    // A and Z files of each size pair up: size, then label (`A..` before `Z..`).
    let mut want = Vec::new();
    for i in (0..20).rev() {
        want.push((format!("t:A{i:03}"), Presence::Base));
        want.push((format!("t:Z{i:03}"), Presence::Compare));
    }
    let mut got = presences(&screen.boxes);
    got.extend(presences(&page.boxes));
    assert_eq!(got, want);
    assert_eq!(page.total, 10);
}

#[test]
fn missing_base_list_is_not_indexed_by_name() {
    let (dir, _, mut idx) = screens("query-screens-base-missing");
    git(&dir, &["branch", "base"]);
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:svc", None, Some(&branch("base")))
    });
    assert!(
        matches!(&got, Err(QueryError::NotIndexed { list }) if list == "refs/heads/base"),
        "{got:?}"
    );
    let got = with_query(&dir, &mut idx, |q| {
        q.level1(&Source::Worktree, Some(&branch("main")))
    });
    assert!(
        matches!(&got, Err(QueryError::NotIndexed { list }) if list.starts_with("worktree:")),
        "{got:?}"
    );
}

/// A page of a group that is gone because the list moved is stale, not missing.
#[test]
fn more_after_the_group_is_gone_is_stale() {
    let (dir, _, mut idx) = screens("query-screens-stale-gone");
    let util = format!("{ARTICLES}/util");
    let screen = group(&dir, &mut idx, "sys:svc", Some(&util));
    std::fs::remove_dir_all(dir.join(&util)).unwrap();
    commit_all(&dir, "no util");
    index(&mut idx, &open(&dir), &branch("main"));
    let got = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            None,
            &screen.snapshots,
            &ScreenRef::Group {
                container: "sys:svc".to_owned(),
                dir: Some(util.clone()),
            },
            0,
        )
    });
    assert!(
        matches!(&got, Err(QueryError::Stale { list }) if list == "refs/heads/main"),
        "{got:?}"
    );
    // Asked for afresh, it is missing.
    let got = with_query(&dir, &mut idx, |q| {
        q.group(&branch("main"), "sys:svc", Some(&util), None)
    });
    assert!(
        matches!(got, Err(QueryError::NoSuchGroup { .. })),
        "{got:?}"
    );
}

/// A page of a definition's screen after the list moved is stale.
#[test]
fn members_more_after_a_replace_is_stale() {
    let (dir, _, mut idx) = screens("query-screens-members-stale");
    let m = with_query(&dir, &mut idx, |q| {
        q.members(&branch("main"), "t:Article", None)
    })
    .unwrap();
    write(&dir, "lib/later.toy", "type t:Later Later pub 1\n");
    commit_all(&dir, "later");
    index(&mut idx, &open(&dir), &branch("main"));
    let got = with_query(&dir, &mut idx, |q| {
        q.more(
            &branch("main"),
            None,
            &m.snapshots,
            &ScreenRef::Members {
                id: "t:Article".to_owned(),
            },
            0,
        )
    });
    assert!(matches!(got, Err(QueryError::Stale { .. })), "{got:?}");
}

/// A container only in the base list has a Level 1 box marked so, and its screen.
#[test]
fn a_container_only_in_the_base_list_has_its_screen() {
    let dir = init("query-screens-base-container");
    write_screens(&dir);
    write(
        &dir,
        ".arch/system.json",
        SYSTEM.replace(
            r#"{ "id": "sys:docs", "label": "Docs" }"#,
            r#"{ "id": "sys:docs", "label": "Docs" },
  { "id": "sys:lib", "label": "Library", "paths": ["lib/**"] }"#,
        ),
    );
    commit_all(&dir, "base");
    git(&dir, &["branch", "base"]);
    write(&dir, ".arch/system.json", SYSTEM);
    commit_all(&dir, "main");
    let mut idx = Index::open(folder("query-screens-base-container")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    index(&mut idx, &open(&dir), &branch("base"));
    let (l, lib) = with_query(&dir, &mut idx, |q| {
        let l = q.level1(&branch("main"), Some(&branch("base"))).unwrap();
        let lib = q
            .group(&branch("main"), "sys:lib", None, Some(&branch("base")))
            .unwrap();
        (l, lib)
    });
    let found = l
        .containers
        .iter()
        .find(|c| c.id == "sys:lib")
        .expect("box");
    assert_eq!((found.presence, found.files), (Presence::Base, 2));
    assert_eq!(lib.id, "lib");
    assert_eq!(lib.crumbs[0].label, "Library");
    assert!(
        presences(&lib.boxes)
            .iter()
            .all(|(_, p)| *p == Presence::Base),
        "{:?}",
        lib.boxes
    );
}
