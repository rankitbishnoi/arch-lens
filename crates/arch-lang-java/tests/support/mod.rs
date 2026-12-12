//! The Spring sample fixture: where its files are, building its history, and reading its golden
//! node lists.
//!
//! The history is built by the fixture's own `build-history.sh`, which carries the hermetic git
//! environment itself, so a person running it by hand gets the same commits as the tests.

#![allow(
    dead_code,
    reason = "each test binary uses a different part of the support code"
)]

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
    let root = sample().join("base");
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    out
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
