//! The on-disk index: what the language packs extracted, stored once per file version, with
//! each ref's list of files, a symbol table and text search.
//!
//! The query layer ([`crate::query`]) reads it; no command does yet.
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
//!   the pack's version changes. A file that could not be read is never stored. Beside that it
//!   holds a summary for list-wide counts: how many of the file's definitions are types and
//!   how many callables, and its namespace, with a checksum of their own, so a summary reads
//!   one row per file and none of its definition rows; the summary is stored in front of the
//!   call sites, so it does not read past them either.
//! - **One row per definition**, keyed by its file's row and its position in the file. A
//!   definition's parent is stored as the parent's position, which core guarantees is an
//!   earlier definition of the same file. Indexes on the id and on the label are the symbol
//!   table.
//! - **File lists**, one per ref, commit or working tree ([`list_name`]): each path and the file
//!   version it holds. A list is replaced by the next run on the same source, writing only the
//!   paths that changed. Each list has a version. A commit's list keeps it while its files and
//!   commit stay the same, and gets a new one whenever either changes. A working-tree list gets
//!   a new one on every run, since it cannot see edits to files no pack claims, such as `.arch`
//!   files. Versions restart in a new generation.
//! - **Call edges** are not stored: [`Index::call_edges`] joins one file's call sites to the
//!   list's definitions when asked, through the pack that extracted the file.
//! - **The names each file calls**, as 64-bit hashes of the labels its calls can reach
//!   ([`LanguagePack::call_labels`](crate::extract::LanguagePack::call_labels)): sorted in the
//!   file's row, and one row each in a table sorted by hash. [`Index::callers`] and
//!   [`Index::files_calling`] find the files that call a name there. They depend on the file
//!   alone, so every list that holds it shares them. A file that calls more than 4,096 names is
//!   stored under all of them instead, and one its pack failed on under none.
//! - **What each file imports**, one row per file version in a table of its own, so a whole list
//!   can be joined without reading anything else: a 64-bit hash of the id and label of each of the file's
//!   types, with its top-level type's position; the same hash for each type an import names, and the
//!   hash of each namespace imported whole, each once
//!   ([`LanguagePack::import_target`](crate::extract::LanguagePack::import_target)); and how many
//!   imports the pack could not tell. A file keeps at most 65,536 different imports, and the rest
//!   count as not told. Nothing joins them yet.
//! - **Text search** over every definition's id and label, split into words
//!   (`placeOrder` → `place`, `order`), with an FTS5 prefix index for 2 and 3 characters.
//!   A search returns the first 50 matches in the index's own order within the list, shown
//!   sorted by id (decision log O9g).
//!
//! # Files and processes
//!
//! `ui` and `mcp` may both have a repository's index open. The folder holds:
//!
//! - `index-v5.current`, the pointer: the number of the live generation;
//! - `index-v5-g<N>.sqlite` (with SQLite's `-wal` and `-shm`), generation N, created before the
//!   pointer names it. The `v5` is the version of the tables, so binaries with different
//!   versions never share a file, and another version's files are left alone;
//! - `index-v5-g<N>.lock`, held shared by every process that has generation N open, so a
//!   generation is never deleted under a process using it;
//! - `index-v5.indexing.lock`, held for a whole indexing run, a rebuild or a clean, and shared
//!   by a check. It and the folder are never deleted, so a process opening the index never loses
//!   its way to them.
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
//! one file may extract under its pack's limits (for Java, 16 MiB of id text, 32 MiB of
//! call text and 200,000 call sites of some 150 bytes each). A working-tree file that grows after it was listed is read up to the 4 MiB file
//! ceiling under its smaller share, then refused as changed. Besides that, a run holds a few
//! hundred bytes per listed path, and SQLite its 32 MiB page cache; nothing grows with the
//! number of definitions.
//! [`Progress`] reports where a run is, at most every 100 ms.
//!
//! [`Index::update_worktree`] brings the working tree's list up to date for only the files that
//! changed, under the same lock and through the same steps. It writes the rows that changed in one
//! commit, or, past the bound above, the whole list as a run does. It deletes the stored files it
//! replaced and leaves the other cleaning up, and the last `TRUNCATE`, to a run that reads
//! everything, so the log can stay at up to the 128 MB from which any commit empties it.
//!
//! # Damage
//!
//! Each file version's row holds an xxh3-64 checksum over its fields and its definition rows,
//! seeded from the blob id, and a connection checks it the first time it reads that file. The
//! summary columns have a checksum of their own, checked on every summary read, and a full read
//! of a file also checks that its summary agrees with its rows.
//! The row of what a file imports is under the main checksum and has one of its own, seeded from the
//! stored file's row, for reading it alone.
//! The checksum covers the list of names a file calls, and a file found under a name that is not
//! in its list is damage. [`Index::check`] runs SQLite's `integrity_check` and the text-search
//! table's own check over the whole index, and compares the table of names with the files' lists:
//! a row missing there would hide a caller, and until the check has run nothing would tell. It also
//! checks every row of imports against its own checksum, and that each stored file has one; that the
//! types in it are the file's is checked when the file is loaded.
//!
//! These mean the index file is damaged, and lead to a rebuild:
//!
//! - SQLite's `SQLITE_CORRUPT` (11) with any extended code (`CORRUPT_VTAB` 267,
//!   `CORRUPT_SEQUENCE` 523, `CORRUPT_INDEX` 779), and `SQLITE_NOTADB` (26), from any statement,
//!   decided on the primary code (the low 8 bits);
//! - SQLite's "no such table" (`SQLITE_ERROR`, 1) when the open generation, opened afresh, has no
//!   index tables (its tables dropped under an open connection; a file emptied under one gives
//!   `SQLITE_CORRUPT`);
//! - a checksum that does not match, rows that do not fit together, a stored file's id out of
//!   range, a list of called names that is not sorted, a file without a sound row of imports, a list that points at a missing stored file, a value of the wrong type in a column
//!   read from the index, or a definition found under an id or label it does not have;
//! - a pointer that is not a generation number, names a missing generation, is a link, or is
//!   over 1 MiB; a generation with no tables, one whose tables have another version, or one
//!   that says it has this version but lacks a column this version added;
//! - a failed check.
//!
//! A folder at the pointer's name is damage too, but it is never rebuilt: the index does not
//! remove a folder, and a new pointer cannot replace one. Every call returns
//! [`IndexError::Io`] until it is removed by hand.
//!
//! Every other error is reported as it is ([`IndexError::Database`], [`IndexError::Io`]):
//! `SQLITE_ERROR` otherwise, `INTERNAL`, `PERM`, `ABORT`, `BUSY`, `LOCKED`, `NOMEM`, `READONLY`,
//! `INTERRUPT`, `IOERR`, `NOTFOUND`, `FULL`, `CANTOPEN`, `PROTOCOL`, `SCHEMA`, `TOOBIG`,
//! `CONSTRAINT`, `MISMATCH`, `MISUSE`, `NOLFS`, `AUTH` and `RANGE`, all with their extended
//! codes, errors that are not SQLite's own, and findings that would mean a bug in this code
//! rather than a damaged file. A rebuild would not help with any of them.
//!
//! A rebuild needs the indexing lock. It writes the next generation, empty: its number is one
//! more than any generation the folder holds a file of, its tables are checkpointed into the
//! file itself, and only then does the pointer name it. Old generations are deleted once no
//! process holds them: right away when none does, otherwise at the first indexing run after the
//! last holder has let go, so for a while the folder can hold two generations. Damage is looked
//! at again under the lock before rebuilding, so processes that find it together rebuild once.
//!
//! What callers see:
//!
//! - [`Index::index_source`] rebuilds and carries on its run into the new index;
//!   [`IndexReport::rebuilt`] says the other sources must be indexed again.
//! - Every other call returns [`IndexError::Rebuilt`] once: the index is empty, index the
//!   sources again. Another process's rebuild is returned the same way, once, and
//!   [`Index::generation`] changes.
//! - A query, or [`Index::open`], that finds damage while an indexing run or a check holds the
//!   repository returns [`IndexError::RebuildWaiting`] rather than wait: try again shortly.
//! - One process rebuilds one repository's index at most once an hour. Damage found within the
//!   hour is [`IndexError::Damaged`], until the hour is over or the index is removed with
//!   [`clean`] (`arch-lens cache clean`) once every ArchLens process for the repository has
//!   stopped.
//!
//! The intended order at the start of a server (`ui`, `mcp`): open the index, index the
//! sources, then call [`Index::check`] on a thread of its own with its own `Index`. On
//! [`IndexError::Rebuilt`], [`CheckOutcome::Rebuilt`] or a changed [`Index::generation`], index
//! the sources again on a background thread; meanwhile queries answer from the new, empty index.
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
//! - A name a file calls adds about a page to its commit, and up to four where pages are full, so
//!   the names of one file add about 64 MiB at most when it is stored, and as much when it is deleted.
//! - Files that call more than 4,096 names are searched for the callers of every definition.
//!   Made on purpose, many of them fill page after page of [`Index::callers`]; each page stays
//!   within its limits, and the pages reach the other files in the end.
//! - The bound on the write-ahead log is soft while a reader holds a checkpoint back: nothing
//!   stops the run. Each busy checkpoint is counted in [`Progress`] and the report, and tried
//!   again after the next commit; the log grows by one commit for each.
//! - A repository's folder is named by a 64-bit hash of its path and records nothing else, so
//!   two repositories whose paths hash alike would share lists.
//! - The names a file calls, its types and its imports are stored as 64-bit hashes that are not
//!   cryptographic. Whoever writes two names can make them hash alike, so a match says what a file
//!   probably means, not what it certainly does.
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

mod call_names;
mod callers;
mod calls;
pub(crate) mod changes;
mod check;
mod clean;
mod encode;
mod generations;
mod links;
pub(crate) mod lists;
mod location;
mod parallel;
pub(crate) mod query;
pub(crate) mod schema;
mod store;
pub(crate) mod summary;
mod tokens;
mod update;
mod wal;

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

pub use crate::extract::CallLabel;
use crate::extract::{
    Definition, DefinitionKind, FileExtraction, PackError, PackRegistry, SourcePlan, plan_source,
};
use crate::git_reader::{self, BlobId, Origin, PathFilter, ReaderHandle, Source};
use crate::meaning_write::{Dir, Missing};

pub use clean::{CleanReport, clean, clean_all};
pub use lists::list_name;
pub use location::{default_cache_root, repo_folder};
pub use update::{MayRead, UpdateReport, WorktreeChange};

use generations::{
    IndexingLock, Opened, first_pointer, lock_indexing, open_generation, pointer_bytes,
    try_lock_indexing,
};
use location::{database_name, pointer_name};
use schema::{INDEXING_CACHE_KIB, QUERY_CACHE_KIB, set_cache_kib};
use store::Checked;
use wal::Wal;

/// How many times opening writes the pointer again when it is removed while it opens.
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
    /// The index is damaged (see Damage in the [module docs](self)) and was not rebuilt,
    /// because this process already rebuilt this repository's index within the hour. It stays
    /// as it is until the hour is over, or until every ArchLens process for the repository has
    /// stopped and `arch-lens cache clean` has removed it.
    Damaged {
        /// What was found.
        message: String,
    },
    /// The index was damaged, or another process replaced or removed it, and it is now a new,
    /// empty one: index the sources again. Returned once per change; [`Index::generation`]
    /// tells the same thing to anyone who asks.
    Rebuilt {
        /// What was found, or what happened.
        damage: String,
    },
    /// The index is damaged, and will be rebuilt once the indexing run or check that holds the
    /// repository now has finished: try again shortly.
    RebuildWaiting {
        /// What was found.
        damage: String,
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
            IndexError::Rebuilt { damage } => write!(
                f,
                "the index was replaced by an empty one ({damage}); index the sources again"
            ),
            IndexError::RebuildWaiting { damage } => write!(
                f,
                "the index is damaged ({damage}) and will be rebuilt once the running index or \
                 check ends; try again shortly"
            ),
            IndexError::Reader(e) => write!(f, "reading the repository: {e}"),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IndexError::Io { source, .. } => Some(source),
            IndexError::Database { source, .. } => Some(source.as_ref()),
            IndexError::Damaged { .. }
            | IndexError::Rebuilt { .. }
            | IndexError::RebuildWaiting { .. } => None,
            IndexError::Reader(e) => Some(e),
        }
    }
}

/// SQLite's primary result codes that mean the file is damaged: `SQLITE_CORRUPT` (11), with any
/// extended code, and `SQLITE_NOTADB` (26). Every other code is reported as it is.
pub(crate) const DAMAGE_CODES: [i32; 2] = [11, 26];

/// SQLite's primary code `SQLITE_ERROR`, which is how a table missing under an open connection
/// shows up (its tables dropped by another connection); the open is tried again to tell.
pub(crate) const ERROR_CODE: i32 = 1;

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        let code = match &error {
            rusqlite::Error::SqliteFailure(e, _) => Some(i32::from(e.extended_code)),
            _ => None,
        };
        if let Some(code) = code
            && DAMAGE_CODES.contains(&(code & 0xff))
        {
            return IndexError::Damaged {
                message: format!("SQLite: {error} (code {code})"),
            };
        }
        IndexError::Database {
            code,
            source: Box::new(error),
        }
    }
}

/// A finding that means a bug in this code rather than a damaged file: reported, never
/// rebuilt, so a bug cannot wipe the index.
pub(crate) fn invariant(message: impl Into<String>) -> IndexError {
    IndexError::Database {
        code: None,
        source: message.into().into(),
    }
}

/// An error reading a typed column of a row from the index: a value of another type, or one
/// that does not convert, can only come from a damaged file, since only this code writes it.
/// Every other error is classified as usual.
pub(crate) fn typed(error: rusqlite::Error) -> IndexError {
    match error {
        rusqlite::Error::InvalidColumnType(..)
        | rusqlite::Error::FromSqlConversionFailure(..)
        | rusqlite::Error::IntegralValueOutOfRange(..)
        | rusqlite::Error::Utf8Error(..) => IndexError::Damaged {
            message: format!("a stored value has the wrong type: {error}"),
        },
        other => other.into(),
    }
}

impl From<git_reader::Error> for IndexError {
    fn from(error: git_reader::Error) -> Self {
        IndexError::Reader(error)
    }
}

/// What one [`Index::index_source`] run did, or, for the files it dealt with, one
/// [`Index::update_worktree`] run ([`UpdateReport::index`]).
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
    /// Files, claimed or not, that are in no list because their path is not UTF-8 or longer than
    /// 4,096 bytes. [`Index::update_worktree`] counts those its own walk passed: for a few paths,
    /// only what is at or under them. It does not go into a folder whose name is not UTF-8, so only
    /// a run of [`Index::index_source`] counts the files in there; and a path given to it that is too
    /// long is not counted. Neither counts files in a folder that cannot be read.
    pub skipped: usize,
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
    /// Whether the index was replaced by an empty one before or during this run, because it
    /// was damaged or another process replaced or removed it. This run's list is complete;
    /// every other source must be indexed again.
    pub rebuilt: bool,
}

impl IndexReport {
    fn of(list: String, listed: usize) -> Self {
        IndexReport {
            list,
            listed,
            parsed: 0,
            reused: 0,
            failed: 0,
            unreadable: 0,
            skipped: 0,
            deleted: 0,
            wal_peak_bytes: 0,
            trigger_checkpoints: 0,
            busy_checkpoints: 0,
            final_checkpoint_busy: false,
            rebuilt: false,
        }
    }

    fn count_wal(&mut self, wal: &Wal) {
        self.wal_peak_bytes = wal.stats.peak_bytes;
        self.trigger_checkpoints = wal.stats.trigger_checkpoints;
        self.busy_checkpoints = wal.stats.busy_checkpoints;
    }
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
    rebuild_interval: Duration,
    check_pause: Duration,
    join: calls::JoinLimits,
    page: callers::PageLimits,
    update: update::UpdateLimits,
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
            rebuild_interval: REBUILD_INTERVAL,
            check_pause: Duration::ZERO,
            join: calls::JoinLimits::default(),
            page: callers::PageLimits::default(),
            update: update::UpdateLimits::default(),
        }
    }
}

/// The shortest time between two rebuilds of one repository's index by one process.
const REBUILD_INTERVAL: Duration = Duration::from_secs(60 * 60);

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

    /// For tests only: the shortest time between two rebuilds of the index by this process
    /// (one hour).
    #[doc(hidden)]
    pub fn with_rebuild_interval(mut self, interval: Duration) -> Self {
        self.rebuild_interval = interval;
        self
    }

    /// For tests only: how long [`Index::check`] waits inside its read transaction before
    /// checking (none).
    #[doc(hidden)]
    pub fn with_check_pause(mut self, pause: Duration) -> Self {
        self.check_pause = pause;
        self
    }

    /// For tests only. The most files and folders one [`Index::update_worktree`] run looks at, and
    /// the most it opens (default 20,000 of each).
    #[doc(hidden)]
    pub fn with_update_steps(mut self, steps: usize) -> Self {
        self.update.steps = steps;
        self
    }

    /// For tests only. How long one [`Index::update_worktree`] run waits for one
    /// [`MayRead::Yes`] (default 5 s); in all it waits six times that.
    #[doc(hidden)]
    pub fn with_update_wait(mut self, wait: Duration) -> Self {
        self.update.wait = wait;
        self
    }

    /// For tests and measurement only. The most text one call-edges join may work through:
    /// calls, targets, lookup keys, definitions handed to the linker, and what the linker spends
    /// itself (default 1 GiB).
    #[doc(hidden)]
    pub fn with_join_work_bytes(mut self, bytes: u64) -> Self {
        self.join.work_bytes = bytes;
        self
    }

    /// For tests and measurement only. The most memory, by the index's estimate, the lookups of
    /// one call-edges join may hold besides the joined file (default 64 MiB).
    #[doc(hidden)]
    pub fn with_join_held_bytes(mut self, bytes: u64) -> Self {
        self.join.held_bytes = bytes;
        self
    }

    /// For tests and measurement only. The most memory, by the index's estimate, the edges of
    /// one call-edges join may hold (default 256 MiB).
    #[doc(hidden)]
    pub fn with_join_edge_bytes(mut self, bytes: u64) -> Self {
        self.join.edge_bytes = bytes;
        self
    }

    /// For tests and measurement only. The most lookups one call-edges join may send to the index
    /// (default 20,000).
    #[doc(hidden)]
    pub fn with_join_lookups(mut self, lookups: usize) -> Self {
        self.join.lookups = lookups;
        self
    }

    /// For tests and measurement only. The most files one page of callers searches (default
    /// 1,000).
    #[doc(hidden)]
    pub fn with_page_files(mut self, files: usize) -> Self {
        self.page.files = files.max(1);
        self
    }

    /// For tests and measurement only. The most rows of the table of names one page of callers
    /// reads (default 20,000).
    #[doc(hidden)]
    pub fn with_page_rows(mut self, rows: usize) -> Self {
        self.page.rows = rows.max(1);
        self
    }

    /// For tests and measurement only. The callers and the bytes of them after which a page ends
    /// (default 10,000 and 16 MiB).
    #[doc(hidden)]
    pub fn with_page_callers(mut self, callers: usize, bytes: u64) -> Self {
        self.page.callers = callers.max(1);
        self.page.bytes = bytes.max(1);
        self
    }

    /// For tests and measurement only. The most definition text one call-edges join may read
    /// through to index stored files' members (default 1 GiB).
    #[doc(hidden)]
    pub fn with_join_scanned_bytes(mut self, bytes: u64) -> Self {
        self.join.scanned_bytes = bytes;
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

/// The calls from one definition to another, in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallEdge {
    /// The calling definition's id.
    pub from: String,
    /// The called definition's id.
    pub to: String,
    /// `Resolved` when any of the calls is resolved, `Guessed` otherwise.
    pub label: CallLabel,
    /// The 0-based lines of the resolved calls, sorted, each once.
    pub resolved_lines: Vec<u32>,
    /// The 0-based lines of the guessed calls, sorted, each once. A line with a call of each
    /// label is in both.
    pub guessed_lines: Vec<u32>,
}

/// The call edges of one file ([`Index::call_edges`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct CallEdges {
    /// One edge per (from, to), sorted by from then to.
    pub edges: Vec<CallEdge>,
    /// Whether a limit stopped the join early, so the edges of the calls it had not reached
    /// are missing. See [`Index::call_edges`].
    pub truncated: bool,
    /// Whether the file's calls were not joined at all, so having no edges says nothing about
    /// them: its pack failed on it or does not join calls, or it was stored by a pack, or a pack
    /// version, that the registry given does not have.
    pub unlinked: bool,
}

/// A definition that calls another, in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Caller {
    /// The path of the file with the calls: the first in path order that holds this content.
    pub path: Arc<str>,
    /// Whether more paths of the list hold the same content.
    pub more_paths: bool,
    /// The calling definition's id.
    pub from: String,
    /// As [`CallEdge::label`].
    pub label: CallLabel,
    /// As [`CallEdge::resolved_lines`].
    pub resolved_lines: Vec<u32>,
    /// As [`CallEdge::guessed_lines`].
    pub guessed_lines: Vec<u32>,
}

/// One page of the callers of a definition ([`Index::callers`]).
///
/// It never says that these are all the callers: a file can call the definition in a way its
/// pack does not see. An empty list means that no caller was found in the files searched.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Callers {
    /// The callers found on this page, sorted by path then by the calling definition's id.
    pub callers: Vec<Caller>,
    /// Files of the list that call something with the definition's name, searched for this page.
    pub files_searched: usize,
    /// Such files not searched yet, on this page or one before it.
    pub files_left: usize,
    /// Whether there can be more of them than `files_left`, which is counted over at most 20,000
    /// rows of the table of names.
    pub files_left_or_more: bool,
    /// How many of the files searched had calls that could not be joined, so callers in them can
    /// be missing: a limit of [`Index::call_edges`] was reached, or the file was stored by a pack
    /// that does not join calls or that the registry given does not have.
    pub files_cut: usize,
    /// The list has the id only as a type, which nothing calls: call its constructors' ids.
    pub not_callable: bool,
    /// More than 64 files declare the id, or so much text that they cannot be read here.
    /// Nothing was searched.
    pub too_many_declarations: bool,
    /// The page asked for goes on from one of an older version of the list, or of another
    /// question. Nothing was searched: start again without `after`.
    pub list_changed: bool,
    /// Where the next page starts, or `None` when there are no more files to search.
    pub next: Option<CallersAfter>,
}

/// Where the next page of [`Index::callers`] or [`Index::files_calling`] starts. It is good for
/// the same question while the list does not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallersAfter {
    generation: u64,
    version: i64,
    /// The hash of what was asked.
    what: u64,
    /// The last stored file the pages so far have dealt with.
    row: i64,
    /// The files left after it, when all of them were counted.
    left: Option<usize>,
}

/// A file that calls something with one name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallingFile {
    /// The file's path: the first in path order that holds this content.
    pub path: String,
    /// Whether more paths of the list hold the same content.
    pub more_paths: bool,
}

/// One page of the files that call something with one name ([`Index::files_calling`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FilesCalling {
    /// The files found on this page, sorted by path.
    pub files: Vec<CallingFile>,
    /// As [`Callers::files_left`].
    pub files_left: usize,
    /// As [`Callers::files_left_or_more`].
    pub files_left_or_more: bool,
    /// As [`Callers::list_changed`].
    pub list_changed: bool,
    /// Where the next page starts, or `None` when there are no more files.
    pub next: Option<CallersAfter>,
}

/// The generation a process has open.
pub(crate) struct Live {
    pub(crate) generation: u64,
    pub(crate) conn: Connection,
    pub(crate) checked: Checked,
    /// Held shared while the generation is open; released when this is dropped.
    pub(crate) _lock: File,
}

/// One repository's index, opened from its folder.
///
/// Every method first reads the pointer and moves to the live generation, so take `&mut self`;
/// share an `Index` between threads behind a lock, or open one per thread.
pub struct Index {
    folder: PathBuf,
    dir: Dir,
    live: Live,
    /// The pointer's bytes when it named the open generation.
    seen: Vec<u8>,
    /// A replacement of the index (a rebuild here, or another process's) that no call has
    /// told the caller about yet.
    unreported: Option<String>,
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

/// What [`Index::check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CheckOutcome {
    /// Both checks passed.
    Clean,
    /// SQLite's integrity check passed, but the text-search check could not get the write lock
    /// it needs, twice, because another connection was writing. Nothing is wrong that is known;
    /// the next check runs it again.
    FtsCheckSkipped {
        /// Why it could not run.
        reason: String,
    },
    /// A check failed, and the index was replaced by an empty one: index the sources again.
    Rebuilt {
        /// What the check found.
        damage: String,
    },
}

/// What reading the pointer again found.
enum Refresh {
    /// It names the open generation.
    Same,
    /// It names another generation, which is now open.
    Moved,
    /// It has been removed.
    Gone,
}

/// Why an index can be replaced without damage being found here.
const MOVED: &str = "another process replaced the index";
const REMOVED: &str = "the index was removed";

/// The damage `error` reports, when it is damage found while opening.
fn damage_message(error: &IndexError) -> Option<String> {
    match error {
        IndexError::Damaged { message } => Some(message.clone()),
        _ => None,
    }
}

/// Opens the live generation, writing the first pointer when there is none (under `held`, or
/// waiting for the indexing lock).
fn open_live(
    dir: &Dir,
    folder: &Path,
    held: Option<&IndexingLock>,
) -> Result<(Live, Vec<u8>), IndexError> {
    for _ in 0..OPEN_ATTEMPTS {
        match open_generation(dir, folder)? {
            Opened::Live(live, bytes) => return Ok((live, bytes)),
            Opened::NoPointer => match held {
                Some(lock) => first_pointer(dir, folder, lock)?,
                None => first_pointer(dir, folder, &lock_indexing(dir, folder, None)?)?,
            },
        }
    }
    Err(IndexError::Io {
        path: folder.join(pointer_name()),
        source: io::Error::other(format!(
            "the pointer was removed {OPEN_ATTEMPTS} times while the index was being opened"
        )),
    })
}

impl Index {
    /// Opens the index in `folder` (usually from [`repo_folder`]), creating the folder, with
    /// mode 0700 on Unix, and an empty index when there is none. The folder itself must not be
    /// a symbolic link, and on Unix no one but its owner may have any access to it: a folder
    /// another user can read or write is refused, since what is stored there is served as the
    /// repository's contents.
    ///
    /// A damaged index is rebuilt here, empty, when no indexing run or check holds the
    /// repository; when one does, this returns [`IndexError::RebuildWaiting`] rather than wait.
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
        let (live, seen) = match open_live(&dir, &folder, None) {
            Ok(opened) => opened,
            Err(error) => {
                let Some(damage) = damage_message(&error) else {
                    return Err(error);
                };
                let Some(lock) = try_lock_indexing(&dir, &folder)? else {
                    return Err(IndexError::RebuildWaiting { damage });
                };
                // Again under the lock: another process may have rebuilt it meanwhile.
                match open_live(&dir, &folder, Some(&lock)) {
                    Ok(opened) => opened,
                    Err(error) => {
                        let Some(damage) = damage_message(&error) else {
                            return Err(error);
                        };
                        let g = generations::rebuild(
                            &dir,
                            &folder,
                            options.rebuild_interval,
                            &damage,
                            &lock,
                        )?;
                        let opened = open_live(&dir, &folder, Some(&lock))?;
                        generations::sweep(&dir, &folder, g, &lock)?;
                        opened
                    }
                }
            }
        };
        Ok(Index {
            folder,
            dir,
            live,
            seen,
            unreported: None,
            options,
        })
    }

    /// The folder the index is in.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The number of the generation this `Index` has open. It changes only when the index is
    /// replaced (rebuilt, or removed and made again), so a caller that keeps several `Index`
    /// values can compare it to learn that the sources need indexing again.
    pub fn generation(&self) -> u64 {
        self.live.generation
    }

    /// The damage `error` reports, if it is damage: [`IndexError::Damaged`], or SQLite's
    /// "no such table" when the open generation, opened afresh, has no tables (its tables were
    /// dropped under an open connection).
    fn damage(&self, error: &IndexError) -> Option<String> {
        match error {
            IndexError::Damaged { message } => Some(message.clone()),
            IndexError::Database { code: Some(c), .. } if c & 0xff == ERROR_CODE => {
                match schema::open(
                    &self.folder.join(database_name(self.live.generation)),
                    false,
                ) {
                    Err(IndexError::Damaged { message }) => Some(format!("{error}; {message}")),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Reads the pointer and moves to the generation it names, if that is not the open one.
    fn refresh(&mut self) -> Result<Refresh, IndexError> {
        match pointer_bytes(&self.dir, &self.folder)? {
            None => Ok(Refresh::Gone),
            Some(bytes) if bytes == self.seen => Ok(Refresh::Same),
            Some(_) => match open_generation(&self.dir, &self.folder)? {
                Opened::NoPointer => Ok(Refresh::Gone),
                Opened::Live(live, bytes) => {
                    self.live = live;
                    self.seen = bytes;
                    Ok(Refresh::Moved)
                }
            },
        }
    }

    /// As [`Index::refresh`], holding the indexing lock: a removed pointer is written again, to
    /// a new generation. Returns whether this moved to another generation.
    fn refresh_held(&mut self, lock: &IndexingLock) -> Result<bool, IndexError> {
        match self.refresh()? {
            Refresh::Same => Ok(false),
            Refresh::Moved => Ok(true),
            Refresh::Gone => {
                first_pointer(&self.dir, &self.folder, lock)?;
                match self.refresh()? {
                    Refresh::Gone => Err(IndexError::Io {
                        path: self.folder.join(pointer_name()),
                        source: io::Error::new(
                            io::ErrorKind::NotFound,
                            "the index's pointer was removed while the indexing lock was held",
                        ),
                    }),
                    _ => Ok(true),
                }
            }
        }
    }

    /// Replaces the damaged live generation with a new, empty one, moves this `Index` to it,
    /// then deletes the generations no process holds any more. Fails with
    /// [`IndexError::Damaged`] when this process rebuilt the index within the hour.
    fn rebuild(&mut self, lock: &IndexingLock, damage: &str) -> Result<(), IndexError> {
        let g = generations::rebuild(
            &self.dir,
            &self.folder,
            self.options.rebuild_interval,
            damage,
            lock,
        )?;
        // Move first: this `Index`'s shared lock on the old generation goes with it, so the
        // sweep can delete it.
        match open_generation(&self.dir, &self.folder)? {
            Opened::Live(live, bytes) => {
                self.live = live;
                self.seen = bytes;
            }
            Opened::NoPointer => {
                return Err(IndexError::Io {
                    path: self.folder.join(pointer_name()),
                    source: io::Error::other("the pointer vanished during a rebuild"),
                });
            }
        }
        self.unreported = Some(damage.to_owned());
        generations::sweep(&self.dir, &self.folder, g, lock)
    }

    /// Runs `f` in one read transaction on the live generation, ended before returning.
    fn read_once<T>(
        &mut self,
        f: &impl Fn(&Connection, &mut Checked) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        let Live { conn, checked, .. } = &mut self.live;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let out = f(&tx, checked)?;
        tx.commit()?;
        Ok(out)
    }

    /// Runs a query: on the live generation, in one read transaction. Damage is looked at
    /// again under the indexing lock, taken only if it is free, and rebuilt if it is still
    /// there; a replaced index is reported once as [`IndexError::Rebuilt`].
    pub(crate) fn read<T>(
        &mut self,
        f: impl Fn(&Connection, &mut Checked) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        if let Some(damage) = self.unreported.take() {
            return Err(IndexError::Rebuilt { damage });
        }
        let damage = match self.refresh() {
            Ok(Refresh::Same) => match self.read_once(&f) {
                Ok(out) => return Ok(out),
                Err(e) => self.damage(&e).ok_or(e)?,
            },
            Ok(Refresh::Moved) => {
                return Err(IndexError::Rebuilt {
                    damage: MOVED.to_owned(),
                });
            }
            Ok(Refresh::Gone) => REMOVED.to_owned(),
            Err(e) => self.damage(&e).ok_or(e)?,
        };
        let Some(lock) = try_lock_indexing(&self.dir, &self.folder)? else {
            return Err(IndexError::RebuildWaiting { damage });
        };
        let again = match self.refresh_held(&lock) {
            Ok(true) => return Err(IndexError::Rebuilt { damage }),
            Ok(false) => self.read_once(&f),
            Err(e) => Err(e),
        };
        match again {
            Ok(out) => Ok(out),
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
                self.unreported = None;
                Err(IndexError::Rebuilt { damage })
            }
        }
    }

    /// Notes that another process replaced the index, for the caller to be told.
    fn note_moved(&mut self) {
        self.unreported.get_or_insert_with(|| MOVED.to_owned());
    }

    /// Takes the indexing lock, waiting for as long as another run holds it, and moves to the
    /// live generation, rebuilding it when it is damaged.
    fn hold(&mut self, reporter: Option<&mut Reporter<'_>>) -> Result<IndexingLock, IndexError> {
        // Let go of a replaced generation before waiting, so it can be deleted; anything else
        // this finds is found again under the lock.
        if let Ok(Refresh::Moved) = self.refresh() {
            self.note_moved();
        }
        let lock = lock_indexing(&self.dir, &self.folder, reporter)?;
        // The pointer may have moved while this waited; it cannot move while the lock is held.
        match self.refresh_held(&lock) {
            Ok(true) => self.note_moved(),
            Ok(false) => {}
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
            }
        }
        generations::sweep(&self.dir, &self.folder, self.live.generation, &lock)?;
        Ok(lock)
    }

    /// Indexes the files of `source` that pass `filter` and that a pack in `registry` claims:
    /// each file whose content and pack have no stored result is read and extracted, on
    /// several threads with at most 4 MiB of source being parsed at once, and stored; the rest
    /// reuse what is stored. Then the source's file list is replaced, lists whose ref or
    /// working-tree folder has gone are dropped, and every stored file no list uses any more is
    /// deleted, in small commits, with the write-ahead log kept under decision log O9h's 256 MB
    /// except for the case under Known limits in the [module docs](self).
    ///
    /// Waits while another process (or another `Index` in this one) indexes or checks the same
    /// repository, with no time limit. Fails only when the source cannot be listed or the index
    /// cannot be written; a file that cannot be read or extracted is counted in the report.
    /// Damage found on the way is rebuilt and the run carries on into the new, empty index
    /// ([`IndexReport::rebuilt`]).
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
        let lock = self.hold(Some(&mut reporter))?;
        let list = list_name(handle, source)?;
        let plan = plan_source(handle, source, filter, registry)?;
        let mut report = match self.run(handle, registry, &plan, list.clone(), &mut reporter) {
            Ok(report) => report,
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
                self.run(handle, registry, &plan, list, &mut reporter)?
            }
        };
        // Told here; if the run had failed, the next call would tell it.
        report.rebuilt = self.unreported.take().is_some();
        reporter.now.busy_checkpoints = report.busy_checkpoints;
        reporter.now.done = report.listed - report.unreadable;
        reporter.now.parsed = report.parsed;
        reporter.phase(Phase::Finished);
        Ok(report)
    }

    /// One indexing run on the live generation, under the lock, with the indexing page cache.
    fn run(
        &mut self,
        handle: &ReaderHandle,
        registry: &PackRegistry,
        plan: &SourcePlan,
        list: String,
        reporter: &mut Reporter<'_>,
    ) -> Result<IndexReport, IndexError> {
        self.with_indexing_cache(|conn, options, wal| {
            index_run(conn, handle, registry, plan, list, options, wal, reporter)
        })
    }

    /// Runs `write` on the live generation with the page cache for indexing.
    fn with_indexing_cache<T>(
        &mut self,
        write: impl FnOnce(&mut Connection, &IndexOptions, &mut Wal) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        let mut wal = self.wal();
        let conn = &mut self.live.conn;
        set_cache_kib(conn, INDEXING_CACHE_KIB)?;
        let result = write(conn, &self.options, &mut wal);
        let restored = set_cache_kib(conn, QUERY_CACHE_KIB);
        let out = result?;
        restored?;
        Ok(out)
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
    /// then tries to empty the write-ahead log (a reader can hold it back). Returns whether the
    /// list was there. Waits, with no time limit and no way to report it, while another process
    /// indexes or checks the repository. When the index was damaged (it is rebuilt) or replaced
    /// by another process, returns [`IndexError::Rebuilt`] without dropping anything: the new
    /// index may hold the list again if it was indexed since, so call again to drop it.
    pub fn drop_list(&mut self, list: &str) -> Result<bool, IndexError> {
        let lock = self.hold(None)?;
        if let Some(damage) = self.unreported.take() {
            return Err(IndexError::Rebuilt { damage });
        }
        match self.drop_once(list) {
            Ok(dropped) => Ok(dropped),
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
                self.unreported = None;
                Err(IndexError::Rebuilt { damage })
            }
        }
    }

    fn drop_once(&mut self, list: &str) -> Result<bool, IndexError> {
        let mut wal = self.wal();
        let batch = self.options.list_batch();
        let commit_bytes = self.options.commit_bytes;
        let conn = &mut self.live.conn;
        lists::clear_leftovers(conn, &mut wal, batch)?;
        let dropped = lists::drop_list(conn, &mut wal, list, batch)?;
        let mut quiet = |_: &Progress| {};
        let reporter = &mut Reporter::new(&mut quiet);
        lists::delete_unused(conn, &mut wal, commit_bytes, None, reporter)?;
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

    /// The call edges of the file at `path` in list `list`: its call sites joined to the
    /// definitions of the same list, by the pack in `registry` that stored the file
    /// ([`LanguagePack::call_linker`](crate::extract::LanguagePack::call_linker)). `None` when
    /// the list does not hold the path. A file whose pack failed or does not join calls, and one
    /// stored by a pack or pack version `registry` does not have, give no edges, with
    /// [`CallEdges::unlinked`] set. The Java pack labels every edge
    /// [`Guessed`](CallLabel::Guessed).
    ///
    /// Edges are worked out on each call, from what the list holds now, so a file's edges
    /// and their labels can change when other files of the list change. Only edges out of this
    /// file's definitions are found; [`Index::callers`] finds those into a definition.
    ///
    /// The file itself is held once; its pack's limits bound it (for Java, 200,000 calls and
    /// 32 MiB of call text). Besides that the join is bounded: at most 20,000 lookups sent to
    /// the index and 2,000,000 answered in all; a lookup by id, or by parent and label, that
    /// finds more than 64 definitions stops the join; at most 64 MiB, by the index's estimate,
    /// of other stored files, answers and keys held, and 256 MiB of edges, enough for an edge
    /// from every one of 200,000 calls; at most 1 GiB of text worked through (the calls, the
    /// targets named, lookup keys, definitions handed to the pack, and what the pack counts
    /// itself); and at most 1 GiB of definition text read through, once per stored file, to index
    /// its members.
    /// Not bounded is SQLite's own search for a key, which is slow in a crafted index file with
    /// ids or labels of megabytes.
    /// Past any of them [`CallEdges::truncated`] is set and the edges of the calls joined so
    /// far are returned.
    pub fn call_edges(
        &mut self,
        registry: &PackRegistry,
        list: &str,
        path: &str,
    ) -> Result<Option<CallEdges>, IndexError> {
        let limits = self.options.join;
        self.read(|conn, checked| calls::call_edges(conn, checked, registry, limits, list, path))
    }

    /// One page of the callers of the definition with id `id` in list `list`, or `None` when the
    /// list does not hold the id. Start with `after` `None`, and go on with [`Callers::next`]
    /// until it is `None`.
    ///
    /// The index stores which names each file calls
    /// ([`LanguagePack::call_labels`](crate::extract::LanguagePack::call_labels)). This takes the
    /// list's files that call the definition's name and joins just those calls, as
    /// [`Index::call_edges`] does, so nothing else is read and the edges are the same. Several
    /// files can declare one id; edges name the id, so one search serves them all.
    ///
    /// Files the pack failed on have no calls stored: they are in no count here.
    ///
    /// A page searches at most 1,000 files and reads at most 20,000 rows of the table of names,
    /// where the rows of files in other lists count too, so a page can be empty and still have a
    /// `next`. The first page reads up to 20,000 rows more to count the files left. A page ends after
    /// the file that brings it to 10,000 callers or 16 MiB of them; the callers in one file can
    /// pass that, up to the 256 MiB of edges of an [`Index::call_edges`] join. Its files
    /// share the limits of one [`Index::call_edges`] join, and count towards them themselves,
    /// except for the first. A file that does not fit in what is left goes to the next page, where
    /// it is the first. One that does not fit even there, or has a call whose lookup finds more
    /// than 64 definitions, is counted in [`Callers::files_cut`] and keeps the callers found.
    ///
    /// When finding out about the definition's own type uses up the limits, which a type declared in
    /// many large files can do, each page searches one file and cuts it. Whoever goes through every
    /// page should stop after a few such pages in a row and say so.
    pub fn callers(
        &mut self,
        registry: &PackRegistry,
        list: &str,
        id: &str,
        after: Option<&CallersAfter>,
    ) -> Result<Option<Callers>, IndexError> {
        let (join, page, generation) = (self.options.join, self.options.page, self.live.generation);
        self.read(|conn, checked| {
            callers::callers(
                conn, checked, registry, join, page, generation, list, id, after,
            )
        })
    }

    /// One page of the files of list `list` that call something labelled `label`, or `None` when
    /// the list is not stored: the files [`Index::callers`] would search, paged in the same way.
    /// None of them is read, so a file here need not have an edge to anything. When a definition
    /// with this label is added, removed or changed, these are the files whose edges it can
    /// change directly; the pack's docs say which labels one change concerns.
    pub fn files_calling(
        &mut self,
        list: &str,
        label: &str,
        after: Option<&CallersAfter>,
    ) -> Result<Option<FilesCalling>, IndexError> {
        let (page, generation) = (self.options.page, self.live.generation);
        self.read(|conn, _| callers::files_calling(conn, page, generation, list, label, after))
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
    let mut report = IndexReport::of(list, plan.claimed.len());
    report.skipped = plan.skipped;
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
    clean_up(conn, handle, options, wal, &mut report, reporter)?;
    Ok(report)
}

/// The end of a full run: vanished lists dropped, unused files deleted, the final checkpoint.
fn clean_up(
    conn: &mut Connection,
    handle: &ReaderHandle,
    options: &IndexOptions,
    wal: &mut Wal,
    report: &mut IndexReport,
    reporter: &mut Reporter<'_>,
) -> Result<(), IndexError> {
    reporter.now.done = 0;
    reporter.phase(Phase::Deleting);
    lists::drop_vanished(conn, wal, handle, options.list_batch())?;
    report.deleted = lists::delete_unused(conn, wal, options.commit_bytes, None, reporter)?;
    report.final_checkpoint_busy = wal.finish(conn)?;
    report.count_wal(wal);
    Ok(())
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

    fn sqlite_error(code: i32) -> IndexError {
        IndexError::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ))
    }

    #[test]
    fn classify_every_primary_code() {
        // Every primary code SQLite defines, 1 to 28 (16 and 24 are unused).
        for code in 1..=28 {
            let damage = matches!(sqlite_error(code), IndexError::Damaged { .. });
            assert_eq!(damage, code == 11 || code == 26, "primary code {code}");
        }
        // CORRUPT with every extended code SQLite has for it.
        for code in [11, 267, 523, 779] {
            assert!(
                matches!(sqlite_error(code), IndexError::Damaged { .. }),
                "extended code {code}"
            );
        }
        // Extended forms of reported codes stay reported, with their code.
        for code in [261, 266, 522, 1034, 2067, 264, 517] {
            match sqlite_error(code) {
                IndexError::Database { code: Some(c), .. } => assert_eq!(c, code),
                other => panic!("extended code {code}: {other:?}"),
            }
        }
        // Errors that are not SQLite's own are reported.
        assert!(matches!(
            IndexError::from(rusqlite::Error::QueryReturnedNoRows),
            IndexError::Database { code: None, .. }
        ));

        // Findings that mean a bug in this code, not a damaged file, are reported too.
        let folder =
            std::env::temp_dir().join(format!("arch-core-index-classify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        let conn = schema::open(&folder.join("t.sqlite"), true).unwrap();
        conn.execute_batch(
            "INSERT INTO refs(ref_id, name, indexed_at, version) VALUES(1, 'refs/heads/x', 0, 1);
             INSERT INTO ref_files(ref_id, path, blob_id) VALUES(1, 'a', 99);",
        )
        .unwrap();
        assert!(matches!(
            lists::check_complete(&conn, 1, "refs/heads/x"),
            Err(IndexError::Database { code: None, .. })
        ));
        drop(conn);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// A fresh index folder for one in-crate test.
    fn scratch_index(name: &str) -> (PathBuf, Index) {
        let folder =
            std::env::temp_dir().join(format!("arch-core-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let index = Index::open(&folder).unwrap();
        (folder, index)
    }

    #[test]
    fn triggers_full_is_reported() {
        let (folder, mut index) = scratch_index("full");
        let pages: i64 = index
            .live
            .conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        index
            .live
            .conn
            .pragma_update(None, "max_page_count", pages)
            .unwrap();
        let big = "x".repeat(1 << 20);
        let written = index.read(|conn, _| {
            conn.execute("INSERT INTO meta(key, value) VALUES('big', ?1)", [&big])?;
            Ok(())
        });
        match written {
            Err(IndexError::Database { code: Some(c), .. }) => assert_eq!(c & 0xff, 13),
            other => panic!("{other:?}"),
        }
        assert_eq!(index.generation(), 1);
        drop(index);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn triggers_interrupt_is_reported() {
        let (folder, mut index) = scratch_index("interrupt");
        let handle = index.live.conn.get_interrupt_handle();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let interrupter = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                    handle.interrupt();
                }
            })
        };
        let counted = index.read(|conn, _| {
            Ok(conn.query_row(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n)
                 SELECT count(*) FROM n",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        });
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        interrupter.join().unwrap();
        match counted {
            Err(IndexError::Database { code: Some(c), .. }) => assert_eq!(c & 0xff, 9),
            other => panic!("{other:?}"),
        }
        assert_eq!(index.generation(), 1);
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
