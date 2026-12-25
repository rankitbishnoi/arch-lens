//! The call edges the index joins for the Spring sample equal the hand-written golden edge
//! lists, at `main` and at `ticket`.

mod support;

use std::collections::BTreeSet;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::{CallLabel, Index};
use support::{build_history, golden_edges, java_files, registry, scratch};

/// Every edge of every sample file at `rev`, as (from, to, label).
fn edges_at(name: &str, rev: &str) -> BTreeSet<(String, String, String)> {
    let dir = build_history(name);
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let registry = registry();
    let mut index = Index::open(scratch(&format!("{name}-index"))).expect("open the index");
    let report = index
        .index_source(
            &handle,
            &Source::Ref(rev.to_owned()),
            &PathFilter::all(),
            &registry,
        )
        .expect("index the source");
    let mut out = BTreeSet::new();
    for path in java_files() {
        let Some(edges) = index
            .call_edges(&registry, &report.list, &path)
            .expect("join the calls")
        else {
            continue;
        };
        assert!(!edges.truncated, "{rev}: {path} truncated");
        for e in edges.edges {
            let label = match e.label {
                CallLabel::Resolved => "resolved",
                _ => "guessed",
            };
            out.insert((e.from, e.to, label.to_owned()));
        }
    }
    out
}

#[test]
fn edges_match_the_goldens_at_main_and_ticket() {
    for (rev, list) in [("main", "base.edges"), ("ticket", "ticket.edges")] {
        let extracted = edges_at(&format!("edges-{rev}"), rev);
        let expected: BTreeSet<(String, String, String)> = golden_edges(list)
            .into_iter()
            .map(|e| (e.from, e.to, e.label))
            .collect();
        let missing: Vec<_> = expected.difference(&extracted).collect();
        let extra: Vec<_> = extracted.difference(&expected).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{rev} differs from {list}\nmissing: {missing:#?}\nextra: {extra:#?}"
        );
    }
}
