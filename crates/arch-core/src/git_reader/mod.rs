//! Reading a git repository without a checkout and without running `git`.
//!
//! [`GitReader`] opens a repository; each thread takes a [`ReaderHandle`] from it and does all
//! reading through that. A handle lists refs, lists and reads the files at any commit or in the
//! working tree ([`Source::Worktree`]), finds merge-bases, and reports which files changed
//! between two sources and which lines changed in each.
//!
//! Everything goes through `gix`; no process is ever started.
//!
//! # `WORKTREE`
//!
//! The working tree holds what git would show: tracked files plus untracked files that are not
//! ignored (`.gitignore` files, `.git/info/exclude`, `core.excludesFile`). Nested repositories
//! and `.git` are never entered. Content is the raw bytes on disk, with no git filters applied,
//! and a file's [`BlobId`] is computed from those bytes. So with `core.autocrlf` or
//! `text`/`eol` attributes, every file with CRLF on disk gets an id that differs from the ref's;
//! [`ReaderHandle::worktree_filters_active`] reports that case. Not handled: sparse checkout and
//! skip-worktree entries (their files read as deleted), Unicode normalisation or case folding of
//! file names, and Windows, where none of this is proven.
//!
//! # Files
//!
//! Only regular and executable files count. Symbolic links and submodules are skipped, and so
//! are paths that are not valid UTF-8 (counted in [`FileList::skipped`]). A working-tree file
//! that cannot be read (for example, no read permission) fails the listing with [`Error::Io`]
//! rather than going missing; a directory that cannot be read is skipped by the walk, so its
//! tracked files read as deleted. On Unix, working-tree files are opened one directory at a time
//! from the working tree's own descriptor, refusing symbolic links at every step, so a directory
//! inside the working tree swapped for a link during a read cannot lead outside it; a FIFO
//! cannot block a read. The guarantee holds beneath the working-tree root: the root itself is
//! reopened by its path, resolved once at open. Not covered: a hard link inside the working tree to a file elsewhere is read like any
//! file, and gix's own walk reads `.gitignore` files with a blocking open.
//!
//! # Line ranges
//!
//! See [`Hunk`]: 0-based, half-open line ranges on both sides, from git's Myers diff with the
//! slider heuristic that `git diff` also applies.

mod diff;
mod error;
mod filter;
mod ids;
mod refs;
mod tree;
mod worktree;

use std::ops::Range;
use std::path::{Path, PathBuf};

pub use error::{Cause, Error};
pub use filter::PathFilter;
pub use ids::{BlobId, CommitId};

/// Object cache per handle, as the tech-stack page sets it.
const OBJECT_CACHE_BYTES: usize = 512 * 1024;

/// What to read: a ref or revision, a resolved commit, or the working tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// Any single revision git understands: a branch, tag, remote branch, `HEAD`, or a hex id.
    /// It is resolved on every call; use [`ReaderHandle::resolve`] and [`Source::Commit`] to pin
    /// a snapshot across several calls.
    Ref(String),
    /// A resolved commit.
    Commit(CommitId),
    /// The files on disk (see the module docs).
    Worktree,
}

/// Where a [`FileEntry`] was listed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    /// The tree of this commit.
    Commit(CommitId),
    /// The working tree.
    Worktree,
}

/// One file: its path, its blob id, and where it was listed from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileEntry {
    path: String,
    id: BlobId,
    origin: Origin,
}

impl FileEntry {
    /// The repository-relative path, with `/` separators.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The blob id of the file's content when it was listed.
    pub fn id(&self) -> BlobId {
        self.id
    }

    /// Where the entry was listed from.
    pub fn origin(&self) -> Origin {
        self.origin
    }
}

/// The files of one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileList {
    /// Files that passed the filter, sorted by path.
    pub entries: Vec<FileEntry>,
    /// Files left out because their path is not valid UTF-8.
    pub skipped: usize,
}

/// One changed file between two sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// Only on the head side.
    Added(FileEntry),
    /// Only on the base side.
    Deleted(FileEntry),
    /// On both sides with different content.
    Modified {
        /// The base side.
        old: FileEntry,
        /// The head side.
        new: FileEntry,
    },
}

impl FileChange {
    /// The path of the change (the head side's for a modification; both sides share it).
    pub fn path(&self) -> &str {
        match self {
            FileChange::Added(e) | FileChange::Deleted(e) => e.path(),
            FileChange::Modified { new, .. } => new.path(),
        }
    }
}

/// The changes between two sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeList {
    /// Changed files that passed the filter, sorted by path.
    pub changes: Vec<FileChange>,
    /// Paths left out because they are not valid UTF-8. Between two commits this counts changed
    /// paths only; with a `WORKTREE` side it counts every such path on either side, changed or
    /// not, since an unreadable name cannot be compared.
    pub skipped: usize,
}

/// A run of changed lines. Ranges are 0-based and half-open: `before` indexes the base file's
/// lines and `after` the head file's. A pure insertion has an empty `before` (its start is where
/// the lines go), and a pure deletion an empty `after`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hunk {
    /// Lines of the base file that were removed or replaced.
    pub before: Range<u32>,
    /// Lines of the head file that were added or replaced.
    pub after: Range<u32>,
}

/// The changed lines of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineChanges {
    /// Changed line ranges, in order. An added file is one hunk `0..0` → `0..n`, a deleted file
    /// `0..n` → `0..0`.
    Text(Vec<Hunk>),
    /// One side looks binary (a NUL byte in its first 8,000 bytes, as git decides). Treat the
    /// whole file as changed.
    Binary,
}

/// What `HEAD` is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// On a branch with commits.
    Branch {
        /// The full ref name, such as `refs/heads/main`.
        name: String,
        /// The commit it points at.
        target: CommitId,
    },
    /// Detached at a commit.
    Detached(CommitId),
    /// On a branch with no commits yet.
    Unborn {
        /// The full ref name.
        name: String,
    },
}

/// A ref that leads to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefInfo {
    /// The full name, such as `refs/remotes/origin/main`.
    pub name: String,
    /// The short name, such as `origin/main`.
    pub short_name: String,
    /// The commit it leads to (tags are peeled).
    pub target: CommitId,
}

/// The repository's refs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refs {
    /// What `HEAD` is.
    pub head: Head,
    /// Local branches.
    pub local: Vec<RefInfo>,
    /// Remote-tracking branches, including a symbolic `origin/HEAD` once, at its target.
    pub remote: Vec<RefInfo>,
    /// Tags, peeled to their commit.
    pub tags: Vec<RefInfo>,
    /// Refs left out because they do not lead to a commit, are dangling, or are unreadable.
    pub skipped: usize,
}

/// An open repository. Cheap to share across threads; read through [`GitReader::handle`].
#[derive(Clone)]
pub struct GitReader {
    repo: gix::ThreadSafeRepository,
    path: PathBuf,
    /// The canonical working tree, when it belongs to the repository (see `discover`).
    worktree: Option<PathBuf>,
}

impl std::fmt::Debug for GitReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitReader")
            .field("path", &self.path)
            .finish()
    }
}

impl GitReader {
    /// Finds the repository at or above `path`, as git does: from a subdirectory, in a linked
    /// worktree, or a bare repository. Uses the user's git configuration. A repository owned by
    /// another user is opened with reduced trust, as gix decides.
    ///
    /// `WORKTREE` is only available when the working tree's `.git` leads back to the repository
    /// that was opened. A `core.worktree` setting that points elsewhere (for example at a
    /// directory outside the project) makes `WORKTREE` calls return [`Error::NoWorktree`]. The
    /// working tree's path is resolved once, at open, so a symbolic link on the way to it that
    /// changes later does not move where reads land.
    pub fn discover(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        open_with(path, gix::ThreadSafeRepository::discover(path))
    }

    /// Opens the repository at exactly `path` (a working tree or a `.git` directory), reading
    /// only the repository's own configuration: no global or system config, no environment.
    /// For reproducible results, such as in tests.
    pub fn open_isolated(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        open_with(
            path,
            gix::ThreadSafeRepository::open_opts(path, gix::open::Options::isolated()),
        )
    }

    /// A handle for the current thread. Keep it for a batch of reads: it holds the object cache.
    pub fn handle(&self) -> ReaderHandle {
        let mut repo = self.repo.to_thread_local();
        repo.object_cache_size_if_unset(OBJECT_CACHE_BYTES);
        // Pin the resolved working tree; without one, gix may keep a relative or linked path.
        let worktree_ok = match &self.worktree {
            Some(dir) => repo.set_workdir(Some(dir.clone())).is_ok(),
            None => false,
        };
        ReaderHandle {
            repo,
            path: self.path.clone(),
            worktree_ok,
        }
    }
}

fn open_with<E>(
    path: &Path,
    opened: Result<gix::ThreadSafeRepository, E>,
) -> Result<GitReader, Error>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match opened {
        Ok(repo) => {
            let worktree = worktree_belongs_to(&repo);
            let path = worktree
                .clone()
                .unwrap_or_else(|| repo.git_dir().to_path_buf());
            Ok(GitReader {
                repo,
                path,
                worktree,
            })
        }
        Err(e) => {
            if is_unsupported_hash(&e) {
                Err(Error::UnsupportedHash {
                    path: path.to_path_buf(),
                })
            } else {
                Err(Error::NotARepository {
                    path: path.to_path_buf(),
                    source: Box::new(e),
                })
            }
        }
    }
}

/// Whether opening failed on the repository's object format. gix names the config key in that
/// error; the key, not a hash name, is matched, because other errors carry the path.
fn is_unsupported_hash(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = Some(e);
    while let Some(err) = cur {
        if err
            .to_string()
            .to_lowercase()
            .contains("extensions.objectformat")
        {
            return true;
        }
        cur = err.source();
    }
    false
}

/// The canonical working tree, if its `.git` (a directory, a symbolic link to one, or a
/// `gitdir:` file in a linked worktree or submodule) leads to the git directory that was opened.
fn worktree_belongs_to(repo: &gix::ThreadSafeRepository) -> Option<PathBuf> {
    let workdir = repo.work_dir()?.canonicalize().ok()?;
    let dot_git = workdir.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    let target = if meta.is_dir() {
        dot_git
    } else if meta.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        workdir.join(text.trim().strip_prefix("gitdir:")?.trim())
    } else {
        return None;
    };
    (target.canonicalize().ok()? == repo.git_dir().canonicalize().ok()?).then_some(workdir)
}

/// Reads one repository on one thread. Every reading operation lives here.
pub struct ReaderHandle {
    repo: gix::Repository,
    path: PathBuf,
    worktree_ok: bool,
}

impl std::fmt::Debug for ReaderHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReaderHandle")
            .field("path", &self.path)
            .finish()
    }
}

impl ReaderHandle {
    /// The working tree, or the git directory of a bare repository.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lists the files of `source` that pass `filter`, without their content.
    pub fn files(&self, source: &Source, filter: &PathFilter) -> Result<FileList, Error> {
        match source {
            Source::Worktree => self.worktree_files(filter),
            other => {
                let commit = self.commit_of(other)?;
                self.tree_files(commit, filter)
            }
        }
    }

    /// Lists the files directly in `dir` (repository-relative, no trailing `/`) at `source`,
    /// without listing the rest of the tree.
    pub(crate) fn files_in_dir(&self, source: &Source, dir: &str) -> Result<FileList, Error> {
        match source {
            Source::Worktree => self.worktree_files_in_dir(dir),
            other => {
                let commit = self.commit_of(other)?;
                self.tree_files_in_dir(commit, dir)
            }
        }
    }

    /// Reads one file listed by [`ReaderHandle::files`]. Returns the blob id of the bytes
    /// actually read with the bytes. For a `WORKTREE` entry whose content or type changed since
    /// it was listed, returns [`Error::ChangedSinceListed`] instead, so content is never paired
    /// with the wrong id.
    pub fn read(&self, entry: &FileEntry) -> Result<(BlobId, Vec<u8>), Error> {
        match entry.origin {
            Origin::Commit(_) => Ok((entry.id, self.blob(entry.id)?)),
            Origin::Worktree => {
                let (id, bytes) = self.read_worktree_file(&entry.path)?;
                if id != entry.id {
                    return Err(Error::ChangedSinceListed {
                        path: entry.path.clone(),
                    });
                }
                Ok((id, bytes))
            }
        }
    }

    /// Lists `source` and yields each entry with its content, one file at a time.
    pub fn read_all<'a>(
        &'a self,
        source: &Source,
        filter: &PathFilter,
    ) -> Result<impl Iterator<Item = Result<(FileEntry, Vec<u8>), Error>> + 'a, Error> {
        let list = self.files(source, filter)?;
        Ok(list
            .entries
            .into_iter()
            .map(move |entry| self.read(&entry).map(|(_, bytes)| (entry, bytes))))
    }

    pub(crate) fn blob(&self, id: BlobId) -> Result<Vec<u8>, Error> {
        let mut blob = self.repo.find_blob(id.to_gix()).map_err(Error::object)?;
        Ok(std::mem::take(&mut blob.data))
    }

    pub(crate) fn is_shallow(&self) -> bool {
        self.repo.is_shallow().unwrap_or(false)
    }
}
