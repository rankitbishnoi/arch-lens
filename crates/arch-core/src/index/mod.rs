//! The on-disk index: what the language packs extracted, stored once per file version, with
//! each ref's list of files, a symbol table and text search.
//!
//! Nothing in ArchLens uses it yet: the indexer here reads one file at a time, with no bound on
//! the write-ahead log and no batching of deletes. The parallel indexer replaces that loop
//! behind the same call before any command indexes a repository.
//!
//! # What is stored
//!
//! One SQLite database (bundled, with FTS5) per repository, under the user's cache directory
//! ([`default_cache_root`], one folder per repository from [`repo_folder`]):
//!
//! - **One row per file version**, keyed by the git blob id, the pack's name and version, and
//!   the extraction [`FORMAT_VERSION`]: so a file is parsed once per version of its content
//!   and of its pack, and a pack's new version makes only that pack's files parse again. It
//!   holds what the pack returned: the namespace, imports, call sites and problems, or the
//!   pack's error, which is stored too, so a file a pack cannot handle is not tried again until
//!   the pack's version changes. A file that could not be read is never stored.
//! - **One row per definition**, keyed by its file's row and its position in the file. A
//!   definition's parent is stored as the parent's position, which core guarantees is an
//!   earlier definition of the same file. Indexes on the id and on the label are the symbol
//!   table.
//! - **File lists**, one per ref, commit or working tree ([`list_name`]): each path and the file
//!   version it holds. A list is replaced by the next run on the same source, writing only the
//!   paths that changed.
//! - **Text search** over every definition's id and label, split into words
//!   (`placeOrder` → `place`, `order`), with an FTS5 prefix index for 2 and 3 characters.
//!   A search returns the first 50 matches in the index's own order within the list, shown
//!   sorted by id (decision log O9g).
//!
//! # Files and processes
//!
//! `ui` and `mcp` may both have a repository's index open. The folder holds:
//!
//! - `index-v1.current`, the pointer: the number of the live generation;
//! - `index-v1-g<N>.sqlite` (with SQLite's `-wal` and `-shm`), generation N, created before the
//!   pointer names it. The `v1` is the version of the tables, so binaries with different
//!   versions never share a file;
//! - `index-v1-g<N>.lock`, held shared by every process that has generation N open, so a
//!   generation is never deleted under a process using it;
//! - `index-v1.indexing.lock`, held for a whole indexing run.
//!
//! Every call reads the pointer first and moves to the generation it names when that has
//! changed. Only one indexing run per repository happens at a time: a second waits for the
//! first, with no time limit, and then finds its results stored. The pointer is written only
//! under the indexing lock, so it never moves during a run. Every write runs in a `BEGIN IMMEDIATE` transaction,
//! with a 5 s busy timeout, in WAL mode with `synchronous=NORMAL`; every query runs in one read
//! transaction that ends before the call returns, so no read is held between calls.
//!
//! # Damage
//!
//! Each file version's row holds an xxh3-64 checksum over its fields and its definition rows,
//! seeded from the blob id, and a connection checks it the first time it reads that file. A
//! mismatch, or rows that do not fit together, is [`IndexError::Damaged`]. Nothing is rebuilt
//! yet: rebuilding a damaged index comes with the background check.
//!
//! The checksum catches accidental damage, not a deliberate edit: it has no key. It does not
//! cover the file lists or the text-search table; a search hit is kept only when its checked
//! definition has the words searched for. The folder is trusted as the user's own: one that
//! anyone else can read, write or enter is refused.
//!
//! # Known limits
//!
//! - [`Index::symbol_by_id`] and [`Index::children`] return every match, and each match loads
//!   its whole stored file.
//! - A repository's folder is named by a 64-bit hash of its path and records nothing else, so
//!   two repositories whose paths hash alike would share lists.
//! - Linked worktrees share one index, so refs that git keeps per worktree (`refs/bisect/*`,
//!   `refs/worktree/*`) share one list name across them.
//! - A branch named like a 40-character commit id can give a list that branch's name and
//!   another commit's files, since the name and the files are looked up separately.
//!
//! # A file that stops the process
//!
//! Nothing is stored for a file whose parse takes the whole process down, so the next run
//! parses it again. Until the Java parser is bounded, a small crafted Java file can make
//! indexing crash or hang every time ArchLens starts on that repository (see 03 · Extraction and
//! Accuracy, "Limits of the Java pack").
//! A hung run holds the indexing lock, so every other process waits to index that repository
//! until the hung one is stopped.

mod encode;
mod lists;
mod location;
mod query;
mod schema;
mod store;
mod tokens;

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, TransactionBehavior};

use crate::extract::{
    Definition, DefinitionKind, FORMAT_VERSION, FileExtraction, FileOutcome, PackError,
    PackRegistry, extract_entry, plan_source,
};
use crate::git_reader::{self, BlobId, Origin, PathFilter, ReaderHandle, Source};
use crate::meaning_write::{Dir, Missing};

pub use lists::list_name;
pub use location::{default_cache_root, repo_folder};

use location::{
    INDEXING_LOCK, database_name, generation_lock_name, parse_pointer, pointer_name, pointer_text,
};
use schema::{INDEXING_CACHE_KIB, QUERY_CACHE_KIB, set_cache_kib};
use store::{BlobKey, Checked};

/// How many newly stored files an indexing run writes per commit.
const FILES_PER_COMMIT: usize = 256;

/// How many times opening follows a pointer that moves while it opens.
const OPEN_ATTEMPTS: usize = 8;

/// Something the index could not do.
#[derive(Debug)]
#[non_exhaustive]
pub enum IndexError {
    /// A file or folder of the index could not be used.
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What went wrong.
        source: io::Error,
    },
    /// SQLite returned an error.
    Database {
        /// SQLite's extended result code, when the error came from SQLite itself.
        code: Option<i32>,
        /// The error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The index holds something it could not have written: a checksum that does not match,
    /// rows that do not fit together, a stored file's id out of range, a pointer that is not a
    /// generation number or names a generation whose file is missing, or a file whose tables
    /// have another version.
    Damaged {
        /// What was found.
        message: String,
    },
    /// The repository could not be read.
    Reader(git_reader::Error),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            IndexError::Database { source, .. } => write!(f, "index database: {source}"),
            IndexError::Damaged { message } => write!(f, "the index is damaged: {message}"),
            IndexError::Reader(e) => write!(f, "reading the repository: {e}"),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IndexError::Io { source, .. } => Some(source),
            IndexError::Database { source, .. } => Some(source.as_ref()),
            IndexError::Damaged { .. } => None,
            IndexError::Reader(e) => Some(e),
        }
    }
}

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        let code = match &error {
            rusqlite::Error::SqliteFailure(e, _) => Some(i32::from(e.extended_code)),
            _ => None,
        };
        IndexError::Database {
            code,
            source: Box::new(error),
        }
    }
}

impl From<git_reader::Error> for IndexError {
    fn from(error: git_reader::Error) -> Self {
        IndexError::Reader(error)
    }
}

/// What one [`Index::index_source`] run did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexReport {
    /// The name the source's file list is stored under ([`list_name`]).
    pub list: String,
    /// Files a pack claims.
    pub listed: usize,
    /// Files sent to their pack, because no result was stored for their content and pack.
    pub parsed: usize,
    /// Files whose stored result was used.
    pub reused: usize,
    /// Files whose pack failed this run (counted in `parsed` too). Their error is stored.
    pub failed: usize,
    /// Files that could not be read. Nothing is stored for them and they are left out of the
    /// list, so the next run tries them again.
    pub unreadable: usize,
}

/// What is stored for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoredOutcome {
    /// What the pack returned, after core's checks.
    Extracted(FileExtraction),
    /// The pack's error.
    Failed(PackError),
}

/// One file of a list, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoredFile {
    /// The repository-relative path.
    pub path: String,
    /// The blob id of the content that was extracted.
    pub blob: BlobId,
    /// The pack's name.
    pub pack: String,
    /// The pack's version.
    pub pack_version: u32,
    /// What came of it.
    pub outcome: StoredOutcome,
}

/// A definition found in a list, with the path of a file that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Found {
    /// The repository-relative path.
    pub path: String,
    /// The definition, with its parent's id.
    pub definition: Definition,
}

/// One text-search match.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SearchHit {
    /// A path that holds the definition (the first in path order when several hold the same
    /// content).
    pub path: String,
    /// The definition's id.
    pub id: String,
    /// The definition's label.
    pub label: String,
    /// Type or callable.
    pub kind: DefinitionKind,
}

/// The generation a process has open.
struct Live {
    generation: u64,
    conn: Connection,
    checked: Checked,
    /// Held shared while the generation is open; released when this is dropped.
    _lock: File,
}

/// One repository's index, opened from its folder.
///
/// Every method first reads the pointer and moves to the live generation, so take `&mut self`;
/// share an `Index` between threads behind a lock, or open one per thread.
pub struct Index {
    folder: PathBuf,
    dir: Dir,
    live: Live,
}

impl fmt::Debug for Index {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Index")
            .field("folder", &self.folder)
            .field("generation", &self.live.generation)
            .finish()
    }
}

fn io_error(path: &Path) -> impl Fn(io::Error) -> IndexError + '_ {
    move |source| IndexError::Io {
        path: path.to_path_buf(),
        source,
    }
}

impl Index {
    /// Opens the index in `folder` (usually from [`repo_folder`]), creating the folder, with
    /// mode 0700 on Unix, and an empty index when there is none. The folder itself must not be
    /// a symbolic link, and on Unix no one but its owner may have any access to it: a folder
    /// another user can read or write is refused, since what is stored there is served as the
    /// repository's contents.
    pub fn open(folder: impl AsRef<Path>) -> Result<Self, IndexError> {
        let folder = folder.as_ref().to_path_buf();
        create_private(&folder).map_err(io_error(&folder))?;
        let link = std::fs::symlink_metadata(&folder).map_err(io_error(&folder))?;
        if !link.is_dir() {
            return Err(IndexError::Io {
                path: folder.clone(),
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the index folder is a symbolic link or not a folder; refusing it",
                ),
            });
        }
        // SQLite is asked to refuse a path with any symbolic link in it, and the way to the
        // folder may have one (macOS's /var, a moved home): resolve it once, here.
        let folder = folder.canonicalize().map_err(io_error(&folder))?;
        check_private(&folder).map_err(io_error(&folder))?;
        let dir = Dir::open(&folder, &[], Missing::Fail).map_err(io_error(&folder))?;
        let generation = match read_pointer(&dir, &folder)? {
            Some(g) => g,
            None => {
                let lock = lock_indexing(&dir, &folder)?;
                let g = first_pointer(&dir, &folder)?;
                drop(lock);
                g
            }
        };
        let live = open_generation(&dir, &folder, generation)?;
        Ok(Index { folder, dir, live })
    }

    /// The folder the index is in.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Reads the pointer and moves to the generation it names, if that is not the open one.
    fn refresh(&mut self) -> Result<(), IndexError> {
        let generation = match read_pointer(&self.dir, &self.folder)? {
            Some(g) => g,
            None => {
                return Err(IndexError::Io {
                    path: self.folder.join(pointer_name()),
                    source: io::Error::new(
                        io::ErrorKind::NotFound,
                        "the index's pointer has been removed",
                    ),
                });
            }
        };
        if generation != self.live.generation {
            self.live = open_generation(&self.dir, &self.folder, generation)?;
        }
        Ok(())
    }

    /// Runs `f` in one read transaction on the live generation, ended before returning.
    fn read<T>(
        &mut self,
        f: impl FnOnce(&Connection, &mut Checked) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        self.refresh()?;
        let Live { conn, checked, .. } = &mut self.live;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let out = f(&tx, checked)?;
        tx.commit()?;
        Ok(out)
    }

    /// Indexes the files of `source` that pass `filter` and that a pack in `registry` claims:
    /// each file whose content and pack have no stored result is read and extracted, one at a
    /// time, and stored; the rest reuse what is stored. Then the source's file list is replaced,
    /// lists whose ref or working-tree folder has gone are dropped, and every stored file no
    /// list uses any more is deleted.
    ///
    /// Waits while another process (or another `Index` in this one) indexes the same
    /// repository. Fails only when the source cannot be listed or the index cannot be written; a
    /// file that cannot be read or extracted is counted in the report.
    pub fn index_source(
        &mut self,
        handle: &ReaderHandle,
        source: &Source,
        filter: &PathFilter,
        registry: &PackRegistry,
    ) -> Result<IndexReport, IndexError> {
        self.refresh()?;
        let _lock = lock_indexing(&self.dir, &self.folder)?;
        // The pointer may have moved while this waited; it cannot move while the lock is held.
        self.refresh()?;
        let list = list_name(handle, source)?;
        let plan = plan_source(handle, source, filter, registry)?;
        let commit = match plan.origin {
            Origin::Commit(c) => Some(c.to_string()),
            Origin::Worktree => None,
        };
        let conn = &mut self.live.conn;
        set_cache_kib(conn, INDEXING_CACHE_KIB)?;
        let result = index_plan(conn, handle, registry, &plan.claimed, &list);
        set_cache_kib(conn, QUERY_CACHE_KIB)?;
        let (entries, report) = result?;

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        lists::replace(&tx, &list, commit.as_deref(), &entries)?;
        lists::drop_vanished(&tx, handle)?;
        lists::delete_unused(&tx)?;
        tx.commit()?;
        Ok(report)
    }

    /// Removes the file list `list` and every stored file no other list uses. Returns whether
    /// the list was there. Waits while another process indexes the repository.
    pub fn drop_list(&mut self, list: &str) -> Result<bool, IndexError> {
        self.refresh()?;
        let _lock = lock_indexing(&self.dir, &self.folder)?;
        self.refresh()?;
        let tx = self
            .live
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let dropped = lists::drop_list(&tx, list)?;
        lists::delete_unused(&tx)?;
        tx.commit()?;
        Ok(dropped)
    }

    /// The names of the stored file lists, sorted.
    pub fn lists(&mut self) -> Result<Vec<String>, IndexError> {
        self.read(|conn, _| lists::names(conn))
    }

    /// What is stored for `path` in list `list`, or `None` when the list does not hold it.
    pub fn file(&mut self, list: &str, path: &str) -> Result<Option<StoredFile>, IndexError> {
        self.read(|conn, checked| query::file(conn, checked, list, path))
    }

    /// The definitions in list `list` with id `id`, one per path that holds one, sorted by
    /// path. Usually one; the same id can be declared in several files. There is no limit on
    /// how many are returned.
    pub fn symbol_by_id(&mut self, list: &str, id: &str) -> Result<Vec<Found>, IndexError> {
        self.read(|conn, checked| query::symbol_by_id(conn, checked, list, id))
    }

    /// The definitions in list `list` labelled `label`, at most `limit` of them before each is
    /// paired with the paths that hold it, sorted by path then id.
    pub fn symbol_by_label(
        &mut self,
        list: &str,
        label: &str,
        limit: usize,
    ) -> Result<Vec<Found>, IndexError> {
        self.read(|conn, checked| query::symbol_by_label(conn, checked, list, label, limit))
    }

    /// The definitions in list `list` whose parent has id `id`, sorted by path then id. There
    /// is no limit on how many are returned.
    pub fn children(&mut self, list: &str, id: &str) -> Result<Vec<Found>, IndexError> {
        self.read(|conn, checked| query::children(conn, checked, list, id))
    }

    /// Text search in list `list`: the definitions whose id or label has a word starting with
    /// each word of `text`. At most 50: the first in the index's order, sorted by id. Text that
    /// has no letters or digits finds nothing. Only the first 256 bytes and 16 words of `text`
    /// are searched for.
    pub fn search(&mut self, list: &str, text: &str) -> Result<Vec<SearchHit>, IndexError> {
        self.read(|conn, checked| query::search(conn, checked, list, text))
    }
}

/// Extracts and stores the files of a plan that have no stored result, committing every
/// [`FILES_PER_COMMIT`] new files. Returns each readable path with its stored file's id, in
/// path order.
fn index_plan(
    conn: &mut Connection,
    handle: &ReaderHandle,
    registry: &PackRegistry,
    claimed: &[(git_reader::FileEntry, crate::extract::PackStamp)],
    list: &str,
) -> Result<(Vec<(String, i64)>, IndexReport), IndexError> {
    let mut report = IndexReport {
        list: list.to_owned(),
        listed: claimed.len(),
        parsed: 0,
        reused: 0,
        failed: 0,
        unreadable: 0,
    };
    let mut entries = Vec::with_capacity(claimed.len());
    let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut pending = 0;
    for (entry, stamp) in claimed {
        let hash = entry.id().to_gix();
        let key = BlobKey {
            hash: hash.as_bytes(),
            pack: stamp.name,
            pack_version: stamp.version,
            format_version: FORMAT_VERSION,
        };
        if let Some(blob_id) = store::lookup(&tx, key)? {
            report.reused += 1;
            entries.push((entry.path().to_owned(), blob_id));
            continue;
        }
        let Some(result) = extract_entry(handle, registry, entry) else {
            continue;
        };
        let outcome = match &result.outcome {
            FileOutcome::Extracted(x) => Ok(x),
            FileOutcome::Failed(e) => {
                report.failed += 1;
                Err(e)
            }
            FileOutcome::Unreadable(_) => {
                report.unreadable += 1;
                continue;
            }
        };
        report.parsed += 1;
        let read = result.blob.to_gix();
        let key = BlobKey {
            hash: read.as_bytes(),
            pack: result.pack.name,
            pack_version: result.pack.version,
            ..key
        };
        let blob_id = store::insert(&tx, key, outcome)?;
        entries.push((result.path, blob_id));
        pending += 1;
        if pending >= FILES_PER_COMMIT {
            tx.commit()?;
            tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            pending = 0;
        }
    }
    tx.commit()?;
    Ok((entries, report))
}

/// Refuses a folder that anyone but its owner can read, write or enter.
#[cfg(unix)]
fn check_private(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(folder)?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the index folder has mode {:o}; others may use it, so it is refused \
                 (make it 0700)",
                mode & 0o777
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// Creates `folder` and any missing parents, with mode 0700 on Unix.
fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(folder)
}

/// The live generation the pointer names, or `None` when there is no pointer yet.
fn read_pointer(dir: &Dir, folder: &Path) -> Result<Option<u64>, IndexError> {
    let name = pointer_name();
    let Some(bytes) = dir.read(&name).map_err(io_error(&folder.join(&name)))? else {
        return Ok(None);
    };
    parse_pointer(&bytes)
        .map(Some)
        .ok_or_else(|| IndexError::Damaged {
            message: format!(
                "{} does not hold a generation number",
                folder.join(&name).display()
            ),
        })
}

/// Writes the first pointer, if there is still none; call it holding the indexing lock. The
/// generation's file is created first, so a pointer never names a file that is not there.
fn first_pointer(dir: &Dir, folder: &Path) -> Result<u64, IndexError> {
    if let Some(g) = read_pointer(dir, folder)? {
        return Ok(g);
    }
    drop(schema::open(&folder.join(database_name(1)), true)?);
    let name = pointer_name();
    dir.replace(&name, pointer_text(1).as_bytes())
        .map_err(io_error(&folder.join(&name)))?;
    Ok(1)
}

/// Takes the indexing lock, waiting for as long as another run holds it.
fn lock_indexing(dir: &Dir, folder: &Path) -> Result<File, IndexError> {
    let path = folder.join(INDEXING_LOCK);
    let file = dir.open_lock_file(INDEXING_LOCK).map_err(io_error(&path))?;
    file.lock().map_err(io_error(&path))?;
    Ok(file)
}

/// Opens generation `generation`, holding its lock shared. When the pointer moves while this
/// waits for the lock, the generation it names now is opened instead.
fn open_generation(dir: &Dir, folder: &Path, mut generation: u64) -> Result<Live, IndexError> {
    for _ in 0..OPEN_ATTEMPTS {
        let name = generation_lock_name(generation);
        let lock_path = folder.join(&name);
        let lock = dir.open_lock_file(&name).map_err(io_error(&lock_path))?;
        lock.lock_shared().map_err(io_error(&lock_path))?;
        match read_pointer(dir, folder)? {
            Some(now) if now != generation => {
                generation = now;
                continue;
            }
            _ => {}
        }
        let conn = schema::open(&folder.join(database_name(generation)), false)?;
        return Ok(Live {
            generation,
            conn,
            checked: Checked::default(),
            _lock: lock,
        });
    }
    Err(IndexError::Io {
        path: folder.join(pointer_name()),
        source: io::Error::other(format!(
            "the pointer moved {OPEN_ATTEMPTS} times while the index was being opened"
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pragmas_read_back() {
        let folder =
            std::env::temp_dir().join(format!("arch-core-index-pragmas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let index = Index::open(&folder).unwrap();
        let conn = &index.live.conn;
        let get = |name: &str| -> String {
            conn.query_row(&format!("PRAGMA {name}"), [], |r| {
                r.get::<_, rusqlite::types::Value>(0)
            })
            .map(|v| match v {
                rusqlite::types::Value::Integer(i) => i.to_string(),
                rusqlite::types::Value::Text(t) => t,
                other => format!("{other:?}"),
            })
            .unwrap()
        };
        assert_eq!(get("journal_mode"), "wal");
        // NORMAL is 1.
        assert_eq!(get("synchronous"), "1");
        assert_eq!(get("busy_timeout"), "5000");
        assert_eq!(get("mmap_size"), "0");
        assert_eq!(get("cache_size"), "-8192");
        assert_eq!(get("trusted_schema"), "0");
        drop(index);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
