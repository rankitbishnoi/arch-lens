//! The watcher with the events of the system it runs on. What it decides is tested against a clock that
//! the tests move, in `src/watcher/tests.rs`.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod support;

use std::path::PathBuf;

use arch_core::git_reader::{Head, Source};
use support::{Watched, commit_all, git, repository, write};

#[test]
fn sees_sources_arch_files_and_new_folders() {
    let dir = repository("sees", &["src/a/A.java", "src/a/B.java"]);
    let mut watched = Watched::start(&dir);
    assert_eq!(watched.class("src/a/A.java").unwrap(), "First");

    write(&dir, "src/a/A.java", "class Second {}");
    watched.until("src/a/A.java", Some("Second"));

    write(&dir, "new/deep/er/N.java", "class N {}");
    watched.until("new/deep/er/N.java", Some("N"));
    write(&dir, "new/deep/er/N.java", "class N2 {}");
    watched.until("new/deep/er/N.java", Some("N2"));

    std::fs::rename(dir.join("new/deep"), dir.join("src/moved")).unwrap();
    watched.until("src/moved/er/N.java", Some("N2"));
    watched.until("new/deep/er/N.java", None);
    write(&dir, "src/moved/er/N.java", "class N3 {}");
    watched.until("src/moved/er/N.java", Some("N3"));

    std::fs::remove_file(dir.join("src/a/B.java")).unwrap();
    watched.until("src/a/B.java", None);
    std::fs::remove_dir_all(dir.join("src/moved")).unwrap();
    watched.until("src/moved/er/N.java", None);
    watched.marker();

    // As an editor saves: a new file that takes the place of the old one.
    write(&dir, "src/a/A.java.tmp", "class Third {}");
    std::fs::rename(dir.join("src/a/A.java.tmp"), dir.join("src/a/A.java")).unwrap();
    watched.until("src/a/A.java", Some("Third"));
    watched.marker();

    for path in [
        ".arch/system.json",
        ".arch/flows/f.json",
        "src/a/.arch.json",
    ] {
        write(&dir, path, "{}");
        let told = watched.marker().concat();
        // Where a new folder is all that was reported, that is what is told.
        assert!(told.iter().any(|told| path.starts_with(told)), "{told:?}");
    }
}

#[test]
fn ignored_folders_wake_nothing() {
    let dir = repository("ignored", &["src/A.java"]);
    write(&dir, ".gitignore", "target/\n");
    write(&dir, "target/debug/G.java", "class G {}");
    let mut watched = Watched::start(&dir);
    assert_eq!(watched.class("target/debug/G.java"), None);
    for n in 0..200 {
        write(&dir, &format!("target/debug/G{n}.java"), "class G {}");
    }
    // Files that no pack claims, beside the sources.
    write(&dir, "src/notes.txt", "x");
    git(&dir, &["status"]);
    let told = watched.marker();
    assert!(told.is_empty(), "{told:?}");
}

#[test]
fn a_new_ignore_rule_removes_files() {
    let dir = repository("new-rule", &["src/A.java"]);
    write(&dir, "gen/G.java", "class G {}");
    let mut watched = Watched::start(&dir);
    assert_eq!(watched.class("gen/G.java").unwrap(), "G");
    write(&dir, ".gitignore", "gen/\n");
    watched.until("gen/G.java", None);
    write(&dir, "gen/G.java", "class G2 {}");
    std::fs::remove_file(dir.join(".gitignore")).unwrap();
    watched.until("gen/G.java", Some("G2"));
    write(&dir, ".git/info/exclude", "gen/\n");
    watched.until("gen/G.java", None);

    // A folder made anew while it was ignored is watched like any other once it is not.
    write(&dir, "gen/api/X.java", "class One {}");
    write(&dir, ".git/info/exclude", "");
    watched.until("gen/api/X.java", Some("One"));
    write(&dir, ".git/info/exclude", "gen/\n");
    watched.until("gen/api/X.java", None);
    std::fs::remove_dir_all(dir.join("gen/api")).unwrap();
    write(&dir, "gen/api/X.java", "class Two {}");
    write(&dir, ".git/info/exclude", "");
    watched.until("gen/api/X.java", Some("Two"));
    write(&dir, "gen/api/X.java", "class Three {}");
    watched.until("gen/api/X.java", Some("Three"));
}

#[test]
fn a_force_added_file_appears() {
    let dir = repository("force-added", &["src/A.java"]);
    write(&dir, ".gitignore", "build/\n");
    write(&dir, "build/Gen.java", "class Gen {}");
    let mut watched = Watched::start(&dir);
    assert_eq!(watched.class("build/Gen.java"), None);
    git(&dir, &["add", "-f", "build/Gen.java"]);
    watched.until("build/Gen.java", Some("Gen"));
    write(&dir, "build/Gen.java", "class Gen2 {}");
    watched.until("build/Gen.java", Some("Gen2"));
}

#[test]
fn a_nested_repository_comes_and_goes() {
    let dir = repository("nested", &["src/A.java"]);
    write(&dir, "lib/L.java", "class L {}");
    let mut watched = Watched::start(&dir);
    assert_eq!(watched.class("lib/L.java").unwrap(), "L");
    git(&dir, &["init", "-q", "--object-format=sha1", "lib"]);
    watched.until("lib/L.java", None);
    std::fs::remove_dir_all(dir.join("lib/.git")).unwrap();
    watched.until("lib/L.java", Some("L"));
}

/// Looking a file up must not wake the watcher again, which would never end.
#[test]
fn one_save_is_one_refresh_then_silence() {
    let dir = repository("silence", &["src/A.java", "src/B.java"]);
    let mut watched = Watched::start(&dir);
    for n in 0..5 {
        write(&dir, "src/A.java", &format!("class A{n} {{}}"));
        assert_eq!(watched.next_refresh(), ["src/A.java"]);
        assert_eq!(watched.class("src/A.java").unwrap(), format!("A{n}"));
        let told = watched.marker();
        assert!(told.is_empty(), "{told:?}");
    }
}

#[test]
fn a_branch_switch_is_one_refresh() {
    const FILES: usize = 2_000;
    let dir = repository("switch", &["src/A.java"]);
    let path = |n: usize| format!("src/p{}/C{n}.java", n / 20);
    for n in 0..FILES {
        write(&dir, &path(n), "class Main {}");
    }
    commit_all(&dir);
    git(&dir, &["switch", "-q", "-c", "other"]);
    for n in 0..FILES {
        write(&dir, &path(n), "class Other {}");
    }
    commit_all(&dir);

    let mut watched = Watched::start(&dir);
    git(&dir, &["switch", "-q", "main"]);
    let mut refreshes = 0;
    for n in [0, FILES / 2, FILES - 1] {
        while watched.class(&path(n)).unwrap() != "Main" {
            watched.next_refresh();
            refreshes += 1;
        }
    }
    refreshes += watched.marker().len();
    // That it is one when the events come in time is tested with a clock of its own. A machine that is
    // so busy that they come seconds late, after the lock has gone, can split them.
    println!("{refreshes} refreshes for {FILES} files");
    assert!((1..=3).contains(&refreshes), "{refreshes} refreshes");
    for n in 0..FILES {
        assert_eq!(watched.class(&path(n)).unwrap(), "Main", "{}", path(n));
    }
}

#[test]
fn a_commit_made_elsewhere_changes_the_refs() {
    let dir = repository("refs", &["src/A.java"]);
    // In a linked worktree, `HEAD` and the index are in a folder of its own, and branches are not.
    let linked: PathBuf = dir.with_file_name("linked");
    let args = ["worktree", "add", "-q", "-b", "side"];
    git(&dir, &[&args[..], &[linked.to_str().unwrap()]].concat());
    let mut watched = Watched::begin(&linked);
    let refs = watched.next_refs();
    let Head::Branch { name, target } = refs.head else {
        panic!("{refs:?}");
    };
    assert_eq!(name, "refs/heads/side");
    watched.until("src/A.java", Some("First"));

    // On another branch, in the main worktree.
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "elsewhere"]);
    let refs = watched.next_refs();
    let main = refs.local.iter().find(|r| r.short_name == "main").unwrap();
    assert_ne!(main.target, target);
    git(&dir, &["tag", "v1"]);
    assert_eq!(watched.next_refs().tags.len(), 1);
    // In a folder that is not there yet.
    git(&dir, &["branch", "feature/one"]);
    while watched.next_refs().local.len() < 3 {}
    git(&linked, &["checkout", "-q", "--detach"]);
    while !matches!(watched.next_refs().head, Head::Detached(_)) {}
}

/// Then the git directory is above the working tree.
#[test]
fn a_worktree_inside_its_bare_repository_is_watched() {
    let from = repository("inside-bare", &["src/A.java"]);
    let bare = from.with_file_name("bare");
    let paths = [&from, &bare].map(|path| path.to_str().unwrap());
    git(&from, &["clone", "-q", "--bare", paths[0], paths[1]]);
    git(&bare, &["worktree", "add", "-q", "-b", "side", "inside"]);
    let mut watched = Watched::start(&bare.join("inside"));
    write(&watched.dir, "src/A.java", "class Saved {}");
    watched.until("src/A.java", Some("Saved"));
    git(&bare, &["branch", "new"]);
    while watched.next_refs().local.len() < 3 {}
}

#[test]
fn two_watchers_on_one_repository_both_tell() {
    let dir = repository("two", &["src/A.java"]);
    let mut one = Watched::start(&dir);
    let mut two = Watched::begin(&dir);
    two.next_refresh();
    write(&dir, "src/A.java", "class Both {}");
    one.until("src/A.java", Some("Both"));
    let mut told = Vec::new();
    while !told.contains(&"src/A.java".to_owned()) {
        told = two.next_refresh();
    }
    assert_eq!(two.class("src/A.java").unwrap(), "Both");
    // The first goes; the second goes on.
    drop(one.watcher.take());
    write(&dir, "src/A.java", "class Second {}");
    two.until("src/A.java", Some("Second"));
}

#[test]
fn a_refresh_reads_everything_again() {
    let dir = repository("refresh", &["src/A.java"]);
    let mut watched = Watched::start(&dir);
    watched.watcher.as_ref().unwrap().refresh();
    assert_eq!(watched.next_refresh(), ["*"]);
    assert!(watched.marker().is_empty());
}

/// Numbers that look random and are the same for the same seed.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(0x9e37_79b9);
        (self.0 >> 33) as usize % n
    }

    fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

/// Whatever happens to the files, and however it falls into bursts, in the end the index holds what a
/// listing of the working tree does.
#[test]
fn random_changes_end_where_a_listing_does() {
    // More, or another run of them: ARCH_LENS_WATCH_ROUNDS=200 ARCH_LENS_WATCH_SEED=7.
    let number = |name: &str| std::env::var(name).ok().map(|n| n.parse::<u64>().unwrap());
    let rounds = number("ARCH_LENS_WATCH_ROUNDS").unwrap_or(12);
    let mut random = Random(number("ARCH_LENS_WATCH_SEED").unwrap_or(1));

    let dir = repository(
        "random",
        &["a/A.java", "b/c/A.java", "b/B.java", "out/A.java"],
    );
    git(&dir, &["branch", "other"]);
    let mut watched = Watched::start(&dir);
    let folders = [
        "a",
        "b",
        "b/c",
        "out",
        "a/out",
        "new",
        "new/deep/er",
        "b/c/d",
    ];
    let names = ["A.java", "B.java", "C.java"];
    let mut done = Vec::new();
    for round in 0..rounds {
        for step in 0..random.below(12) + 1 {
            let (folder, other) = (random.one(&folders), random.one(&folders));
            let file = format!("{folder}/{}", random.one(&names));
            let what = random.below(16);
            done.push(format!("{round}.{step}: {what} {file} {other}"));
            // What cannot be done in this state is not done.
            match what {
                0..=5 => {
                    if std::fs::create_dir_all(dir.join(folder)).is_ok() {
                        let class = format!("class R{round}x{step} {{}}");
                        let _ = std::fs::write(dir.join(&file), class);
                    }
                }
                6 => drop(std::fs::remove_file(dir.join(&file))),
                7 => drop(std::fs::remove_dir_all(dir.join(folder))),
                8 | 9 => drop(std::fs::rename(dir.join(folder), dir.join(other))),
                10 => {
                    let to = format!("{other}/{}", random.one(&names));
                    drop(std::fs::rename(dir.join(&file), dir.join(to)));
                }
                11 => {
                    let rules = random.one(&["out/\n", "", "b/c/\n*.txt\n", "C.java\n"]);
                    write(&dir, ".gitignore", rules);
                }
                12 => drop(std::fs::write(
                    dir.join(folder).join(".gitignore"),
                    "B.java\n",
                )),
                13 => git(&dir, &["add", "-A"]),
                14 => commit_all(&dir),
                _ => git(
                    &dir,
                    &["checkout", "-q", "-f", random.one(&["main", "other"])],
                ),
            }
        }
        // With pauses of some length between the rounds, so that bursts begin anywhere.
        if random.below(3) > 0 {
            watched.marker();
        }
        if round % 4 != 3 && round + 1 != rounds {
            continue;
        }
        watched.marker();
        let listed = watched
            .reader
            .handle()
            .files(&Source::Worktree, &watched.sources());
        let listed = listed.unwrap().entries;
        for entry in &listed {
            let stored = watched.blob(entry.path());
            let trail = &done[done.len().saturating_sub(40)..];
            assert_eq!(stored, Some(entry.id()), "{}: {trail:#?}", entry.path());
        }
        for path in folders
            .iter()
            .flat_map(|f| names.map(|n| format!("{f}/{n}")))
        {
            let is_listed = listed.iter().any(|entry| entry.path() == path);
            let trail = &done[done.len().saturating_sub(40)..];
            assert_eq!(
                watched.blob(&path).is_some(),
                is_listed,
                "{path}: {trail:#?}"
            );
        }
    }
}
