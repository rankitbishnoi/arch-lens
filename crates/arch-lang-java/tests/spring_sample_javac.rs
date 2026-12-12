//! The Spring sample is valid Java at both versions: `javac` compiles it, tests included,
//! against the JUnit stub, with every lint on and warnings as errors.
//!
//! Without `javac` on `PATH` these tests print a skip line and pass, so `cargo test` works
//! without a JDK. Set `ARCH_LENS_REQUIRE_JAVAC=1` to make a missing `javac` fail instead.

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use support::{build_history, junit_stub, sample, scratch};

/// Whether `javac` can run; panics instead of skipping when `ARCH_LENS_REQUIRE_JAVAC` is set.
fn javac_available() -> bool {
    let found = Command::new("javac")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    let required =
        std::env::var("ARCH_LENS_REQUIRE_JAVAC").is_ok_and(|v| !v.is_empty() && v != "0");
    if !found {
        assert!(
            !required,
            "javac not found and ARCH_LENS_REQUIRE_JAVAC is set"
        );
        // Straight to stderr: the test harness captures `eprintln!` from passing tests, which
        // would hide the skip.
        let _ = writeln!(std::io::stderr(), "skipped: javac not found");
    }
    found
}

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

/// Compiles the project under `root` plus the JUnit stub into a fresh directory.
fn compile(root: &Path, name: &str) {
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
}

#[test]
fn base_compiles_with_javac() {
    if !javac_available() {
        return;
    }
    compile(&sample().join("base"), "javac_base");
}

#[test]
fn ticket_compiles_with_javac() {
    if !javac_available() {
        return;
    }
    // The ticket version as the history has it, written out through the git reader.
    let repo = build_history("javac_ticket_repo");
    let handle = GitReader::open_isolated(&repo).expect("open").handle();
    let files = handle
        .files(&Source::Ref("ticket".into()), &PathFilter::all())
        .expect("list the ticket branch");
    let tree = scratch("javac_ticket_tree");
    for entry in &files.entries {
        let (_, bytes) = handle.read(entry).expect("read");
        let path = tree.join(entry.path());
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create parents");
        std::fs::write(path, bytes).expect("write");
    }
    compile(&tree, "javac_ticket");
}
