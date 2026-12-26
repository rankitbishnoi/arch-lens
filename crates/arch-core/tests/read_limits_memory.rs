//! What a refusal costs: the reader does not load what it refuses, and a large file in the
//! working tree is hashed without holding it.
//!
//! Its own binary with a single test, because the allocator that counts is process-wide.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use arch_core::git_reader::{Error, GitReader, PathFilter, ReadLimits, Source};
use support::{commit_all, git, init, mktree, tree_bomb, write};

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), SeqCst) + layout.size();
        PEAK.fetch_max(now, SeqCst);
        // SAFETY: the caller's layout, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), SeqCst);
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: usize = 1 << 20;

/// Runs `work` and returns its result with the most it held at once, in bytes.
fn peak<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = NOW.load(SeqCst);
    PEAK.store(before, SeqCst);
    let out = work();
    (out, PEAK.load(SeqCst) - before)
}

#[test]
fn refusals_and_large_files_stay_small() {
    let dir = init("limits-memory");
    write(&dir, "big.bin", vec![0; 8 * MIB]);
    commit_all(&dir, "a file over the ceiling");
    write(&dir, "video.bin", vec![0; 32 * MIB]);
    let video = git(&dir, &["hash-object", "video.bin"]);
    // A million directories, described by seven objects.
    let tree = tree_bomb(&dir, &mktree(&dir, ""), 6);
    let bomb = git(&dir, &["commit-tree", "-m", "bomb", &tree]);

    let all = PathFilter::all();
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let main = Source::Ref("main".to_owned());

    let at_ref = handle.files(&main, &all).unwrap().entries.remove(0);
    let (read, held) = peak(|| handle.read(&at_ref));
    assert!(matches!(read, Err(Error::TooLarge { .. })), "{read:?}");
    assert!(held < MIB, "a refused read at a ref held {held} bytes");

    let (listed, held) = peak(|| handle.files(&Source::Worktree, &all).unwrap());
    assert_eq!(listed.entries.len(), 2);
    assert_eq!(listed.entries[1].id().to_string(), video);
    assert!(held < MIB, "a listing with a large file held {held} bytes");

    let (read, held) = peak(|| handle.read(&listed.entries[0]));
    assert!(matches!(read, Err(Error::TooLarge { .. })), "{read:?}");
    assert!(held < MIB, "a refused read in WORKTREE held {held} bytes");

    // gix reads a `.gitignore` once there is an untracked file to match, and keeps far more than
    // its size.
    write(&dir, ".gitignore", "a\n".repeat(MIB / 2 + 1));
    git(&dir, &["add", ".gitignore"]);
    let (listed, held) = peak(|| handle.files(&Source::Worktree, &all));
    assert!(matches!(listed, Err(Error::TooLarge { .. })), "{listed:?}");
    assert!(held < MIB, "a refused .gitignore held {held} bytes");

    // Nor for a lookup beside it, which gix by itself would take into every folder for a name
    // with a wildcard.
    std::fs::rename(dir.join(".gitignore"), dir.join("rules")).unwrap();
    write(
        &dir,
        "sub/.gitignore",
        std::fs::read(dir.join("rules")).unwrap(),
    );
    git(&dir, &["add", "-A"]);
    write(&dir, "sub/new.txt", "n");
    write(&dir, "*.txt", "n");
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let (looked_up, held) = peak(|| handle.worktree_entry("*.txt"));
    assert!(looked_up.unwrap().is_some());
    assert!(
        held < MIB,
        "a lookup beside a large .gitignore held {held} bytes"
    );

    let limits = ReadLimits::default().with_listing_bytes(64 << 10);
    let handle = GitReader::open_isolated_with(&dir, limits)
        .unwrap()
        .handle();
    let bomb = Source::Commit(bomb.parse().unwrap());
    let (listed, held) = peak(|| handle.files(&bomb, &all));
    assert!(matches!(listed, Err(Error::TooLarge { .. })), "{listed:?}");
    assert!(held < MIB, "a refused listing held {held} bytes");
}
