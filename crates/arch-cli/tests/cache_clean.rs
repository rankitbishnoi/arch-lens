//! `arch-lens cache clean`: removes the current repository's index, or every repository's with
//! `--all`, leaves what another process has open, and says what it did.
//!
//! The binary runs with `HOME` (and, off macOS, `XDG_CACHE_HOME`) pointed at a scratch folder,
//! so the user's own cache is never touched.

#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git, and the binary is run as a process"
)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use arch_core::git_reader::GitReader;
use arch_core::index::{Index, repo_folder};

const CHILD_FOLDER: &str = "ARCH_LENS_TEST_HOLD_FOLDER";

/// A fresh, empty folder for one test, outside any git repository.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "arch-lens-cache-clean-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// The cache root the binary uses with `home` as its home folder.
fn cache_root(home: &Path) -> PathBuf {
    if std::env::consts::OS == "macos" {
        home.join("Library/Caches/arch-lens")
    } else {
        home.join("xdg-cache/arch-lens")
    }
}

/// `arch-lens cache clean` and `args`, run in `cwd` with `home` as the home folder.
fn run(cwd: &Path, home: &Path, args: &[&str]) -> (Output, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_arch-lens"))
        .args(["cache", "clean"])
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("the arch-lens binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    (output, stdout)
}

/// A git repository with one commit, in `dir`.
fn repository(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "--object-format=sha1", "-b", "main"]);
    std::fs::write(dir.join("a.toy"), "x\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
}

/// The index folder of the repository in `dir`, with an index made in it.
fn index_of(dir: &Path, home: &Path) -> PathBuf {
    let handle = GitReader::open_isolated(dir).unwrap().handle();
    let folder = repo_folder(&cache_root(home), &handle).unwrap();
    drop(Index::open(&folder).unwrap());
    folder
}

/// Not a test on its own: a process that holds the index in `ARCH_LENS_TEST_HOLD_FOLDER` open
/// until its input ends.
#[test]
fn hold_child() {
    let Some(at) = std::env::var_os(CHILD_FOLDER) else {
        return;
    };
    let mut idx = Index::open(PathBuf::from(at)).unwrap();
    idx.lists().unwrap();
    println!("ready");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    while std::io::stdin().read_line(&mut line).unwrap_or(0) != 0 {
        line.clear();
    }
}

/// Runs `cache clean` until it removes something, for up to 5 s: a lock that is free can look
/// held for a moment while another test's child process starts.
fn run_until_removed(cwd: &Path, home: &Path, args: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (output, stdout) = run(cwd, home, args);
        assert!(output.status.success(), "{output:?}");
        if stdout.contains("removed ") && !stdout.contains("in use: ") || Instant::now() > deadline
        {
            return stdout;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn removes_the_current_repositorys_index() {
    let base = scratch("current");
    let (home, repo) = (base.join("home"), base.join("repo"));
    repository(&repo);
    let folder = index_of(&repo, &home);
    // From a subfolder too.
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    let stdout = run_until_removed(&repo.join("sub"), &home, &[]);
    for name in ["index-v1.current", "index-v1-g1.sqlite", "index-v1-g1.lock"] {
        let line = format!("removed {} (", folder.join(name).display());
        assert!(stdout.contains(&line), "no {line:?} in:\n{stdout}");
        assert!(!folder.join(name).exists());
    }
    let last = stdout.lines().last().unwrap();
    assert!(
        last.starts_with("removed ") && last.ends_with("; 0 in use"),
        "{last}"
    );
    // Again: nothing left to remove.
    let (output, stdout) = run(&repo, &home, &[]);
    assert!(output.status.success());
    assert!(
        stdout.starts_with(&format!("nothing to remove in {}", folder.display())),
        "{stdout}"
    );
}

#[test]
fn outside_a_repository_it_asks_for_all() {
    let base = scratch("outside");
    let (output, _) = run(&base, &base.join("home"), &[]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not in a git repository; use --all"),
        "{stderr}"
    );
}

#[test]
fn all_removes_every_repositorys_index_and_leaves_other_files() {
    let base = scratch("all");
    let home = base.join("home");
    let (one, two) = (base.join("one"), base.join("two"));
    repository(&one);
    repository(&two);
    let first = index_of(&one, &home);
    let second = index_of(&two, &home);
    assert_ne!(first, second);
    std::fs::write(cache_root(&home).join("notes.txt"), "keep").unwrap();
    std::fs::write(first.join("index-v2-g1.sqlite"), "another version").unwrap();
    let stdout = run_until_removed(&base, &home, &["--all"]);
    for folder in [&first, &second] {
        assert!(!folder.join("index-v1-g1.sqlite").exists(), "{stdout}");
    }
    assert!(
        stdout.contains(&format!(
            "left: {} (not an ArchLens v1 file)",
            first.join("index-v2-g1.sqlite").display()
        )),
        "{stdout}"
    );
    assert!(first.join("index-v2-g1.sqlite").exists());
    assert!(cache_root(&home).join("notes.txt").exists());
}

#[test]
fn a_generation_open_in_another_process_is_reported_in_use() {
    let base = scratch("in-use");
    let (home, repo) = (base.join("home"), base.join("repo"));
    repository(&repo);
    let folder = index_of(&repo, &home);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["hold_child", "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_FOLDER, &folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("ready") {
        line.clear();
        assert_ne!(
            out.read_line(&mut line).unwrap(),
            0,
            "the child ended early"
        );
    }
    let (output, stdout) = run(&repo, &home, &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains(&format!(
            "in use: {}",
            folder.join("index-v1-g1.sqlite").display()
        )),
        "{stdout}"
    );
    assert!(
        stdout.lines().last().unwrap().ends_with("; 1 in use"),
        "{stdout}"
    );
    assert!(folder.join("index-v1-g1.sqlite").exists());
    assert!(folder.join("index-v1.current").exists());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let stdout = run_until_removed(&repo, &home, &[]);
    assert!(!folder.join("index-v1-g1.sqlite").exists(), "{stdout}");
}

#[test]
fn a_running_index_leaves_the_folder_alone() {
    let base = scratch("running");
    let (home, repo) = (base.join("home"), base.join("repo"));
    repository(&repo);
    let folder = index_of(&repo, &home);
    // An indexing run holds the repository.
    let held = std::fs::File::options()
        .read(true)
        .write(true)
        .open(folder.join("index-v1.indexing.lock"))
        .unwrap();
    held.lock().unwrap();
    let (output, stdout) = run(&repo, &home, &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains(&format!("in use: {}", folder.display())),
        "{stdout}"
    );
    assert!(!stdout.contains("removed /"), "{stdout}");
    assert!(folder.join("index-v1-g1.sqlite").exists());
    drop(held);
}

#[test]
fn all_carries_on_past_a_folder_it_cannot_clean_and_fails() {
    use std::os::unix::fs::PermissionsExt as _;
    let base = scratch("all-refused");
    let home = base.join("home");
    let (one, two) = (base.join("one"), base.join("two"));
    repository(&one);
    repository(&two);
    let first = index_of(&one, &home);
    let second = index_of(&two, &home);
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (output, stdout) = run(&base, &home, &["--all"]);
    std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        stdout.contains(&format!(
            "removed {} (",
            second.join("index-v1-g1.sqlite").display()
        )),
        "{stdout}"
    );
    assert!(!second.join("index-v1-g1.sqlite").exists());
    assert!(first.join("index-v1-g1.sqlite").exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("error: ") && stderr.contains(&first.display().to_string()),
        "{stderr}"
    );
}
