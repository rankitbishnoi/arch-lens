//! A `.gitignore` over 1 MiB that comes with another branch is not read, whatever git is doing.
//!
//! Its own binary with a single test, because the allocator that counts is process-wide.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use arch_cli::watcher::{Event, Failure};
use support::{Watched, commit_all, git, repository, write};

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

#[test]
fn an_oversized_gitignore_is_never_read() {
    let dir = repository("oversized", &["src/A.java", "big/B.java"]);
    for n in 0..500 {
        write(&dir, &format!("src/p{}/C{n}.java", n / 10), "class Main {}");
    }
    commit_all(&dir);
    git(&dir, &["switch", "-q", "-c", "other"]);
    for n in 0..500 {
        write(
            &dir,
            &format!("src/p{}/C{n}.java", n / 10),
            "class Other {}",
        );
    }
    write(&dir, "big/.gitignore", &"a\n".repeat(4 * MIB));
    commit_all(&dir);
    git(&dir, &["switch", "-q", "main"]);

    let mut watched = Watched::start(&dir);
    let before = NOW.load(SeqCst);
    PEAK.store(before, SeqCst);
    for round in 0..4 {
        git(&dir, &["switch", "-q", "other"]);
        // The caller is told that this branch cannot be listed.
        loop {
            match watched.next() {
                Event::Failed(Failure::Reading(error)) => {
                    assert!(error.to_string().contains("big/.gitignore"), "{error}");
                    break;
                }
                Event::Refreshed { .. } | Event::RefsChanged(_) => {}
                other => panic!("round {round}: {other:?}"),
            }
        }
        git(&dir, &["switch", "-q", "main"]);
        watched.next_refresh();
        watched.until("src/p49/C499.java", Some("Main"));
    }
    // gix would hold about 47 times the size of the file.
    let held = PEAK.load(SeqCst) - before;
    println!("held at most {held} bytes");
    assert!(held < 6 * MIB, "held {held} bytes");
}
