//! Text search through the query layer: the index's own search (decision log O9g), with the
//! container each hit sits in, and the hits' annotations once each.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::index::Index;
use arch_core::query::NodeKind;
use support::index::{branch, folder, index, open};
use support::meaning::{SYSTEM, indexed, with_query};
use support::{commit_all, init, write};

#[test]
fn search_adds_container_and_annotation() {
    let (dir, _, mut idx) = indexed("query-search-meaning");
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    let order = found
        .hits
        .iter()
        .find(|h| h.id == "t:Order")
        .expect("t:Order is found");
    assert_eq!(order.path, "services/orders/a.toy");
    assert_eq!(order.container.as_deref(), Some("sys:orders"));
    assert_eq!(order.kind, NodeKind::Type);
    assert!(found.hits.iter().any(|h| h.id == "t:Order#place"));
    // Annotations come once, by id; a hit with none has no entry.
    let annotated: Vec<(&str, Option<&str>)> = found
        .annotations
        .iter()
        .map(|(id, a)| (id.as_str(), a.description.as_deref()))
        .collect();
    assert_eq!(annotated, [("t:Order", Some("Takes orders"))]);
    let util = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "util")).unwrap();
    assert_eq!(util.hits.len(), 1);
    assert_eq!(util.hits[0].container, None, "unclaimed code is Unassigned");
}

#[test]
fn search_order_is_the_index_order() {
    let (dir, _, mut idx) = indexed("query-search-order");
    for text in ["o", "pay", "in", "zzz"] {
        let direct: Vec<(String, String)> = idx
            .search("refs/heads/main", text)
            .unwrap()
            .into_iter()
            .map(|h| (h.id, h.path))
            .collect();
        let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), text)).unwrap();
        let through: Vec<(String, String)> =
            found.hits.into_iter().map(|h| (h.id, h.path)).collect();
        assert_eq!(through, direct, "{text}");
    }
}

#[test]
fn id_held_in_two_containers_takes_the_first_path_and_names_the_other() {
    let dir = init("query-search-two-paths");
    let same = "type t:Twin Twin pub 1\n";
    write(&dir, "services/orders/twin.toy", same);
    write(&dir, "services/billing/twin.toy", same);
    write(&dir, ".arch/system.json", SYSTEM);
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-search-two-paths")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "twin")).unwrap();
    assert_eq!(found.hits.len(), 1);
    let twin = &found.hits[0];
    // Paths in order: billing's comes first.
    assert_eq!(twin.path, "services/billing/twin.toy");
    assert_eq!(twin.container.as_deref(), Some("sys:billing"));
    assert_eq!(twin.also_in, ["sys:orders"]);
}
