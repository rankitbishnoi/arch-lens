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
    let pointer = std::fs::read_to_string(folder.join("index-v3.current")).expect("a pointer");
    folder.join(format!("index-v3-g{}.sqlite", pointer.trim()))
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
    let tmp = folder.join("index-v3.current.test-tmp");
    std::fs::write(&tmp, format!("{g}\n")).unwrap();
    std::fs::rename(&tmp, folder.join("index-v3.current")).unwrap();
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

/// The generation the pointer in `folder` names.
pub fn generation(folder: &Path) -> u64 {
    std::fs::read_to_string(folder.join("index-v3.current"))
        .expect("a pointer")
        .trim()
        .parse()
        .expect("a generation number")
}

/// Options for a test that rebuilds the same index more than once.
pub fn rebuild_often() -> arch_core::index::IndexOptions {
    arch_core::index::IndexOptions::default().with_rebuild_interval(std::time::Duration::ZERO)
}

/// Whether `result` says the index was replaced by an empty one.
pub fn is_rebuilt<T: std::fmt::Debug>(result: &Result<T, arch_core::index::IndexError>) -> bool {
    matches!(result, Err(arch_core::index::IndexError::Rebuilt { .. }))
}

/// Calls `f` again while it returns [`IndexError::RebuildWaiting`], for up to 5 s. A lock that
/// is free can look held for a moment: a `git` child that another test is starting holds a copy
/// of every open descriptor until it runs `git`.
pub fn settled<T>(
    mut f: impl FnMut() -> Result<T, arch_core::index::IndexError>,
) -> Result<T, arch_core::index::IndexError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match f() {
            Err(arch_core::index::IndexError::RebuildWaiting { .. })
                if std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

/// Empties the live generation's write-ahead log into the database file, so the file on disk
/// holds every page. Call it with no `Index` open.
pub fn checkpoint(folder: &Path) {
    let conn = raw(folder);
    let busy: i64 = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
        .unwrap();
    assert_eq!(busy, 0, "the checkpoint was held back");
}

/// The page size and the leaf pages of table or index `name` in the live generation, from
/// SQLite's `dbstat` table.
pub fn leaf_pages(folder: &Path, name: &str) -> (usize, Vec<u64>) {
    let conn = raw(folder);
    let size: i64 = conn
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap();
    let pages = conn
        .prepare("SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf' ORDER BY pageno")
        .unwrap()
        .query_map([name], |r| r.get::<_, i64>(0))
        .unwrap()
        .map(|p| p.unwrap() as u64)
        .collect();
    (size as usize, pages)
}

/// Changes the first byte sequence `from` in the live generation's leaf pages of `name` to `to`
/// (the same length), in the file itself. Call it after [`checkpoint`], with no `Index` open.
pub fn edit_bytes(folder: &Path, name: &str, from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len());
    let (size, pages) = leaf_pages(folder, name);
    let file = live_file(folder);
    let mut bytes = std::fs::read(&file).unwrap();
    for page in pages {
        let start = (page as usize - 1) * size;
        let found = bytes[start..start + size]
            .windows(from.len())
            .position(|w| w == from);
        if let Some(at) = found {
            bytes[start + at..start + at + to.len()].copy_from_slice(to);
            std::fs::write(&file, bytes).unwrap();
            return;
        }
    }
    panic!(
        "{:?} is not in a leaf page of {name}",
        String::from_utf8_lossy(from)
    );
}
