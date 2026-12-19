//! The index's symbol table and text search, within one file list.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::extract::DefinitionKind;
use arch_core::index::Index;
use support::index::{branch, folder, index, many_files, open, raw};
use support::{commit_all, git, init, write};

const MAIN: &str = "refs/heads/main";

/// `main` declares a type with two methods in two files; `other` declares something else.
fn two_branches(name: &str) -> (std::path::PathBuf, Index) {
    let dir = init(name);
    write(
        &dir,
        "src/order.toy",
        "ns acme\n\
         type t:acme.OrderService OrderService pub 4\n\
         fn t:acme.OrderService#placeOrder placeOrder pub 3 placeOrder() parent=t:acme.OrderService\n\
         fn t:acme.OrderService#cancel cancel pub 4 cancel() parent=t:acme.OrderService\n",
    );
    write(
        &dir,
        "src/copy.toy",
        "type t:acme.OrderService OrderService pub 1\n",
    );
    write(&dir, "src/other.toy", "type t:acme.Billing place pub 1\n");
    commit_all(&dir, "base");
    git(&dir, &["checkout", "-q", "-b", "other"]);
    write(&dir, "src/extra.toy", "type t:acme.Ordinal Ordinal pub 1\n");
    commit_all(&dir, "other");
    git(&dir, &["checkout", "-q", "main"]);
    let mut idx = Index::open(folder(name)).unwrap();
    let handle = open(&dir);
    index(&mut idx, &handle, &branch("main"));
    index(&mut idx, &handle, &branch("other"));
    (dir, idx)
}

#[test]
fn symbol_by_id_and_by_label_within_a_list() {
    let (_dir, mut idx) = two_branches("index-symbols");
    let by_id = idx.symbol_by_id(MAIN, "t:acme.OrderService", 10).unwrap();
    let paths: Vec<&str> = by_id.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["src/copy.toy", "src/order.toy"]);
    let place = idx
        .symbol_by_id(MAIN, "t:acme.OrderService#placeOrder", 10)
        .unwrap();
    assert_eq!(place.len(), 1);
    assert_eq!(
        place[0].definition.parent.as_deref(),
        Some("t:acme.OrderService")
    );
    let by_label = idx.symbol_by_label(MAIN, "place", 10).unwrap();
    let ids: Vec<&str> = by_label.iter().map(|f| f.definition.id.as_str()).collect();
    assert_eq!(ids, ["t:acme.Billing"]);
    // Only in the other list.
    assert!(
        idx.symbol_by_id(MAIN, "t:acme.Ordinal", 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        idx.symbol_by_id("refs/heads/other", "t:acme.Ordinal", 10)
            .unwrap()
            .len(),
        1
    );
    assert!(
        idx.symbol_by_id("refs/heads/none", "t:acme.Ordinal", 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn children_by_parent_position() {
    let (_dir, mut idx) = two_branches("index-children");
    let children = idx.children(MAIN, "t:acme.OrderService", 10).unwrap();
    let ids: Vec<(&str, &str)> = children
        .iter()
        .map(|f| (f.path.as_str(), f.definition.id.as_str()))
        .collect();
    assert_eq!(
        ids,
        [
            ("src/order.toy", "t:acme.OrderService#cancel"),
            ("src/order.toy", "t:acme.OrderService#placeOrder"),
        ]
    );
    assert!(
        idx.children(MAIN, "t:acme.OrderService#cancel", 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn symbol_by_id_and_children_stop_at_the_limit() {
    let dir = init("index-limits");
    // The same id in five files, each with three children.
    for f in 0..5 {
        write(
            &dir,
            &format!("src/s{f}.toy"),
            format!(
                "type t:acme.Same Same pub 9\n\
                 fn t:acme.Same#a{f} a pub 2 a() parent=t:acme.Same\n\
                 fn t:acme.Same#b{f} b pub 3 b() parent=t:acme.Same\n\
                 fn t:acme.Same#c{f} c pub 4 c() parent=t:acme.Same\n"
            ),
        );
    }
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("index-limits")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.symbol_by_id(MAIN, "t:acme.Same", 100).unwrap().len(), 5);
    assert_eq!(idx.symbol_by_id(MAIN, "t:acme.Same", 2).unwrap().len(), 2);
    assert!(idx.symbol_by_id(MAIN, "t:acme.Same", 0).unwrap().is_empty());
    assert_eq!(idx.children(MAIN, "t:acme.Same", 100).unwrap().len(), 15);
    assert_eq!(idx.children(MAIN, "t:acme.Same", 4).unwrap().len(), 4);
    // The first parent's children come first.
    let ids: Vec<String> = idx
        .children(MAIN, "t:acme.Same", 2)
        .unwrap()
        .into_iter()
        .map(|f| f.definition.id)
        .collect();
    assert_eq!(ids, ["t:acme.Same#a0", "t:acme.Same#b0"]);
}

#[test]
fn search_finds_tokens_and_prefixes() {
    let (_dir, mut idx) = two_branches("index-search-words");
    let ids = |idx: &mut Index, text: &str| -> Vec<String> {
        idx.search(MAIN, text)
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect()
    };
    // A whole word, a 2- and a 3-letter prefix, a longer one, and two words at once.
    assert_eq!(
        ids(&mut idx, "order"),
        [
            "t:acme.OrderService",
            "t:acme.OrderService",
            "t:acme.OrderService#cancel",
            "t:acme.OrderService#placeOrder",
        ]
    );
    assert_eq!(
        ids(&mut idx, "pl"),
        ["t:acme.Billing", "t:acme.OrderService#placeOrder"]
    );
    assert_eq!(ids(&mut idx, "can"), ["t:acme.OrderService#cancel"]);
    assert_eq!(ids(&mut idx, "Billi"), ["t:acme.Billing"]);
    assert_eq!(
        ids(&mut idx, "place ORDER"),
        ["t:acme.OrderService#placeOrder"]
    );
    // Ordinal is only in the other list.
    assert!(ids(&mut idx, "ordinal").is_empty());
    let hit = &idx.search(MAIN, "cancel").unwrap()[0];
    assert_eq!(
        (hit.path.as_str(), hit.label.as_str(), hit.kind),
        ("src/order.toy", "cancel", DefinitionKind::Callable)
    );
}

#[test]
fn search_text_is_not_fts_syntax() {
    let (_dir, mut idx) = two_branches("index-search-syntax");
    for text in [
        "",
        "*",
        "\"",
        "NEAR(order cancel)",
        "order OR billing",
        "^order",
        "a:b",
        "-",
    ] {
        let hits = idx.search(MAIN, text);
        assert!(hits.is_ok(), "{text:?}: {hits:?}");
    }
    // `OR` is a word to find, not an operator: nothing has the word `or`.
    assert!(idx.search(MAIN, "order OR billing").unwrap().is_empty());
}

#[test]
fn fts_table_declares_prefix_2_3() {
    let at = folder("index-fts-declaration");
    drop(Index::open(&at).unwrap());
    let sql: String = raw(&at)
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE name = 'fts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(sql.contains("prefix='2 3'"), "{sql}");
    assert!(
        sql.contains("content=''") && sql.contains("contentless_delete=1"),
        "{sql}"
    );
}

#[test]
fn first_50_in_rowid_order_after_the_list_filter_shown_by_id() {
    let dir = init("index-first-50");
    // `other` is indexed first, so its 60 matches have the lowest rowids.
    git(&dir, &["checkout", "-q", "--orphan", "other"]);
    many_files(&dir, "o", 60, "zed");
    commit_all(&dir, "other");
    git(&dir, &["checkout", "-q", "--orphan", "main"]);
    git(&dir, &["rm", "-q", "-r", "--cached", "."]);
    std::fs::remove_dir_all(dir.join("o")).unwrap();
    // On main, path order (the order files are stored in) is the reverse of id order.
    for i in 0..70 {
        write(
            &dir,
            &format!("m/f{i:03}.toy"),
            format!("type t:m.zed{:03} zed{:03} pub 1\n", 999 - i, 999 - i),
        );
    }
    commit_all(&dir, "main");
    let handle = open(&dir);
    let mut idx = Index::open(folder("index-first-50")).unwrap();
    index(&mut idx, &handle, &branch("other"));
    index(&mut idx, &handle, &branch("main"));

    let hits = idx.search(MAIN, "zed").unwrap();
    // The first 50 stored, f000..f049, are ids zed999 down to zed950, shown sorted by id.
    let expected: Vec<String> = (950..=999).map(|n| format!("t:m.zed{n:03}")).collect();
    let ids: Vec<String> = hits.iter().map(|h| h.id.clone()).collect();
    assert_eq!(ids, expected);
    assert!(hits.iter().all(|h| h.path.starts_with("m/")));
}

#[test]
fn hits_are_rechecked() {
    let (_dir, mut idx) = two_branches("index-recheck");
    let at = idx.folder().to_path_buf();
    // A text-search row that claims a word its definition does not have.
    let k: i64 = raw(&at)
        .query_row(
            "SELECT k FROM defs WHERE id = 't:acme.OrderService#cancel'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    raw(&at)
        .execute_batch(&format!(
            "DELETE FROM fts WHERE rowid = {k}; \
             INSERT INTO fts(rowid, tokens) VALUES({k}, 'bogus cancel');"
        ))
        .unwrap();
    assert!(idx.search(MAIN, "bogus").unwrap().is_empty());
    assert_eq!(idx.search(MAIN, "cancel").unwrap().len(), 1);
}

#[test]
fn only_the_first_16_words_are_searched_for() {
    let (_dir, mut idx) = two_branches("index-search-cap");
    // The first 16 words all start a word of `cancel`; the 17th matches nothing.
    let text = format!("cancel{} nomatch", " c".repeat(15));
    assert_eq!(idx.search(MAIN, &text).unwrap().len(), 1);
    let long = "order ".repeat(100_000);
    assert_eq!(idx.search(MAIN, &long).unwrap().len(), 4);
}

#[test]
fn only_the_first_256_bytes_are_searched_for() {
    let (_dir, mut idx) = two_branches("index-search-bytes");
    // A word after 256 bytes is not read.
    assert!(
        idx.search(MAIN, &format!("{}cancel", " ".repeat(256)))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        idx.search(MAIN, &format!("{}cancel", " ".repeat(249)))
            .unwrap()
            .len(),
        1
    );
    // A character across byte 256 is cut before it, without a panic.
    let across = format!("{}é", " ".repeat(255));
    assert!(idx.search(MAIN, &across).unwrap().is_empty());
}
