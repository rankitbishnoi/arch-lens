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
//! are paths that are not valid UTF-8 or longer than 4,096 bytes (counted in
//! [`FileList::skipped`]). A working-tree file that cannot be read (for example, no read
//! permission) fails the listing with [`Error::Io`] rather than going missing; a directory that
//! cannot be read is skipped by the walk, so its tracked files read as deleted. That includes one
//! whose path from the root of the disk is longer than the system takes (1,024 bytes on macOS, 4,096
//! on Linux): the files in it are not counted. On Unix, working-tree files are opened one directory
//! at a time from the working tree's own descriptor, refusing symbolic links at every step, so a directory
//! inside the working tree swapped for a link during a read cannot lead outside it; a FIFO
//! cannot block a read. The guarantee holds beneath the working-tree root: the root itself is
//! reopened by its path, resolved once at open. Not covered: a hard link inside the working tree to a file elsewhere is read like any
//! file, and gix's own walk reads `.gitignore` files with a blocking open.
//!
//! # Limits
//!
//! A repository can hold files and directories of any size, and a very small one can describe a
//! listing with a billion entries. So the reader has ceilings, [`ReadLimits`], set when the
//! repository is opened, and refuses with [`Error::TooLarge`] before it loads what is over one:
//!
//! - **A file** (4 MiB): its size is looked up first, in the object's header or on the open file.
//!   A listing of `WORKTREE` still includes a file over the ceiling, with its id; only reading it
//!   is refused.
//! - **A listing** (64 MiB for a whole source, 4 MiB for one directory): for each entry, its path
//!   (or its name, for one directory) plus 28 bytes. The count stops the walk. At a ref,
//!   directories, links and submodules count too, and a directory's own size is looked up before
//!   it is loaded; in `WORKTREE` only files count. The changes between two commits have the same
//!   ceiling, and only what differs counts. To find it, both versions of every directory that
//!   differs are loaded, and those have the same ceiling again on each side, by size, each time
//!   one is loaded. Two commits that can each be listed never pass that one.
//! - **A path** (4,096 bytes, fixed): a file with a longer one is left out of every listing and of
//!   the changes between two sources, and counted beside them, rather than refused. It still counts
//!   towards the ceiling of the listing.
//! - **A tracked `.gitignore`** (1 MiB, fixed) when `WORKTREE` is walked: gix keeps about 47 times
//!   its size in memory. Looking up files ([`ReaderHandle::worktree_entry`]) goes only into the
//!   folders above them, and refuses only for those in these folders and the root, just before gix
//!   would read them.
//!
//! A line diff has no error: past a limit on its work, [`ReaderHandle::changed_lines`] answers
//! [`LineChanges::WholeFile`]. The limits are constants that count steps, not time, so the same
//! two contents give the same answer on every machine:
//!
//! - **Finding the changes** (1,000,000,000): the lines from the first change to the last, both
//!   sides added, times the most rounds one search may take, which is 256, or 512 from about
//!   65,000 lines, 1,024 from about 262,000, 2,048 from about 1,000,000. So a file of the default
//!   size can only pass it when its lines average under 9 bytes over a long stretch.
//! - **Moving each hunk to where git puts it** (20,000,000,000): the hunks found, times the lines of
//!   both files. A file of 200,000 lines passes it when more than 50,000 separate places changed.
//!
//! Behind them, no single allocation gix makes for an object or the index may pass 64 MiB, or
//! more if a ceiling is raised far enough to need it. That catches a small file stored as a delta
//! on a huge one, which fails with [`Error::Object`]. So does the index of a very large working
//! tree (560,000 files still open), unless `listing_bytes` is raised. `GIT_ALLOC_LIMIT` in the environment overrides it.
//!
//! These are limits on one file, listing or allocation, not on the whole process. Without a
//! ceiling of their own:
//!
//! - the number of refs, and a ref or revision that leads to a large object other than a commit:
//!   it is loaded under the allocation limit only, and the handle keeps the memory;
//! - the time to rebuild objects stored as deltas, a directory or a file: thousands of tiny ones
//!   on one huge object, or a long chain of them, take far longer than their sizes suggest. So do
//!   objects whose compressed data was padded to be far larger than their content;
//! - the work of many line diffs together: the limits are for one file. A
//!   [check](crate::query::Query::check) has one for all of its files;
//! - several large `.gitignore` files on one path, and untracked ones;
//! - names chosen to collide in the hash table that gix makes of git's index where git ignores case.
//!   Many are found, and gix then does not ignore case, but names chosen with that check in mind pass
//!   it: 150,000 folders with 300,000 files took 12.5 s for each walk;
//! - paths in git's index with thousands of folders in them, where git ignores case: gix hashes every
//!   folder above a file from the start of the path, so one path 20,000 folders deep takes 1.5 s for
//!   each walk;
//! - the names gix's own walk of the working tree has queued before they are counted.
//!
//! # Line ranges
//!
//! See [`Hunk`]: 0-based, half-open line ranges on both sides, from git's Myers diff with the
//! slider heuristic that `git diff` also applies.

mod diff;
mod error;
mod filter;
mod ids;
mod limits;
mod lookup;
mod paths;
mod refs;
mod spellings;
mod tree;
mod worktree;

use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

pub(crate) use diff::{LineWork, line_changes_within};
pub use error::{Cause, Error, Oversized};
pub use filter::PathFilter;
pub use ids::{BlobId, CommitId};
pub use limits::ReadLimits;
pub use lookup::{TrackedFiles, WatchPlan};
pub(crate) use paths::{Subtrees, folder_order};
pub use refs::MAX_REVISION_BYTES;
pub(crate) use refs::check_revision;
pub(crate) use worktree::{MAX_PATH_BYTES, There, is_normal_relative_path};

/// Object cache per handle, as the tech-stack page sets it.
const OBJECT_CACHE_BYTES: usize = 512 * 1024;

/// The most read of a `.git` file that names the git directory.
const DOT_GIT_FILE_BYTES: u64 = 64 << 10;

/// What to read: a ref or revision, a resolved commit, or the working tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// `HEAD`, a branch, tag or remote-branch name, or a commit id, as
    /// [`ReaderHandle::resolve`] accepts them; revision expressions such as `HEAD~1` are refused
    /// with [`Error::RevisionNotAllowed`]. It is resolved on every call; use
    /// [`ReaderHandle::resolve`] and [`Source::Commit`] to pin a snapshot across several calls.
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
    /// The file `source` holds at `path` with content `id`, which a stored list says. `None` for a
    /// ref, which may lead elsewhere by now.
    pub(crate) fn listed(path: &str, id: BlobId, source: &Source) -> Option<Self> {
        let origin = match source {
            Source::Commit(commit) => Origin::Commit(*commit),
            Source::Worktree => Origin::Worktree,
            Source::Ref(_) => return None,
        };
        Some(FileEntry {
            path: path.to_owned(),
            id,
            origin,
        })
    }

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
    /// Files left out because their path is not valid UTF-8 or longer than 4,096 bytes, whether or
    /// not the filter would have let them through.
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
#[non_exhaustive]
pub struct ChangeList {
    /// Changed files that passed the filter, sorted by path.
    pub changes: Vec<FileChange>,
    /// Paths left out because they are not valid UTF-8 or longer than 4,096 bytes. Between two
    /// commits this counts changed paths only; with a `WORKTREE` side it counts every such path on
    /// either side, changed or not, since what is not listed cannot be compared.
    pub skipped: usize,
    /// Changed symbolic links and submodules, which are never read: added, deleted, pointed
    /// somewhere else, or swapped with a file (which is in `changes` too). `None` with a
    /// `WORKTREE` side, whose listing does not say.
    pub links: Option<usize>,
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
    /// One side looks binary (a NUL byte in its first 8,000 bytes, as git decides). Which lines
    /// changed is not known.
    Binary,
    /// Working out the ranges would take too much work, so they are not known. The hunk covers
    /// every line of both sides, as if all of them had changed; it is not what git would report.
    /// See "Limits" in the module docs.
    WholeFile(Hunk),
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
    limits: ReadLimits,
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
    ///
    /// Reads are held to the default [`ReadLimits`].
    pub fn discover(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::discover_with(path, ReadLimits::default())
    }

    /// As [`GitReader::discover`], with other size limits.
    ///
    /// The limits also set how much gix may allocate for one object or the index, and that
    /// overrides `gitoxide.objects.allocLimit` in the repository's and the user's git
    /// configuration. `GIT_ALLOC_LIMIT` in the environment still wins over it.
    pub fn discover_with(path: impl AsRef<Path>, limits: ReadLimits) -> Result<Self, Error> {
        let path = path.as_ref();
        let opened = gix::ThreadSafeRepository::discover_opts(
            path,
            Default::default(),
            |options, _trust| options.config_overrides([limits.config_override()]),
        );
        open_with(path, opened, limits)
    }

    /// Opens the repository at exactly `path` (a working tree or a `.git` directory), reading
    /// only the repository's own configuration: no global or system config, no environment.
    /// For reproducible results, such as in tests. Reads are held to the default
    /// [`ReadLimits`].
    pub fn open_isolated(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_isolated_with(path, ReadLimits::default())
    }

    /// As [`GitReader::open_isolated`], with other size limits.
    pub fn open_isolated_with(path: impl AsRef<Path>, limits: ReadLimits) -> Result<Self, Error> {
        let path = path.as_ref();
        let options = gix::open::Options::isolated().config_overrides([limits.config_override()]);
        open_with(
            path,
            gix::ThreadSafeRepository::open_opts(path, options),
            limits,
        )
    }

    /// How far gix trusts the repository: `Full` when the current user owns it (its git
    /// directory, common directory and working tree) or `safe.directory` in the user's or the
    /// system's git configuration allows it; `Reduced` otherwise.
    pub(crate) fn trust(&self) -> gix::sec::Trust {
        self.repo.to_thread_local().git_dir_trust()
    }

    /// The canonical working tree, when it belongs to the repository (see `discover`).
    pub(crate) fn worktree(&self) -> Option<&Path> {
        self.worktree.as_deref()
    }

    /// As [`GitReader::discover_with`], with gix's trust in the repository forced to `trust`,
    /// for tests of what is done with a repository the user does not own.
    #[cfg(test)]
    pub(crate) fn discover_with_trust(
        path: impl AsRef<Path>,
        limits: ReadLimits,
        trust: gix::sec::Trust,
    ) -> Result<Self, Error> {
        let path = path.as_ref();
        let opened = gix::ThreadSafeRepository::discover_opts(
            path,
            Default::default(),
            |options, _trust| {
                options
                    .config_overrides([limits.config_override()])
                    .with_enforced_trust(trust)
            },
        );
        open_with(path, opened, limits)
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
            limits: self.limits,
            longest_path: MAX_PATH_BYTES,
            walk_index: std::cell::RefCell::new(None),
        }
    }
}

fn open_with<E>(
    path: &Path,
    opened: Result<gix::ThreadSafeRepository, E>,
    limits: ReadLimits,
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
                limits,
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
        // gix refuses the same file over this size; the start of one leads nowhere.
        let mut text = String::new();
        let file = std::fs::File::open(&dot_git).ok()?;
        file.take(DOT_GIT_FILE_BYTES)
            .read_to_string(&mut text)
            .ok()?;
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
    limits: ReadLimits,
    /// The longest path listed: always [`MAX_PATH_BYTES`], except in tests of the working tree, since
    /// no system opens a path that long.
    longest_path: usize,
    /// The index as the last walk used it.
    walk_index: std::cell::RefCell<Option<spellings::WalkIndex>>,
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

    /// The repository's common git directory: the `.git` directory that every linked worktree
    /// of the repository shares.
    pub fn common_dir(&self) -> &Path {
        self.repo.common_dir()
    }

    /// The git directory of this working tree, which holds its `HEAD`, `index` and `index.lock`.
    /// In a linked worktree it is not the [common one](Self::common_dir).
    pub fn git_dir(&self) -> &Path {
        self.repo.git_dir()
    }

    /// Lists the files of `source` that pass `filter`, without their content.
    ///
    /// Fails with [`Error::TooLarge`] when the whole source, not only what passes `filter`, is
    /// over [`ReadLimits::listing_bytes`], or for `WORKTREE` when a tracked `.gitignore` is over
    /// 1 MiB.
    pub fn files(&self, source: &Source, filter: &PathFilter) -> Result<FileList, Error> {
        match source {
            Source::Worktree => self.worktree_files(filter),
            other => {
                let commit = self.commit_of(other)?;
                self.tree_files(commit, filter)
            }
        }
    }

    /// The paths [`ReaderHandle::files`] would list, sorted, and how many are left out because
    /// they are not UTF-8 or too long. In `WORKTREE` no file is opened, so one that cannot be read is
    /// listed.
    pub(crate) fn paths(&self, source: &Source) -> Result<(Vec<String>, usize), Error> {
        match source {
            Source::Worktree => self.worktree_paths(),
            other => {
                let list = self.tree_files(self.commit_of(other)?, &PathFilter::all())?;
                let paths = list.entries.into_iter().map(|e| e.path).collect();
                Ok((paths, list.skipped))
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
    ///
    /// A file over [`ReadLimits::file_bytes`] gives [`Error::TooLarge`] without being read, also
    /// when it changed in `WORKTREE` since it was listed.
    pub fn read(&self, entry: &FileEntry) -> Result<(BlobId, Vec<u8>), Error> {
        self.read_at_most(entry, u64::MAX)
    }

    /// As [`ReaderHandle::read`], with a ceiling of `max` bytes if that is lower than the
    /// handle's own.
    pub(crate) fn read_at_most(
        &self,
        entry: &FileEntry,
        max: u64,
    ) -> Result<(BlobId, Vec<u8>), Error> {
        let max = max.min(self.limits.file_bytes);
        match entry.origin {
            Origin::Commit(_) => {
                self.check_object_size(entry.id.to_gix(), Oversized::File, &entry.path, max)?;
                Ok((entry.id, self.blob(entry.id)?))
            }
            Origin::Worktree => {
                let (id, bytes) = self.read_worktree_file(&entry.path, max)?;
                if id != entry.id {
                    return Err(Error::ChangedSinceListed {
                        path: entry.path.clone(),
                    });
                }
                Ok((id, bytes))
            }
        }
    }

    /// Lists `source` and yields each entry with its content, one file at a time. A file over its
    /// ceiling yields [`Error::TooLarge`] in its place.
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

    /// Refuses the object `id`, which is `what` at `path`, if it is over `limit` bytes.
    fn check_object_size(
        &self,
        id: gix::ObjectId,
        what: Oversized,
        path: &str,
        limit: u64,
    ) -> Result<(), Error> {
        match self.object_size(id)? {
            Some(size) if size > limit => Err(Error::TooLarge {
                what,
                path: path.to_owned(),
                size,
                limit,
            }),
            _ => Ok(()),
        }
    }

    /// The size of an object's content, from its header: the content is neither read nor built
    /// from its delta bases. gix fails to build an object that comes out at another length than its
    /// header says, but it can hand out content that this handle still has from an earlier read, and a
    /// crafted repository can hold a longer one under the same id. `None` when the object is missing,
    /// which reading it reports better.
    fn object_size(&self, id: gix::ObjectId) -> Result<Option<u64>, Error> {
        let header = self.repo.try_find_header(id).map_err(Error::object)?;
        Ok(header.map(|h| h.size()))
    }

    /// The content of a blob, whatever its size: check that first.
    fn blob(&self, id: BlobId) -> Result<Vec<u8>, Error> {
        let mut blob = self.repo.find_blob(id.to_gix()).map_err(Error::object)?;
        Ok(std::mem::take(&mut blob.data))
    }

    pub(crate) fn is_shallow(&self) -> bool {
        self.repo.is_shallow().unwrap_or(false)
    }

    /// A reader for the same repository, with the same limits and working tree, that other
    /// threads can take their own handles from.
    pub(crate) fn share(&self) -> GitReader {
        GitReader {
            repo: self.repo.clone().into_sync(),
            path: self.path.clone(),
            worktree: self.worktree_ok.then(|| self.path.clone()),
            limits: self.limits,
        }
    }

    /// The size of a listed file without reading it: its object's header at a ref, its length
    /// on disk in `WORKTREE`, at most the file ceiling. `None` when it cannot be found, which
    /// reading it reports better.
    pub(crate) fn size_of(&self, entry: &FileEntry) -> Option<u64> {
        let size = match entry.origin {
            Origin::Commit(_) => self.object_size(entry.id.to_gix()).ok().flatten()?,
            Origin::Worktree => {
                let workdir = self.workdir().ok()?;
                std::fs::symlink_metadata(workdir.join(&entry.path))
                    .ok()?
                    .len()
            }
        };
        Some(size.min(self.limits.file_bytes))
    }
}
