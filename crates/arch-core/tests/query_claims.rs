//! The Level 0-1 summary: entries from `system.json`, containers claiming code by their
//! `paths` globs, the Unassigned group, and every claim problem reported rather than failing.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::git_reader::Source;
use arch_core::index::Index;
use arch_core::query::{ContainerBox, Level1, Problem, QueryError, UNASSIGNED};
use support::index::{branch, folder, index, open, raw};
use support::meaning::{indexed, with_query, write_code};
use support::{commit_all, git, init, write};

fn level1(dir: &std::path::Path, idx: &mut Index, source: &Source) -> Level1 {
    with_query(dir, idx, |q| q.level1(source, None)).unwrap()
}

/// (id, files, types, callables) of each box, in the order given.
fn counts(l: &Level1) -> Vec<(String, u64, u64, u64)> {
    l.containers
        .iter()
        .map(|c: &ContainerBox| (c.id.clone(), c.files, c.types, c.callables))
        .collect()
}

fn row(id: &str, files: u64, types: u64, callables: u64) -> (String, u64, u64, u64) {
    (id.to_owned(), files, types, callables)
}

/// A repository with only the fixture's code and the given `system.json`, indexed on `main`.
fn with_system(name: &str, system: Option<&str>) -> (std::path::PathBuf, Index) {
    let dir = init(name);
    write_code(&dir);
    if let Some(system) = system {
        write(&dir, ".arch/system.json", system);
    }
    commit_all(&dir, "base");
    let mut idx = Index::open(folder(name)).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    (dir, idx)
}

fn container(id: &str, paths: &[&str]) -> String {
    let paths: Vec<String> = paths.iter().map(|p| format!("{p:?}")).collect();
    format!(
        r#"{{ "id": "{id}", "label": "{id}", "paths": [{}] }}"#,
        paths.join(", ")
    )
}

fn system_of(containers: &[String]) -> String {
    format!(r#"{{ "containers": [{}] }}"#, containers.join(", "))
}

#[test]
fn level1_counts_each_container() {
    let (dir, _, mut idx) = indexed("query-level1-counts");
    let l = level1(&dir, &mut idx, &branch("main"));
    // Largest first, then by label; a container that owns no code is still a box.
    assert_eq!(
        counts(&l),
        [
            row("sys:orders", 2, 3, 2),
            row("sys:billing", 1, 1, 1),
            row(UNASSIGNED, 1, 1, 0),
            row("sys:docs", 0, 0, 0),
        ]
    );
    let orders = &l.containers[0];
    assert_eq!(
        (
            orders.label.as_str(),
            orders.kind.as_deref(),
            orders.unassigned
        ),
        ("Orders", Some("service"), false)
    );
    assert!(l.containers[2].unassigned);
    assert!(l.more.is_none());
    assert_eq!(l.snapshots.compare.list, "refs/heads/main");
    assert_eq!(l.snapshots.compare.generation, idx.generation());
}

#[test]
fn level0_entries_and_edges_from_system_json() {
    let (dir, _, mut idx) = indexed("query-level0");
    let l = level1(&dir, &mut idx, &branch("main"));
    let ids = |v: &[String]| v.to_vec();
    assert_eq!(
        ids(&l
            .actors
            .items
            .iter()
            .map(|a| a.id.clone())
            .collect::<Vec<_>>()),
        ["sys:buyer"]
    );
    assert_eq!(l.external.items[0].id, "ext:pay");
    assert_eq!(l.infra.items[0].id, "infra:db");
    assert_eq!(
        (l.edges.items[0].from.as_str(), l.edges.items[0].to.as_str()),
        ("sys:orders", "infra:db")
    );
    assert_eq!(
        (
            l.actors.total,
            l.external.total,
            l.infra.total,
            l.edges.total
        ),
        (1, 1, 1, 1)
    );
}

#[test]
fn unclaimed_code_is_unassigned() {
    let system = system_of(&[container("sys:billing", &["services/billing/**"])]);
    let (dir, mut idx) = with_system("query-unassigned", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row(UNASSIGNED, 3, 4, 2), row("sys:billing", 1, 1, 1)]
    );
}

#[test]
fn no_system_json_is_all_unassigned() {
    let (dir, mut idx) = with_system("query-no-system", None);
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(counts(&l), [row(UNASSIGNED, 4, 5, 3)]);
    assert_eq!(l.problems.total, 0, "{:?}", l.problems);
    assert_eq!(l.actors.total, 0);
}

#[test]
fn path_claimed_twice_is_reported_and_first_wins() {
    let (dir, _, mut idx) = indexed("query-claimed-twice");
    let l = level1(&dir, &mut idx, &branch("main"));
    let twice: Vec<_> = l
        .problems
        .items
        .iter()
        .filter_map(|p| match p {
            Problem::ClaimedTwice {
                path,
                container,
                also,
                ..
            } => Some((path.as_str(), container.as_str(), also.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        twice,
        [("services/orders/shared/s.toy", "sys:orders", "sys:billing")]
    );
}

#[test]
fn empty_paths_claim_nothing() {
    let system = system_of(&[container("sys:db", &[])]);
    let (dir, mut idx) = with_system("query-empty-paths", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row(UNASSIGNED, 4, 5, 3), row("sys:db", 0, 0, 0)]
    );
}

#[test]
fn directory_without_glob_claims_nothing_with_hint() {
    let system = system_of(&[container("sys:orders", &["services/orders"])]);
    let (dir, mut idx) = with_system("query-no-glob", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row(UNASSIGNED, 4, 5, 3), row("sys:orders", 0, 0, 0)]
    );
    assert!(
        l.problems.items.iter().any(|p| matches!(
            p,
            Problem::Glob { container, pattern, message, .. }
                if container == "sys:orders" && pattern == "services/orders"
                    && message.contains("services/orders/**")
        )),
        "{:?}",
        l.problems
    );
}

#[test]
fn basename_glob_claims_at_any_depth() {
    let system = system_of(&[container("sys:all", &["*.toy"])]);
    let (dir, mut idx) = with_system("query-basename-glob", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(counts(&l), [row("sys:all", 4, 5, 3)]);
}

#[test]
fn a_bad_glob_is_a_problem_and_claims_nothing() {
    let system = system_of(&[container(
        "sys:bad",
        &["!services/**", "services/billing/**"],
    )]);
    let (dir, mut idx) = with_system("query-bad-glob", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row(UNASSIGNED, 4, 5, 3), row("sys:bad", 0, 0, 0)]
    );
    assert!(
        l.problems.items.iter().any(|p| matches!(
            p,
            Problem::Glob { container, pattern, .. } if container == "sys:bad" && pattern == "!services/**"
        )),
        "{:?}",
        l.problems
    );
}

#[test]
fn too_many_patterns_is_a_problem() {
    let many: Vec<String> = (0..300).map(|i| format!("none{i}/**")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let system = system_of(&[
        container("sys:many", &many),
        container("sys:billing", &["services/billing/**"]),
    ]);
    let (dir, mut idx) = with_system("query-many-patterns", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    // The first 256 patterns count; the rest, billing's included, are left out.
    assert_eq!(
        counts(&l),
        [
            row(UNASSIGNED, 4, 5, 3),
            row("sys:billing", 0, 0, 0),
            row("sys:many", 0, 0, 0)
        ]
    );
    assert!(
        l.problems.items.iter().any(|p| matches!(
            p,
            Problem::TooManyPatterns {
                limit: 256,
                ignored: 45,
                ..
            }
        )),
        "{:?}",
        l.problems
    );
}

#[test]
fn more_than_30_boxes_fold_in_stable_order() {
    let dir = init("query-fold-level1");
    let mut containers = Vec::new();
    for c in 0..40 {
        for f in 0..=c {
            write(
                &dir,
                &format!("d{c:02}/f{f}.toy"),
                format!("type t:D{c}F{f} X pub 1\n"),
            );
        }
        containers.push(container(
            &format!("sys:d{c:02}"),
            &[&format!("d{c:02}/**")],
        ));
    }
    write(&dir, ".arch/system.json", system_of(&containers));
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-fold-level1")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(l.containers.len(), 30);
    // The 30 largest, largest first; the 10 smallest fold, with their totals.
    assert_eq!(l.containers[0].id, "sys:d39");
    assert_eq!(l.containers[29].id, "sys:d10");
    let more = l.more.expect("ten boxes fold");
    assert_eq!(
        (more.boxes, more.files, more.types, more.callables),
        (10, 55, 55, 0)
    );
}

#[test]
fn level1_reads_no_definition_rows() {
    let (dir, at, mut idx) = indexed("query-level1-no-defs");
    let before = counts(&level1(&dir, &mut idx, &branch("main")));
    // With every definition row gone, a summary that read them would change or fail.
    raw(&at).execute_batch("DELETE FROM defs;").unwrap();
    let mut fresh = Index::open(&at).unwrap();
    assert_eq!(counts(&level1(&dir, &mut fresh, &branch("main"))), before);
}

#[test]
fn never_indexed_list_is_not_indexed() {
    let (dir, _, mut idx) = indexed("query-not-indexed");
    git(&dir, &["branch", "-q", "other"]);
    let got = with_query(&dir, &mut idx, |q| q.level1(&branch("other"), None));
    assert!(
        matches!(&got, Err(QueryError::NotIndexed { list }) if list == "refs/heads/other"),
        "{got:?}"
    );
}

#[test]
fn meaning_is_read_at_the_lists_commit() {
    let (dir, _, mut idx) = indexed("query-meaning-at-commit");
    let indexed_at = git(&dir, &["rev-parse", "HEAD"]);
    // A newer commit renames a container, but the list was not indexed again.
    write(
        &dir,
        ".arch/system.json",
        support::meaning::SYSTEM.replace("\"Orders\"", "\"Orders v2\""),
    );
    commit_all(&dir, "rename");
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        l.snapshots.compare.commit.as_deref(),
        Some(indexed_at.as_str())
    );
    assert_eq!(l.containers[0].label, "Orders");
    // Indexed again, the list and its meaning move together.
    index(&mut idx, &open(&dir), &branch("main"));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(l.containers[0].label, "Orders v2");
}

#[test]
fn worktree_meaning_is_read_from_disk() {
    let (dir, _, mut idx) = indexed("query-meaning-worktree");
    write(
        &dir,
        ".arch/system.json",
        support::meaning::SYSTEM.replace("\"Orders\"", "\"Orders on disk\""),
    );
    index(&mut idx, &open(&dir), &Source::Worktree);
    let l = level1(&dir, &mut idx, &Source::Worktree);
    assert_eq!(l.snapshots.compare.commit, None);
    assert_eq!(l.containers[0].label, "Orders on disk");
}

#[test]
fn claims_cache_is_keyed_on_the_list_and_generation() {
    let (dir, at, mut idx) = indexed("query-claims-cache");
    let handle = open(&dir);
    let mut cache = arch_core::query::QueryCache::new();
    let first = arch_core::query::Query::new(&mut idx, &handle, &mut cache)
        .level1(&branch("main"), None)
        .unwrap();
    // The index is replaced, and the same commit is indexed again with no pack for its
    // files: same list, same commit, same version (versions restart), different content.
    // Only the generation tells the two apart.
    raw(&at)
        .execute("UPDATE defs SET label = 'Ordr' WHERE id = 't:Order'", [])
        .unwrap();
    let rebuilt = support::index::settled(|| idx.file("refs/heads/main", "services/orders/a.toy"));
    assert!(support::index::is_rebuilt(&rebuilt), "{rebuilt:?}");
    support::index::index_with(
        &mut idx,
        &handle,
        &branch("main"),
        &arch_core::extract::PackRegistry::new(),
    );
    let second = arch_core::query::Query::new(&mut idx, &handle, &mut cache)
        .level1(&branch("main"), None)
        .unwrap();
    assert_ne!(
        second.snapshots.compare.generation,
        first.snapshots.compare.generation
    );
    assert_eq!(
        second.snapshots.compare.version,
        first.snapshots.compare.version
    );
    assert_eq!(
        second.snapshots.compare.commit,
        first.snapshots.compare.commit
    );
    assert_eq!(counts(&first)[0], row("sys:orders", 2, 3, 2));
    assert!(
        counts(&second).iter().all(|r| r.1 == 0),
        "{:?}",
        counts(&second)
    );
}

#[test]
fn a_shared_cache_follows_a_list_whose_files_change_at_the_same_commit() {
    let (dir, _, mut idx) = indexed("query-cache-files-change");
    let handle = open(&dir);
    let mut cache = arch_core::query::QueryCache::new();
    let first = arch_core::query::Query::new(&mut idx, &handle, &mut cache)
        .level1(&branch("main"), None)
        .unwrap();
    // The same commit indexed again with fewer paths: same commit and meaning, other files.
    // Only the list's version tells the two apart.
    idx.index_source(
        &handle,
        &branch("main"),
        &arch_core::git_reader::PathFilter::new(&["services/billing/**"], &[]).unwrap(),
        &support::index::registry(),
    )
    .unwrap();
    let second = arch_core::query::Query::new(&mut idx, &handle, &mut cache)
        .level1(&branch("main"), None)
        .unwrap();
    assert_eq!(
        second.snapshots.compare.commit,
        first.snapshots.compare.commit
    );
    assert_eq!(
        second.snapshots.compare.generation,
        first.snapshots.compare.generation
    );
    assert_ne!(
        second.snapshots.compare.version,
        first.snapshots.compare.version
    );
    assert_eq!(
        counts(&second),
        [
            row("sys:billing", 1, 1, 1),
            row("sys:docs", 0, 0, 0),
            row("sys:orders", 0, 0, 0),
        ]
    );
}

#[test]
fn a_shared_cache_reads_worktree_meaning_again_once_the_list_is_indexed_again() {
    let (dir, _, mut idx) = indexed("query-cache-worktree");
    let handle = open(&dir);
    let mut cache = arch_core::query::QueryCache::new();
    index(&mut idx, &handle, &Source::Worktree);
    let label = |idx: &mut Index, cache: &mut arch_core::query::QueryCache| {
        let l = arch_core::query::Query::new(idx, &handle, cache)
            .level1(&Source::Worktree, None)
            .unwrap();
        (l.snapshots.compare.version, l.containers[0].label.clone())
    };
    let (v1, first) = label(&mut idx, &mut cache);
    assert_eq!(first, "Orders");
    write(
        &dir,
        ".arch/system.json",
        support::meaning::SYSTEM.replace("\"Orders\"", "\"Orders on disk\""),
    );
    // Until the working tree is indexed again, its meaning is the one read for this version.
    assert_eq!(label(&mut idx, &mut cache), (v1, "Orders".to_owned()));
    index(&mut idx, &handle, &Source::Worktree);
    let (v2, second) = label(&mut idx, &mut cache);
    assert_ne!(v2, v1);
    assert_eq!(second, "Orders on disk");
}

#[test]
fn a_file_name_pattern_gets_no_hint_and_a_long_pattern_claims_nothing() {
    let long = format!(
        "services/{}*",
        "x".repeat(arch_core::query::MAX_PATTERN_BYTES)
    );
    let system = system_of(&[
        container("sys:util", &["u.toy"]),
        container("sys:long", &[long.as_str(), "services/**"]),
    ]);
    let (dir, mut idx) = with_system("query-pattern-shapes", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [
            row(UNASSIGNED, 3, 4, 3),
            row("sys:util", 1, 1, 0),
            row("sys:long", 0, 0, 0),
        ]
    );
    let globs: Vec<(&str, usize)> = l
        .problems
        .items
        .iter()
        .filter_map(|p| match p {
            Problem::Glob {
                container, pattern, ..
            } => Some((container.as_str(), pattern.len())),
            _ => None,
        })
        .collect();
    // Only the long pattern, shown cut short.
    assert_eq!(globs, [("sys:long", 100)]);
}

#[test]
fn a_container_id_over_the_limit_claims_nothing_and_is_reported_once() {
    let limit = arch_core::query::MAX_CONTAINER_ID_BYTES;
    assert_eq!(limit, 256);
    let kept = format!("sys:{}", "k".repeat(limit - 4));
    let long = format!("sys:{}", "l".repeat(limit - 3));
    assert_eq!((kept.len(), long.len()), (256, 257));
    let system = system_of(&[
        // Its patterns are not read: the one-path pattern gets no hint of its own.
        container(&long, &["services/orders/**", "services/orders/a.toy"]),
        container(&kept, &["services/billing/**"]),
    ]);
    let (dir, mut idx) = with_system("query-long-container-id", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [
            row(UNASSIGNED, 3, 4, 2),
            row(&kept, 1, 1, 1),
            row(&long, 0, 0, 0),
        ]
    );
    // Once, with the id cut to 100 characters.
    assert_eq!(
        l.problems.items,
        [Problem::LongContainerId {
            container: format!("sys:{}", "l".repeat(96)),
            limit: 256,
        }]
    );
    // A hit in the code it would have claimed has no container.
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    let order = found.hits.iter().find(|h| h.id == "t:Order").expect("hit");
    assert_eq!(order.container, None);
    assert!(
        order.also_in.iter().all(|c| c != &long),
        "{:?}",
        order.also_in
    );
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "invoice")).unwrap();
    let invoice = found
        .hits
        .iter()
        .find(|h| h.id == "t:Invoice")
        .expect("hit");
    assert_eq!(invoice.container.as_deref(), Some(kept.as_str()));
}

/// Unassigned keeps its box when the containers fold past the cap, however small it is: 29
/// containers show beside it.
#[test]
fn unassigned_never_folds() {
    let dir = init("query-unassigned-never-folds");
    let mut containers = Vec::new();
    for c in 0..31 {
        for f in 0..=c + 1 {
            write(
                &dir,
                &format!("d{c:02}/f{f}.toy"),
                format!("type t:D{c}F{f} X pub 1\n"),
            );
        }
        containers.push(container(
            &format!("sys:d{c:02}"),
            &[&format!("d{c:02}/**")],
        ));
    }
    // Smaller than every container.
    write(&dir, "loose/u.toy", "type t:Loose Loose pub 1\n");
    write(&dir, ".arch/system.json", system_of(&containers));
    commit_all(&dir, "base");
    let mut idx = Index::open(folder("query-unassigned-never-folds")).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(l.containers.len(), 30);
    assert_eq!(l.containers[28].id, "sys:d02");
    assert_eq!(l.containers[29].id, UNASSIGNED);
    assert!(l.containers[29].unassigned);
    let more = l.more.expect("two containers fold");
    assert_eq!((more.boxes, more.files, more.types), (2, 5, 5));
}

/// A container whose id is the Unassigned box's is reported, claims nothing and has no box:
/// `unassigned` always means the code no container claims.
#[test]
fn a_container_named_unassigned_has_no_box() {
    let system = system_of(&[
        container(UNASSIGNED, &["services/**"]),
        container("sys:billing", &["services/billing/**"]),
    ]);
    let (dir, mut idx) = with_system("query-reserved-container-id", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row(UNASSIGNED, 3, 4, 2), row("sys:billing", 1, 1, 1)]
    );
    assert!(l.containers[0].unassigned);
    assert_eq!(
        l.problems.items,
        [Problem::ReservedContainerId {
            container: UNASSIGNED.to_owned()
        }]
    );
    // Its patterns are not read: a hit in the code it names has no container.
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    let order = found.hits.iter().find(|h| h.id == "t:Order").expect("hit");
    assert_eq!(order.container, None);
}

/// A second container with an id already used is reported, claims nothing and has no box; the
/// first keeps its claims.
#[test]
fn a_duplicate_container_id_has_no_box() {
    let system = system_of(&[
        container("sys:a", &["services/orders/**"]),
        container("sys:a", &["services/billing/**"]),
    ]);
    let (dir, mut idx) = with_system("query-duplicate-container-id", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    assert_eq!(
        counts(&l),
        [row("sys:a", 2, 3, 2), row(UNASSIGNED, 2, 2, 1)]
    );
    assert_eq!(
        l.problems.items,
        [Problem::DuplicateContainer {
            container: "sys:a".to_owned()
        }]
    );
}

/// Whatever `system.json` says, no two boxes on Level 1 share an id.
#[test]
fn level1_box_ids_are_unique() {
    let system = system_of(&[
        container("sys:a", &["services/orders/**"]),
        container(UNASSIGNED, &["lib/**"]),
        container("sys:a", &["lib/**"]),
        container("sys:b", &["services/billing/**"]),
        container("sys:b", &[]),
    ]);
    let (dir, mut idx) = with_system("query-unique-box-ids", Some(&system));
    let l = level1(&dir, &mut idx, &branch("main"));
    let mut ids: Vec<&str> = l.containers.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids.len(), 3, "{ids:?}");
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids, ["sys:a", "sys:b", UNASSIGNED]);
    assert_eq!(l.problems.total, 3, "{:?}", l.problems);
}
