//! The size ceilings on file reads and listings, at a ref and in `WORKTREE`.
//!
//! The ceilings here are small, so the fixtures are too. `read_limits_memory.rs` checks that a
//! refusal does not load what it refuses.

mod support;

use std::path::Path;

use arch_core::git_reader::{
    Error, FileChange, FileEntry, GitReader, Oversized, PathFilter, ReadLimits, ReaderHandle,
    Source,
};
use support::{commit_all, git, init, mktree, tree_bomb, write};

/// What a listing counts for each entry beside its path.
const ENTRY: u64 = 28;

fn open(dir: &Path, limits: ReadLimits) -> ReaderHandle {
    GitReader::open_isolated_with(dir, limits)
        .expect("open the fixture")
        .handle()
}

fn files_up_to(bytes: u64) -> ReadLimits {
    ReadLimits::default().with_file_bytes(bytes)
}

fn listings_up_to(bytes: u64) -> ReadLimits {
    ReadLimits::default().with_listing_bytes(bytes)
}

fn main_ref() -> Source {
    Source::Ref("main".to_owned())
}

fn entry(handle: &ReaderHandle, source: &Source, path: &str) -> FileEntry {
    handle
        .files(source, &PathFilter::all())
        .expect("list the fixture")
        .entries
        .into_iter()
        .find(|e| e.path() == path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
}

/// The parts of a `TooLarge`: what, path, size and limit.
fn too_large<T>(result: Result<T, Error>) -> (Oversized, String, u64, u64) {
    match result {
        Err(Error::TooLarge {
            what,
            path,
            size,
            limit,
        }) => (what, path, size, limit),
        Err(other) => panic!("expected TooLarge, got {other:?}"),
        Ok(_) => panic!("expected TooLarge, but it succeeded"),
    }
}

/// `len` bytes that do not compress, different for each `seed`.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// Leaves only the first 200 bytes of the loose object `id`: enough for its header, not for its
/// content.
fn cut_loose_object(dir: &Path, id: &str) {
    let path = dir.join(".git/objects").join(&id[..2]).join(&id[2..]);
    let bytes = std::fs::read(&path).expect("a loose object");
    assert!(bytes.len() > 400, "{} bytes is too few to cut", bytes.len());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &bytes[..200]).unwrap();
}

/// Packs every object, and checks none stayed loose.
fn pack_everything(dir: &Path) {
    git(dir, &["repack", "-adfq"]);
    git(dir, &["prune-packed"]);
    let count = git(dir, &["count-objects"]);
    assert!(count.starts_with("0 objects"), "{count}");
}

// Files

/// Three files around a ceiling of 1,000 bytes.
fn three_sizes(name: &str) -> std::path::PathBuf {
    let dir = init(name);
    write(&dir, "under.bin", noise(999, 1));
    write(&dir, "at.bin", noise(1000, 2));
    write(&dir, "over.bin", noise(1001, 3));
    commit_all(&dir, "three sizes");
    dir
}

fn check_three_sizes(dir: &Path, source: &Source) {
    let handle = open(dir, files_up_to(1000));
    let read = |path: &str| handle.read(&entry(&handle, source, path));
    assert_eq!(read("under.bin").unwrap().1, noise(999, 1));
    assert_eq!(read("at.bin").unwrap().1, noise(1000, 2));
    let refused = read("over.bin");
    let message = refused.as_ref().unwrap_err().to_string();
    assert_eq!(
        message,
        "\"over.bin\" is 1001 bytes, over the limit of 1000 bytes for one file"
    );
    assert_eq!(
        too_large(refused),
        (Oversized::File, "over.bin".to_owned(), 1001, 1000)
    );
}

#[test]
fn file_at_a_ref_is_read_up_to_the_ceiling() {
    let dir = three_sizes("limits-file-ref");
    check_three_sizes(&dir, &main_ref());
    pack_everything(&dir);
    check_three_sizes(&dir, &main_ref());
}

#[test]
fn file_in_worktree_is_read_up_to_the_ceiling() {
    let dir = three_sizes("limits-file-worktree");
    check_three_sizes(&dir, &Source::Worktree);
}

#[test]
fn file_over_the_ceiling_is_refused_from_its_header() {
    let dir = init("limits-file-header");
    write(&dir, "big.bin", noise(5000, 1));
    commit_all(&dir, "one");
    cut_loose_object(&dir, &git(&dir, &["rev-parse", "main:big.bin"]));

    let handle = open(&dir, files_up_to(1000));
    let refused = handle.read(&entry(&handle, &main_ref(), "big.bin"));
    assert_eq!(
        too_large(refused),
        (Oversized::File, "big.bin".to_owned(), 5000, 1000)
    );
    // Reading the object is what fails without the ceiling.
    let handle = open(&dir, ReadLimits::default());
    let read = handle.read(&entry(&handle, &main_ref(), "big.bin"));
    assert!(matches!(read, Err(Error::Object { .. })), "{read:?}");
}

/// `git verify-pack` lines of objects stored as deltas, by object id: the stored delta's size.
fn deltas(dir: &Path) -> Vec<(String, u64)> {
    let pack = std::fs::read_dir(dir.join(".git/objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "idx"))
        .expect("a pack");
    git(dir, &["verify-pack", "-v", pack.to_str().unwrap()])
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        // id, type, size, size in pack, offset, depth, base
        .filter(|f| f.len() == 7 && f[1] == "blob")
        .map(|f| (f[0].to_owned(), f[2].parse().unwrap()))
        .collect()
}

/// Two versions of `f.bin`, the second stored as a delta on the first. Git tries an object
/// against larger ones of the same name first, and the pack is checked to have done so.
fn delta_on(name: &str, base: &[u8], version: &[u8]) -> std::path::PathBuf {
    let dir = init(name);
    write(&dir, "f.bin", base);
    commit_all(&dir, "the base");
    write(&dir, "f.bin", version);
    commit_all(&dir, "the delta");
    pack_everything(&dir);
    let id = git(&dir, &["rev-parse", "main:f.bin"]);
    let stored = deltas(&dir);
    let delta = stored.iter().find(|(d, _)| *d == id);
    let (_, size) = delta.unwrap_or_else(|| panic!("f.bin is not a delta: {stored:?}"));
    assert!(*size < 100, "{size}");
    dir
}

#[test]
fn delta_object_is_judged_by_its_result_size() {
    let base = noise(9000, 1);
    let dir = delta_on("limits-delta", &base, &base[..8000]);

    let handle = open(&dir, files_up_to(7999));
    assert_eq!(
        too_large(handle.read(&entry(&handle, &main_ref(), "f.bin"))),
        (Oversized::File, "f.bin".to_owned(), 8000, 7999)
    );
    let handle = open(&dir, files_up_to(8000));
    let (_, bytes) = handle
        .read(&entry(&handle, &main_ref(), "f.bin"))
        .expect("at the ceiling");
    assert_eq!(bytes, &base[..8000]);
}

/// A 2 MiB file stored as a delta on a 40 MiB one: its own size is under the default ceiling,
/// but building it would take twice the base.
#[test]
fn small_delta_on_a_huge_base_is_refused() {
    let mut small = vec![0; 2 << 20];
    small.extend_from_slice(b"tail");
    let dir = delta_on("limits-hidden-base", &vec![0; 40 << 20], &small);
    // The repository cannot raise the limit for itself.
    git(&dir, &["config", "gitoxide.objects.allocLimit", "1g"]);

    let isolated = GitReader::open_isolated_with(&dir, ReadLimits::default()).unwrap();
    let discovered = GitReader::discover_with(&dir, ReadLimits::default()).unwrap();
    for handle in [isolated.handle(), discovered.handle()] {
        let read = handle.read(&entry(&handle, &main_ref(), "f.bin"));
        let Err(Error::Object { source }) = &read else {
            panic!("expected Object, got {:?}", read.map(|(id, _)| id));
        };
        assert!(
            format!("{source:?}").contains("too large"),
            "not the allocation limit: {source:?}"
        );
    }
    // A higher ceiling raises the allocation limit with it, and the file reads.
    let handle = open(&dir, files_up_to(40 << 20));
    let (_, bytes) = handle
        .read(&entry(&handle, &main_ref(), "f.bin"))
        .expect("within a raised limit");
    assert!(bytes == small);
}

#[test]
fn oversized_gitattributes_is_refused() {
    let dir = init("limits-gitattributes");
    let comment = |len: usize| format!("#{}\n", "x".repeat(len - 2));
    write(&dir, ".gitattributes", comment(1000));
    let handle = open(&dir, files_up_to(1000));
    assert!(!handle.worktree_filters_active().unwrap());

    write(&dir, ".gitattributes", comment(1001));
    assert_eq!(
        too_large(handle.worktree_filters_active()),
        (Oversized::File, ".gitattributes".to_owned(), 1001, 1000)
    );

    write(&dir, ".gitattributes", "");
    write(&dir, ".git/info/attributes", comment(1001));
    assert_eq!(
        too_large(handle.worktree_filters_active()),
        (
            Oversized::File,
            ".git/info/attributes".to_owned(),
            1001,
            1000
        )
    );
}

#[test]
fn worktree_lists_a_file_over_the_ceiling_with_gits_id() {
    let dir = init("limits-large-listed");
    // Longer than one piece of the streamed hash, and not a whole number of them.
    write(&dir, "video.bin", noise(200_001, 1));
    write(&dir, "small.txt", "small\n");
    let git_id = git(&dir, &["hash-object", "video.bin"]);

    let handle = open(&dir, files_up_to(1000));
    let listed = handle.files(&Source::Worktree, &PathFilter::all()).unwrap();
    let paths: Vec<&str> = listed.entries.iter().map(|e| e.path()).collect();
    assert_eq!(paths, ["small.txt", "video.bin"]);
    assert_eq!(listed.entries[1].id().to_string(), git_id);
    assert_eq!(
        too_large(handle.read(&listed.entries[1])),
        (Oversized::File, "video.bin".to_owned(), 200_001, 1000)
    );
}

// Listings

/// Just enough passes, one byte less is refused as a whole listing.
fn check_listing_ceiling(dir: &Path, source: &Source, count: u64) {
    let all = PathFilter::all();
    let listed = open(dir, listings_up_to(count)).files(source, &all);
    assert!(listed.is_ok(), "{listed:?}");
    let refused = open(dir, listings_up_to(count - 1)).files(source, &all);
    let message = refused.as_ref().unwrap_err().to_string();
    assert_eq!(
        message,
        format!(
            "the listing of the repository is at least {count} bytes, over the limit of {} bytes \
             for a whole listing",
            count - 1
        )
    );
    assert_eq!(
        too_large(refused),
        (Oversized::Listing, String::new(), count, count - 1)
    );
    // The filter does not make a listing smaller: the whole source is walked either way.
    let one = PathFilter::new(&["a.txt"], &[]).unwrap();
    too_large(open(dir, listings_up_to(count - 1)).files(source, &one));
}

#[test]
fn listing_at_a_ref_is_refused_just_over_the_ceiling() {
    let dir = init("limits-listing-ref");
    write(&dir, "a.txt", "a");
    write(&dir, "b.txt", "b");
    commit_all(&dir, "two files");
    check_listing_ceiling(&dir, &main_ref(), 2 * (5 + ENTRY));

    // Each directory is an entry too, and every path counts in full.
    write(&dir, "d/e/c.txt", "c");
    commit_all(&dir, "a directory");
    let count = 2 * (5 + ENTRY) + (1 + ENTRY) + (3 + ENTRY) + (9 + ENTRY);
    check_listing_ceiling(&dir, &main_ref(), count);
}

#[test]
fn listing_in_worktree_is_refused_just_over_the_ceiling() {
    let dir = init("limits-listing-worktree");
    write(&dir, "a.txt", "a");
    commit_all(&dir, "one file");
    write(&dir, "d/b.txt", "untracked");
    check_listing_ceiling(&dir, &Source::Worktree, (5 + ENTRY) + (7 + ENTRY));
}

/// The count stops the listing before it opens any file.
#[cfg(unix)]
#[test]
fn listing_in_worktree_counts_before_it_hashes() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = init("limits-listing-worktree-order");
    write(&dir, "a.txt", "a");
    write(&dir, "b.txt", "b");
    let locked = dir.join("a.txt");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads a mode-000 file anyway; there is nothing to prove there.
    let unreadable = std::fs::read(&locked).is_err();
    let all = PathFilter::all();
    let refused = open(&dir, listings_up_to(40)).files(&Source::Worktree, &all);
    let hashed = open(&dir, ReadLimits::default()).files(&Source::Worktree, &all);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    too_large(refused);
    if unreadable {
        assert!(matches!(hashed, Err(Error::Io { .. })), "{hashed:?}");
    }
}

#[test]
fn nested_tree_over_the_ceiling_is_refused_from_its_header() {
    let dir = init("limits-nested-tree");
    for i in 0..100 {
        write(&dir, &format!("d/{i:03}.txt"), i.to_string());
    }
    commit_all(&dir, "a full directory");
    let tree = git(&dir, &["rev-parse", "main:d"]);
    cut_loose_object(&dir, &tree);

    let all = PathFilter::all();
    let refused = open(&dir, listings_up_to(1000)).files(&main_ref(), &all);
    // The entry for `d`, then its tree.
    let size = (1 + ENTRY) + 100 * (7 + ENTRY);
    assert_eq!(
        too_large(refused),
        (Oversized::Listing, String::new(), size, 1000)
    );
    let loaded = open(&dir, ReadLimits::default()).files(&main_ref(), &all);
    assert!(matches!(loaded, Err(Error::Object { .. })), "{loaded:?}");
}

#[test]
fn a_directory_over_its_own_ceiling_still_lists_with_the_whole_tree() {
    let dir = init("limits-full-directory");
    for i in 0..20 {
        write(&dir, &format!("d/{i:02}.txt"), i.to_string());
    }
    commit_all(&dir, "a full directory");
    let handle = open(&dir, ReadLimits::default().with_directory_bytes(100));
    for source in [main_ref(), Source::Worktree] {
        let listed = handle.files(&source, &PathFilter::all()).unwrap();
        assert_eq!(listed.entries.len(), 20);
    }
}

#[test]
fn listing_stops_on_a_tree_that_repeats_itself() {
    let dir = init("limits-tree-bomb");
    let empty = mktree(&dir, "");
    write(&dir, "f", "f");
    let blob = git(&dir, &["hash-object", "-w", "f"]);
    let file = mktree(&dir, &format!("100644 blob {blob}\tf\n"));
    for (bottom, levels) in [(empty, 5), (file, 4)] {
        let tree = tree_bomb(&dir, &bottom, levels);
        let commit = git(&dir, &["commit-tree", "-m", "bomb", &tree]);
        let source = Source::Commit(commit.parse().unwrap());
        // 10,000 entries on the last level alone, at 28 bytes and more each.
        let limit = 200_000;
        let refused = open(&dir, listings_up_to(limit)).files(&source, &PathFilter::all());
        let (what, path, size, at) = too_large(refused);
        assert_eq!((what, path.as_str(), at), (Oversized::Listing, "", limit));
        // It stopped at the first entry past the ceiling.
        assert!(size > limit && size < limit + 100, "{size}");
    }
}

#[test]
fn changed_files_have_the_listing_ceiling() {
    let dir = init("limits-changed");
    write(&dir, "same.txt", "same");
    write(&dir, "gone/a.txt", "a");
    let base = Source::Commit(commit_all(&dir, "base").parse().unwrap());
    std::fs::remove_dir_all(dir.join("gone")).unwrap();
    write(&dir, "new/b.txt", "b");
    let head = Source::Commit(commit_all(&dir, "head").parse().unwrap());

    // `same.txt` is in neither count.
    let count = (4 + ENTRY) + (10 + ENTRY) + (3 + ENTRY) + (9 + ENTRY);
    let changed = |limit: u64| {
        open(&dir, listings_up_to(limit)).changed_files(&base, &head, &PathFilter::all())
    };
    assert_eq!(changed(count).unwrap().changes.len(), 2);
    assert_eq!(
        too_large(changed(count - 1)),
        (Oversized::Listing, String::new(), count, count - 1)
    );
}

/// Both versions of a changed directory are loaded whole, but the part that is the same is not
/// counted as listed, so the changes pass at a ceiling that is too low to list either commit.
#[test]
fn changed_files_do_not_count_the_unchanged_part_of_a_directory() {
    let dir = init("limits-changed-wide");
    for d in ["a", "b", "c"] {
        for i in 0..100 {
            write(&dir, &format!("{d}/{i:03}.txt"), i.to_string());
        }
    }
    let base = Source::Commit(commit_all(&dir, "base").parse().unwrap());
    for d in ["a", "b", "c"] {
        write(&dir, &format!("{d}/000.txt"), "changed");
    }
    let head = Source::Commit(commit_all(&dir, "head").parse().unwrap());

    let one_directory = 100 * (7 + ENTRY);
    let changed = |limit: u64| {
        open(&dir, listings_up_to(limit)).changed_files(&base, &head, &PathFilter::all())
    };
    // What one side loads, 10,500 bytes, fits; its listing, 11,187, does not.
    let ceiling = 10_600;
    too_large(open(&dir, listings_up_to(ceiling)).files(&base, &PathFilter::all()));
    let changes = changed(ceiling).unwrap().changes;
    let paths: Vec<&str> = changes.iter().map(FileChange::path).collect();
    assert_eq!(paths, ["a/000.txt", "b/000.txt", "c/000.txt"]);
    // A directory over the whole ceiling is not loaded.
    assert_eq!(
        too_large(changed(one_directory - 1)),
        (
            Oversized::Listing,
            "a".to_owned(),
            one_directory,
            one_directory - 1
        )
    );
}

/// Two commits whose root holds each of `pairs` as a directory, one version a side.
fn commits_of_pairs(dir: &Path, pairs: &[(String, String)]) -> [Source; 2] {
    let commit = |trees: Vec<&String>| {
        let lines: String = trees
            .iter()
            .enumerate()
            .map(|(i, tree)| format!("040000 tree {tree}\td{i:03}\n"))
            .collect();
        let root = mktree(dir, &lines);
        let id = git(dir, &["commit-tree", "-m", "pairs", &root]);
        Source::Commit(id.parse().unwrap())
    };
    [
        commit(pairs.iter().map(|p| &p.0).collect()),
        commit(pairs.iter().map(|p| &p.1).collect()),
    ]
}

/// A directory loaded again counts again, and so does each of many different ones, although
/// each fits and next to nothing in them differs.
#[test]
fn changed_files_stop_when_directories_are_loaded_again() {
    let dir = init("limits-loaded-again");
    write(&dir, "f", "f");
    let blob = git(&dir, &["hash-object", "-w", "f"]);
    // 100 files that are the same, and `extra` that are not.
    let tree = |extra: &[String]| {
        let mut lines: String = (0..100)
            .map(|i| format!("100644 blob {blob}\t{i:03}\n"))
            .collect();
        for name in extra {
            lines.push_str(&format!("100644 blob {blob}\t{name}\n"));
        }
        mktree(&dir, &lines)
    };
    let same = 100 * (3 + ENTRY);
    // The old side is one entry smaller, so the new one is the one reported.
    let new_size = same + 2 * (3 + ENTRY);
    let pair = |i: usize| {
        (
            tree(&[format!("x{i:02}")]),
            tree(&[format!("y{i:02}"), format!("z{i:02}")]),
        )
    };
    let one_pair = vec![pair(0); 40];
    let many_pairs: Vec<_> = (0..40).map(pair).collect();
    for pairs in [one_pair, many_pairs] {
        let [base, head] = commits_of_pairs(&dir, &pairs);
        let changed = |from: &Source, to: &Source, limit: u64| {
            open(&dir, listings_up_to(limit)).changed_files(from, to, &PathFilter::all())
        };
        let limit = 10 * new_size;
        let refused = (Oversized::Listing, String::new(), 11 * new_size, limit);
        // Either side can be the one that passes it.
        assert_eq!(too_large(changed(&base, &head, limit)), refused);
        assert_eq!(too_large(changed(&head, &base, limit)), refused);

        let all = 40 * new_size;
        assert_eq!(changed(&base, &head, all).unwrap().changes.len(), 120);
        assert_eq!(
            too_large(changed(&base, &head, all - 1)),
            (Oversized::Listing, String::new(), all, all - 1)
        );
    }
}

/// Looking for a tree that is not there is slow, so the first one stops the walk: it does not go
/// on to the ceiling, however many others the directory names.
#[test]
fn a_missing_directory_stops_the_walk_at_once() {
    let dir = init("limits-missing-directory");
    write(&dir, "f", "f");
    let blob = git(&dir, &["hash-object", "-w", "f"]);
    let tree = |name: &str| mktree(&dir, &format!("100644 blob {blob}\t{name}\n"));
    let pair = (tree("old"), tree("new"));
    let [base, head] = commits_of_pairs(&dir, &vec![pair.clone(); 100]);
    for id in [&pair.0, &pair.1] {
        let object = dir.join(".git/objects").join(&id[..2]).join(&id[2..]);
        std::fs::remove_file(object).unwrap();
    }

    // The root is 3,100 bytes, which fits. Its 100 names count 3,200, which do not.
    let handle = open(&dir, listings_up_to(3_150));
    let all = PathFilter::all();
    let changed = handle.changed_files(&base, &head, &all);
    assert!(matches!(changed, Err(Error::Object { .. })), "{changed:?}");
    let listed = handle.files(&base, &all);
    assert!(matches!(listed, Err(Error::Object { .. })), "{listed:?}");
}

/// The ceiling on what is loaded refuses no two commits that can each be listed.
#[test]
fn two_commits_that_list_can_be_compared() {
    let dir = init("limits-both-list");
    let tree = |content: &str| {
        // Short names, so that what an entry counts is as close to its size as it gets.
        for d in ["a", "b", "c"] {
            for i in 0..50 {
                write(&dir, &format!("{d}/{i:02}"), i.to_string());
                write(&dir, &format!("{d}/s/{i:02}"), i.to_string());
            }
            write(&dir, &format!("{d}/s/00"), content);
        }
        Source::Commit(commit_all(&dir, content).parse().unwrap())
    };
    let (base, head) = (tree("one"), tree("two"));
    let count = 3 * ((1 + ENTRY) + 50 * (4 + ENTRY) + (3 + ENTRY) + 50 * (6 + ENTRY));

    let at = open(&dir, listings_up_to(count));
    let under = open(&dir, listings_up_to(count - 1));
    let all = PathFilter::all();
    for commit in [&base, &head] {
        assert_eq!(at.files(commit, &all).unwrap().entries.len(), 300);
        too_large(under.files(commit, &all));
    }
    let changes = at.changed_files(&base, &head, &all).unwrap().changes;
    let paths: Vec<&str> = changes.iter().map(FileChange::path).collect();
    assert_eq!(paths, ["a/s/00", "b/s/00", "c/s/00"]);
}

#[test]
fn oversized_tracked_gitignore_is_refused_before_the_walk() {
    const MAX: u64 = 1 << 20;
    let comment = |len: u64| format!("#{}\n", "x".repeat(len as usize - 2));
    let refused = |dir: &Path| {
        let listed = open(dir, ReadLimits::default()).files(&Source::Worktree, &PathFilter::all());
        too_large(listed)
    };

    let dir = init("limits-gitignore");
    write(&dir, "a.txt", "a");
    write(&dir, "sub/.gitignore", comment(MAX));
    commit_all(&dir, "at the ceiling");
    let list = || open(&dir, ReadLimits::default()).files(&Source::Worktree, &PathFilter::all());
    assert_eq!(list().unwrap().entries.len(), 2);

    write(&dir, "sub/.gitignore", comment(MAX + 1));
    let expected = |path: &str| (Oversized::File, path.to_owned(), MAX + 1, MAX);
    assert_eq!(refused(&dir), expected("sub/.gitignore"));
    // Every call that walks the whole working tree is covered; a lookup, only below it.
    let handle = open(&dir, ReadLimits::default());
    too_large(handle.worktree_filters_active());
    write(&dir, "sub/b.txt", "b");
    assert!(handle.worktree_entry("a.txt").unwrap().is_some());
    assert_eq!(
        too_large(handle.worktree_entry("sub/b.txt")),
        expected("sub/.gitignore")
    );
    std::fs::remove_file(dir.join("sub/b.txt")).unwrap();
    // A ref listing does not read it.
    assert!(handle.files(&main_ref(), &PathFilter::all()).is_ok());

    // An untracked one is the user's own file.
    git(&dir, &["rm", "-q", "--cached", "sub/.gitignore"]);
    assert_eq!(list().unwrap().entries.len(), 2);

    // Where file names ignore case, git and gix read this one as `.gitignore`.
    let dir = init("limits-gitignore-case");
    write(&dir, ".GitIgnore", comment(MAX + 1));
    commit_all(&dir, "another spelling");
    assert_eq!(refused(&dir), expected(".GitIgnore"));

    // Left out by a sparse checkout, it is read from the repository instead.
    let dir = init("limits-gitignore-sparse");
    write(&dir, ".gitignore", comment(MAX + 1));
    commit_all(&dir, "sparse");
    git(&dir, &["update-index", "--skip-worktree", ".gitignore"]);
    std::fs::remove_file(dir.join(".gitignore")).unwrap();
    assert_eq!(refused(&dir), expected(".gitignore"));
}

/// A `.gitignore` one byte over the ceiling, whose one rule is `*.tmp`.
fn oversized_ignoring_tmp() -> Vec<u8> {
    let mut content = b"*.tmp\n#".to_vec();
    content.resize((1 << 20) + 1, b'x');
    content
}

/// The path a lookup of `path` refuses, for its size.
fn refused_lookup(dir: &Path, path: &str) -> String {
    let looked_up = open(dir, ReadLimits::default()).worktree_entry(path);
    let (what, refused, size, limit) = too_large(looked_up);
    assert_eq!(
        (what, size, limit),
        (Oversized::File, (1 << 20) + 1, 1 << 20)
    );
    refused
}

#[test]
fn a_lookup_is_refused_below_an_oversized_gitignore() {
    // In the root, and two folders up. A tracked path is refused as an untracked one is.
    let dir = init("limits-lookup-above");
    write(&dir, "a/b/c/tracked.txt", "t");
    write(&dir, "beside/tracked.txt", "t");
    for at in [".gitignore", "a/.gitignore"] {
        write(&dir, at, oversized_ignoring_tmp());
        commit_all(&dir, at);
        write(&dir, "a/b/c/new.txt", "n");
        for path in ["a/b/c/tracked.txt", "a/b/c/new.txt"] {
            assert_eq!(refused_lookup(&dir, path), at);
        }
        for path in ["a/b/c/new.txt", at] {
            std::fs::remove_file(dir.join(path)).unwrap();
        }
        commit_all(&dir, "without it");
    }

    // One that is not tracked is the user's own, and its rules apply.
    write(&dir, "a/.gitignore", oversized_ignoring_tmp());
    write(&dir, "a/b/c/new.txt", "n");
    write(&dir, "a/b/c/new.tmp", "n");
    let handle = open(&dir, ReadLimits::default());
    let looked_up = |path: &str| handle.worktree_entry(path).unwrap();
    assert!(looked_up("a/b/c/new.txt").is_some());
    assert_eq!(looked_up("a/b/c/new.tmp"), None);

    // It stays so beside a tracked one of the same size, which refuses only what is below it.
    write(&dir, "beside/.gitignore", oversized_ignoring_tmp());
    git(&dir, &["add", "beside/.gitignore"]);
    let handle = open(&dir, ReadLimits::default());
    assert!(handle.worktree_entry("a/b/c/new.txt").unwrap().is_some());
    assert_eq!(
        refused_lookup(&dir, "beside/tracked.txt"),
        "beside/.gitignore"
    );

    // Deleted, it has no rules left to read.
    std::fs::remove_file(dir.join("beside/.gitignore")).unwrap();
    let handle = open(&dir, ReadLimits::default());
    assert!(
        handle
            .worktree_entry("beside/tracked.txt")
            .unwrap()
            .is_some()
    );

    // Left out by a sparse checkout, it is read from the repository instead.
    git(
        &dir,
        &["update-index", "--skip-worktree", "beside/.gitignore"],
    );
    assert_eq!(
        refused_lookup(&dir, "beside/tracked.txt"),
        "beside/.gitignore"
    );
    let handle = open(&dir, ReadLimits::default());
    assert!(handle.worktree_entry("a/b/c/new.txt").unwrap().is_some());
}

/// Only the files looked up count towards the ceiling of a listing, not those beside them.
#[test]
fn a_lookup_does_not_count_what_is_beside_it() {
    let dir = init("limits-lookup-beside");
    for i in 0..100 {
        write(&dir, &format!("beside{i:03}.txt"), "b");
    }
    let handle = open(&dir, ReadLimits::default().with_listing_bytes(64));
    assert!(handle.worktree_entry("beside007.txt").unwrap().is_some());
}

/// git and editors save a file by renaming a new one over it. A lookup at that moment must not
/// take a tracked `.gitignore` for the user's own.
#[test]
fn a_gitignore_replaced_during_a_lookup_is_still_refused() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // On macOS `Z` is the folder `z` too.
    let folders: &[&str] = if cfg!(target_os = "macos") {
        &["z", "Z"]
    } else {
        &["z"]
    };
    let dir = init("limits-lookup-replaced");
    // Looked at before the one in `z`, which gives the replacement time to happen.
    for i in 0..50 {
        write(&dir, &format!("a{i}/.gitignore"), "*.tmp\n");
    }
    write(&dir, "z/.gitignore", oversized_ignoring_tmp());
    commit_all(&dir, "one");
    write(&dir, "z/new.txt", "n");

    let handle = open(&dir, ReadLimits::default());
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                write(&dir, ".git/new", oversized_ignoring_tmp());
                std::fs::rename(dir.join(".git/new"), dir.join("z/.gitignore")).unwrap();
            }
        });
        let passed = (0..200)
            .flat_map(|_| folders)
            .filter(|folder| {
                let looked_up = handle.worktree_entry(&format!("{folder}/new.txt"));
                !matches!(looked_up, Err(Error::TooLarge { .. }))
            })
            .count();
        done.store(true, Ordering::Relaxed);
        assert_eq!(passed, 0);
    });
}

/// Records `dir`'s file at `on_disk` in the index under the name `tracked_as`, as a commit made
/// on another machine can.
#[cfg(target_os = "macos")]
fn track_as(dir: &Path, on_disk: &str, tracked_as: &str) {
    let id = git(dir, &["hash-object", "-w", on_disk]);
    let entry = format!("100644,{id},{tracked_as}");
    let as_written = "core.precomposeUnicode=false";
    git(
        dir,
        &[
            "-c",
            as_written,
            "update-index",
            "--add",
            "--cacheinfo",
            &entry,
        ],
    );
    let listed = git(dir, &["-c", as_written, "ls-files", "-z"]);
    assert!(listed.contains(tracked_as), "{listed:?}");
}

/// On a disk where two spellings name one folder, the index can hold either.
#[cfg(target_os = "macos")]
#[test]
fn a_folder_spelled_another_way_is_still_checked() {
    for (name, tracked, on_disk) in [
        ("decomposed", "e\u{301}/.gitignore", "\u{e9}/.gitignore"),
        ("capital", "\u{c9}/.gitignore", "\u{e9}/.gitignore"),
        ("ascii", "Sub/.GitIgnore", "sub/.gitignore"),
    ] {
        let dir = init(&format!("limits-lookup-{name}"));
        write(&dir, on_disk, oversized_ignoring_tmp());
        track_as(&dir, on_disk, tracked);
        let beside = on_disk.replace(".gitignore", "a.tmp");
        write(&dir, &beside, "a");
        assert_eq!(refused_lookup(&dir, &beside), tracked);
    }

    // The same for one that a sparse checkout leaves out.
    let dir = init("limits-lookup-left-out");
    write(&dir, "Sub/.gitignore", oversized_ignoring_tmp());
    commit_all(&dir, "capital");
    git(&dir, &["update-index", "--skip-worktree", "Sub/.gitignore"]);
    std::fs::remove_file(dir.join("Sub/.gitignore")).unwrap();
    write(&dir, "Sub/new.txt", "n");
    assert_eq!(refused_lookup(&dir, "sub/new.txt"), "Sub/.gitignore");
}

/// An unreadable `.gitignore` does not fail the lookup of a tracked file beside it.
#[cfg(unix)]
#[test]
fn a_lookup_passes_over_an_unreadable_gitignore() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = init("limits-lookup-unreadable");
    write(&dir, "sub/.gitignore", "*.tmp\n");
    write(&dir, "sub/a.txt", "a");
    commit_all(&dir, "one");
    let locked = dir.join("sub/.gitignore");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it anyway; there is nothing to prove there.
    let unreadable = std::fs::read(&locked).is_err();
    let looked_up = open(&dir, ReadLimits::default()).worktree_entry("sub/a.txt");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    if unreadable {
        assert!(looked_up.unwrap().is_some());
    }
}

/// A `.gitignore` that cannot be opened, or is in a directory that cannot be, changes nothing
/// for the files that can.
#[cfg(unix)]
#[test]
fn unreadable_gitignore_does_not_fail_the_walk() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = init("limits-gitignore-unreadable");
    write(&dir, "a.txt", "a");
    write(&dir, "data/.gitignore", "*\n!.gitignore\n");
    commit_all(&dir, "a kept directory");
    let locked = dir.join("data");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root opens it anyway; there is nothing to prove there.
    let unreadable = std::fs::read_dir(&locked).is_err();
    let handle = open(&dir, ReadLimits::default());
    let listed = handle.files(&Source::Worktree, &PathFilter::all());
    let one = handle.worktree_entry("a.txt");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if unreadable {
        let listed = listed.unwrap().entries;
        let paths: Vec<&str> = listed.iter().map(FileEntry::path).collect();
        assert_eq!(paths, ["a.txt"]);
        assert!(one.unwrap().is_some());
    }
}

/// The `.git` file of a linked worktree is read to 64 KiB, as much as gix accepts.
#[test]
fn git_file_is_read_up_to_64_kib() {
    let dir = init("limits-git-file");
    write(&dir, "a.txt", "a");
    commit_all(&dir, "one");
    git(&dir, &["worktree", "add", "-q", "linked", "-b", "linked"]);
    let linked = dir.join("linked");
    let reader = GitReader::open_isolated(&linked).unwrap();
    assert!(reader.handle().worktree_entry("a.txt").unwrap().is_some());

    let pointer = std::fs::read_to_string(linked.join(".git")).unwrap();
    // Opened through the git directory, so gix itself does not read the file.
    let git_dir = pointer.trim().strip_prefix("gitdir: ").unwrap().to_owned();
    let opened = || GitReader::open_isolated(&git_dir).unwrap().handle();
    let has_worktree = |pad: usize| {
        std::fs::write(linked.join(".git"), " ".repeat(pad) + &pointer).unwrap();
        opened().worktree_entry("a.txt").is_ok()
    };
    assert!(has_worktree(1000));
    assert!(!has_worktree(64 << 10));
}

/// A directory name that is not UTF-8 does not hide its `.gitignore`. Only Linux file systems
/// take such a name.
#[cfg(target_os = "linux")]
#[test]
fn oversized_gitignore_under_a_non_utf8_directory_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;

    let dir = init("limits-gitignore-bytes");
    let sub = dir.join(std::ffi::OsStr::from_bytes(b"d\xff"));
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join(".gitignore"), vec![b'#'; (1 << 20) + 1]).unwrap();
    commit_all(&dir, "bytes");
    let listed = open(&dir, ReadLimits::default()).files(&Source::Worktree, &PathFilter::all());
    let (what, path, size, limit) = too_large(listed);
    assert_eq!(
        (what, size, limit),
        (Oversized::File, (1 << 20) + 1, 1 << 20)
    );
    assert_eq!(path, "d\u{fffd}/.gitignore");
}
