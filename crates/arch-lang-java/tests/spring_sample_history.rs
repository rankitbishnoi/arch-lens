//! The Spring sample's history, built by its script and read back through the git reader.

mod support;

use arch_core::git_reader::{
    FileChange, GitReader, Head, LineChanges, PathFilter, ReaderHandle, Source,
};
use support::{SERVICE, build_history, git, run_history_script, scratch};

fn open(dir: &std::path::Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the built history")
        .handle()
}

fn branch(name: &str) -> Source {
    Source::Ref(name.to_owned())
}

/// The text of `path` at `rev`, read through the git reader.
fn text_at(handle: &ReaderHandle, rev: &str, path: &str) -> String {
    let files = handle
        .files(&branch(rev), &PathFilter::all())
        .expect("list files");
    let entry = files
        .entries
        .iter()
        .find(|e| e.path() == path)
        .unwrap_or_else(|| panic!("{path} is not on {rev}"));
    let (_, bytes) = handle.read(entry).expect("read a file");
    String::from_utf8(bytes).expect("UTF-8 source")
}

/// The source of the method whose declaration line contains `signature`, up to its closing
/// brace at the same indentation.
fn method_text(source: &str, signature: &str) -> Option<String> {
    let lines: Vec<&str> = source.lines().collect();
    let start = lines.iter().position(|l| l.contains(signature))?;
    let indent = &lines[start][..lines[start].len() - lines[start].trim_start().len()];
    let end = lines[start..]
        .iter()
        .position(|l| *l == format!("{indent}}}"))?;
    Some(lines[start..=start + end].join("\n"))
}

#[test]
fn history_has_main_and_ticket_branches() {
    let dir = build_history("branches");
    let refs = open(&dir).refs().expect("list refs");
    let local: Vec<&str> = refs.local.iter().map(|r| r.short_name.as_str()).collect();
    assert_eq!(local, ["main", "ticket"]);
    assert!(
        matches!(&refs.head, Head::Branch { name, .. } if name == "refs/heads/main"),
        "HEAD is {:?}",
        refs.head
    );
    assert!(refs.remote.is_empty() && refs.tags.is_empty());
}

#[test]
fn ticket_is_one_commit_on_top_of_main() {
    let dir = build_history("one_commit");
    let handle = open(&dir);
    let main = handle.resolve("main").expect("resolve main");
    let ticket = handle.resolve("ticket").expect("resolve ticket");
    assert_ne!(main, ticket);
    assert_eq!(
        handle
            .merge_base(&branch("main"), &branch("ticket"))
            .expect("a merge-base"),
        main
    );
    assert_eq!(git(&dir, &["rev-list", "--count", "main..ticket"]), "1");
    assert_eq!(git(&dir, &["rev-list", "--count", "main"]), "1");
}

#[test]
fn ticket_changes_only_the_service() {
    let dir = build_history("diff");
    let handle = open(&dir);
    let changes = handle
        .changed_files(&branch("main"), &branch("ticket"), &PathFilter::all())
        .expect("diff main and ticket");
    assert_eq!(changes.skipped, 0);
    let [change] = changes.changes.as_slice() else {
        panic!("expected one changed file, got {:?}", changes.changes);
    };
    assert!(matches!(change, FileChange::Modified { .. }), "{change:?}");
    assert_eq!(change.path(), SERVICE);
    match handle.changed_lines(change).expect("changed lines") {
        LineChanges::Text(hunks) => assert!(!hunks.is_empty(), "no hunks"),
        LineChanges::Binary => panic!("the service reads as binary"),
        LineChanges::WholeFile(_) => panic!("the service is too much work"),
    }
}

#[test]
fn ticket_adds_private_changes_public_removes_one() {
    let dir = build_history("method_changes");
    let handle = open(&dir);
    let base = text_at(&handle, "main", SERVICE);
    let ticket = text_at(&handle, "ticket", SERVICE);

    // Added: a private method that only the ticket branch declares.
    assert!(!base.contains(" normalise(String"));
    assert!(ticket.contains("    private static String normalise(String slug) {"));

    // Removed: a public method that only the base declares.
    assert!(base.contains("    public int count() {"));
    assert!(!ticket.contains(" count("));

    // Changed: the same public signature with a different body.
    let signature = "    public Optional<Article> find(String slug) {";
    let before = method_text(&base, signature).expect("find(String) on main");
    let after = method_text(&ticket, signature).expect("find(String) on ticket");
    assert_ne!(before, after);
}

/// The commit ids the script must produce. They change only when the fixture's files, the
/// commit messages, names or dates change; update them deliberately when that is intended.
const PINNED: [(&str, &str); 2] = [
    ("main", "2ee9fae96faa8c89ff53de43a9bac1446cf063ff"),
    ("ticket", "fb3ecbe5d2cd766ba4799bb2276500579298d5c0"),
];

fn assert_pinned(dir: &std::path::Path) {
    let handle = open(dir);
    for (rev, id) in PINNED {
        assert_eq!(
            handle.resolve(rev).expect("resolve").to_string(),
            id,
            "{rev} is not the pinned commit"
        );
    }
}

#[test]
fn history_has_the_pinned_commit_ids() {
    assert_pinned(&build_history("pinned"));
}

#[test]
fn history_ignores_the_callers_environment() {
    // Each of these changes the ids or breaks the build if it reaches git or the shell.
    let root = scratch("dirty_env");
    // The destination's parent: git would read this ignore file if HOME pointed here.
    std::fs::create_dir_all(root.join(".config/git")).expect("create a home config");
    std::fs::write(root.join(".config/git/ignore"), "pom.xml\n").expect("a home ignore file");
    let template = root.join("template");
    std::fs::create_dir_all(template.join("hooks")).expect("create a template");
    std::fs::write(template.join("hooks/pre-commit"), "#!/bin/sh\nexit 1\n").expect("a hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = template.join("hooks/pre-commit");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let xdg = root.join("xdg");
    std::fs::create_dir_all(xdg.join("git")).expect("create xdg");
    std::fs::write(xdg.join("git/ignore"), "pom.xml\n").expect("an ignore file");
    let dest = root.join("repo");
    // Run by a relative path, so the script's own `cd` would consult CDPATH.
    let out = std::process::Command::new("sh")
        .current_dir(support::sample().parent().expect("the fixtures directory"))
        .arg("spring-sample/build-history.sh")
        .arg(&dest)
        .env("CDPATH", "/nonexistent")
        .env("GIT_DEFAULT_HASH", "sha256")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "commit.gpgsign")
        .env("GIT_CONFIG_VALUE_0", "true")
        .env("GIT_TEMPLATE_DIR", &template)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("HOME", &root)
        .output()
        .expect("run sh");
    assert!(
        out.status.success(),
        "build-history.sh failed in a dirty environment: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_pinned(&dest);
}

/// Copies `from` into `to`, recursively.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("create a copy directory");
    for entry in std::fs::read_dir(from).expect("read a fixture directory") {
        let path = entry.expect("a directory entry").path();
        let target = to.join(path.file_name().expect("a name"));
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("copy a fixture file");
        }
    }
}

#[test]
fn history_commits_only_the_project_files() {
    // A copy of the fixture with stray files in both versions, as an editor or Finder leaves.
    let root = scratch("only_project_files");
    let copy = root.join("spring-sample");
    copy_dir(&support::sample(), &copy);
    for stray in [
        "base/src/.DS_Store",
        "ticket/src/.DS_Store",
        "ticket/.Main.java.swp",
    ] {
        std::fs::write(copy.join(stray), "stray\n").expect("plant a stray file");
    }
    let dir = root.join("repo");
    let out = std::process::Command::new("sh")
        .arg(copy.join("build-history.sh"))
        .arg(&dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("run sh");
    assert!(
        out.status.success(),
        "build-history.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_pinned(&dir);
    let handle = open(&dir);
    for rev in ["main", "ticket"] {
        let files = handle
            .files(&branch(rev), &PathFilter::all())
            .expect("list files");
        for entry in &files.entries {
            let path = entry.path();
            assert!(
                path == "pom.xml" || (path.starts_with("src/") && path.ends_with(".java")),
                "{rev} commits {path}"
            );
        }
    }
}

#[test]
fn script_refuses_a_non_empty_destination() {
    let dest = scratch("not_empty");
    std::fs::create_dir_all(&dest).expect("create");
    std::fs::write(dest.join("keep.txt"), "keep\n").expect("write");
    let out = run_history_script(&dest);
    assert!(
        !out.status.success(),
        "the script overwrote a non-empty directory"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not empty"));
    assert!(!dest.join(".git").exists());
    assert_eq!(
        std::fs::read_to_string(dest.join("keep.txt")).expect("still there"),
        "keep\n"
    );
}
