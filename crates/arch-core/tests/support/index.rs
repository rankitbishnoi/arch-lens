//! Helpers for the index tests: a fresh index folder per test, the toy registry, and a raw
//! connection to the live generation for checks and deliberate damage.

use std::path::{Path, PathBuf};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, ReaderHandle, Source};
use arch_core::index::{Index, IndexReport};

use super::toy::{OTHER, TOY};

/// A path for one test's index folder, removed first and not created.
pub fn folder(name: &str) -> PathBuf {
    let dir = super::root().join("index-folders").join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("wipe the old index folder");
    }
    dir
}

/// The toy pack and the second toy pack.
pub fn registry() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(TOY)).unwrap();
    registry.register(Box::new(OTHER)).unwrap();
    registry
}

pub fn open(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the fixture")
        .handle()
}

pub fn branch(name: &str) -> Source {
    Source::Ref(name.to_owned())
}

/// Indexes `source` with `registry` and every path.
pub fn index_with(
    index: &mut Index,
    handle: &ReaderHandle,
    source: &Source,
    registry: &PackRegistry,
) -> IndexReport {
    index
        .index_source(handle, source, &PathFilter::all(), registry)
        .expect("index the source")
}

/// Indexes `source` with the toy registry.
pub fn index(index: &mut Index, handle: &ReaderHandle, source: &Source) -> IndexReport {
    index_with(index, handle, source, &registry())
}

/// The live generation's database file in `folder`.
pub fn live_file(folder: &Path) -> PathBuf {
    let pointer = std::fs::read_to_string(folder.join("index-v1.current")).expect("a pointer");
    folder.join(format!("index-v1-g{}.sqlite", pointer.trim()))
}

/// A plain connection to the live generation, outside the index's own code.
pub fn raw(folder: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(live_file(folder)).expect("open the index file");
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    conn
}

/// Moves the pointer to generation `g`, the way a rebuild would: write, then rename.
pub fn move_pointer(folder: &Path, g: u64) {
    let tmp = folder.join("index-v1.current.test-tmp");
    std::fs::write(&tmp, format!("{g}\n")).unwrap();
    std::fs::rename(&tmp, folder.join("index-v1.current")).unwrap();
}

/// `n` files `f00.toy` … each declaring one type whose id and label hold `word`.
pub fn many_files(dir: &Path, prefix: &str, n: usize, word: &str) {
    for i in 0..n {
        super::write(
            dir,
            &format!("{prefix}/f{i:03}.toy"),
            format!("type t:{prefix}.{word}{i:03} {word}{i:03} pub 1\n"),
        );
    }
}

/// Creates `dir` with mode 0700, as an index folder must be.
#[cfg(unix)]
pub fn make_private(dir: &Path) {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .unwrap();
}
