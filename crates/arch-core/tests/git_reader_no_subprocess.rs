//! The reader's operations run neither `git` from PATH nor any command a repository or the
//! user's global config can name (filters, textconv, external diff, fsmonitor, ssh, askpass,
//! credential helper, editor, pager, gpg, hooks).
//!
//! The test re-runs its own binary as a child with a PATH whose only `git` is a logger, a HOME
//! whose global config names the logger for every such command, and a fixture repository that
//! does the same. The child opens the repository the production way, shows that the global
//! config was loaded, and runs every reader operation; the parent checks the child finished
//! them all and that the logger never ran. Re-running the binary keeps the environment change
//! out of this process.
//!
//! What it does not see: a process started by absolute path that is not one of these commands.
//! The clippy ban on `Command::new` in this crate covers the crate's own code.

#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "the test builds fixtures with git and runs itself as a child process"
)]

mod support;

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use arch_core::git_reader::{GitReader, PathFilter, Source};

const TEST_NAME: &str = "reader_runs_no_external_program";
/// Set in the child: where to record the operations it completed.
const SENTINEL_VAR: &str = "ARCH_LENS_NO_SUBPROCESS_SENTINEL";
/// Set in the child: the fixture repository.
const REPO_VAR: &str = "ARCH_LENS_NO_SUBPROCESS_REPO";

const OPERATIONS: &[&str] = &[
    "discover",
    "global-config-loaded",
    "refs",
    "resolve",
    "files-at-ref",
    "read-at-ref",
    "read-all-at-ref",
    "files-worktree",
    "read-worktree",
    "read-all-worktree",
    "worktree-entry",
    "worktree-filters-active",
    "merge-base",
    "changed-ref-to-ref",
    "changed-ref-to-worktree",
    "changed-worktree-to-ref",
];

/// Every config key that names a command git may run: (section, key, tag for the log).
const ARMS: &[(&str, &str, &str)] = &[
    ("filter \"log\"", "clean", "clean"),
    ("filter \"log\"", "smudge", "smudge"),
    ("filter \"log\"", "process", "process"),
    ("diff \"log\"", "textconv", "textconv"),
    ("diff \"log\"", "command", "diff-command"),
    ("diff", "external", "diff-external"),
    ("core", "fsmonitor", "fsmonitor"),
    ("core", "sshCommand", "ssh"),
    ("core", "askPass", "askpass"),
    ("core", "editor", "editor"),
    ("core", "pager", "pager"),
    ("credential", "helper", "!credential"),
    ("gpg", "program", "gpg"),
];

/// Hooks git runs around index and ref updates and checkouts.
const HOOKS: &[&str] = &[
    "post-index-change",
    "reference-transaction",
    "post-checkout",
    "pre-commit",
];

#[test]
fn reader_runs_no_external_program() {
    if let (Some(sentinel), Some(repo)) =
        (std::env::var_os(SENTINEL_VAR), std::env::var_os(REPO_VAR))
    {
        run_child(Path::new(&sentinel), Path::new(&repo));
        return;
    }

    let base = support::fresh("no_subprocess");
    let log = base.join("calls.log");
    let logger = base.join("logger.sh");
    std::fs::write(
        &logger,
        format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\nexit 1\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&logger, std::fs::Permissions::from_mode(0o755)).unwrap();
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(&logger, bin.join("git")).unwrap();

    // The repository: two branches, then edits on disk so worktree diffs have content.
    let repo = support::init("no_subprocess/repo");
    support::write(&repo, "a.txt", "one\ntwo\n");
    support::write(&repo, ".gitattributes", "* filter=log diff=log\n");
    support::commit_all(&repo, "base");
    support::git(&repo, &["checkout", "-q", "-b", "feat"]);
    support::write(&repo, "a.txt", "one\nTWO\n");
    support::commit_all(&repo, "feat");
    support::git(&repo, &["checkout", "-q", "main"]);
    support::write(&repo, "a.txt", "one\ntwo\nthree\n");
    support::write(&repo, "new.txt", "untracked\n");
    support::write(
        &repo,
        "x.globalignored",
        "ignored only by the global config\n",
    );

    // Arm every command git could run, per repository and globally.
    let armed = |file: &Path| {
        let mut config = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        for (section, key, arm) in ARMS {
            writeln!(config, "[{section}]\n\t{key} = {} {arm}", logger.display()).unwrap();
        }
    };
    armed(&repo.join(".git/config"));
    let home = base.join("home");
    let xdg = home.join(".config");
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    let global = home.join(".gitconfig");
    armed(&global);
    // Hooks: a directory of hooks named for what git runs around index and ref updates, each
    // the logger, set as `core.hooksPath` in both configs.
    let hooks = base.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in HOOKS {
        std::fs::copy(&logger, hooks.join(hook)).unwrap();
    }
    for file in [repo.join(".git/config"), global.clone()] {
        let mut config = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        writeln!(config, "[core]\n\thooksPath = {}", hooks.display()).unwrap();
    }
    let global_excludes = base.join("global-excludes");
    std::fs::write(&global_excludes, "*.globalignored\n").unwrap();
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(&global)
        .unwrap();
    writeln!(
        config,
        "[core]\n\texcludesFile = {}",
        global_excludes.display()
    )
    .unwrap();

    // Positive controls: each arm, run the way git would (through the shell), leaves a log line.
    for (_, _, arm) in ARMS {
        let command = format!("{} {arm}", logger.display());
        let _ = Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .status()
            .unwrap();
    }
    for hook in HOOKS {
        let _ = Command::new(hooks.join(hook)).status().unwrap();
    }
    let _ = Command::new("git")
        .env("PATH", &bin)
        .arg("status")
        .status()
        .unwrap();
    let logged = std::fs::read_to_string(&log).expect("the logger writes when it runs");
    assert_eq!(
        logged.lines().count(),
        ARMS.len() + HOOKS.len() + 1,
        "{logged}"
    );
    std::fs::remove_file(&log).unwrap();

    let sentinel = base.join("operations.txt");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--test-threads=1", "--nocapture"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .env("GIT_CONFIG_GLOBAL", &global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(SENTINEL_VAR, &sentinel)
        .env(REPO_VAR, &repo)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let done = std::fs::read_to_string(&sentinel).expect("the child records what it ran");
    assert_eq!(done.lines().collect::<Vec<_>>(), OPERATIONS);
    assert!(
        !log.exists(),
        "a process was started: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
}

fn run_child(sentinel: &Path, repo: &Path) {
    let mut done = std::fs::File::create(sentinel).unwrap();
    let mut mark = |op: &str| writeln!(done, "{op}").unwrap();
    let all = PathFilter::all();
    let main = Source::Ref("main".into());
    let feat = Source::Ref("feat".into());

    let reader = GitReader::discover(repo).expect("discover");
    let handle = reader.handle();
    mark("discover");
    // The global config was loaded: its excludes file hides this file, which an isolated open
    // (repository config only) lists.
    let listed = |h: &arch_core::git_reader::ReaderHandle| {
        h.files(&Source::Worktree, &PathFilter::all())
            .unwrap()
            .entries
            .iter()
            .any(|e| e.path() == "x.globalignored")
    };
    assert!(!listed(&handle), "the global excludes file was not applied");
    assert!(listed(&GitReader::open_isolated(repo).unwrap().handle()));
    mark("global-config-loaded");
    assert!(!handle.refs().unwrap().local.is_empty());
    mark("refs");
    handle.resolve("main").unwrap();
    mark("resolve");
    let at_ref = handle.files(&main, &all).unwrap();
    mark("files-at-ref");
    for entry in &at_ref.entries {
        handle.read(entry).unwrap();
    }
    mark("read-at-ref");
    assert!(handle.read_all(&main, &all).unwrap().all(|r| r.is_ok()));
    mark("read-all-at-ref");
    let on_disk = handle.files(&Source::Worktree, &all).unwrap();
    mark("files-worktree");
    for entry in &on_disk.entries {
        handle.read(entry).unwrap();
    }
    mark("read-worktree");
    assert!(
        handle
            .read_all(&Source::Worktree, &all)
            .unwrap()
            .all(|r| r.is_ok())
    );
    mark("read-all-worktree");
    assert!(handle.worktree_entry("a.txt").unwrap().is_some());
    mark("worktree-entry");
    // The repository's armed `filter=log` attribute is seen, so the attributes were read.
    assert!(handle.worktree_filters_active().unwrap());
    mark("worktree-filters-active");
    handle.merge_base(&main, &feat).unwrap();
    mark("merge-base");
    for (base, head, op) in [
        (&main, &feat, "changed-ref-to-ref"),
        (&main, &Source::Worktree, "changed-ref-to-worktree"),
        (&Source::Worktree, &main, "changed-worktree-to-ref"),
    ] {
        let changes = handle.changed_files(base, head, &all).unwrap().changes;
        assert!(!changes.is_empty(), "{op}");
        for change in &changes {
            handle.changed_lines(change).unwrap();
        }
        mark(op);
    }
}
