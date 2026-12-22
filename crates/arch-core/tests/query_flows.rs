//! One flow and one ticket's nodes: each id looked up in the list, system entries from
//! `system.json`, planned nodes from ticket records, and "missing" winning over "planned" for a
//! flow step (decision log 29).

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::query::{Change, EndStatus, PlanStatus, Problem, QueryError, StepEnd};
use support::index::{branch, index, open};
use support::meaning::{indexed, with_query};
use support::{commit_all, write};

fn end(e: &StepEnd) -> (&str, EndStatus, Option<&str>, Option<&str>, Vec<&str>) {
    (
        e.id.as_str(),
        e.status,
        e.path.as_deref(),
        e.container.as_deref(),
        e.planned_by.items.iter().map(String::as_str).collect(),
    )
}

#[test]
fn flow_steps_in_order_with_status() {
    let (dir, _, mut idx) = indexed("query-flow-steps");
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    assert_eq!(flow.id, "api:place");
    assert_eq!(flow.label.as_deref(), Some("Place an order"));
    assert_eq!(flow.file, "services/orders/.arch.json");
    assert_eq!(flow.steps.total, 4);
    let steps = &flow.steps.items;
    let a = "services/orders/a.toy";
    let b = "services/billing/b.toy";
    assert_eq!(
        end(&steps[0].from),
        ("sys:buyer", EndStatus::System, None, None, vec![])
    );
    assert_eq!(steps[0].label.as_deref(), Some("POST /orders"));
    assert_eq!(
        end(&steps[0].to),
        (
            "t:Order#place",
            EndStatus::Exists,
            Some(a),
            Some("sys:orders"),
            vec![]
        )
    );
    assert_eq!(
        end(&steps[1].to),
        (
            "t:Invoice#pay",
            EndStatus::Exists,
            Some(b),
            Some("sys:billing"),
            vec![]
        )
    );
}

#[test]
fn missing_and_planned_step_is_missing_with_both_tags() {
    let (dir, _, mut idx) = indexed("query-flow-missing");
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    let steps = &flow.steps.items;
    // Planned by ABC-1 and not built: missing wins, and the ticket is still named.
    assert_eq!(
        end(&steps[2].to),
        (
            "t:Invoice#refund",
            EndStatus::Missing,
            None,
            None,
            vec!["ABC-1"]
        )
    );
    assert_eq!(
        end(&steps[3].to),
        ("t:Ghost#boo", EndStatus::Missing, None, None, vec![])
    );
}

#[test]
fn flows_load_from_module_files_and_flow_files() {
    let (dir, _, mut idx) = indexed("query-flow-files");
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "journey:buy")).unwrap();
    assert_eq!(flow.file, ".arch/flows/cross.arch.json");
    assert_eq!(
        end(&flow.steps.items[0].to),
        ("ext:pay", EndStatus::System, None, None, vec![])
    );
    let none = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:none"));
    assert!(
        matches!(&none, Err(QueryError::NoSuchFlow { id }) if id == "api:none"),
        "{none:?}"
    );
}

#[test]
fn ticket_nodes_exist_or_planned() {
    let (dir, _, mut idx) = indexed("query-ticket-nodes");
    let t = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "ABC-1")).unwrap();
    assert_eq!((t.id.as_str(), t.title.as_str()), ("ABC-1", "Refunds"));
    assert_eq!(t.status.as_deref(), Some("in_progress"));
    let nodes: Vec<_> = t
        .nodes
        .items
        .iter()
        .map(|n| {
            (
                n.id.as_str(),
                n.change,
                n.status,
                n.path.as_deref(),
                n.container.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        nodes,
        [
            (
                "t:Invoice#refund",
                Change::Add,
                PlanStatus::Planned,
                None,
                None
            ),
            (
                "t:Order",
                Change::Add,
                PlanStatus::Exists,
                Some("services/orders/a.toy"),
                Some("sys:orders")
            ),
            (
                "t:Order#place",
                Change::Modify,
                PlanStatus::Exists,
                Some("services/orders/a.toy"),
                Some("sys:orders")
            ),
            ("t:Gone#x", Change::Modify, PlanStatus::Missing, None, None),
            (
                "t:Util",
                Change::Remove,
                PlanStatus::Exists,
                Some("lib/u.toy"),
                None
            ),
        ]
    );
    let flows: Vec<_> = t
        .flows
        .items
        .iter()
        .map(|f| (f.id.as_str(), f.change, f.status))
        .collect();
    assert_eq!(
        flows,
        [
            ("api:new", Change::Add, PlanStatus::Planned),
            ("api:place", Change::Modify, PlanStatus::Exists)
        ]
    );
    let none = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "ABC-9"));
    assert!(
        matches!(&none, Err(QueryError::NoSuchTicket { key }) if key == "ABC-9"),
        "{none:?}"
    );
}

#[test]
fn plan_lists_and_flow_steps_are_capped_with_a_total() {
    let (dir, _, mut idx) = indexed("query-caps");
    let ids: Vec<String> = (0..600).map(|i| format!("\"t:New{i}\"")).collect();
    write(
        &dir,
        ".arch/tickets/ABC-2.json",
        format!(
            r#"{{ "id": "ABC-2", "kind": "ticket", "title": "Big", "plan": {{ "nodes": {{ "add": [{}] }} }}, "result": null }}"#,
            ids.join(", ")
        ),
    );
    let steps: Vec<String> = (0..600)
        .map(|_| r#"{ "from": "sys:buyer", "to": "ext:pay" }"#.to_owned())
        .collect();
    write(
        &dir,
        ".arch/flows/long.arch.json",
        format!(
            r#"{{ "flows": [{{ "id": "journey:long", "type": "user_journey", "steps": [{}] }}] }}"#,
            steps.join(", ")
        ),
    );
    commit_all(&dir, "big");
    index(&mut idx, &open(&dir), &branch("main"));
    let t = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "ABC-2")).unwrap();
    assert_eq!((t.nodes.items.len(), t.nodes.total), (500, 600));
    assert_eq!(t.nodes.items[499].id, "t:New499");
    let f = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "journey:long")).unwrap();
    assert_eq!((f.steps.items.len(), f.steps.total), (500, 600));
}

/// One file's content at 20 paths: a node held at more paths than a call looks at.
#[test]
fn a_node_held_at_many_paths_is_looked_up_at_its_first_16() {
    let (dir, _, mut idx) = indexed("query-many-paths");
    for i in 0..20 {
        write(
            &dir,
            &format!("held/p{i:02}.toy"),
            "type t:Many Many pub 1\n",
        );
    }
    let system = support::meaning::SYSTEM.replace(
        r#"{ "id": "sys:docs", "label": "Docs" }"#,
        r#"{ "id": "sys:docs", "label": "Docs" },
    { "id": "sys:mid", "label": "Mid", "paths": ["held/p0[12].toy"] },
    { "id": "sys:late", "label": "Late", "paths": ["held/p1[6-9].toy"] }"#,
    );
    write(&dir, ".arch/system.json", system);
    write(
        &dir,
        ".arch/flows/many.arch.json",
        r#"{ "flows": [{ "id": "many", "type": "api", "steps": [{ "from": "sys:buyer", "to": "t:Many" }] }] }"#,
    );
    commit_all(&dir, "many");
    index(&mut idx, &open(&dir), &branch("main"));

    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "many")).unwrap();
    let to = &flow.steps.items[0].to;
    assert_eq!(
        end(to),
        (
            "t:Many",
            EndStatus::Exists,
            Some("held/p00.toy"),
            None,
            vec![]
        )
    );
    // p01 and p02 are among the first 16 paths; p16 to p19 are not.
    assert_eq!(to.also_in, ["sys:mid"]);

    let found = with_query(&dir, &mut idx, |q| q.search(&branch("main"), "many")).unwrap();
    let hit = found.hits.iter().find(|h| h.id == "t:Many").unwrap();
    assert_eq!(hit.path, "held/p00.toy");
    assert_eq!(hit.also_in, ["sys:mid"]);
}

/// A flow's annotations come once, by node id, however many step ends are that node.
#[test]
fn annotations_come_once_per_flow() {
    let (dir, _, mut idx) = indexed("query-flow-annotations");
    write(
        &dir,
        ".arch/flows/twice.arch.json",
        r#"{ "flows": [{ "id": "twice", "type": "api", "steps": [
            { "from": "t:Order", "to": "t:Order#place" },
            { "from": "t:Order#place", "to": "t:Order" }
        ] }] }"#,
    );
    commit_all(&dir, "twice");
    index(&mut idx, &open(&dir), &branch("main"));
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "twice")).unwrap();
    let annotated: Vec<(&str, Option<&str>)> = flow
        .annotations
        .iter()
        .map(|(id, a)| (id.as_str(), a.description.as_deref()))
        .collect();
    assert_eq!(annotated, [("t:Order", Some("Takes orders"))]);
}

/// The tickets named on one step end stop at 16, sorted, with their total; a ticket that names
/// the node more than once counts once.
#[test]
fn planned_by_is_capped_per_step_end() {
    let (dir, _, mut idx) = indexed("query-planned-by-capped");
    for i in (1..=20).rev() {
        write(
            &dir,
            &format!(".arch/tickets/T-{i:02}.json"),
            format!(
                r#"{{ "id": "T-{i:02}", "kind": "ticket", "title": "t", "plan": {{ "nodes": {{ "add": ["t:Ghost#boo", "t:Ghost#boo"] }} }}, "result": null }}"#
            ),
        );
    }
    commit_all(&dir, "planned");
    index(&mut idx, &open(&dir), &branch("main"));
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    let ghost = &flow.steps.items[3].to;
    assert_eq!(ghost.id, "t:Ghost#boo");
    assert_eq!(ghost.planned_by.total, 20);
    let expected: Vec<String> = (1..=16).map(|i| format!("T-{i:02}")).collect();
    assert_eq!(ghost.planned_by.items, expected);
    assert_eq!(arch_core::query::MAX_PLANNED_BY, 16);
}

/// A ticket record whose id is longer than a key may be is a problem, and plans nothing.
#[test]
fn a_ticket_record_with_a_long_id_is_a_problem() {
    let (dir, _, mut idx) = indexed("query-ticket-long-id");
    let long = "A".repeat(arch_core::tickets::MAX_KEY_LEN + 1);
    write(
        &dir,
        ".arch/tickets/LONG-1.json",
        format!(
            r#"{{ "id": "{long}", "kind": "ticket", "title": "t", "plan": {{ "nodes": {{ "add": ["t:Ghost#boo"] }} }}, "result": null }}"#
        ),
    );
    commit_all(&dir, "long");
    index(&mut idx, &open(&dir), &branch("main"));
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    assert_eq!(flow.steps.items[3].to.planned_by.total, 0);
    let about: Vec<&str> = flow
        .problems
        .items
        .iter()
        .filter_map(|p| match p {
            Problem::File { path, message } if path == ".arch/tickets/LONG-1.json" => {
                Some(message.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(about, ["the record's id is longer than 128 characters"]);
    let missing = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), &long));
    assert!(
        matches!(missing, Err(QueryError::NoSuchTicket { .. })),
        "{missing:?}"
    );
}

/// A node held in two stored files: its paths come in path order, whichever file was stored
/// first.
#[test]
fn paths_from_two_stored_files_come_in_path_order() {
    let (dir, _, mut idx) = indexed("query-two-blobs");
    write(&dir, "held/z.toy", "type t:Two Two pub 1\n");
    write(
        &dir,
        ".arch/flows/two.arch.json",
        r#"{ "flows": [{ "id": "two", "type": "api", "steps": [{ "from": "sys:buyer", "to": "t:Two" }] }] }"#,
    );
    commit_all(&dir, "z first");
    index(&mut idx, &open(&dir), &branch("main"));
    // Different content: a second stored file, stored after the first, at a lower path.
    write(&dir, "held/a.toy", "type t:Two Two pub 2\n");
    commit_all(&dir, "a later");
    index(&mut idx, &open(&dir), &branch("main"));
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "two")).unwrap();
    assert_eq!(flow.steps.items[0].to.path.as_deref(), Some("held/a.toy"));
}

/// A ticket record whose id is not its file name is a problem and is left out, whether its file
/// sorts before or after the record named for that id.
#[test]
fn a_misnamed_ticket_record_never_replaces_the_real_one() {
    let (dir, _, mut idx) = indexed("query-ticket-misnamed");
    let fake = |id: &str| {
        format!(
            r#"{{ "id": "{id}", "kind": "ticket", "title": "Fake", "plan": {{ "nodes": {{ "add": ["t:Ghost#boo"] }} }}, "result": null }}"#
        )
    };
    write(&dir, ".arch/tickets/AAA-0.json", fake("ABC-1"));
    write(&dir, ".arch/tickets/ZZZ-9.json", fake("ABC-1"));
    write(&dir, ".arch/tickets/AAA-1.json", fake("XYZ-5"));
    commit_all(&dir, "misnamed");
    index(&mut idx, &open(&dir), &branch("main"));

    let t = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "ABC-1")).unwrap();
    assert_eq!(t.title, "Refunds");
    let mismatched: Vec<&str> = t
        .problems
        .items
        .iter()
        .filter_map(|p| match p {
            Problem::File { path, message } if message.ends_with("is not its file name") => {
                Some(path.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        mismatched,
        [
            ".arch/tickets/AAA-0.json",
            ".arch/tickets/AAA-1.json",
            ".arch/tickets/ZZZ-9.json"
        ]
    );
    // Their plans count for nothing.
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    assert_eq!(flow.steps.items[3].to.id, "t:Ghost#boo");
    assert_eq!(flow.steps.items[3].to.planned_by.total, 0);
    // An id only a misnamed record has is not a ticket.
    let missing = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "XYZ-5"));
    assert!(
        matches!(&missing, Err(QueryError::NoSuchTicket { key }) if key == "XYZ-5"),
        "{missing:?}"
    );
}

/// A flow step's ends are generated code, a `system.json` entry or missing: never planned.
#[test]
fn step_ends_use_end_status() {
    let (dir, _, mut idx) = indexed("query-end-status");
    let flow = with_query(&dir, &mut idx, |q| q.flow(&branch("main"), "api:place")).unwrap();
    let statuses: Vec<EndStatus> = flow
        .steps
        .items
        .iter()
        .flat_map(|s| [s.from.status, s.to.status])
        .collect();
    assert_eq!(
        statuses,
        [
            EndStatus::System,
            EndStatus::Exists,
            EndStatus::Exists,
            EndStatus::Exists,
            EndStatus::Exists,
            EndStatus::Missing,
            EndStatus::Exists,
            EndStatus::Missing,
        ]
    );
}

/// A planned flow follows the node rule: there is exists, an `add` that is not there is
/// planned, and any other entry that is not there is missing.
#[test]
fn planned_flow_status_follows_the_node_rule() {
    let (dir, _, mut idx) = indexed("query-planned-flow-status");
    write(
        &dir,
        ".arch/tickets/ABC-3.json",
        r#"{ "id": "ABC-3", "kind": "ticket", "title": "Flows", "plan": { "flows": {
            "add": ["api:place", "api:new"], "modify": ["api:gone"], "remove": ["journey:buy", "api:old"]
        } }, "result": null }"#,
    );
    commit_all(&dir, "flows");
    index(&mut idx, &open(&dir), &branch("main"));
    let t = with_query(&dir, &mut idx, |q| q.ticket(&branch("main"), "ABC-3")).unwrap();
    let flows: Vec<_> = t
        .flows
        .items
        .iter()
        .map(|f| (f.id.as_str(), f.change, f.status))
        .collect();
    assert_eq!(
        flows,
        [
            ("api:place", Change::Add, PlanStatus::Exists),
            ("api:new", Change::Add, PlanStatus::Planned),
            ("api:gone", Change::Modify, PlanStatus::Missing),
            ("journey:buy", Change::Remove, PlanStatus::Exists),
            ("api:old", Change::Remove, PlanStatus::Missing),
        ]
    );
}
