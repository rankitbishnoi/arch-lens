//! Diffs of Java through the index: the Spring sample's ticket branch against its hand-written
//! expected diff, and a class whose method can no longer be read.

mod support;

use std::path::Path;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::Index;
use arch_core::query::{Diff, NodeKind, ParentRef, Query, QueryCache};
use arch_lang_java::JavaPack;
use support::{SERVICE, build_history, git, golden_text, sample, scratch};

fn word(v: impl std::fmt::Debug) -> String {
    format!("{v:?}").to_lowercase()
}

/// Indexes `base` and `compare` of the repository at `dir`, and compares them.
fn diff(name: &str, dir: &Path, compare: &Source, base: &str) -> Diff {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(JavaPack::new())).unwrap();
    let handle = GitReader::open_isolated(dir).unwrap().handle();
    let mut index = Index::open(scratch(&format!("{name}-index"))).unwrap();
    let base = Source::Ref(base.to_owned());
    for source in [&base, compare] {
        index
            .index_source(&handle, source, &PathFilter::all(), &registry)
            .unwrap();
    }
    let mut cache = QueryCache::new();
    Query::new(&mut index, &handle, &mut cache)
        .diff(compare, &base)
        .unwrap()
}

/// `<change> <id> <path> <fields or ->`, tab-separated, one per changed node, sorted by id.
fn lines(d: &Diff) -> Vec<String> {
    let mut out: Vec<(String, String)> = d
        .nodes
        .iter()
        .map(|n| {
            let side = n.compare.as_ref().or(n.base.as_ref()).expect("a side");
            let fields: Vec<String> = n.fields.iter().map(word).collect();
            let fields = if fields.is_empty() {
                "-".to_owned()
            } else {
                fields.join(",")
            };
            let line = format!("{}\t{}\t{}\t{fields}", word(n.change), side.id, side.path);
            (side.id.clone(), line)
        })
        .collect();
    out.sort();
    out.into_iter().map(|(_, line)| line).collect()
}

#[test]
fn diff_equals_the_golden() {
    let dir = build_history("diff-golden");
    let d = diff(
        "diff-golden",
        &dir,
        &Source::Ref("ticket".to_owned()),
        "main",
    );
    let text = golden_text("ticket.diff");
    let want: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(want.len(), 3);
    assert_eq!(lines(&d), want);
    let files: Vec<&str> = d.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, [SERVICE]);
    assert!(d.files[0].base.is_none() && d.files[0].compare.is_none());
    // The class is not changed itself; it contains the changes.
    let class = ParentRef::Node {
        id: "java:com.acme.articles.service.ArticleService".to_owned(),
        kind: NodeKind::Type,
        path: SERVICE.to_owned(),
    };
    let on_class: Vec<_> = d.parents.iter().filter(|p| p.at == class).collect();
    assert_eq!(on_class.len(), 1);
    assert!(on_class[0].contains_changes);
    let counts = &on_class[0].counts;
    assert_eq!((counts.added, counts.modified, counts.removed), (1, 1, 1));
}

/// A method whose header no longer parses is left out, and its text is then counted in its
/// class's body. Neither is reported as a change that nobody made.
#[test]
fn a_broken_method_header_is_not_a_changed_class() {
    let dir = build_history("diff-broken-header");
    let text = std::fs::read_to_string(sample().join("base").join(SERVICE)).unwrap();
    assert!(text.contains("count()"));
    std::fs::write(dir.join(SERVICE), text.replacen("count()", "count(", 1)).unwrap();
    assert!(git(&dir, &["status", "--porcelain"]).contains("ArticleService.java"));
    let d = diff("diff-broken-header", &dir, &Source::Worktree, "main");
    let service = "java:com.acme.articles.service.ArticleService";
    assert_eq!(
        lines(&d),
        [
            format!("notcomparable\t{service}\t{SERVICE}\t-"),
            format!("notcomparable\t{service}#count()\t{SERVICE}\t-"),
        ]
    );
    // The file changed, which marks what holds it; no definition is known to contain a change.
    for p in &d.parents {
        let in_code = matches!(p.at, ParentRef::Node { .. });
        assert_eq!(p.contains_changes, !in_code, "{:?}", p.at);
        assert_eq!((p.files.modified, p.files.not_comparable), (1, 1));
    }
    assert_eq!(d.files[0].compare.as_ref().unwrap().problems.total, 1);
}

/// An unclosed brace makes the methods after it read as members of the class before them, under
/// other ids. No method was added or removed, and none is said to be, in either direction.
#[test]
fn an_unclosed_brace_adds_and_removes_nothing() {
    let file = "src/main/java/p/A.java";
    let nested = "package p;\npublic class A {\n  static class In {\n    void i() {}\n  }\n  \
                  void a() {}\n  void b() {}\n}\n";
    let beside = "package p;\nclass A {\n  void a() {\n    if (true) { }\n  }\n  void b() {}\n}\n\
                  class B {\n  void c() {}\n}\n";
    // A stray brace ends `In` early, and `In.run` takes the id of `A.run`.
    let same_name = "package p;\nclass A {\n  static class In {\n    void i() {}\n    \
                     void run() { in(); }\n  }\n  void run() { outer(); }\n}\n";
    let cut = |clean: &str| clean.replacen("\n  }\n", "\n", 1);
    let stray = same_name.replacen("void i() {}", "void i() {} }", 1);
    for (name, clean, broken) in [
        ("nested", nested, cut(nested)),
        ("beside", beside, cut(beside)),
        ("stray", same_name, stray),
    ] {
        assert_ne!(clean, broken);
        for (way, main, worktree) in [
            ("breaks", clean, broken.as_str()),
            ("mends", broken.as_str(), clean),
        ] {
            let name = format!("diff-brace-{name}-{way}");
            let dir = build_history(&name);
            let full = dir.join(file);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, main).unwrap();
            git(&dir, &["add", "-A"]);
            let who = [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
            ];
            git(&dir, &[&who[..], &["commit", "-q", "-m", "brace"]].concat());
            std::fs::write(&full, worktree).unwrap();
            let head = git(&dir, &["rev-parse", "HEAD"]);
            let d = diff(&name, &dir, &Source::Worktree, &head);
            let counts = &d.summary.nodes;
            assert!(counts.not_comparable > 0, "{name}: {:?}", lines(&d));
            assert_eq!(
                (counts.added, counts.removed),
                (0, 0),
                "{name}: {:?}",
                lines(&d)
            );
            // Only `a()` in `beside` lost its own brace.
            let touched = u64::from(name.contains("beside"));
            assert_eq!(counts.modified, touched, "{name}: {:?}", lines(&d));
        }
    }
}
