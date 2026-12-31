//! Fixture repositories for the git reader tests, built with the `git` command line.
//!
//! Only the tests run `git`; the reader itself never does. Every call is hermetic: no global or
//! system config, fixed names and dates, and a ceiling so git never walks up into the
//! repository the tests live in. Git also runs as if its default object format were SHA-256, so
//! a fixture that forgets to ask for SHA-1, the only format the reader supports, fails here
//! rather than on a git whose built-in default has changed.

#![allow(
    dead_code,
    reason = "each test binary uses a different part of the fixtures"
)]
#![allow(
    clippy::disallowed_methods,
    reason = "the fixtures, unlike the reader, are built with the git command line"
)]

pub mod gauge;
pub mod index;
pub mod link;
pub mod meaning;
pub mod toy;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The root every fixture lives under.
pub fn root() -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("git-reader-fixtures");
    std::fs::create_dir_all(&root).expect("create the fixture root");
    root
}

/// An empty directory for one test, wiped first.
pub fn fresh(name: &str) -> PathBuf {
    let dir = root().join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("wipe the old fixture");
    }
    std::fs::create_dir_all(&dir).expect("create the fixture");
    dir
}

/// A `git` command with the hermetic environment, run in `dir`.
pub fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", root())
        .env("GIT_DEFAULT_HASH", "sha256")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
    cmd
}

/// Runs `git` in `dir` and returns its trimmed standard output; panics on failure.
pub fn git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> String {
    let out = git_command(dir)
        .args(args)
        .output()
        .expect("run git for a fixture");
    assert!(
        out.status.success(),
        "git {:?} in {} failed: {}",
        args.iter()
            .map(|a| a.as_ref().to_owned())
            .collect::<Vec<_>>(),
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A new repository on `main` in a fresh directory.
pub fn init(name: &str) -> PathBuf {
    let dir = fresh(name);
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    dir
}

/// Writes `content` to `path` under `dir`, creating parent directories.
pub fn write(dir: &Path, path: &str, content: impl AsRef<[u8]>) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().expect("a parent")).expect("create parents");
    std::fs::write(full, content).expect("write a fixture file");
}

/// Stages everything and commits; returns the commit id.
pub fn commit_all(dir: &Path, message: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Runs `command` with `input` on its standard input and returns its trimmed standard output;
/// panics on failure.
fn piped(command: &mut Command, input: &str) -> String {
    use std::io::Write as _;
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run git for a fixture");
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(input.as_bytes()).expect("write its input");
    drop(stdin);
    let out = child.wait_with_output().expect("wait for git");
    assert!(out.status.success(), "{:?} failed", command.get_args());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The id of the tree `git mktree` makes of `lines`.
pub fn mktree(dir: &Path, lines: &str) -> String {
    piped(git_command(dir).arg("mktree"), lines)
}

/// Commits `files` (path, content) to `main` beside what it holds, and returns the commit id. The
/// working tree is left alone, so a path can be longer than the disk allows.
pub fn commit_beside(dir: &Path, files: &[(&str, &str)]) -> String {
    let lines: String = files
        .iter()
        .map(|(path, content)| {
            let blob = piped(
                git_command(dir).args(["hash-object", "-w", "--stdin"]),
                content,
            );
            format!("100644 {blob}\t{path}\n")
        })
        .collect();
    let index = dir.join(".git/index-beside");
    let run = |args: &[&str], input: &str| {
        piped(
            git_command(dir).env("GIT_INDEX_FILE", &index).args(args),
            input,
        )
    };
    run(&["read-tree", "main"], "");
    run(&["update-index", "--index-info"], &lines);
    let tree = run(&["write-tree"], "");
    let commit = git(dir, &["commit-tree", &tree, "-p", "main", "-m", "beside"]);
    git(dir, &["update-ref", "refs/heads/main", &commit]);
    commit
}

/// A tree of ten directories that are all the same tree, `levels` deep, with `bottom` as the
/// last: a few objects that describe `10^levels` directories.
pub fn tree_bomb(dir: &Path, bottom: &str, levels: usize) -> String {
    (0..levels).fold(bottom.to_owned(), |tree, _| {
        let lines: String = (0..10)
            .map(|i| format!("040000 tree {tree}\t{i}\n"))
            .collect();
        mktree(dir, &lines)
    })
}

/// A symbolic link at `link` (under `dir`) pointing at `target`.
#[cfg(unix)]
pub fn symlink(dir: &Path, target: &str, link: &str) {
    std::os::unix::fs::symlink(target, dir.join(link)).expect("create a symlink");
}

/// Sets the executable bits on `path` under `dir`, so `git add` records mode 100755.
#[cfg(unix)]
pub fn make_executable(dir: &Path, path: &str) {
    use std::os::unix::fs::PermissionsExt;
    let full = dir.join(path);
    let mut perms = std::fs::metadata(&full).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(full, perms).expect("chmod");
}

/// Hunks as `git diff -U0 --diff-algorithm=myers` reports them, as 0-based half-open
/// `(before, after)` ranges.
pub fn git_diff_hunks(old: &[u8], new: &[u8], name: &str) -> Vec<(u32, u32, u32, u32)> {
    let dir = fresh(name);
    write(&dir, "old", old);
    write(&dir, "new", new);
    let out = git_command(&dir)
        .args([
            "diff",
            "--no-index",
            "-U0",
            "--diff-algorithm=myers",
            "--no-ext-diff",
            "--no-textconv",
            "old",
            "new",
        ])
        .output()
        .expect("run git diff");
    // `git diff --no-index` exits 1 when the files differ.
    assert!(out.status.code().is_some_and(|c| c <= 1), "git diff failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("@@ "))
        .map(|l| {
            let mut parts = l.split(' ').skip(1);
            let (a, b) = range(parts.next().expect("old range").trim_start_matches('-'));
            let (c, d) = range(parts.next().expect("new range").trim_start_matches('+'));
            (a, b, c, d)
        })
        .collect()
}

/// `start,count` (1-based, count 1 if absent; for count 0 the start is the line before) to a
/// 0-based half-open range.
fn range(text: &str) -> (u32, u32) {
    let (start, count) = match text.split_once(',') {
        Some((s, c)) => (s.parse::<u32>().unwrap(), c.parse::<u32>().unwrap()),
        None => (text.parse::<u32>().unwrap(), 1),
    };
    if count == 0 {
        (start, start)
    } else {
        (start - 1, start - 1 + count)
    }
}
