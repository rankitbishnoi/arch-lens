//! The check of a plan against the Spring sample's ticket branch, which changes `find(String)`,
//! removes `count()` and adds a private `normalise(String)`.

mod support;

use std::path::Path;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::Index;
use arch_core::query::{
    BaseCommit, Changed, Check, Happened, PlanOutcome, Query, QueryCache, check_inputs,
};
use support::{SERVICE, build_history, git, registry, scratch};

const TYPE: &str = "java:com.acme.articles.service.ArticleService";

/// Checks the ticket branch, or the working tree with `extra` written over the branch, against the
/// plan `nodes`. The record is a commit on top of the sample's, whose own ids are pinned.
fn check(name: &str, nodes: &str, worktree: bool, edit: Option<(&str, &str)>) -> Check {
    let dir = build_history(name);
    git(&dir, &["checkout", "-q", "ticket"]);
    let record = format!(
        r#"{{ "id": "XAP-34", "kind": "ticket", "title": "T", "result": null,
            "plan": {{ "nodes": {nodes} }} }}"#
    )
    .replace("TYPE", TYPE);
    std::fs::create_dir_all(dir.join(".arch/tickets")).unwrap();
    std::fs::write(dir.join(".arch/tickets/XAP-34.json"), record).unwrap();
    if let Some((from, to)) = edit {
        let text = std::fs::read_to_string(dir.join(SERVICE)).unwrap();
        assert!(text.contains(from));
        std::fs::write(dir.join(SERVICE), text.replace(from, to)).unwrap();
    }
    let source = match worktree {
        // Nothing is committed: the ticket's changes are only on disk.
        true => {
            git(&dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            Source::Worktree
        }
        false => {
            commit(&dir);
            Source::Ref("ticket".to_owned())
        }
    };
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let inputs = check_inputs(&handle, &source, None, Some("XAP-34")).unwrap();
    let BaseCommit::Found { commit } = &inputs.base else {
        panic!("{inputs:?}")
    };
    let mut index = Index::open(scratch(&format!("{name}-index"))).unwrap();
    for source in [&Source::Commit(commit.parse().unwrap()), &source] {
        index
            .index_source(&handle, source, &PathFilter::all(), &registry())
            .unwrap();
    }
    let mut cache = QueryCache::new();
    Query::new(&mut index, &handle, &mut cache)
        .check(&source, &inputs)
        .unwrap()
}

fn commit(dir: &Path) {
    git(dir, &["add", "-A"]);
    let who = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.com",
    ];
    git(dir, &[&who[..], &["commit", "-q", "-m", "record"]].concat());
}

/// The member part of each unplanned definition's id.
fn unplanned(c: &Check) -> Vec<String> {
    let each = c.unplanned.items.iter().map(|u| match &u.changed {
        Changed::Node { node, .. } => {
            let side = node.compare.as_ref().or(node.base.as_ref()).unwrap();
            side.id.strip_prefix(TYPE).unwrap().to_owned()
        }
        other => panic!("{other:?}"),
    });
    each.collect()
}

const TWO: &str = r#"{ "modify": ["TYPE#find(String)"], "remove": ["TYPE#count()"] }"#;

#[test]
fn the_added_private_method_is_built_not_planned() {
    for (name, worktree) in [("check-private", false), ("check-private-disk", true)] {
        let c = check(name, TWO, worktree, None);
        assert_eq!(unplanned(&c), ["#normalise(String)"]);
        assert_eq!((c.summary.built, c.plan.total), (2, 2), "{:?}", c.plan);
    }
}

#[test]
fn it_is_gone_once_planned() {
    let three = TWO.replacen('{', r#"{ "add": ["TYPE#normalise(String)"],"#, 1);
    for (name, worktree) in [("check-planned", false), ("check-planned-disk", true)] {
        let c = check(name, &three, worktree, None);
        assert_eq!(unplanned(&c), [""; 0]);
        assert_eq!((c.summary.built, c.plan.total), (3, 3), "{:?}", c.plan);
    }
}

#[test]
fn planning_the_class_does_not_cover_its_methods() {
    let c = check("check-class", r#"{ "modify": ["TYPE"] }"#, false, None);
    assert_eq!(c.plan.items[0].outcome, PlanOutcome::Built);
    assert_eq!(c.plan.items[0].happened, Some(Happened::ContainsChanges));
    assert_eq!(
        unplanned(&c),
        ["#count()", "#find(String)", "#normalise(String)"]
    );
}

#[test]
fn a_planned_method_built_under_another_name() {
    let c = check(
        "check-renamed",
        r#"{ "modify": ["TYPE#listByTitle()"] }"#,
        false,
        Some((" listByTitle(", " listed(")),
    );
    let entry = &c.plan.items[0];
    assert_eq!(entry.outcome, PlanOutcome::BuiltAnotherWay, "{entry:?}");
    let to = &entry.renamed.items[0];
    assert_eq!(to.base_id, format!("{TYPE}#listByTitle()"));
    assert_eq!(to.to.id, format!("{TYPE}#listed()"));
}
