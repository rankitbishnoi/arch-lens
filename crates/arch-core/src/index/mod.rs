//! The on-disk index: what the language packs extracted, stored once per file version, with
//! each ref's list of files, a symbol table and text search.
//!
//! Nothing in ArchLens uses it yet.
//!
//! # What is stored
//!
//! One SQLite database (bundled, with FTS5) per repository, under the user's cache directory
//! ([`default_cache_root`], one folder per repository from [`repo_folder`]):
//!
//! - **One row per file version**, keyed by the git blob id, the pack's name and version, and
//!   the extraction [`FORMAT_VERSION`](crate::extract::FORMAT_VERSION): so a file is parsed once per version of its content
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
//! first, with no time limit, and then finds its results stored. A waiting run says so once
//! through its progress callback ([`Phase::Waiting`]); [`Index::drop_list`] waits silently. The pointer is written only
//! under the indexing lock, so it never moves during a run. Every write runs in a `BEGIN IMMEDIATE` transaction,
//! with a 5 s busy timeout, in WAL mode with `synchronous=NORMAL`; every query runs in one read
//! transaction that ends before the call returns, so no read is held between calls.
//!
//! # Indexing
//!
//! [`Index::index_source`] first looks up every claimed file's stored result in one read
//! transaction. Files with none are deduplicated by content and pack, then read and parsed on
//! worker threads ([`IndexOptions::with_workers`]; by default the number of CPUs, at most 8,
//! each with an 8 MiB stack). A worker asks for its file's share of a 4 MiB parse budget
//! (decision log O9l) before reading it: its size, at least 4 KiB and at most the whole budget,
//! so a larger file runs alone. Shares are granted strictly in path order, so no file waits
//! behind later ones, and each is given back only once that file's rows are written. One writer,
//! on the calling thread, stores the results in path order, so stored files get the same ids,
//! and searches the same order, as one file at a time would give them.
//!
//! Writes are committed by their estimated size in the write-ahead log: at most 16 MiB, or 256
//! files, per commit, and a file over that on its own. After every commit, a log of 128 MB or
//! more is checkpointed with `TRUNCATE` and a 2 s busy timeout, which keeps it under 256 MB
//! (decision log O9h) with two exceptions, each one commit of its own: a crafted file with very
//! many definitions (decision log O9n), and a path over 4 MiB (see Known limits). A reader that
//! holds the checkpoint back makes it come back busy, which is counted, not an error, and it is
//! tried again after the next commit. A file list that changes by more than 10,000 paths, or
//! 4 MiB of path text, is written under a name no caller sees in commits of at most that much,
//! then switched in with one small commit; readers see the old list or the new one. Lists that
//! are gone are renamed out of sight in one commit each and their rows deleted in batches, then
//! stored files no list uses are deleted in batches under the same policy, and the run ends with
//! one more `TRUNCATE`. A run that stops part-way leaves nothing a reader sees; the next run clears what
//! it left.
//!
//! Memory: at most 4 MiB of source, from the read until its rows are written, and at most two
//! files per worker parsed or waiting to be written, with what they extracted. A file can
//! extract far more than its size, so the bound on results is two per worker times the most
//! one file may extract under its pack's limits (for Java, 16 MiB of id text). A working-tree
//! file that grows after it was listed is read up to the 4 MiB file ceiling under its smaller
//! share, then refused as changed. Besides that, a run holds a few hundred bytes per listed
//! path, and SQLite its 32 MiB page cache; nothing grows with the number of definitions.
//! [`Progress`] reports where a run is, at most every 100 ms.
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
//! - The limit on [`Index::symbol_by_id`], [`Index::symbol_by_label`] and [`Index::children`]
//!   counts definitions; each is then returned once for every path that holds its file, and
//!   each match loads its whole stored file.
//! - One stored file's rows are written in one commit, and deleted in one (decision log O9n).
//!   A file with very many definitions can make that commit large: 60,000 definitions with
//!   names spread at random wrote 50 MiB when stored and 174 MiB when deleted, in an index of a
//!   million definitions, and both grow with the index. So one crafted file can push the
//!   write-ahead log past 256 MB for a moment, until a cap on definitions per file is built.
//! - A file list is written in commits of at most 4 MiB of path text, but one path longer than
//!   that is written in a commit of its own, bounded only by the 64 MiB listing ceiling, so a
//!   crafted repository can push the write-ahead log past 256 MB for a moment that way too.
//! - The bound on the write-ahead log is soft while a reader holds a checkpoint back: nothing
//!   stops the run. Each busy checkpoint is counted in [`Progress`] and the report, and tried
//!   again after the next commit; the log grows by one commit for each.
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
mod parallel;
mod query;
mod schema;
mod store;
mod tokens;
mod wal;

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

use crate::extract::{
    Definition, DefinitionKind, FileExtraction, PackError, PackRegistry, SourcePlan, plan_source,
};
use crate::git_reader::{self, BlobId, Origin, PathFilter, ReaderHandle, Source};
use crate::meaning_write::{Dir, Missing};

pub use lists::list_name;
pub use location::{default_cache_root, repo_folder};

use location::{
    INDEXING_LOCK, database_name, generation_lock_name, parse_pointer, pointer_name, pointer_text,
};
use schema::{INDEXING_CACHE_KIB, QUERY_CACHE_KIB, set_cache_kib};
use store::Checked;
use wal::Wal;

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
    /// Stored files deleted because no list uses them any more.
    pub deleted: usize,
    /// The largest the write-ahead log was seen after a commit, in bytes.
    pub wal_peak_bytes: u64,
    /// Checkpoints run because the write-ahead log reached the trigger (decision log O9h).
    pub trigger_checkpoints: usize,
    /// How many of those a reader held back. Each is tried again after the next commit.
    pub busy_checkpoints: usize,
    /// Whether a reader held back the checkpoint at the end of the run, leaving the log for
    /// the next checkpoint to empty.
    pub final_checkpoint_busy: bool,
}

/// Settings for indexing, given when the index is opened ([`Index::open_with`]). The defaults
/// are the decided values; only the number of worker threads is meant to be changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexOptions {
    workers: usize,
    parse_budget_bytes: u64,
    wal_trigger_bytes: u64,
    checkpoint_busy_timeout: Duration,
    commit_bytes: u64,
    list_commit_paths: usize,
}

impl Default for IndexOptions {
    fn default() -> Self {
        IndexOptions {
            workers: std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(MAX_DEFAULT_WORKERS),
            parse_budget_bytes: 4 << 20,
            wal_trigger_bytes: 128_000_000,
            checkpoint_busy_timeout: Duration::from_secs(2),
            commit_bytes: 16 << 20,
            list_commit_paths: 10_000,
        }
    }
}

/// The most worker threads used by default; with one writer, more add little.
const MAX_DEFAULT_WORKERS: usize = 8;

/// The most worker threads, each with an 8 MiB stack.
const MAX_WORKERS: usize = 64;

impl IndexOptions {
    /// Parses with `workers` threads, from 1 to 64. The default is the number of CPUs, at most
    /// 8.
    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = workers.clamp(1, MAX_WORKERS);
        self
    }

    /// What one commit of a file list may hold: the paths, and a quarter of a commit's bytes of
    /// path text, since each path is written twice and a long one on overflow pages.
    fn list_batch(&self) -> lists::Batch {
        lists::Batch {
            paths: self.list_commit_paths,
            bytes: (self.commit_bytes / 4).max(1),
        }
    }

    /// For tests and measurement only: changing it breaks decision log O9l. The most bytes of
    /// source being parsed at once (at least 1).
    #[doc(hidden)]
    pub fn with_parse_budget_bytes(mut self, bytes: u64) -> Self {
        self.parse_budget_bytes = bytes.max(1);
        self
    }

    /// For tests and measurement only: changing it breaks decision log O9h. The write-ahead
    /// log size from which a checkpoint runs after a commit.
    #[doc(hidden)]
    pub fn with_wal_trigger_bytes(mut self, bytes: u64) -> Self {
        self.wal_trigger_bytes = bytes;
        self
    }

    /// For tests and measurement only: changing it breaks decision log O9h. How long a
    /// checkpoint waits for readers.
    #[doc(hidden)]
    pub fn with_checkpoint_busy_timeout(mut self, timeout: Duration) -> Self {
        self.checkpoint_busy_timeout = timeout;
        self
    }

    /// For tests and measurement only: changing it can break decision log O9h. The estimated
    /// write-ahead log one commit of stored files or deletes may write.
    #[doc(hidden)]
    pub fn with_commit_bytes(mut self, bytes: u64) -> Self {
        self.commit_bytes = bytes.max(1);
        self
    }

    /// For tests and measurement only: changing it can break decision log O9h. The most
    /// changed paths of a file list written in one commit.
    #[doc(hidden)]
    pub fn with_list_commit_paths(mut self, paths: usize) -> Self {
        self.list_commit_paths = paths.max(1);
        self
    }
}

/// Where an indexing run is, passed to the callback of [`Index::index_source_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Progress {
    /// What the run is doing.
    pub phase: Phase,
    /// Files a pack claims.
    pub listed: usize,
    /// While indexing, and once finished: files whose result is stored or reused, counting
    /// each path. While deleting: stored files deleted so far.
    pub done: usize,
    /// Files parsed so far.
    pub parsed: usize,
    /// Checkpoints a reader has held back so far: the write-ahead log is growing past its
    /// trigger until the reader lets go.
    pub busy_checkpoints: usize,
}

/// What an indexing run is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Phase {
    /// Another process (or another [`Index`]) is indexing this repository; this run starts
    /// when that one ends. There is no time limit.
    Waiting,
    /// Parsing and storing files.
    Indexing,
    /// Deleting lists that are gone and stored files no list uses.
    Deleting,
    /// Done; the counts are final.
    Finished,
}

/// How often progress is reported while indexing or deleting.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Calls a progress callback at most every [`PROGRESS_EVERY`], and at once on a new phase.
pub(crate) struct Reporter<'a> {
    callback: &'a mut dyn FnMut(&Progress),
    last: Option<Instant>,
    pub(crate) now: Progress,
}

impl<'a> Reporter<'a> {
    fn new(callback: &'a mut dyn FnMut(&Progress)) -> Self {
        Reporter {
            callback,
            last: None,
            now: Progress {
                phase: Phase::Indexing,
                listed: 0,
                done: 0,
                parsed: 0,
                busy_checkpoints: 0,
            },
        }
    }

    fn phase(&mut self, phase: Phase) {
        self.now.phase = phase;
        self.tick_now();
    }

    pub(crate) fn tick_now(&mut self) {
        // Counted from the start of the call, so a slow callback is called again at once.
        self.last = Some(Instant::now());
        (self.callback)(&self.now);
    }

    pub(crate) fn tick(&mut self) {
        if self.last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            self.tick_now();
        }
    }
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
    options: IndexOptions,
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
        Self::open_with(folder, IndexOptions::default())
    }

    /// As [`Index::open`], with other indexing settings for this `Index`'s runs.
    pub fn open_with(folder: impl AsRef<Path>, options: IndexOptions) -> Result<Self, IndexError> {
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
                let lock = lock_indexing(&dir, &folder, None)?;
                let g = first_pointer(&dir, &folder)?;
                drop(lock);
                g
            }
        };
        let live = open_generation(&dir, &folder, generation)?;
        Ok(Index {
            folder,
            dir,
            live,
            options,
        })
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
    /// each file whose content and pack have no stored result is read and extracted, on
    /// several threads with at most 4 MiB of source being parsed at once, and stored; the rest
    /// reuse what is stored. Then the source's file list is replaced, lists whose ref or
    /// working-tree folder has gone are dropped, and every stored file no list uses any more is
    /// deleted, in small commits, with the write-ahead log kept under decision log O9h's 256 MB
    /// except for the two cases under Known limits in the [module docs](self).
    ///
    /// Waits while another process (or another `Index` in this one) indexes the same
    /// repository, with no time limit. Fails only when the source cannot be listed or the index
    /// cannot be written; a file that cannot be read or extracted is counted in the report.
    pub fn index_source(
        &mut self,
        handle: &ReaderHandle,
        source: &Source,
        filter: &PathFilter,
        registry: &PackRegistry,
    ) -> Result<IndexReport, IndexError> {
        self.index_source_with_progress(handle, source, filter, registry, &mut |_| {})
    }

    /// As [`Index::index_source`], calling `progress` on the calling thread: once with
    /// [`Phase::Waiting`] if another run holds the repository, at most every 100 ms while
    /// indexing and deleting, and once with [`Phase::Finished`].
    ///
    /// Except for `Waiting`, `progress` runs while this run holds the repository's indexing lock
    /// and an open write: keep it quick, since every other indexer of the repository waits
    /// meanwhile, and never index or drop a list of the same repository from it, which would
    /// wait for itself.
    pub fn index_source_with_progress(
        &mut self,
        handle: &ReaderHandle,
        source: &Source,
        filter: &PathFilter,
        registry: &PackRegistry,
        progress: &mut dyn FnMut(&Progress),
    ) -> Result<IndexReport, IndexError> {
        let mut reporter = Reporter::new(progress);
        self.refresh()?;
        let _lock = lock_indexing(&self.dir, &self.folder, Some(&mut reporter))?;
        // The pointer may have moved while this waited; it cannot move while the lock is held.
        self.refresh()?;
        let list = list_name(handle, source)?;
        let plan = plan_source(handle, source, filter, registry)?;
        let mut wal = self.wal();
        let conn = &mut self.live.conn;
        set_cache_kib(conn, INDEXING_CACHE_KIB)?;
        let result = index_run(
            conn,
            handle,
            registry,
            &plan,
            list,
            &self.options,
            &mut wal,
            &mut reporter,
        );
        let restored = set_cache_kib(conn, QUERY_CACHE_KIB);
        let report = result?;
        restored?;
        reporter.now.busy_checkpoints = report.busy_checkpoints;
        reporter.now.done = report.listed - report.unreadable;
        reporter.now.parsed = report.parsed;
        reporter.phase(Phase::Finished);
        Ok(report)
    }

    /// The WAL policy for the live generation.
    fn wal(&self) -> Wal {
        Wal::new(
            self.folder.join(database_name(self.live.generation)),
            self.options.wal_trigger_bytes,
            self.options.checkpoint_busy_timeout,
        )
    }

    /// Removes the file list `list` and every stored file no other list uses, in small commits,
    /// then tries to empty the write-ahead log (a reader can hold it back). Returns whether the list was there. Waits, with no
    /// time limit and no way to report it, while another process indexes the repository.
    pub fn drop_list(&mut self, list: &str) -> Result<bool, IndexError> {
        self.refresh()?;
        let _lock = lock_indexing(&self.dir, &self.folder, None)?;
        self.refresh()?;
        let mut wal = self.wal();
        let batch = self.options.list_batch();
        let commit_bytes = self.options.commit_bytes;
        let conn = &mut self.live.conn;
        lists::clear_leftovers(conn, &mut wal, batch)?;
        let dropped = lists::drop_list(conn, &mut wal, list, batch)?;
        let mut quiet = |_: &Progress| {};
        lists::delete_unused(conn, &mut wal, commit_bytes, &mut Reporter::new(&mut quiet))?;
        wal.finish(conn)?;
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

    /// The definitions in list `list` with id `id`, at most `limit` of them before each is
    /// paired with the paths that hold it, sorted by path. Usually one; the same id can be
    /// declared in several files.
    pub fn symbol_by_id(
        &mut self,
        list: &str,
        id: &str,
        limit: usize,
    ) -> Result<Vec<Found>, IndexError> {
        self.read(|conn, checked| query::symbol_by_id(conn, checked, list, id, limit))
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

    /// The definitions in list `list` whose parent has id `id`, sorted by path then id: at
    /// most `limit` definitions with that id are taken as parents, and at most `limit`
    /// children in all before each is paired with the paths that hold it.
    pub fn children(
        &mut self,
        list: &str,
        id: &str,
        limit: usize,
    ) -> Result<Vec<Found>, IndexError> {
        self.read(|conn, checked| query::children(conn, checked, list, id, limit))
    }

    /// Text search in list `list`: the definitions whose id or label has a word starting with
    /// each word of `text`. At most 50: the first in the index's order, sorted by id. Text that
    /// has no letters or digits finds nothing. Only the first 256 bytes and 16 words of `text`
    /// are searched for.
    pub fn search(&mut self, list: &str, text: &str) -> Result<Vec<SearchHit>, IndexError> {
        self.read(|conn, checked| query::search(conn, checked, list, text))
    }
}

/// One indexing run under the lock: leftovers cleared, files stored, the list replaced,
/// vanished lists dropped, unused files deleted, and the final checkpoint.
#[allow(clippy::too_many_arguments)]
fn index_run(
    conn: &mut Connection,
    handle: &ReaderHandle,
    registry: &PackRegistry,
    plan: &SourcePlan,
    list: String,
    options: &IndexOptions,
    wal: &mut Wal,
    reporter: &mut Reporter<'_>,
) -> Result<IndexReport, IndexError> {
    let batch = options.list_batch();
    lists::clear_leftovers(conn, wal, batch)?;
    let mut report = IndexReport {
        list,
        listed: plan.claimed.len(),
        parsed: 0,
        reused: 0,
        failed: 0,
        unreadable: 0,
        deleted: 0,
        wal_peak_bytes: 0,
        trigger_checkpoints: 0,
        busy_checkpoints: 0,
        final_checkpoint_busy: false,
    };
    reporter.now.listed = report.listed;
    reporter.now.phase = Phase::Indexing;
    let entries = parallel::index_files(
        conn,
        handle,
        registry,
        &plan.claimed,
        options,
        wal,
        &mut report,
        reporter,
    )?;
    let commit = match plan.origin {
        Origin::Commit(c) => Some(c.to_string()),
        Origin::Worktree => None,
    };
    lists::replace(conn, wal, &report.list, commit.as_deref(), &entries, batch)?;
    drop(entries);
    reporter.now.done = 0;
    reporter.phase(Phase::Deleting);
    lists::drop_vanished(conn, wal, handle, batch)?;
    report.deleted = lists::delete_unused(conn, wal, options.commit_bytes, reporter)?;
    report.final_checkpoint_busy = wal.finish(conn)?;
    report.wal_peak_bytes = wal.stats.peak_bytes;
    report.trigger_checkpoints = wal.stats.trigger_checkpoints;
    report.busy_checkpoints = wal.stats.busy_checkpoints;
    Ok(report)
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

/// Takes the indexing lock, waiting for as long as another run holds it. When it is held,
/// says so once through `reporter` before waiting.
fn lock_indexing(
    dir: &Dir,
    folder: &Path,
    reporter: Option<&mut Reporter<'_>>,
) -> Result<File, IndexError> {
    let path = folder.join(INDEXING_LOCK);
    let file = dir.open_lock_file(INDEXING_LOCK).map_err(io_error(&path))?;
    match file.try_lock() {
        Ok(()) => return Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            if let Some(reporter) = reporter {
                reporter.phase(Phase::Waiting);
            }
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(io_error(&path)(e)),
    }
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
    fn a_checkpoint_puts_the_busy_timeout_back() {
        let folder = std::env::temp_dir().join(format!(
            "arch-core-index-busy-timeout-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        let options =
            IndexOptions::default().with_checkpoint_busy_timeout(Duration::from_millis(200));
        let mut index = Index::open_with(&folder, options).unwrap();
        // Ends with the final checkpoint, under the short timeout.
        assert!(!index.drop_list("refs/heads/none").unwrap());
        let ms: i64 = index
            .live
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ms, 5000);
        drop(index);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn options_default_to_the_decided_values() {
        let o = IndexOptions::default();
        // Decision log O9l and O9h, and the commit sizes in 09 · Tech Stack and Resource
        // Budget, "As built".
        assert_eq!(o.parse_budget_bytes, 4 * 1024 * 1024);
        assert_eq!(o.wal_trigger_bytes, 128_000_000);
        assert_eq!(o.checkpoint_busy_timeout, Duration::from_secs(2));
        assert_eq!(o.commit_bytes, 16 * 1024 * 1024);
        assert_eq!(o.list_commit_paths, 10_000);
        assert!((1..=8).contains(&o.workers));
        let low = IndexOptions::default()
            .with_workers(0)
            .with_parse_budget_bytes(0);
        assert_eq!((low.workers, low.parse_budget_bytes), (1, 1));
    }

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
