//! The Spring sample fixture: where its files are, building its history, and reading its golden
//! node lists.
//!
//! The history is built by the fixture's own `build-history.sh`, which carries the hermetic git
//! environment itself, so a person running it by hand gets the same commits as the tests.

#![allow(
    dead_code,
    reason = "each test binary uses a different part of the support code"
)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Path of a changed file the ticket branch touches, relative to the project root.
pub const SERVICE: &str = "src/main/java/com/acme/articles/service/ArticleService.java";

/// The fixture directory: `base/`, `ticket/`, `golden/` and the history script.
pub fn sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spring-sample")
}

/// The JUnit stub the fixture's tests compile against. Kept outside the fixture on purpose.
pub fn junit_stub() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/junit-stub")
}

/// A path for one test under the target's temp dir, removed first and not created.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("spring-sample")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("remove the old scratch directory");
    }
    std::fs::create_dir_all(dir.parent().expect("a parent")).expect("create the scratch root");
    dir
}

/// Runs `build-history.sh` into `dest` with nothing from the caller's environment but `PATH`.
pub fn run_history_script(dest: &Path) -> std::process::Output {
    Command::new("sh")
        .arg(sample().join("build-history.sh"))
        .arg(dest)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("run sh")
}

/// Builds the fixture's history in a fresh directory named `name`; panics if the script fails.
pub fn build_history(name: &str) -> PathBuf {
    let dest = scratch(name);
    let out = run_history_script(&dest);
    assert!(
        out.status.success(),
        "build-history.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    dest
}

/// Runs `git` in `dir` with the same hermetic environment the script uses; returns trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let parent = dir.parent().expect("a parent");
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", parent)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", parent)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Which version of the fixture to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// `base/`, the `main` commit.
    Base,
    /// `base/` with `ticket/` laid over it, the `ticket` branch.
    Ticket,
}

/// The text of `path` (relative to the project root) in `version`, if the file exists.
pub fn source(version: Version, path: &str) -> Option<String> {
    let overlay = sample().join("ticket").join(path);
    let file = if version == Version::Ticket && overlay.is_file() {
        overlay
    } else {
        sample().join("base").join(path)
    };
    std::fs::read_to_string(file).ok()
}

/// Every `.java` file of the project, relative to its root, sorted. The overlay never adds or
/// deletes files, so both versions have the same list.
pub fn java_files() -> Vec<String> {
    java_files_under(&sample().join("base"))
}

/// One line of a golden node list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    /// The node ID, such as `java:com.acme.articles.Application`.
    pub id: String,
    /// The file that declares it, relative to the project root.
    pub path: String,
}

/// The raw text of `golden/<name>`.
pub fn golden_text(name: &str) -> String {
    std::fs::read_to_string(sample().join("golden").join(name)).expect("read a golden file")
}

/// Parses a golden node list: `#` comment lines at the top only, then one `<id>\t<path>` per
/// line, no blank lines, no surrounding whitespace, ending in a newline.
pub fn parse_golden(text: &str) -> Result<Vec<Node>, String> {
    if !text.ends_with('\n') {
        return Err("the file does not end in a newline".into());
    }
    let mut nodes = Vec::new();
    let mut in_header = true;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.starts_with('#') {
            if !in_header {
                return Err(format!("line {n}: a comment after the first node"));
            }
            continue;
        }
        in_header = false;
        if line.trim() != line || line.is_empty() {
            return Err(format!(
                "line {n}: blank, or leading or trailing whitespace"
            ));
        }
        let mut parts = line.split('\t');
        let (Some(id), Some(path), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("line {n}: not exactly <id> TAB <path>"));
        };
        if id.is_empty() || path.is_empty() || id.contains(' ') || path.contains(' ') {
            return Err(format!("line {n}: an empty field or a space"));
        }
        nodes.push(Node {
            id: id.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(nodes)
}

/// The parsed golden list `golden/<name>`; panics if it is malformed.
pub fn golden(name: &str) -> Vec<Node> {
    parse_golden(&golden_text(name)).unwrap_or_else(|e| panic!("golden/{name}: {e}"))
}

/// The `java-edges` fixture directory: small javac-valid files for the ID rule's edge cases.
pub fn edges() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/java-edges")
}

/// Every `.java` file under `dir`, relative to it with `/` separators, sorted.
pub fn java_files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read a fixture directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_some_and(|e| e == "java") {
                let rel = path.strip_prefix(root).expect("under the root");
                out.push(rel.to_str().expect("a UTF-8 path").replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Runs the Java pack on `source` with core's checks applied, as a run would.
pub fn extract(source: &[u8]) -> arch_core::extract::FileExtraction {
    let mut registry = arch_core::extract::PackRegistry::new();
    registry
        .register(Box::new(arch_lang_java::JavaPack::new()))
        .expect("register the Java pack");
    let (_, result) = registry
        .extract("Test.java", source)
        .expect("the Java pack claims .java");
    result.expect("the pack returns an extraction")
}

/// The ids the Java pack extracts from `source`, in canonical order.
pub fn ids(source: &str) -> Vec<String> {
    extract(source.as_bytes())
        .definitions
        .into_iter()
        .map(|d| d.id)
        .collect()
}

/// The ids extracted from `source` that start with `prefix`, with the prefix removed.
pub fn ids_under(source: &str, prefix: &str) -> Vec<String> {
    ids(source)
        .into_iter()
        .filter_map(|id| id.strip_prefix(prefix).map(str::to_owned))
        .collect()
}

/// The binary names of the class files under `dir` (`p/Outer$1Local.class` gives
/// `p.Outer$1Local`).
pub fn class_names(dir: &Path) -> std::collections::BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).expect("read a class directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_some_and(|e| e == "class") {
                let rel = path.strip_prefix(root).expect("under the root");
                let rel = rel.to_str().expect("a UTF-8 path").replace('\\', "/");
                let name = rel.strip_suffix(".class").expect("a class file");
                out.insert(name.replace('/', "."));
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

/// Whether a binary name has an all-digit segment: an anonymous class, or something inside one.
pub fn is_anonymous(binary: &str) -> bool {
    binary
        .split('$')
        .skip(1)
        .any(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `javac` can run; panics instead of skipping when `ARCH_LENS_REQUIRE_JAVAC` is set.
pub fn javac_available() -> bool {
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
