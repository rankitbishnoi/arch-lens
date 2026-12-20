//! What indexing holds in memory: results are written as they come, so neither the peak nor
//! what stays after a run grows with the number of definitions in the repository; only the
//! per-path listing does.
//!
//! Its own binary with a single test, because the allocator that counts is process-wide.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use arch_core::git_reader::PathFilter;
use arch_core::index::Index;
use support::index::{branch, folder, open, registry};
use support::{commit_all, init, write};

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

const KIB: usize = 1 << 10;
const MIB: i64 = 1 << 20;

/// What one cold index of `files` files of 50 definitions each cost: the most Rust memory held
/// at once, what the index still held after it, what the index and the caller's reader handle
/// held together, and SQLite's own high-water mark.
fn cold_index(files: usize) -> (usize, usize, usize, i64) {
    let name = format!("memory-{files}");
    let dir = init(&name);
    for f in 0..files {
        let mut text = format!("type t:p{f}.Svc Svc{f} pub 60\n");
        for i in 0..49 {
            // On line i + 1, inside its type's lines 0..60.
            text.push_str(&format!(
                "fn t:p{f}.Svc#method{i}(int) method{i} pub {} method{i}(int) parent=t:p{f}.Svc\n",
                i + 2
            ));
        }
        write(&dir, &format!("src/m{:02}/F{f:05}.toy", f % 64), text);
    }
    commit_all(&dir, "base");
    let handle = open(&dir);
    let registry = registry();
    let at = folder(&name);
    let mut idx = Index::open(&at).unwrap();
    // SAFETY: plain calls into SQLite's memory statistics.
    unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) };
    let before = NOW.load(SeqCst);
    PEAK.store(before, SeqCst);
    let report = idx
        .index_source(&handle, &branch("main"), &PathFilter::all(), &registry)
        .unwrap();
    let peak = PEAK.load(SeqCst) - before;
    let held = NOW.load(SeqCst).saturating_sub(before);
    // SAFETY: as above.
    let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) };
    assert_eq!(report.parsed, files);
    drop(idx);
    // What is left belongs to the reader handle: its object cache, at most 512 KiB.
    let index_held = held.saturating_sub(NOW.load(SeqCst).saturating_sub(before));
    let defs: i64 = support::index::raw(&at)
        .query_row("SELECT count(*) FROM defs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(defs, files as i64 * 50, "every definition is stored");
    (peak, index_held, held, sqlite)
}

#[test]
fn memory_does_not_grow_with_the_repository() {
    let (small_peak, small_index, small_held, small_sqlite) = cold_index(2000);
    let (large_peak, large_index, large_held, large_sqlite) = cold_index(8000);
    println!(
        "2k files: peak {} KiB, index held {} KiB, with the reader {} KiB, SQLite {} KiB; \
         8k files: peak {} KiB, index held {} KiB, with the reader {} KiB, SQLite {} KiB",
        small_peak / KIB,
        small_index / KIB,
        small_held / KIB,
        small_sqlite / 1024,
        large_peak / KIB,
        large_index / KIB,
        large_held / KIB,
        large_sqlite / 1024
    );
    // Nothing the index keeps after a run grows with the repository.
    assert!(
        large_index.saturating_sub(small_index) <= 256 * KIB,
        "the index held {small_index} then {large_index} bytes after the run"
    );
    // The reader's object cache fills up to its 512 KiB as more trees are read.
    assert!(
        large_held <= 256 * KIB + 512 * KIB,
        "{large_held} bytes held after the run"
    );
    // The peak grows only by the per-path listing: well under the ~10 KiB a file's 50
    // definitions would add if results were held.
    let per_file = large_peak.saturating_sub(small_peak) / 6000;
    assert!(
        per_file <= KIB,
        "{per_file} bytes more per file at the peak"
    );
    // SQLite's own memory: the 32 MiB page cache while indexing plus its working memory. It
    // levels off at 40.0 MiB from 8k files up (32k measured), a little over 32 + 8 MiB.
    for sqlite in [small_sqlite, large_sqlite] {
        assert!(sqlite <= 48 * MIB, "SQLite held {} KiB", sqlite / 1024);
    }
}
