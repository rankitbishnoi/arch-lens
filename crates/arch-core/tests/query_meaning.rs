//! Reading the meaning layer for a query: annotations by node id, flows from module files and
//! `.arch/flows/`, and a file that cannot be read or parsed reported as a problem while the
//! query still answers.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::query::{Problem, UNASSIGNED};
use support::index::{branch, index, open};
use support::meaning::{indexed, with_query};
use support::{commit_all, write};

#[test]
fn annotations_attach_by_id() {
    let (dir, _, mut idx) = indexed("query-annotations");
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    assert!(found.hits.iter().any(|h| h.id == "t:Order"));
    let annotation = found.annotations.get("t:Order").expect("annotated");
    assert_eq!(annotation.tags, ["core"]);
}

#[test]
fn same_id_in_two_modules_is_a_problem_and_the_first_is_kept() {
    let (dir, _, mut idx) = indexed("query-annotation-twice");
    write(
        &dir,
        "services/billing/.arch.json",
        r#"{ "module": "billing", "annotations": { "t:Order": { "description": "Not here" } } }"#,
    );
    commit_all(&dir, "twice");
    index(&mut idx, &open(&dir), &branch("main"));
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    // Module files are read in path order: billing's comes first.
    assert_eq!(
        found
            .annotations
            .get("t:Order")
            .and_then(|a| a.description.as_deref()),
        Some("Not here")
    );
    assert!(
        found.problems.items.iter().any(|p| matches!(
            p,
            Problem::DuplicateAnnotation { id, kept, ignored, .. }
                if id == "t:Order" && kept == "services/billing/.arch.json"
                    && ignored == "services/orders/.arch.json"
        )),
        "{:?}",
        found.problems
    );
}

#[test]
fn same_flow_id_twice_is_a_problem_and_the_first_is_kept() {
    let (dir, _, mut idx) = indexed("query-flow-twice");
    write(
        &dir,
        ".arch/flows/again.arch.json",
        r#"{ "flows": [{ "id": "api:place", "type": "api", "label": "Again" }] }"#,
    );
    commit_all(&dir, "twice");
    index(&mut idx, &open(&dir), &branch("main"));
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    // Flow files under `.arch/flows/` are read before module files, each set in path order.
    assert_eq!(flow.file, ".arch/flows/again.arch.json");
    assert!(
        flow.problems.items.iter().any(|p| matches!(
            p,
            Problem::DuplicateFlow { id, kept, ignored, .. }
                if id == "api:place" && kept == ".arch/flows/again.arch.json"
                    && ignored == "services/orders/.arch.json"
        )),
        "{:?}",
        flow.problems
    );
}

#[test]
fn unparsable_file_is_a_problem_not_an_error() {
    let (dir, _, mut idx) = indexed("query-unparsable");
    write(&dir, "services/billing/.arch.json", "{ \"module\": ");
    write(
        &dir,
        ".arch/system.json",
        r#"{ "containers": "not a list" }"#,
    );
    commit_all(&dir, "broken");
    index(&mut idx, &open(&dir), &branch("main"));
    let l = with_query(&dir, &mut idx, |q| q.level1(&branch("main"), None)).unwrap();
    let files: Vec<&str> = l
        .problems
        .items
        .iter()
        .filter_map(|p| match p {
            Problem::File { path, .. } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(files, [".arch/system.json", "services/billing/.arch.json"]);
    // With no readable system.json, all code is Unassigned; the rest still loads.
    assert_eq!(l.containers.len(), 1);
    assert_eq!(l.containers[0].id, UNASSIGNED);
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place"));
    assert!(flow.is_ok(), "{flow:?}");
}

#[test]
fn problems_are_capped_with_their_true_total() {
    let (dir, _, mut idx) = indexed("query-problems-capped");
    let flows: Vec<String> = (0..150)
        .map(|_| r#"{ "id": "dup", "type": "api", "steps": [] }"#.to_owned())
        .collect();
    write(
        &dir,
        ".arch/flows/dup.arch.json",
        format!(r#"{{ "flows": [{}] }}"#, flows.join(", ")),
    );
    commit_all(&dir, "duplicates");
    index(&mut idx, &open(&dir), &branch("main"));
    let l = with_query(&dir, &mut idx, |q| q.level1(&branch("main"), None)).unwrap();
    // 149 duplicate flows from the meaning, then the fixture's one path claimed twice.
    assert_eq!(l.problems.total, 150);
    assert_eq!(l.problems.items.len(), arch_core::query::MAX_PROBLEMS);
    assert!(
        l.problems
            .items
            .iter()
            .all(|p| matches!(p, Problem::DuplicateFlow { id, .. } if id == "dup")),
        "{:?}",
        l.problems.items
    );
}

#[test]
fn meaning_past_the_budget_is_left_out_and_reported() {
    let (dir, _, mut idx) = indexed("query-meaning-budget");
    // One large module file, committed at many paths: one blob, many files.
    let big = format!(
        r#"{{ "module": "m", "annotations": {{ "t:Big": {{ "description": "{}" }} }} }}"#,
        "x".repeat(1_000_000)
    );
    for i in 0..20 {
        write(&dir, &format!("pad/m{i:02}/.arch.json"), &big);
    }
    commit_all(&dir, "big");
    index(&mut idx, &open(&dir), &branch("main"));
    let l = with_query(&dir, &mut idx, |q| q.level1(&branch("main"), None)).unwrap();
    // 16 MiB holds 17 of the large files (the last may go past it); the other 3, then the
    // orders module file and the ticket record after them, are left out.
    let too_many: Vec<&Problem> = l
        .problems
        .items
        .iter()
        .filter(|p| matches!(p, Problem::TooManyFiles { .. }))
        .collect();
    assert!(
        matches!(too_many[..], [Problem::TooManyFiles { ignored: 5, .. }]),
        "{too_many:?}"
    );
    let duplicates = l
        .problems
        .items
        .iter()
        .filter(|p| matches!(p, Problem::DuplicateAnnotation { id, .. } if id == "t:Big"))
        .count();
    assert_eq!(duplicates, 16);
    // The query still answers, from what was read.
    assert_eq!(l.containers[0].id, "sys:orders");
}

#[test]
fn file_problems_are_capped_with_their_true_total() {
    let (dir, _, mut idx) = indexed("query-file-problems-capped");
    for i in 0..120 {
        write(&dir, &format!(".arch/flows/bad{i:03}.arch.json"), "{");
    }
    commit_all(&dir, "bad");
    index(&mut idx, &open(&dir), &branch("main"));
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    assert_eq!(found.problems.total, 120);
    assert_eq!(found.problems.items.len(), arch_core::query::MAX_PROBLEMS);
    assert!(
        matches!(&found.problems.items[0], Problem::File { path, .. } if path == ".arch/flows/bad000.arch.json"),
        "{:?}",
        found.problems.items[0]
    );
}

/// When the budget leaves files out, that comes first, ahead of problems the cap would
/// otherwise let push it out.
#[test]
fn files_left_out_come_first_among_the_problems() {
    let (dir, _, mut idx) = indexed("query-meaning-budget-first");
    for i in 0..120 {
        write(&dir, &format!(".arch/flows/bad{i:03}.arch.json"), "{");
    }
    let big = format!(
        r#"{{ "module": "m", "annotations": {{ "t:Big": {{ "description": "{}" }} }} }}"#,
        "x".repeat(1_000_000)
    );
    for i in 0..18 {
        write(&dir, &format!("pad/m{i:02}/.arch.json"), &big);
    }
    commit_all(&dir, "bad and big");
    index(&mut idx, &open(&dir), &branch("main"));
    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "order")).unwrap();
    // 17 large files are read; the 18th, the orders module file and the ticket record are not.
    assert!(
        matches!(
            &found.problems.items[0],
            Problem::TooManyFiles { ignored: 3, .. }
        ),
        "{:?}",
        found.problems.items[0]
    );
    // That, 120 unreadable flow files and 16 duplicate annotations.
    assert_eq!(found.problems.total, 137);
    assert_eq!(found.problems.items.len(), arch_core::query::MAX_PROBLEMS);
}
