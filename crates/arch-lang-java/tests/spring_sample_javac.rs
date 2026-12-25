//! The Spring sample is valid Java at both versions: `javac` compiles it, tests included,
//! against the JUnit stub, with every lint on and warnings as errors.
//!
//! Without `javac` on `PATH` these tests print a skip line and pass, so `cargo test` works
//! without a JDK. Set `ARCH_LENS_REQUIRE_JAVAC=1` to make a missing `javac` fail instead.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use std::collections::BTreeSet;

use support::{
    build_history, class_names, golden, golden_edges, invokes_by_method, is_anonymous,
    javac_available, javac_calls, junit_stub, sample, scratch,
};

fn java_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read a source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            java_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "java") {
            out.push(path);
        }
    }
}

/// Compiles the project under `root` plus the JUnit stub into a fresh directory, and returns it.
fn compile(root: &Path, name: &str) -> PathBuf {
    let mut sources = Vec::new();
    java_sources(&root.join("src"), &mut sources);
    java_sources(&junit_stub(), &mut sources);
    assert!(sources.len() > 10, "found only {} sources", sources.len());
    let out_dir = scratch(name);
    let out = Command::new("javac")
        .args(["--release", "17", "-Xlint:all", "-Werror", "-d"])
        .arg(&out_dir)
        .args(&sources)
        .output()
        .expect("run javac");
    assert!(
        out.status.success(),
        "javac failed on {}:\n{}",
        root.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out_dir
            .join("com/acme/articles/service/ArticleService.class")
            .is_file(),
        "javac produced no class files"
    );
    out_dir
}

#[test]
fn base_compiles_with_javac() {
    if !javac_available() {
        return;
    }
    compile(&sample().join("base"), "javac_base");
}

#[test]
fn golden_types_match_javac_class_files() {
    if !javac_available() {
        return;
    }
    // Every type in the golden list has the class file javac writes for it, local classes'
    // numbers included, and every named class javac writes for the project is in the list.
    let classes = compile(&sample().join("base"), "javac_golden_types");
    let javac: BTreeSet<String> = class_names(&classes)
        .into_iter()
        .filter(|c| c.starts_with("com.acme.") && !is_anonymous(c))
        .collect();
    let golden: BTreeSet<String> = golden("base.nodes")
        .into_iter()
        .filter(|n| !n.id.contains('#'))
        .map(|n| n.id.strip_prefix("java:").expect("java: prefix").to_owned())
        .collect();
    assert_eq!(golden, javac);
    assert!(golden.contains("com.acme.articles.repository.CachingArticleRepository$2Lookup"));
}

#[test]
fn ticket_compiles_with_javac() {
    if !javac_available() {
        return;
    }
    compile(&ticket_tree("javac_ticket"), "javac_ticket");
}

/// The ticket version as the history has it, written out through the git reader.
fn ticket_tree(name: &str) -> PathBuf {
    let repo = build_history(&format!("{name}_repo"));
    let handle = GitReader::open_isolated(&repo).expect("open").handle();
    let files = handle
        .files(&Source::Ref("ticket".into()), &PathFilter::all())
        .expect("list the ticket branch");
    let tree = scratch(&format!("{name}_tree"));
    for entry in &files.entries {
        let (_, bytes) = handle.read(entry).expect("read");
        let path = tree.join(entry.path());
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create parents");
        std::fs::write(path, bytes).expect("write");
    }
    tree
}

#[test]
fn golden_edges_match_javac_invoke_targets() {
    if !javac_available() {
        return;
    }
    // Every golden edge is a guess, but in this sample every guess is right: the caller's method
    // (or a lambda javac moved out of it) invokes the target's owner, name and parameter types.
    for (tree, list) in [
        (sample().join("base"), "base.edges"),
        (ticket_tree("javac_edges"), "ticket.edges"),
    ] {
        let compiled = compile(&tree, &format!("javac_{list}"));
        let classes = class_names(&compiled);
        let methods = invokes_by_method(&compiled, "com.acme.");
        let edges = golden_edges(list);
        assert_eq!(edges.len(), 43, "{list}");
        for edge in edges {
            let from = edge.from.trim_start_matches("java:");
            let to = edge.to.trim_start_matches("java:");
            if let Err(e) = javac_calls(&methods, &classes, from, to) {
                panic!("{list}: {e}");
            }
        }
    }
}
