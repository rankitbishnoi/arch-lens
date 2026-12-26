//! A ticket's plan held against what its branch changed: what a check is measured against, what
//! became of each planned id, what changed that no plan names, and what the report says when it
//! cannot tell.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::git_reader::Source;
use arch_core::index::Index;
use arch_core::query::{
    BaseCommit, BranchFrom, Changed, Check, CheckInputs, Comparison, KeyFrom, Query, QueryCache,
    TicketState, check_inputs,
};
use support::index::{branch, folder, index, open};
use support::{commit_all, fresh, git, init, write};

/// A file of a fixture: its path and its text; no text deletes it.
type File<'a> = (&'a str, &'a str);

const FEAT: &str = "feat/ABC-1-work";
const RECORD: &str = ".arch/tickets/ABC-1.json";

fn lay(dir: &Path, files: &[File<'_>]) {
    for (path, text) in files {
        if text.is_empty() {
            std::fs::remove_file(dir.join(path)).unwrap();
        } else {
            write(dir, path, text);
        }
    }
}

/// `base` on `main`, and `changes` made to it on a branch named for the ticket.
fn two(name: &str, base: &[File<'_>], changes: &[File<'_>]) -> PathBuf {
    let dir = init(name);
    lay(&dir, base);
    commit_all(&dir, "base");
    git(&dir, &["checkout", "-q", "-b", FEAT]);
    lay(&dir, changes);
    commit_all(&dir, "changes");
    dir
}

/// Indexes what `inputs` names and `source`, and checks.
fn run(name: &str, dir: &Path, source: &Source, inputs: &CheckInputs) -> Check {
    let handle = open(dir);
    let mut idx = Index::open(folder(name)).unwrap();
    if let BaseCommit::Found { commit } = &inputs.base {
        let base = Source::Commit(commit.parse().unwrap());
        index(&mut idx, &handle, &base);
    }
    index(&mut idx, &handle, source);
    let mut cache = QueryCache::new();
    Query::new(&mut idx, &handle, &mut cache)
        .check(source, inputs)
        .unwrap()
}

fn check_at(name: &str, dir: &Path, source: &Source) -> Check {
    let inputs = check_inputs(&open(dir), source, None, None).unwrap();
    run(name, dir, source, &inputs)
}

/// The check of the ticket's branch against `main`.
fn check(name: &str, base: &[File<'_>], changes: &[File<'_>]) -> Check {
    let dir = two(name, base, changes);
    check_at(name, &dir, &branch(FEAT))
}

fn list(ids: &[&str]) -> String {
    serde_json::to_string(ids).unwrap()
}

/// A record whose plan adds, modifies and removes these nodes.
fn plan(add: &[&str], modify: &[&str], remove: &[&str]) -> String {
    let (add, modify, remove) = (list(add), list(modify), list(remove));
    format!(
        r#"{{ "id": "ABC-1", "kind": "ticket", "title": "T", "result": null, "plan": {{
            "nodes": {{ "add": {add}, "modify": {modify}, "remove": {remove} }} }} }}"#
    )
}

/// The value of `v` as the answer's JSON writes it.
fn word(v: impl serde::Serialize) -> String {
    let v = serde_json::to_value(v).unwrap();
    v.as_str().unwrap_or("-").to_owned()
}

/// `<planned> <id>: <outcome> <happened or reason>`, one for each plan entry.
fn outcomes(c: &Check) -> Vec<String> {
    assert_eq!(c.plan.total, c.plan.items.len() as u64);
    let line = |e: &arch_core::query::PlanEntry| {
        assert_eq!(e.happened.is_none(), e.unsure.is_some(), "{e:?}");
        let what = match &e.unsure {
            Some(u) => word(u.reason),
            None => word(e.happened),
        };
        format!("{} {}: {} {what}", word(e.planned), e.id, word(e.outcome))
    };
    c.plan.items.iter().map(line).collect()
}

/// `<change> <id>`, one for each change that is not planned, with `?` when in doubt and `^` when
/// under something planned.
fn unplanned(c: &Check) -> Vec<String> {
    assert_eq!(c.unplanned.total, c.unplanned.items.len() as u64);
    let line = |u: &arch_core::query::Unplanned| {
        let (change, id, under) = match &u.changed {
            Changed::Node {
                node,
                under_planned,
            } => {
                let side = node.compare.as_ref().or(node.base.as_ref()).unwrap();
                (word(node.change), side.id.clone(), *under_planned)
            }
            Changed::Flow { id, change, .. } => (word(change), format!("flow {id}"), false),
            Changed::System {
                at,
                change,
                under_planned,
            } => {
                let at = serde_json::to_value(at).unwrap();
                let id = at.get("id").or(at.get("from")).unwrap();
                (word(change), format!("system {}", word(id)), *under_planned)
            }
            Changed::Annotation { id, change, .. } => {
                (word(change), format!("annotation {id}"), false)
            }
            other => panic!("{other:?}"),
        };
        let doubt = if u.unsure.is_some() { "?" } else { "" };
        let under = if under { "^" } else { "" };
        format!("{change} {id}{doubt}{under}")
    };
    c.unplanned.items.iter().map(line).collect()
}

/// A type of three methods, whose bodies are the given texts.
fn class(name: &str, a: &str, b: &str) -> String {
    format!(
        "ns acme\ntype t:acme.{name} {name} pub 9 body={name}\n\
         fn t:acme.{name}#a a pub 4 a() parent=t:acme.{name} body={a}\n\
         fn t:acme.{name}#b b pub 5 b() parent=t:acme.{name} body={b}\n"
    )
}

#[test]
fn inputs_base_is_the_merge_base() {
    let dir = two("check-inputs-base", &[("a.toy", "ns a\n")], &[]);
    let fork = git(&dir, &["rev-parse", "main"]);
    git(&dir, &["checkout", "-q", "main"]);
    write(&dir, "later.toy", "ns later\n");
    commit_all(&dir, "main moves on");
    let inputs = check_inputs(&open(&dir), &branch(FEAT), None, None).unwrap();
    assert_eq!(inputs.base, BaseCommit::Found { commit: fork });
    assert_eq!(inputs.head, Some(git(&dir, &["rev-parse", FEAT])));
    let key = inputs.key.unwrap();
    assert_eq!((key.key.as_str(), key.from), ("ABC-1", KeyFrom::Branch));
    let given = check_inputs(&open(&dir), &branch(FEAT), None, Some("XY-9")).unwrap();
    let key = given.key.unwrap();
    assert_eq!((key.key.as_str(), key.from), ("XY-9", KeyFrom::Caller));
    // `main` is checked out, so the working tree is `main`'s and has no key.
    let worktree = check_inputs(&open(&dir), &Source::Worktree, None, None).unwrap();
    assert_eq!(worktree.key, None);
}

/// The branch used, by name, and who named it.
fn used(dir: &Path, given: Option<&str>) -> (String, BranchFrom) {
    let inputs = check_inputs(&open(dir), &branch(FEAT), given, None).unwrap();
    let used = inputs.default_branch.unwrap();
    (used.name, used.from)
}

#[test]
fn inputs_default_branch_order() {
    let config = r#"{ "defaultBranch": "trunk" }"#;
    let dir = two("check-inputs-order", &[("a.toy", "ns a\n")], &[]);
    git(&dir, &["branch", "master", "main"]);
    git(&dir, &["branch", "trunk", "main"]);
    git(&dir, &["branch", "other", "main"]);
    let built_in = |name: &str| (name.to_owned(), BranchFrom::BuiltIn);
    assert_eq!(used(&dir, None), built_in("refs/heads/main"));
    git(&dir, &["update-ref", "refs/remotes/origin/dev", "main"]);
    git(
        &dir,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/dev",
        ],
    );
    assert_eq!(used(&dir, None), built_in("refs/remotes/origin/HEAD"));
    write(&dir, ".arch/config.json", config);
    commit_all(&dir, "config");
    assert_eq!(
        used(&dir, None),
        ("refs/heads/trunk".to_owned(), BranchFrom::Config)
    );
    assert_eq!(
        used(&dir, Some("other")),
        ("refs/heads/other".to_owned(), BranchFrom::Caller)
    );
    // One that is not there is not replaced by another.
    let inputs = check_inputs(&open(&dir), &branch(FEAT), Some("nope"), None).unwrap();
    assert!(
        matches!(&inputs.base, BaseCommit::Missing { message } if message.contains("nope")),
        "{inputs:?}"
    );
}

#[test]
fn inputs_stale_local_branch_uses_the_remote() {
    let dir = two("check-inputs-stale", &[("a.toy", "ns a\n")], &[]);
    // `origin` has merged work that the branch started from, and the local `main` has not.
    let merged = commit_all(&dir, "somebody else's");
    git(&dir, &["update-ref", "refs/remotes/origin/main", &merged]);
    write(&dir, "mine.toy", "ns mine\n");
    commit_all(&dir, "mine");
    let inputs = check_inputs(&open(&dir), &branch(FEAT), None, None).unwrap();
    assert_eq!(inputs.base, BaseCommit::Found { commit: merged });
}

#[test]
fn inputs_a_tag_named_main_is_not_the_branch() {
    let dir = two("check-inputs-tag", &[("a.toy", "ns a\n")], &[]);
    git(&dir, &["tag", "main", FEAT]);
    let fork = git(&dir, &["rev-parse", "refs/heads/main"]);
    let inputs = check_inputs(&open(&dir), &branch(FEAT), None, None).unwrap();
    assert_eq!(inputs.base, BaseCommit::Found { commit: fork });
    for tag in ["refs/tags/main", "v1"] {
        git(&dir, &["tag", "-f", "v1", FEAT]);
        let inputs = check_inputs(&open(&dir), &branch(FEAT), Some(tag), None).unwrap();
        assert!(
            matches!(inputs.base, BaseCommit::Missing { .. }),
            "{inputs:?}"
        );
    }
}

#[test]
fn inputs_broken_config_is_visible() {
    for (name, config) in [
        ("check-inputs-schema", r#"{ "defaultBranch": 3 }"#),
        (
            "check-inputs-pattern",
            r#"{ "tickets": { "keyPattern": "(" } }"#,
        ),
    ] {
        let dir = two(
            name,
            &[("a.toy", "ns a\n")],
            &[(".arch/config.json", config)],
        );
        let inputs = check_inputs(&open(&dir), &branch(FEAT), None, None).unwrap();
        assert!(inputs.config_problem.is_some(), "{inputs:?}");
        assert_eq!(inputs.key.unwrap().key, "ABC-1");
        assert!(matches!(inputs.base, BaseCommit::Found { .. }));
    }
}

/// A branch can name itself, and so have nothing to compare. The report says so.
#[test]
fn inputs_config_naming_the_branch_itself_is_visible() {
    let config = format!(r#"{{ "defaultBranch": "{FEAT}" }}"#);
    let record = plan(&["t:acme.New"], &[], &[]);
    let c = check(
        "check-inputs-itself",
        &[("a.toy", "ns a\n")],
        &[
            (".arch/config.json", &config),
            (RECORD, &record),
            ("b.toy", &class("New", "1", "2")),
        ],
    );
    assert_eq!(c.comparison, Comparison::SameCommit);
    let used = c.inputs.default_branch.as_ref().unwrap();
    assert_eq!(used.name, format!("refs/heads/{FEAT}"));
    assert_eq!(used.from, BranchFrom::Config);
    assert_eq!(outcomes(&c), ["add t:acme.New: not_built unchanged"]);
}

#[test]
fn plan_outcomes_of_add_modify_remove() {
    let one = |name: &str, body: &str| format!("fn t:{name} {name} pub 9 {name}() body={body}\n");
    // Each in a file of its own, so that no file changes besides those meant to.
    let base = [
        ("same.toy", one("Same", "s")),
        ("changed.toy", one("Changed", "c1")),
        ("gone.toy", one("Gone", "g")),
    ];
    let base: Vec<File<'_>> = base.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let (changed, new) = (one("Changed", "c2"), one("New", "n"));
    let all = ["t:Same", "t:Changed", "t:Gone", "t:New", "t:Never"];
    let of = |name: &str, record: &str| {
        let changes = [
            ("changed.toy", changed.as_str()),
            ("gone.toy", ""),
            ("new.toy", &new),
            (RECORD, record),
        ];
        let mut lines = outcomes(&check(name, &base, &changes));
        lines.sort();
        lines
    };
    assert_eq!(
        of("check-plan-add", &plan(&all, &[], &[])),
        [
            "add t:Changed: built_another_way modified",
            "add t:Gone: not_built removed",
            "add t:Never: not_built not_there",
            "add t:New: built added",
            "add t:Same: not_built unchanged",
        ]
    );
    assert_eq!(
        of("check-plan-modify", &plan(&[], &all, &[])),
        [
            "modify t:Changed: built modified",
            "modify t:Gone: not_built removed",
            "modify t:Never: not_built not_there",
            "modify t:New: built_another_way added",
            "modify t:Same: not_built unchanged",
        ]
    );
    assert_eq!(
        of("check-plan-remove", &plan(&[], &[], &all)),
        [
            "remove t:Changed: not_built modified",
            "remove t:Gone: built removed",
            "remove t:Never: not_built not_there",
            "remove t:New: not_built added",
            "remove t:Same: not_built unchanged",
        ]
    );
}

#[test]
fn plan_removal_of_one_of_two_copies() {
    let copy = "fn t:Twice Twice pub 9 t() body=t\n";
    let record = plan(&[], &["t:Twice"], &["t:Twice"]);
    let c = check(
        "check-plan-copies",
        &[("a.toy", copy), ("b.toy", copy)],
        &[("a.toy", ""), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        [
            "remove t:Twice: not_built copy_removed",
            "modify t:Twice: built_another_way copy_removed",
        ]
    );
}

#[test]
fn plan_absent_id_in_a_broken_file_is_unsure() {
    let record = plan(&["t:acme.Lost"], &[], &["t:other.Lost2"]);
    let c = check(
        "check-plan-broken",
        &[("src/Lost.toy", "ns acme\noops nothing\n")],
        &[(RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        [
            "remove t:other.Lost2: not_built not_there",
            "add t:acme.Lost: unsure flagged",
        ]
    );
    // Nothing ties the other id to the file, so the file is listed.
    let unread = &c.unread_sources;
    assert_eq!(
        (unread.items[0].path.as_str(), unread.total),
        ("src/Lost.toy", 1)
    );
    assert_eq!(c.validation.unread_sources.total, 0);
    assert!(!c.complete);
}

#[test]
fn plan_type_with_members_not_comparable_is_unsure() {
    let record = plan(&[], &["t:acme.Order"], &[]);
    let base = class("Order", "1", "2");
    // `b` is lost, and the file has a problem.
    let broken = base.replace("fn t:acme.Order#b", "oops t:acme.Order#b");
    let c = check(
        "check-plan-members",
        &[("Order.toy", &base)],
        &[("Order.toy", &broken), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        ["modify t:acme.Order: unsure members_not_comparable"]
    );
    assert_eq!(unplanned(&c), ["not_comparable t:acme.Order#b?"]);
    assert!(!c.complete);
}

#[test]
fn plan_same_code_in_a_changed_file_is_unsure() {
    let record = plan(&[], &["t:acme.Order#a"], &[]);
    let (old, new) = (class("Order", "1", "2"), class("Order", "1", "3"));
    let c = check(
        "check-plan-lines",
        &[("Order.toy", &old)],
        &[("Order.toy", &new), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        ["modify t:acme.Order#a: unsure lines_not_compared"]
    );
}

#[test]
fn plan_renamed_node_gives_both_ids() {
    let (old, new) = (class("Old", "1", "2"), class("New", "1", "2"));
    let new = new.replace("body=New", "body=Old");
    let record = plan(&[], &["t:acme.Old"], &["t:acme.Old#a"]);
    let c = check(
        "check-plan-renamed",
        &[("Old.toy", &old)],
        &[("Old.toy", ""), ("New.toy", &new), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        [
            "modify t:acme.Old: built_another_way renamed",
            "remove t:acme.Old#a: built_another_way renamed",
        ]
    );
    let to = &c.plan.items[0].renamed.items;
    assert_eq!(to.len(), 1);
    assert_eq!(
        (to[0].base_id.as_str(), to[0].to.id.as_str()),
        ("t:acme.Old", "t:acme.New")
    );
    assert_eq!(to[0].to.path, "New.toy");
}

#[test]
fn plan_rename_as_remove_and_add_is_built() {
    let (old, new) = (class("Old", "1", "2"), class("New", "1", "2"));
    let new = new.replace("body=New", "body=Old");
    let record = plan(&["t:acme.New"], &[], &["t:acme.Old"]);
    let c = check(
        "check-plan-rename-planned",
        &[("Old.toy", &old)],
        &[("Old.toy", ""), ("New.toy", &new), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        [
            "add t:acme.New: built renamed",
            "remove t:acme.Old: built renamed"
        ]
    );
}

#[test]
fn unplanned_member_of_a_planned_class_is_listed() {
    let record = plan(&["t:acme.New"], &[], &[]);
    let c = check(
        "check-unplanned-member",
        &[("a.toy", "ns a\n")],
        &[("New.toy", &class("New", "1", "2")), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["add t:acme.New: built added"]);
    assert_eq!(
        unplanned(&c),
        ["added t:acme.New#a^", "added t:acme.New#b^"]
    );
}

#[test]
fn unplanned_import_only_file_is_listed() {
    let old = class("Order", "1", "2");
    let new = format!("import x.Y\n{old}")
        .replace("pub 9", "pub 10")
        .replace("pub 4", "pub 5");
    let c = check(
        "check-unplanned-import",
        &[("Order.toy", &old)],
        &[("Order.toy", &new)],
    );
    assert!(unplanned(&c).is_empty(), "{:?}", c.unplanned);
    let files: Vec<&str> = c.files.items.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, ["Order.toy"]);
    assert_eq!((c.summary.files, c.complete), (1, false));
}

const SYSTEM: &str = r#"{ "containers": [
    { "id": "sys:orders", "label": "Orders", "paths": ["src/**"] }] }"#;

#[test]
fn unplanned_flows_annotations_and_system_entries() {
    let system = SYSTEM.replace("\"Orders\"", "\"Order desk\"");
    let flow =
        r#"{ "flows": [{ "id": "f", "type": "api", "steps": [{ "from": "a", "to": "b" }] }] }"#;
    let module = r#"{ "module": "m", "annotations": { "sys:orders": { "description": "d" } } }"#;
    let c = check(
        "check-unplanned-meaning",
        &[(".arch/system.json", SYSTEM), ("a.toy", "ns a\n")],
        &[
            (".arch/system.json", &system),
            (".arch/flows/f.arch.json", flow),
            (".arch.json", module),
        ],
    );
    assert_eq!(
        unplanned(&c),
        [
            "added flow f",
            "modified system sys:orders",
            "added annotation sys:orders",
        ]
    );
}

#[test]
fn unplanned_new_code_no_container_claims() {
    let file = |name: &str| format!("fn t:{name} {name} pub 9 {name}() body={name}\n");
    let (one, two_, three) = (file("One"), file("Two"), file("Three"));
    let grown = format!("{one}{three}");
    let changes = [("lib/two.toy", two_.as_str()), ("one.toy", &grown)];
    let claimed = ("src/four.toy", "fn t:Four Four pub 9 f() body=4\n");
    let c = check(
        "check-unassigned",
        &[(".arch/system.json", SYSTEM), ("one.toy", &one)],
        &[changes[0], changes[1], claimed],
    );
    let files = c.unassigned.as_ref().unwrap();
    let lines = files.items.iter();
    let lines: Vec<String> = lines
        .map(|f| format!("{} {}", word(f.change), f.path))
        .collect();
    assert_eq!(lines, ["added lib/two.toy", "modified one.toy"]);
    let broken = check(
        "check-unassigned-unknown",
        &[(".arch/system.json", "{"), ("one.toy", &one)],
        &[changes[0]],
    );
    assert_eq!(broken.unassigned, None);
    assert_eq!((broken.summary.unassigned, broken.complete), (0, false));
}

/// Which plan a check uses, for each kind of record.
#[test]
fn states_of_the_ticket_record() {
    let named = plan(&["t:X"], &[], &[]);
    let empty = plan(&[], &[], &[]);
    let epic = r#"{ "id": "ABC-1", "kind": "epic", "title": "E", "result": null }"#;
    let none = r#"{ "id": "ABC-1", "kind": "ticket", "title": "T", "result": null }"#;
    let other = named.replace("ABC-1", "ABC-2");
    for (name, record, state) in [
        ("planned", named.as_str(), TicketState::Planned),
        ("empty", &empty, TicketState::NoPlan),
        ("none", none, TicketState::NoPlan),
        ("epic", epic, TicketState::Epic),
        ("broken", "{", TicketState::Unusable),
        ("misnamed", &other, TicketState::NotFound),
    ] {
        let name = format!("check-ticket-{name}");
        let c = check(&name, &[("a.toy", "ns a\n")], &[(RECORD, record)]);
        assert_eq!(c.ticket, state, "{name}");
        let broken = u64::from(state == TicketState::Unusable);
        assert_eq!(c.validation.summary.files, broken, "{name}");
        assert_eq!(c.plan.total, u64::from(state == TicketState::Planned));
    }
}

#[test]
fn misnamed_record_is_listed_and_not_used() {
    let record = plan(&["t:X"], &[], &[]).replace("ABC-1", "ABC-2");
    let c = check(
        "check-misnamed",
        &[("a.toy", "ns a\n")],
        &[(RECORD, &record)],
    );
    let listed: Vec<(&str, &str)> = c
        .misnamed
        .items
        .iter()
        .map(|m| (m.path.as_str(), m.key.as_str()))
        .collect();
    assert_eq!(listed, [(RECORD, "ABC-2")]);
    assert_eq!((c.summary.misnamed, c.ticket), (1, TicketState::NotFound));
}

#[test]
fn status_changes_nothing() {
    let record = plan(&["t:X"], &[], &[]);
    let done = record.replace(r#""title": "T","#, r#""title": "T", "status": "done","#);
    assert_ne!(record, done);
    let [a, b] = [("check-status-a", record), ("check-status-b", done)]
        .map(|(name, r)| check(name, &[("a.toy", "ns a\n")], &[(RECORD, &r)]));
    assert_eq!((a.plan, a.summary), (b.plan, b.summary));
}

#[test]
fn states_no_base() {
    let record = plan(&["t:acme.New"], &[], &["t:gone"]);
    let new = class("New", "1", "2");
    let dir = two(
        "check-no-base",
        &[("a.toy", "ns a\n")],
        &[
            ("New.toy", &new),
            (RECORD, &record),
            (".arch/config.json", "{ \"x\": 1 }"),
        ],
    );
    git(&dir, &["checkout", "-q", "--orphan", "lone"]);
    commit_all(&dir, "no history in common");
    git(&dir, &["branch", "-f", "main", "lone"]);
    let c = check_at("check-no-base", &dir, &branch(FEAT));
    assert!(matches!(c.comparison, Comparison::NoBase { .. }));
    assert_eq!(
        outcomes(&c),
        [
            "add t:acme.New: unsure no_base",
            "remove t:gone: unsure no_base"
        ]
    );
    assert_eq!((c.summary.unplanned, c.complete), (0, false));
    assert_eq!(c.validation.summary.files, 1, "schema errors are not lost");
}

#[test]
fn states_shallow_clone_has_no_base() {
    let origin = two(
        "check-shallow-origin",
        &[("a.toy", "ns a\n")],
        &[("b.toy", "ns b\n")],
    );
    git(&origin, &["checkout", "-q", "main"]);
    write(&origin, "c.toy", "ns c\n");
    commit_all(&origin, "main moves on");
    let clone = fresh("check-shallow-clone");
    let url = format!("file://{}", origin.display());
    git(
        &clone,
        &["clone", "-q", "--depth=1", "--no-single-branch", &url, "."],
    );
    let source = branch(&format!("origin/{FEAT}"));
    let c = check_at("check-shallow", &clone, &source);
    assert!(c.inputs.shallow);
    assert_eq!(c.inputs.key.as_ref().unwrap().key, "ABC-1");
    assert!(
        matches!(&c.comparison, Comparison::NoBase { message } if message.contains("shallow")),
        "{:?}",
        c.comparison
    );
    assert!(!c.complete);
}

#[test]
fn states_worktree_equals_the_same_change_committed() {
    let record = plan(&["t:acme.New"], &["t:acme.Order"], &["t:never"]);
    let (old, new) = (class("Order", "1", "2"), class("Order", "1", "3"));
    let dir = two("check-worktree", &[("Order.toy", &old)], &[]);
    let added = class("New", "1", "2");
    lay(
        &dir,
        &[("Order.toy", &new), ("New.toy", &added), (RECORD, &record)],
    );
    let on_disk = check_at("check-worktree-a", &dir, &Source::Worktree);
    commit_all(&dir, "the same");
    let committed = check_at("check-worktree-b", &dir, &branch(FEAT));
    assert_eq!(outcomes(&on_disk), outcomes(&committed));
    assert_eq!(unplanned(&on_disk), unplanned(&committed));
    assert_eq!(on_disk.summary, committed.summary);
    assert_eq!(on_disk.summary.built, 2);
}

#[test]
fn states_worktree_file_too_large_to_index() {
    let huge = "ns acme\n".to_owned() + &"# padding\n".repeat(500_000);
    let dir = two(
        "check-too-large",
        &[("a.toy", "ns a\n"), ("Old.toy", &huge)],
        &[],
    );
    let clean = check_at("check-too-large-a", &dir, &Source::Worktree);
    assert_eq!(clean.summary.not_indexed, 0, "the base holds the same");
    assert!(clean.complete, "{clean:?}");
    write(&dir, "Huge.toy", &huge);
    let c = check_at("check-too-large-b", &dir, &Source::Worktree);
    assert_eq!(c.not_indexed.items, ["Huge.toy"]);
    assert_eq!((c.summary.files_in_doubt, c.complete), (1, false));
    // As the same file is once it is committed.
    commit_all(&dir, "huge");
    let committed = check_at("check-too-large-c", &dir, &branch(FEAT));
    assert_eq!(committed.not_indexed, c.not_indexed);
    assert_eq!(committed.files, c.files);
    assert_eq!(committed.unassigned, c.unassigned);
}

#[test]
fn states_sparse_checkout_is_not_clean() {
    // Files that only `HEAD` has may be left out too, so an id that is nowhere is not said to be.
    let record = plan(&["t:Never"], &[], &["t:acme.Order"]).replace(
        r#""plan": {"#,
        r#""plan": { "flows": { "add": ["never"] },"#,
    );
    let order = class("Order", "1", "2");
    let dir = two(
        "check-sparse",
        &[("Order.toy", &order), ("a.toy", "ns a\n")],
        &[(RECORD, &record)],
    );
    git(&dir, &["update-index", "--skip-worktree", "Order.toy"]);
    std::fs::remove_file(dir.join("Order.toy")).unwrap();
    let c = check_at("check-sparse", &dir, &Source::Worktree);
    assert_eq!(
        outcomes(&c),
        [
            "add t:Never: unsure sparse_checkout",
            "remove t:acme.Order: unsure sparse_checkout",
            "add never: unsure sparse_checkout",
        ]
    );
    assert_eq!(
        unplanned(&c),
        ["removed t:acme.Order#a?^", "removed t:acme.Order#b?^"]
    );
    assert!(c.worktree.is_some() && !c.complete);
}

#[test]
fn states_validation_is_the_same_as_validate() {
    let module = r#"{ "module": "m", "annotations": { "t:acme.Old": {}, "t:Lost": {} } }"#;
    let (old, new) = (class("Old", "1", "2"), class("New", "1", "2"));
    let new = new.replace("body=New", "body=Old");
    let record = plan(&["t:Lost.more", "t:nowhere"], &[], &["t:acme.Old"]);
    let name = "check-validation";
    let dir = two(
        name,
        &[
            ("Old.toy", &old),
            ("Lost.toy", "oops\n"),
            (".arch.json", module),
        ],
        &[("Old.toy", ""), ("New.toy", &new), (RECORD, &record)],
    );
    let c = check_at(name, &dir, &branch(FEAT));
    assert_eq!(c.validation.summary.annotations, 2);
    let BaseCommit::Found { commit } = &c.inputs.base else {
        panic!("{:?}", c.inputs)
    };
    let handle = open(&dir);
    let mut idx = Index::open(folder("check-validation-alone")).unwrap();
    let base = Source::Commit(commit.parse().unwrap());
    for source in [&base, &branch(FEAT)] {
        index(&mut idx, &handle, source);
    }
    let mut cache = QueryCache::new();
    let mut alone = Query::new(&mut idx, &handle, &mut cache)
        .validate(&branch(FEAT), Some(&base))
        .unwrap();
    // The two indexes are not one, so only where the answers come from differs.
    alone.snapshots = c.validation.snapshots.clone();
    assert_eq!(c.validation, alone);
}

/// A record whose plan modifies and removes these flows, and modifies these nodes.
fn plan_flows(modify: &[&str], remove: &[&str], nodes: &[&str]) -> String {
    let (modify, remove, nodes) = (list(modify), list(remove), list(nodes));
    format!(
        r#"{{ "id": "ABC-1", "kind": "ticket", "title": "T", "result": null, "plan": {{
            "nodes": {{ "modify": {nodes} }},
            "flows": {{ "modify": {modify}, "remove": {remove} }} }} }}"#
    )
}

fn flow(id: &str, label: &str) -> String {
    format!(
        r#"{{ "flows": [{{ "id": "{id}", "type": "api", "label": "{label}", "steps": [] }}] }}"#
    )
}

#[test]
fn plan_outcomes_of_flows_and_system_entries() {
    let system = SYSTEM.replace("\"Orders\"", "\"Order desk\"");
    let record = plan_flows(&["f", "same", "never"], &["gone"], &["sys:orders"]);
    let c = check(
        "check-plan-declared",
        &[
            (".arch/system.json", SYSTEM),
            (".arch/flows/f.arch.json", &flow("f", "one")),
            (".arch/flows/same.arch.json", &flow("same", "one")),
            (".arch/flows/gone.arch.json", &flow("gone", "one")),
        ],
        &[
            (".arch/system.json", &system),
            (".arch/flows/f.arch.json", &flow("f", "two")),
            (".arch/flows/gone.arch.json", ""),
            (RECORD, &record),
        ],
    );
    assert_eq!(
        outcomes(&c),
        [
            "modify same: not_built unchanged",
            "modify never: not_built not_there",
            "modify sys:orders: built modified",
            "modify f: built modified",
            "remove gone: built removed",
        ]
    );
    assert!(unplanned(&c).is_empty(), "{:?}", c.unplanned);
}

#[test]
fn plan_absent_flow_and_container_in_broken_files_are_unsure() {
    let record = plan_flows(&["f", "never"], &[], &["sys:orders", "sys:never"]);
    let c = check(
        "check-plan-declared-broken",
        &[
            (".arch/system.json", SYSTEM),
            (".arch/flows/f.arch.json", &flow("f", "one")),
        ],
        &[
            (".arch/system.json", "{"),
            (".arch/flows/f.arch.json", "{"),
            (RECORD, &record),
        ],
    );
    assert_eq!(
        outcomes(&c),
        [
            "modify sys:orders: unsure meaning_unreadable",
            "modify sys:never: unsure system_file",
            "modify f: unsure meaning_unreadable",
            "modify never: unsure meaning_may_have_moved",
        ]
    );
    assert_eq!(c.validation.summary.files, 2);
}

#[test]
fn plan_annotation_change_in_a_broken_file_is_unsure() {
    let note = |d: &str| {
        format!(
            r#"{{ "module": "m", "annotations": {{ "t:acme.Order#a": {{ "description": "{d}" }} }} }}"#
        )
    };
    let record = plan(&[], &["t:acme.Order#a"], &[]);
    let order = class("Order", "1", "2");
    let base = [("Order.toy", order.as_str()), (".arch.json", &note("one"))];
    let c = check(
        "check-plan-note-broken",
        &base,
        &[(".arch.json", "{"), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        ["modify t:acme.Order#a: unsure meaning_unreadable"]
    );
    // Known, and only the annotation: built, and the entry says that no code changed.
    let c = check(
        "check-plan-note",
        &base,
        &[(".arch.json", &note("two")), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify t:acme.Order#a: built annotated"]);
    let places = &c.plan.items[0].places.items;
    assert_eq!((places.len(), places[0].path.as_str()), (1, "Order.toy"));
    let fields: Vec<String> = places[0].fields.iter().map(word).collect();
    assert_eq!(fields, ["meaning"]);
}

/// A definition whose code cannot be compared, and whose annotation is known to differ: nothing says
/// that what was planned was done.
#[test]
fn plan_only_the_annotation_is_known_to_differ() {
    let note = |d: &str| {
        format!(
            r#"{{ "module": "m", "annotations": {{ "t:acme.Order": {{ "description": "{d}" }} }} }}"#
        )
    };
    let order = class("Order", "1", "2");
    // Losing `b` can be what changed the body around it.
    let broken = order
        .replace("body=Order", "body=other")
        .replace("fn t:acme.Order#b", "oops t:acme.Order#b");
    let record = plan(&[], &["t:acme.Order"], &[]);
    let c = check(
        "check-plan-note-flagged",
        &[("Order.toy", &order), (".arch.json", &note("one"))],
        &[
            ("Order.toy", &broken),
            (".arch.json", &note("two")),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["modify t:acme.Order: unsure flagged"]);
}

/// Each list is judged on its own, so one of the two always shows.
#[test]
fn plan_id_in_two_lists_is_judged_twice() {
    let (old, new) = (class("Order", "1", "2"), class("Order", "9", "2"));
    let twice = "t:acme.Order#a";
    let record = plan(&[twice, twice], &[twice], &[twice]);
    let c = check(
        "check-plan-two-lists",
        &[("Order.toy", &old)],
        &[("Order.toy", &new), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        [
            "remove t:acme.Order#a: not_built modified",
            "add t:acme.Order#a: built_another_way modified",
            "modify t:acme.Order#a: built modified",
        ]
    );
}

#[test]
fn unplanned_ignores_bookkeeping() {
    let module = |links: &str| {
        format!(r#"{{ "module": "m", "annotations": {{ "sys:orders": {{ {links} }} }} }}"#)
    };
    let c = check(
        "check-bookkeeping",
        &[(".arch/system.json", SYSTEM), (".arch.json", &module(""))],
        &[(
            ".arch.json",
            &module(r#""links": { "tickets": ["ABC-1"] }"#),
        )],
    );
    assert!(unplanned(&c).is_empty(), "{:?}", c.unplanned);
    assert!(c.complete, "{c:?}");
}

/// A list indexed before the branch moved on says nothing of the new commits.
#[test]
fn states_a_list_behind_its_branch_is_not_complete() {
    let name = "check-behind";
    let dir = two(name, &[("a.toy", "ns a\n")], &[("b.toy", "ns b\n")]);
    let handle = open(&dir);
    let mut idx = Index::open(folder(name)).unwrap();
    let source = branch(FEAT);
    index(&mut idx, &handle, &source);
    let before = check_inputs(&handle, &source, None, None).unwrap();
    let BaseCommit::Found { commit } = &before.base else {
        panic!("{before:?}")
    };
    let base = Source::Commit(commit.parse().unwrap());
    index(&mut idx, &handle, &base);
    write(&dir, "c.toy", "ns c\n");
    commit_all(&dir, "more");
    let after = check_inputs(&open(&dir), &source, None, None).unwrap();
    let mut cache = QueryCache::new();
    let mut q = Query::new(&mut idx, &handle, &mut cache);
    assert!(q.check(&source, &before).unwrap().complete);
    assert!(!q.check(&source, &after).unwrap().complete);
}

#[test]
fn check_json_shape_is_pinned() {
    let record = plan(&["t:acme.New"], &[], &["t:gone"]);
    let new = class("New", "1", "2").replace("fn t:acme.New#b", "# ");
    let c = check(
        "check-shape",
        &[("a.toy", "ns a\n")],
        &[
            ("New.toy", &new),
            (RECORD, &record),
            (".arch/tickets/ABC-7.json", &record),
        ],
    );
    let mut json = serde_json::to_value(&c).unwrap();
    let map = json.as_object_mut().unwrap();
    let inputs = map.remove("inputs").unwrap();
    assert!(map.remove("validation").unwrap()["summary"].is_object());
    let commit = |v: &serde_json::Value| assert_eq!(v.as_str().unwrap().len(), 40);
    commit(&inputs["base"]["commit"]);
    commit(&inputs["head"]);
    assert_eq!(
        inputs["defaultBranch"],
        serde_json::json!({ "name": "refs/heads/main", "from": "built_in" })
    );
    assert_eq!(
        inputs["key"],
        serde_json::json!({ "key": "ABC-1", "from": "branch" })
    );
    assert_eq!(
        inputs["keyPattern"],
        serde_json::json!({ "pattern": r"[A-Z][A-Z0-9]+-\d+", "fromConfig": false })
    );
    assert_eq!(inputs["shallow"], false);
    assert!(inputs["configProblem"].is_null());
    let none = serde_json::json!({ "items": [], "total": 0 });
    let node = json["unplanned"]["items"][0]["changed"]["node"].take();
    assert_eq!(node["compare"]["id"], "t:acme.New#a");
    assert_eq!(
        json,
        serde_json::json!({
            "comparison": { "state": "compared" },
            "ticket": "planned",
            "lines": "not_compared",
            "summary": {
                "built": 1, "builtAnotherWay": 0, "notBuilt": 1, "unsure": 0,
                "unplanned": 1, "unplannedInDoubt": 0, "files": 0, "filesInDoubt": 0,
                "unassigned": 1, "unassignedInDoubt": 0, "notIndexed": 0, "misnamed": 1
            },
            "complete": true,
            "plan": { "total": 2, "items": [
                {
                    "id": "t:gone", "part": "node", "planned": "remove", "outcome": "not_built",
                    "happened": "not_there", "places": none, "renamed": none, "unsure": null
                },
                {
                    "id": "t:acme.New", "part": "node", "planned": "add", "outcome": "built",
                    "happened": "added", "renamed": none, "unsure": null,
                    "places": { "total": 1, "items": [
                        { "path": "New.toy", "change": "added", "fields": [] }
                    ] }
                }
            ] },
            "unplanned": { "total": 1, "items": [{
                "changed": { "what": "node", "node": null, "underPlanned": true }, "unsure": null
            }] },
            "files": none,
            "unassigned": { "total": 1, "items": [
                { "path": "New.toy", "change": "added", "unsure": null }
            ] },
            "notIndexed": none,
            "unreadSources": none, "uncheckedSources": 0,
            "misnamed": { "total": 1, "items": [
                { "path": ".arch/tickets/ABC-7.json", "key": "ABC-1" }
            ] },
            "otherFiles": 2, "changedLinks": 0, "skippedPaths": 0, "worktree": null
        })
    );
}

/// Where a member is in its type is told by their lines. What shares the type's last line may be
/// beside it.
#[test]
fn unplanned_neighbour_on_the_last_line_is_not_under_the_type() {
    let text = "type t:P P pub 4\nfn t:P#m m pub 2 m() parent=t:P\nfn t:S S pub 4 s() start=3\n\
                # last\n";
    let record = plan(&["t:P"], &[], &[]);
    let c = check(
        "check-unplanned-neighbour",
        &[("a.toy", "ns a\n")],
        &[("P.toy", text), (RECORD, &record)],
    );
    assert_eq!(unplanned(&c), ["added t:P#m^", "added t:S"]);
}

#[test]
fn unplanned_rename_in_one_file_is_not_new_code() {
    let (old, new) = (class("Order", "1", "2"), class("Order", "1", "2"));
    let new = new.replace("t:acme.Order#b b", "t:acme.Order#c c");
    let c = check(
        "check-unassigned-renamed",
        &[("Order.toy", &old)],
        &[("Order.toy", &new)],
    );
    assert_eq!(unplanned(&c), ["renamed t:acme.Order#c"]);
    assert_eq!(c.summary.unassigned, 0);
}

/// Of two flows with one id only the first counts, so a change to the second is not seen.
#[test]
fn plan_flow_with_a_taken_id_is_unsure() {
    let record = plan_flows(&["f"], &[], &[]);
    let (one, two) = (flow("f", "one"), flow("f", "two"));
    let c = check(
        "check-plan-flow-twice",
        &[
            (".arch/flows/a.arch.json", &one),
            (".arch/flows/b.arch.json", &one),
        ],
        &[(".arch/flows/b.arch.json", &two), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify f: unsure duplicate_flow"]);
    assert!(!c.complete);
}

/// One side indexed without a pack that the other was indexed with: ids seem to come or go, and no
/// file changed.
#[test]
fn plan_ids_that_no_changed_file_explains_are_unsure() {
    use arch_core::extract::PackRegistry;
    use support::index::{index_with, registry};
    use support::toy::TOY;
    let only_toy = || {
        let mut registry = PackRegistry::new();
        registry.register(Box::new(TOY)).unwrap();
        registry
    };
    let alt = "fn t:Alt Alt pub 9 a() body=a\n";
    let come = plan(&["t:Alt"], &["t:Alt"], &[]);
    let gone = plan(&[], &[], &["t:Alt"]);
    for (name, record, [of_base, of_source], want) in [
        (
            "check-plan-come",
            come,
            [only_toy(), registry()],
            &["add", "modify"][..],
        ),
        (
            "check-plan-gone",
            gone,
            [registry(), only_toy()],
            &["remove"],
        ),
    ] {
        let dir = two(
            name,
            &[("a.toy", "ns a\n"), ("b.alt", alt)],
            &[(RECORD, &record)],
        );
        let handle = open(&dir);
        let source = branch(FEAT);
        let inputs = check_inputs(&handle, &source, None, None).unwrap();
        let BaseCommit::Found { commit } = &inputs.base else {
            panic!("{inputs:?}")
        };
        let mut idx = Index::open(folder(name)).unwrap();
        let base = Source::Commit(commit.parse().unwrap());
        index_with(&mut idx, &handle, &base, &of_base);
        index_with(&mut idx, &handle, &source, &of_source);
        let mut cache = QueryCache::new();
        let c = Query::new(&mut idx, &handle, &mut cache)
            .check(&source, &inputs)
            .unwrap();
        let want: Vec<String> = want
            .iter()
            .map(|p| format!("{p} t:Alt: unsure index_mismatch"))
            .collect();
        assert_eq!(outcomes(&c), want);
    }
}

/// What a file declares that neither side can use may have changed, and no diff says so.
#[test]
fn states_a_file_broken_on_both_sides_is_not_complete() {
    let broken = ".arch/flows/f.arch.json";
    let c = check(
        "check-broken-twice",
        &[("a.toy", "ns a\n"), (broken, "{")],
        &[(broken, "{ ")],
    );
    assert_eq!((c.summary.unplanned, c.complete), (0, false));
    assert!(c.validation.complete);
}

/// What a pack could not read in a file is not hidden by a planned definition that it could.
#[test]
fn unplanned_code_that_could_not_be_read_is_in_doubt() {
    let record = plan(&["t:New"], &[], &[]);
    let text = "fn t:New New pub 9 n()\noops a definition was left out\n";
    let c = check(
        "check-gap-beside-planned",
        &[("a.toy", "ns a\n")],
        &[("New.toy", text), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["add t:New: built added"]);
    let files: Vec<&str> = c.files.items.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, ["New.toy"]);
    assert_eq!((c.summary.files_in_doubt, c.complete), (1, false));
}

#[test]
fn unplanned_copies_of_a_planned_id_are_listed() {
    let one = |body: &str| format!("fn t:pay pay pub 9 pay() body={body}\n");
    let (a, b, c_) = (one("a"), one("b"), one("c"));
    let record = plan(&["t:pay"], &[], &[]);
    let c = check(
        "check-copies-added",
        &[("x.toy", "ns x\n")],
        &[("a.toy", &a), ("z.toy", &b), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["add t:pay: built added"]);
    assert_eq!(unplanned(&c), ["added t:pay"]);
    let places = c.plan.items[0].places.items.iter();
    let places: Vec<&str> = places.map(|p| p.path.as_str()).collect();
    assert_eq!(places, ["a.toy", "z.toy"]);
    // One changed as planned, and one more beside it.
    let record = plan(&[], &["t:pay"], &[]);
    let c = check(
        "check-copies-modified",
        &[("m.toy", &a)],
        &[("m.toy", &b), ("a.toy", &c_), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify t:pay: built modified"]);
    assert_eq!(unplanned(&c), ["added t:pay"]);
}

/// A relation has no id that a plan could name, and an annotation on a planned entry changes it.
#[test]
fn unplanned_relations_of_a_planned_entry_are_listed() {
    let edge =
        r#""edges": [{ "from": "sys:orders", "to": "x", "relation": "uses" }], "containers""#;
    let system = SYSTEM.replace("\"containers\"", edge);
    let record = plan(&[], &["sys:orders"], &[]);
    let c = check(
        "check-relation",
        &[(".arch/system.json", SYSTEM)],
        &[(".arch/system.json", &system), (RECORD, &record)],
    );
    assert_eq!(c.validation.summary.files, 0, "{:?}", c.validation.files);
    assert_eq!(outcomes(&c), ["modify sys:orders: not_built unchanged"]);
    assert_eq!(unplanned(&c), ["added system sys:orders^"]);
    let module = r#"{ "module": "m", "annotations": { "sys:orders": { "description": "d" } } }"#;
    let c = check(
        "check-annotated-entry",
        &[(".arch/system.json", SYSTEM)],
        &[(".arch.json", module), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify sys:orders: built annotated"]);
}

#[cfg(unix)]
#[test]
fn states_links_and_broken_settings_are_not_complete() {
    let name = "check-link";
    let dir = two(name, &[("a.toy", "ns a\n")], &[]);
    support::symlink(&dir, "a.toy", "b.toy");
    commit_all(&dir, "link");
    let c = check_at(name, &dir, &branch(FEAT));
    assert_eq!((c.changed_links, c.complete), (Some(1), false));
    let c = check(
        "check-broken-settings",
        &[("a.toy", "ns a\n")],
        &[(".arch/approvers.json", "{")],
    );
    assert!(!c.complete);
}

#[test]
fn inputs_key_pattern_of_the_branch_is_visible() {
    let config = r#"{ "tickets": { "keyPattern": "ZZZ-[0-9]+" } }"#;
    let c = check(
        "check-inputs-own-pattern",
        &[("a.toy", "ns a\n")],
        &[(".arch/config.json", config)],
    );
    assert_eq!((c.inputs.key, c.ticket), (None, TicketState::NoKey));
    let used = &c.inputs.key_pattern;
    assert_eq!(
        (used.pattern.as_str(), used.from_config),
        ("ZZZ-[0-9]+", true)
    );
}

/// Code that moved into a file that was not indexed seems to be gone.
#[test]
fn plan_removal_beside_a_file_that_was_not_indexed_is_unsure() {
    let one = "fn t:X X pub 9 x() body=x\n";
    let record = plan(&[], &[], &["t:X"]);
    let name = "check-moved-to-huge";
    let dir = two(name, &[("A.toy", one)], &[(RECORD, &record)]);
    std::fs::remove_file(dir.join("A.toy")).unwrap();
    let huge = one.to_owned() + &"# padding\n".repeat(500_000);
    write(&dir, "Huge.toy", huge);
    let c = check_at(name, &dir, &Source::Worktree);
    assert_eq!(outcomes(&c), ["remove t:X: unsure not_indexed"]);
}

/// A definition that a broken file may have had at the base is not called new.
#[test]
fn plan_add_that_the_base_may_have_is_unsure() {
    let record = plan(&["t:acme.X"], &[], &[]);
    let c = check(
        "check-plan-base-broken",
        &[("X.toy", "ns acme\noops nothing\n")],
        &[
            ("X.toy", "ns acme\nfn t:acme.X X pub 9 x()\n"),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["add t:acme.X: unsure flagged"]);
}

#[test]
fn unplanned_files_that_failed_or_changed_with_an_annotation() {
    let order = class("Order", "1", "2");
    let module = r#"{ "module": "m", "annotations": { "t:acme.Order": { "description": "d" } } }"#;
    let c = check(
        "check-quiet",
        &[("Order.toy", &order)],
        &[
            ("Order.toy", &format!("{order}# a comment\n")),
            (".arch.json", module),
            ("Fails.toy", "boom\n"),
        ],
    );
    let line = |f: &arch_core::query::CheckedFile| {
        let why = f.unsure.as_ref().map_or("-".to_owned(), |u| word(u.reason));
        format!("{} {} {why}", word(f.change), f.path)
    };
    let files: Vec<String> = c.files.items.iter().map(line).collect();
    assert_eq!(
        files,
        ["added Fails.toy pack_failed", "modified Order.toy -"]
    );
    assert_eq!(c.summary.files_in_doubt, 1);
}

/// What a sparse checkout leaves out is not said to be deleted, in the `.arch` files either.
#[test]
fn unplanned_removals_in_a_sparse_checkout_are_in_doubt() {
    let name = "check-sparse-more";
    let gone = ["Empty.toy", ".arch/flows/f.arch.json"];
    let dir = two(
        name,
        &[(gone[0], "ns a\n"), (gone[1], &flow("f", "one"))],
        &[],
    );
    for path in gone {
        git(&dir, &["update-index", "--skip-worktree", path]);
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    let c = check_at(name, &dir, &Source::Worktree);
    assert_eq!(unplanned(&c), ["removed flow f?"]);
    assert_eq!((c.summary.files, c.summary.files_in_doubt), (1, 1));
}

/// One definition that is new for certain makes its file's code new, whatever else is in doubt.
#[test]
fn unassigned_needs_one_new_definition_for_certain() {
    let twice = "fn t:B b pub 9 b() body=b\n";
    let c = check(
        "check-unassigned-doubt",
        // The base may have had `t:A`. `t:In#b` has the name of one that is gone, in a file with a
        // problem, so it may be that one; `t:Z` beside it is new.
        &[("a.toy", "oops\n"), ("z.toy", twice)],
        &[
            ("a.toy", "fn t:A a pub 9 a()\n"),
            (
                "z.toy",
                "oops\nfn t:In#b b pub 9 b() body=b\nfn t:Z c pub 9 c() body=c\n",
            ),
        ],
    );
    let files = &c.unassigned.as_ref().unwrap().items;
    let doubt: Vec<(&str, bool)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.unsure.is_some()))
        .collect();
    assert_eq!(doubt, [("a.toy", true), ("z.toy", false)]);
    assert_eq!(c.summary.unassigned_in_doubt, 1);
}

/// Each of these makes a check incomplete by itself.
#[test]
fn states_what_makes_a_check_incomplete() {
    let base = [("a.toy", "ns a\n")];
    let lost = r#"{ "module": "m", "annotations": { "t:lost.X": {} } }"#;
    let c = check(
        "check-incomplete-doubt",
        &[("a.toy", "ns a\n"), ("X.toy", "ns lost\noops\n")],
        &[(".arch.json", lost)],
    );
    assert_eq!(c.validation.summary.annotations_in_doubt, 1);
    assert!(!c.complete);
    // Git may change what is on disk, with nobody having edited it.
    let name = "check-incomplete-filters";
    let dir = two(name, &base, &[(".gitattributes", "*.toy text eol=lf\n")]);
    let c = check_at(name, &dir, &Source::Worktree);
    assert!(c.worktree.is_some() && !c.complete, "{c:?}");
    // A path that is not UTF-8, which only a tree object can hold here.
    let name = "check-incomplete-path";
    let dir = two(name, &base, &[]);
    let blob = git(&dir, &["rev-parse", "HEAD:a.toy"]);
    let tree = support::mktree(
        &dir,
        &format!("100644 blob {blob}\ta.toy\n100644 blob {blob}\t\"b\\377.toy\"\n"),
    );
    let odd = git(&dir, &["commit-tree", &tree, "-p", "HEAD", "-m", "odd"]);
    let feat = format!("refs/heads/{FEAT}");
    let clean = git(&dir, &["rev-parse", "HEAD^{tree}"]);
    git(&dir, &["update-ref", &feat, &odd]);
    let c = check_at(name, &dir, &branch(FEAT));
    assert_eq!((c.skipped_paths, c.complete), (1, false));
    // The same path deleted: only the base has it.
    let gone = git(&dir, &["commit-tree", &clean, "-p", &odd, "-m", "gone"]);
    git(&dir, &["update-ref", &feat, &gone]);
    git(&dir, &["update-ref", "refs/heads/main", &odd]);
    let c = check_at("check-incomplete-path-gone", &dir, &branch(FEAT));
    assert!(c.validation.complete);
    assert_eq!((c.skipped_paths, c.complete), (1, false));
    // The validation cut one of its own lists.
    let unread: Vec<String> = (0..101).map(|i| format!("u{i}.toy")).collect();
    let files: Vec<File<'_>> = unread.iter().map(|p| (p.as_str(), "oops\n")).collect();
    let c = check("check-incomplete-cut", &files, &[(".arch.json", lost)]);
    assert_eq!(c.validation.summary.annotations_in_doubt, 0);
    assert!(!c.validation.complete && !c.complete);
    // A key pattern that cannot be used matches its schema.
    let pattern = r#"{ "tickets": { "keyPattern": "(" } }"#;
    let c = check(
        "check-incomplete-pattern",
        &base,
        &[(".arch/config.json", pattern)],
    );
    assert_eq!((c.validation.summary.files, c.complete), (0, false));
}

#[test]
fn plan_places_stop_at_sixteen_with_the_total() {
    let record = plan(&["t:pay"], &[], &[]);
    let paths: Vec<String> = (0..18).map(|i| format!("p{i:02}.toy")).collect();
    let mut files: Vec<File<'_>> = paths
        .iter()
        .map(|p| (p.as_str(), "fn t:pay pay pub 9 pay()\n"))
        .collect();
    files.push((RECORD, &record));
    let c = check("check-places", &[("a.toy", "ns a\n")], &files);
    let places = &c.plan.items[0].places;
    assert_eq!((places.items.len(), places.total), (16, 18));
    assert_eq!((c.summary.unplanned, c.complete), (17, false));
}

/// Many planned ids at many long paths: past 16 MiB of paths the rest count as in files that changed,
/// which is never less than is known.
#[test]
fn plan_ids_at_very_long_paths_are_bounded() {
    let ids: Vec<String> = (0..2_300).map(|i| format!("t:f{i:04}")).collect();
    let text: String = ids
        .iter()
        .map(|id| format!("fn {id} f pub 9999 f()\n"))
        .collect();
    let under = ["d".repeat(200), "e".repeat(200), "f".repeat(150)].join("/");
    let paths: Vec<String> = (0..15).map(|i| format!("{under}/p{i:02}.toy")).collect();
    let files: Vec<File<'_>> = paths.iter().map(|p| (p.as_str(), text.as_str())).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let record = plan(&[], &ids, &[]);
    let c = check("check-long-paths", &files, &[(RECORD, &record)]);
    let (same, rest) = (c.summary.not_built, c.summary.unsure);
    assert_eq!(same + rest, 2_300);
    // About 560 bytes, and 256 more, for each of 15 paths.
    assert!((1_300..1_450).contains(&same), "{same}");
    let last = &c.plan.items[c.plan.items.len() - 1];
    assert_eq!(
        word(last.unsure.as_ref().unwrap().reason),
        "lines_not_compared"
    );
}

/// An entry of `system.json` cannot hide behind a planned definition with its id, nor behind another
/// entry with it.
#[test]
fn unplanned_system_entries_with_a_planned_id_are_listed() {
    let container = |id: &str| {
        format!(r#"{{ "containers": [{{ "id": "{id}", "label": "L", "paths": ["**"] }}] }}"#)
    };
    let record = plan(&["t:acme.New"], &[], &[]);
    let c = check(
        "check-entry-as-type",
        &[("a.toy", "ns a\n")],
        &[
            ("New.toy", "type t:acme.New New pub 9\n"),
            (".arch/system.json", &container("t:acme.New")),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["add t:acme.New: built added"]);
    assert_eq!(unplanned(&c), ["added system t:acme.New"]);
    let more = SYSTEM.replace("\"Orders\"", "\"Desk\"").replacen(
        '{',
        r#"{ "infra": [{ "id": "sys:orders", "label": "I" }],"#,
        1,
    );
    let record = plan(&[], &["sys:orders"], &[]);
    let c = check(
        "check-entry-twice",
        &[(".arch/system.json", SYSTEM)],
        &[(".arch/system.json", &more), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify sys:orders: built modified"]);
    assert_eq!(unplanned(&c), ["added system sys:orders"]);
}

#[test]
fn unplanned_copy_beside_a_planned_rename_is_listed() {
    let class_of = |id: &str, body: &str| format!("fn {id} f pub 9 f() body={body}\n");
    let (old, new, evil) = (
        class_of("t:old", "one"),
        class_of("t:new", "one"),
        class_of("t:new", "other"),
    );
    let record = plan(&["t:new"], &[], &["t:old"]);
    let c = check(
        "check-copy-beside-rename",
        &[("m.toy", &old)],
        &[("m.toy", &new), ("a/evil.toy", &evil), (RECORD, &record)],
    );
    assert_eq!(
        outcomes(&c),
        ["add t:new: built renamed", "remove t:old: built renamed"]
    );
    assert_eq!(unplanned(&c), ["added t:new"]);
}

/// A copy that went beside one that changed as planned.
#[test]
fn unplanned_removal_of_a_copy_is_listed() {
    let one = |body: &str| format!("fn t:pay pay pub 9 pay() body={body}\n");
    let (a, b) = (one("a"), one("b"));
    for (name, record, want) in [
        (
            "check-copy-gone",
            plan(&[], &["t:pay"], &[]),
            &["removed t:pay"][..],
        ),
        (
            "check-copy-to-remove",
            plan(&[], &["t:pay"], &["t:pay"]),
            &[],
        ),
    ] {
        let c = check(
            name,
            &[("a.toy", &a), ("b.toy", &a)],
            &[("a.toy", &b), ("b.toy", ""), (RECORD, &record)],
        );
        assert!(outcomes(&c).contains(&"modify t:pay: built modified".to_owned()));
        assert_eq!(unplanned(&c), want);
    }
}

/// An entry that shares its id with a planned one, or takes the id of a planned definition, meets no plan.
#[test]
fn plan_is_not_met_by_another_system_entry() {
    let infra = r#"{ "infra": [{ "id": "sys:orders", "label": "I" }],"#;
    let with_infra = SYSTEM.replacen('{', infra, 1);
    let record = plan(&[], &["sys:orders"], &[]);
    let c = check(
        "check-entry-other-kind",
        &[(".arch/system.json", SYSTEM)],
        &[(".arch/system.json", &with_infra), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify sys:orders: not_built unchanged"]);
    assert_eq!(unplanned(&c), ["added system sys:orders"]);
    // Two of one kind.
    let actors = |n: usize| {
        let all = vec![r#"{ "id": "sys:buyer", "label": "B" }"#; n].join(", ");
        format!(r#"{{ "actors": [{all}] }}"#)
    };
    let record = plan(&[], &["sys:buyer"], &[]);
    let c = check(
        "check-entry-same-kind",
        &[(".arch/system.json", &actors(1))],
        &[(".arch/system.json", &actors(2)), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["modify sys:buyer: not_built unchanged"]);
    assert_eq!(unplanned(&c), ["added system sys:buyer"]);
    // Both new: the plan's is the first.
    let record = plan(&["sys:buyer"], &[], &[]);
    let c = check(
        "check-entry-two-new",
        &[("a.toy", "ns a\n")],
        &[(".arch/system.json", &actors(2)), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["add sys:buyer: built added"]);
    assert_eq!(unplanned(&c), ["added system sys:buyer"]);
    // The other one was there, and it is the one that changed.
    let record = plan(&[], &["sys:orders"], &[]);
    let c = check(
        "check-entry-other-changed",
        &[(".arch/system.json", &with_infra)],
        &[
            (
                ".arch/system.json",
                &with_infra.replace(r#""label": "I""#, r#""label": "J""#),
            ),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["modify sys:orders: not_built unchanged"]);
    assert_eq!(unplanned(&c), ["modified system sys:orders"]);
    // A definition with such an id is what was planned.
    let record = plan(&["sys:orders"], &[], &[]);
    let c = check(
        "check-entry-and-type",
        &[("a.toy", "ns a\n")],
        &[
            ("b.toy", "type sys:orders O pub 9\n"),
            (".arch/system.json", SYSTEM),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["add sys:orders: built added"]);
    assert_eq!(unplanned(&c), ["added system sys:orders"]);
    // No code was written, only an actor with the id.
    let posing = r#"{ "actors": [{ "id": "t:acme.Order#pay", "label": "P" }] }"#;
    let record = plan(&["t:acme.Order#pay"], &[], &[]);
    let c = check(
        "check-entry-posing",
        &[("a.toy", "ns a\n")],
        &[(".arch/system.json", posing), (RECORD, &record)],
    );
    assert_eq!(outcomes(&c), ["add t:acme.Order#pay: not_built not_there"]);
    assert_eq!(unplanned(&c), ["added system t:acme.Order#pay"]);
}

#[test]
fn plan_moved_with_another_annotation_is_not_only_annotated() {
    let note = |d: &str| {
        format!(r#"{{ "module": "m", "annotations": {{ "t:X": {{ "description": "{d}" }} }} }}"#)
    };
    let one = "fn t:X X pub 9 x() body=x\n";
    let record = plan(&[], &["t:X"], &[]);
    let c = check(
        "check-moved-annotated",
        &[("a.toy", one), (".arch.json", &note("one"))],
        &[
            ("a.toy", ""),
            ("b.toy", one),
            (".arch.json", &note("two")),
            (RECORD, &record),
        ],
    );
    assert_eq!(outcomes(&c), ["modify t:X: built moved"]);
}

/// The planned entry went and another one still has, or now has, its id.
#[test]
fn plan_removal_of_an_entry_whose_id_stays_is_not_built() {
    let infra = r#"{ "infra": [{ "id": "sys:orders", "label": "I" }] }"#;
    let both = SYSTEM.replacen('{', &infra.replace("] }", "],"), 1);
    let record = plan(&[], &[], &["sys:orders"]);
    for (name, base, listed) in [
        (
            "check-entry-moved",
            SYSTEM,
            &["added system sys:orders"][..],
        ),
        ("check-entry-stays", &both, &[]),
    ] {
        let c = check(
            name,
            &[(".arch/system.json", base)],
            &[(".arch/system.json", infra), (RECORD, &record)],
        );
        assert_eq!(c.validation.summary.files, 0, "{:?}", c.validation.files);
        assert_eq!(outcomes(&c), ["remove sys:orders: not_built modified"]);
        assert_eq!(unplanned(&c), listed);
    }
}
