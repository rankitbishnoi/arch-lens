//! The Java pack's output on the Spring sample equals the hand-written golden node lists.

mod support;

use std::collections::BTreeSet;

use arch_core::extract::{PackRegistry, run_in_memory};
use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_lang_java::JavaPack;
use support::{build_history, golden};

fn registry() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry
        .register(Box::new(JavaPack::new()))
        .expect("register the Java pack");
    registry
}

#[test]
fn extraction_matches_the_goldens_at_main_and_ticket() {
    let dir = build_history("extract_goldens");
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let registry = registry();
    for (rev, list) in [("main", "base.nodes"), ("ticket", "ticket.nodes")] {
        let run = run_in_memory(
            &handle,
            &Source::Ref(rev.to_owned()),
            &PathFilter::all(),
            &registry,
        )
        .expect("run the pack");
        let flagged: Vec<String> = run
            .flagged()
            .map(|f| format!("{}: {:?}", f.path, f.outcome))
            .collect();
        assert!(flagged.is_empty(), "{rev}: flagged files {flagged:#?}");
        assert_eq!(run.unclaimed, 1, "{rev}: only pom.xml is left unclaimed");

        let extracted: BTreeSet<(String, String)> = run
            .definitions()
            .map(|(path, d)| (d.id.clone(), path.to_owned()))
            .collect();
        let expected: BTreeSet<(String, String)> =
            golden(list).into_iter().map(|n| (n.id, n.path)).collect();
        let missing: Vec<_> = expected.difference(&extracted).collect();
        let extra: Vec<_> = extracted.difference(&expected).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{rev} differs from {list}\nmissing: {missing:#?}\nextra: {extra:#?}"
        );
    }
}
