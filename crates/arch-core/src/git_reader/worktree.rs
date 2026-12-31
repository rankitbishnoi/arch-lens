//! Files of the working tree, read from disk.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::EmissionMode;

use super::limits::{ENTRY_BYTES, MAX_GITIGNORE_BYTES};
use super::paths::{Subtrees, folder_of, is_under, listable};
use super::{
    BlobId, CommitId, Error, FileEntry, FileList, Origin, Oversized, PathFilter, ReaderHandle,
};

/// How much of a file over the ceiling is held at a time while it is hashed.
const HASH_PIECE_BYTES: usize = 64 << 10;

/// Looks up which paths have a regular file on disk, reached without a symbolic link, whether or
/// not a listing would include it. Opens nothing. It remembers the last directory it went into,
/// so many paths in one deep directory, in path order, look at each directory above them once.
pub(crate) struct OnDisk<'w> {
    workdir: &'w Path,
    /// A directory under the working tree, no link among it and its parents; `""` for the root.
    dir: String,
    /// How many files and folders were looked at.
    pub(crate) looked: usize,
}

/// What [`OnDisk::look`] found at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum There {
    /// A regular file.
    File,
    /// A directory.
    Folder,
    /// Nothing, or something that is never listed, such as a symbolic link.
    Neither,
}

impl OnDisk<'_> {
    /// Whether there is one at `path` (repository-relative, `/`-separated). A path that is not
    /// plainly under the working tree, such as one with a `..`, has none.
    pub(crate) fn has(&mut self, path: &str) -> std::io::Result<bool> {
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Ok(false);
        }
        let (at, there) = self.look(path)?;
        Ok(at.len() == path.len() && there == There::File)
    }

    /// What is at `path`, a repository-relative path without a `..`. When something on the way
    /// to it is not a directory, the answer is that thing and its path: no file is under it.
    pub(crate) fn look<'p>(&mut self, path: &'p str) -> std::io::Result<(&'p str, There)> {
        let parent = folder_of(path);
        while !is_under(parent.as_bytes(), self.dir.as_bytes()) {
            let up = self.dir.rfind('/').unwrap_or(0);
            self.dir.truncate(up);
        }
        let there = |kind: Option<std::fs::FileType>| match kind {
            Some(kind) if kind.is_file() => There::File,
            Some(kind) if kind.is_dir() => There::Folder,
            _ => There::Neither,
        };
        while self.dir.len() < parent.len() {
            let from = self.dir.len() + usize::from(!self.dir.is_empty());
            let end = parent[from..].find('/').map_or(parent.len(), |i| from + i);
            let at = &path[..end];
            let kind = there(self.kind(at)?);
            if kind != There::Folder {
                return Ok((at, kind));
            }
            self.dir.replace_range(.., at);
        }
        Ok((path, there(self.kind(path)?)))
    }

    /// What is at `path`, a link itself and not what it leads to; `None` when nothing is.
    fn kind(&mut self, path: &str) -> std::io::Result<Option<std::fs::FileType>> {
        self.looked += 1;
        match std::fs::symlink_metadata(self.workdir.join(path)) {
            Ok(meta) => Ok(Some(meta.file_type())),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

/// How often a file that keeps getting shorter while it is hashed is tried before giving up.
const HASH_ATTEMPTS: usize = 3;

impl ReaderHandle {
    /// The working tree, if the repository has one that belongs to it (see
    /// [`GitReader::discover`](super::GitReader::discover)).
    pub(crate) fn workdir(&self) -> Result<&Path, Error> {
        if !self.worktree_ok {
            return Err(Error::NoWorktree);
        }
        self.repo.workdir().ok_or(Error::NoWorktree)
    }

    /// The files [`Self::walk_paths`] finds, each with its id. The names are collected and
    /// counted first, so a listing over its ceiling stops before any file is opened.
    fn walk(
        &self,
        patterns: Vec<BString>,
        filter: &PathFilter,
        only_in: Option<&str>,
    ) -> Result<FileList, Error> {
        let workdir = self.workdir()?.to_path_buf();
        let (paths, skipped) = self.walk_paths(patterns, filter, only_in)?;
        let mut entries = Vec::with_capacity(paths.len());
        for path in paths {
            // Listed as a regular file; if it has gone or changed type since, leave it out. An
            // unreadable file fails the listing with `Io` rather than silently going missing.
            if let Some(id) = hash_regular_file(&workdir, &path, self.limits.file_bytes)? {
                entries.push(FileEntry {
                    path,
                    id,
                    origin: Origin::Worktree,
                });
            }
        }
        Ok(FileList { entries, skipped })
    }

    /// Walks the working tree as git does, with `patterns` as pathspecs (none: everything), or
    /// for the files directly in the directory `only_in`. Returns the paths found, sorted, and
    /// how many were left out because they are not UTF-8 or too long. Opens none of the files.
    fn walk_paths(
        &self,
        patterns: Vec<BString>,
        filter: &PathFilter,
        only_in: Option<&str>,
    ) -> Result<(Vec<String>, usize), Error> {
        let workdir = self.workdir()?.to_path_buf();
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        self.check_tracked_gitignores(&workdir, &index)?;
        self.walk_checked(index, patterns, filter, only_in)
    }

    /// [`Self::walk_paths`] once the tracked `.gitignore` files that gix will read are known to be
    /// within their ceiling.
    fn walk_checked(
        &self,
        index: gix::worktree::Index,
        patterns: Vec<BString>,
        filter: &PathFilter,
        only_in: Option<&str>,
    ) -> Result<(Vec<String>, usize), Error> {
        let options = self
            .repo
            .dirwalk_options()
            .map_err(Error::object)?
            .emit_tracked(true)
            .emit_untracked(EmissionMode::Matching)
            .emit_ignored(None)
            .recurse_repositories(false);
        let index = self.walk_index(&index)?;
        let walk = self
            .walk_repo(&index)?
            .dirwalk_iter(index, patterns, Default::default(), options)
            .map_err(Error::object)?;
        let (what, limit) = match only_in {
            Some(_) => (Oversized::Directory, self.limits.directory_bytes),
            None => (Oversized::Listing, self.limits.listing_bytes),
        };
        let mut counted: u64 = 0;
        let mut paths = Vec::new();
        let mut skipped = 0;
        for item in walk {
            let item = item.map_err(Error::object)?;
            let entry = item.entry;
            if entry.disk_kind != Some(Kind::File)
                || !matches!(entry.status, Status::Tracked | Status::Untracked)
            {
                continue;
            }
            let name = match only_in {
                Some(dir) => match name_directly_in(dir.as_bytes(), &entry.rela_path) {
                    Some(name) => name,
                    None => continue,
                },
                None => entry.rela_path.as_slice(),
            };
            // Counted before the filter, as at a ref: gix has listed it either way.
            counted = counted.saturating_add(name.len() as u64 + ENTRY_BYTES);
            if counted > limit {
                return Err(Error::TooLarge {
                    what,
                    path: only_in.unwrap_or_default().to_owned(),
                    size: counted,
                    limit,
                });
            }
            match listable(&entry.rela_path, self.longest_path) {
                Some(path) if filter.matches(path) => paths.push(path.to_owned()),
                Some(_) => {}
                None => skipped += 1,
            }
        }
        paths.sort_unstable();
        Ok((paths, skipped))
    }

    /// Refuses a tracked `.gitignore` over [`MAX_GITIGNORE_BYTES`] before gix's walk reads it
    /// whole. An untracked one is the user's own file and is not checked.
    fn check_tracked_gitignores(
        &self,
        workdir: &Path,
        index: &gix::index::State,
    ) -> Result<(), Error> {
        for entry in tracked_gitignores(index) {
            let path = entry.path(index);
            let size = match gitignore_at(workdir, path)? {
                Gitignore::Size(size) => size,
                // Left out by a sparse checkout: gix reads it from the repository instead.
                Gitignore::Missing if is_left_out(entry) => {
                    self.object_size(entry.id)?.unwrap_or_default()
                }
                Gitignore::Missing | Gitignore::Unreadable => continue,
            };
            if size > MAX_GITIGNORE_BYTES {
                return Err(too_large(&path.to_str_lossy(), size, MAX_GITIGNORE_BYTES));
            }
        }
        Ok(())
    }

    pub(crate) fn worktree_files(&self, filter: &PathFilter) -> Result<FileList, Error> {
        self.walk(Vec::new(), filter, None)
    }

    /// The paths of [`Self::worktree_files`] with every file let through, none of them opened.
    pub(crate) fn worktree_paths(&self) -> Result<(Vec<String>, usize), Error> {
        self.walk_paths(Vec::new(), &PathFilter::all(), None)
    }

    /// For each of `paths`, whether the working-tree file there has the content that `commit` holds at
    /// that path: `None` when it holds none. `false` for one that cannot be read. Hashes each file that
    /// `commit` holds.
    pub(crate) fn same_as_commit(
        &self,
        commit: CommitId,
        paths: &[&str],
    ) -> Result<Vec<Option<bool>>, Error> {
        let workdir = self.workdir()?;
        let held = self.tree_files(commit, &PathFilter::all())?.entries;
        Ok(paths
            .iter()
            .map(|&path| {
                let at = held.binary_search_by(|e| e.path.as_str().cmp(path));
                let at = at.ok()?;
                let id = hash_regular_file(workdir, path, self.limits.file_bytes);
                Some(matches!(id, Ok(Some(id)) if id == held[at].id))
            })
            .collect())
    }

    /// The working-tree files directly in `dir` (repository-relative, no trailing `/`), by the
    /// same rules as a full listing, walking only `dir`. Files deeper down are walked past, but
    /// neither counted nor opened.
    pub(crate) fn worktree_files_in_dir(&self, dir: &str) -> Result<FileList, Error> {
        let literal = BString::from(format!(":(top,literal){dir}"));
        self.walk(vec![literal], &PathFilter::all(), Some(dir))
    }

    /// The entry for one working-tree path, by the same rules as a full listing, without
    /// walking the whole tree: for a watcher event.
    ///
    /// `path` must be repository-relative and normalised (`src/a.java`, no `.`, `..`, leading
    /// `/` or backslashes), outside any `.git` directory, and with no symbolic link among its
    /// parent directories; otherwise [`Error::InvalidPath`]. A segment that HFS+ or NTFS would
    /// treat as `.git` (such as `git~1`) is refused too, although a full listing of `WORKTREE`
    /// includes files under such a directory. Returns `None` when the path is
    /// missing, ignored, a symbolic link, inside a nested repository, or otherwise not listed.
    ///
    /// Fails with [`Error::TooLarge`] when a tracked `.gitignore` in the root or a folder above
    /// `path` is over 1 MiB.
    pub fn worktree_entry(&self, path: &str) -> Result<Option<FileEntry>, Error> {
        let workdir = self.workdir()?.to_path_buf();
        check_relative_path(&workdir, path)?;
        // Only a regular file can be an entry; a directory would be looked up with everything
        // under it.
        match std::fs::symlink_metadata(workdir.join(path)) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Ok(None),
        }
        let found = self.look_up(vec![path.to_owned()])?.files;
        if !found.iter().any(|f| f == path) {
            return Ok(None);
        }
        let id = hash_regular_file(&workdir, path, self.limits.file_bytes)?;
        Ok(id.map(|id| FileEntry {
            path: path.to_owned(),
            id,
            origin: Origin::Worktree,
        }))
    }

    /// Looks paths up on disk (see [`OnDisk`]).
    pub(crate) fn on_disk(&self) -> Result<OnDisk<'_>, Error> {
        Ok(OnDisk {
            workdir: self.workdir()?,
            dir: String::new(),
            looked: 0,
        })
    }

    /// Whether a listing of the working tree would include each of `paths`, by the rules of
    /// [`Self::worktree_entry`]; `None` where that cannot be told. One walk for all of them, and
    /// no file is opened.
    pub(crate) fn worktree_lists(&self, paths: &[&str]) -> Vec<Option<bool>> {
        let Ok(workdir) = self.workdir() else {
            return vec![None; paths.len()];
        };
        let usable: Vec<bool> = paths
            .iter()
            .map(|path| check_relative_path(workdir, path).is_ok())
            .collect();
        let literals: Vec<BString> = paths
            .iter()
            .zip(&usable)
            .filter(|&(_, &usable)| usable)
            .map(|(path, _)| BString::from(format!(":(top,literal){path}")))
            .collect();
        if literals.is_empty() {
            return vec![None; paths.len()];
        }
        let found = self.walk_paths(literals, &PathFilter::all(), None);
        paths
            .iter()
            .zip(usable)
            .map(|(&path, usable)| {
                let (found, _) = found.as_ref().ok()?;
                usable.then(|| found.binary_search_by(|f| f.as_str().cmp(path)).is_ok())
            })
            .collect()
    }

    /// Whether git leaves some tracked files out of the working tree on purpose: a sparse
    /// checkout, or entries marked skip-worktree by hand. Their files read as deleted.
    pub(crate) fn worktree_is_sparse(&self) -> Result<bool, Error> {
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        Ok(index.is_sparse()
            || index
                .entries()
                .iter()
                .any(|e| e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)))
    }

    /// Reads and hashes one working-tree file, failing if it is no longer a regular file or is
    /// over `max` bytes.
    pub(crate) fn read_worktree_file(
        &self,
        path: &str,
        max: u64,
    ) -> Result<(BlobId, Vec<u8>), Error> {
        let workdir = self.workdir()?;
        match read_regular_file(workdir, path, max)? {
            Some(found) => Ok(found),
            None => Err(Error::ChangedSinceListed {
                path: path.to_owned(),
            }),
        }
    }

    /// Whether git would transform file content between the repository and the disk:
    /// `core.autocrlf` is `true` or `input`, or a `.gitattributes` file (or
    /// `.git/info/attributes`) sets `text`, `eol`, `crlf`, `filter` (for example LFS), `ident` or
    /// `working-tree-encoding`. When it does, the affected files on disk get blob ids that differ
    /// from the ref's, since the reader hashes raw bytes.
    ///
    /// An attributes file over [`ReadLimits::file_bytes`](super::ReadLimits::file_bytes) gives
    /// [`Error::TooLarge`].
    pub fn worktree_filters_active(&self) -> Result<bool, Error> {
        let workdir = self.workdir()?.to_path_buf();
        let config = self.repo.config_snapshot();
        if let Some(value) = config.string("core.autocrlf") {
            let value = value.to_str_lossy().to_lowercase();
            if matches!(value.as_str(), "true" | "input" | "yes" | "on" | "1") {
                return Ok(true);
            }
        }
        // `info/` lives in the common directory, shared by linked worktrees. It is inside the
        // repository, so it is read the way git reads it, following a symbolic link.
        let info = self.repo.common_dir().join("info").join("attributes");
        let max = self.limits.file_bytes;
        match read_attributes(&info, max) {
            Ok(Content::Whole(bytes)) if sets_content_attribute(&bytes) => return Ok(true),
            Ok(Content::Whole(_)) => {}
            Ok(Content::Over(size)) => return Err(too_large(".git/info/attributes", size, max)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(Error::Io { path: info, source }),
        }
        let filter = PathFilter::new(&[".gitattributes"], &[])?;
        let attribute_files = self.walk(Vec::new(), &filter, None)?;
        for entry in attribute_files.entries {
            if let Some((_, bytes)) = read_regular_file(&workdir, &entry.path, max)?
                && sets_content_attribute(&bytes)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Whether `entry` is named `.gitignore`, in any case: on a file system that ignores it, another
/// spelling is the same file.
fn is_gitignore(index: &gix::index::State, entry: &gix::index::Entry) -> bool {
    let path = entry.path(index);
    let name = path.rfind_byte(b'/').map_or(path, |i| path[i + 1..].into());
    name.eq_ignore_ascii_case(b".gitignore")
}

fn tracked_gitignores(index: &gix::index::State) -> impl Iterator<Item = &gix::index::Entry> {
    index
        .entries()
        .iter()
        .filter(|entry| is_gitignore(index, entry))
}

/// Whether `entry` is marked as left out of the working tree, as a sparse checkout does.
fn is_left_out(entry: &gix::index::Entry) -> bool {
    entry
        .flags
        .contains(gix::index::entry::Flags::SKIP_WORKTREE)
}

/// What is on disk where a `.gitignore` may be.
enum Gitignore {
    /// A regular file of this size.
    Size(u64),
    /// Nothing, or not a regular file reached without symbolic links.
    Missing,
    /// Something this process may not open. gix cannot read it either: the walk skips a directory
    /// like that, and hashing reports a file like that.
    Unreadable,
}

fn gitignore_at(workdir: &Path, path: &BStr) -> Result<Gitignore, Error> {
    match open_beneath(workdir, path) {
        Ok(Some((_, size))) => Ok(Gitignore::Size(size)),
        Ok(None) => Ok(Gitignore::Missing),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(Gitignore::Unreadable),
        Err(source) => Err(gitignore_io(workdir, path, source)),
    }
}

fn gitignore_io(workdir: &Path, path: &BStr, source: std::io::Error) -> Error {
    Error::Io {
        path: workdir.join(path.to_str_lossy().as_ref()),
        source,
    }
}

/// Keeps gix from reading a tracked `.gitignore` over [`MAX_GITIGNORE_BYTES`] on a walk that goes
/// into some of the folders: each is checked before the walk goes into it.
///
/// It goes from the folder on disk, not through the names in the index: the index can spell a
/// folder in a way that differs as text but is the same folder on this disk.
pub(super) struct Gitignores<'a> {
    workdir: &'a Path,
    index: &'a gix::index::State,
    /// Those over the ceiling that a sparse checkout leaves out, which gix reads from the
    /// repository instead: by path in lower case, the path in the index and the size.
    left_out: HashMap<Vec<u8>, (&'a BStr, u64)>,
    /// The folders that hold a tracked one, with its paths in the index. Filled when first
    /// needed, and opens no file.
    tracked: Option<HashMap<FolderId, Vec<&'a BStr>>>,
    /// How many files and folders were looked at.
    pub(super) looked: usize,
}

impl<'a> Gitignores<'a> {
    /// For a walk to the paths `within`.
    pub(super) fn new(
        handle: &ReaderHandle,
        workdir: &'a Path,
        index: &'a gix::index::State,
        within: &Subtrees,
    ) -> Result<Self, Error> {
        let mut left_out = HashMap::new();
        // The mark first: it is at hand, and the names of a large index are not.
        for entry in index.entries() {
            if !is_left_out(entry) || !is_gitignore(index, entry) {
                continue;
            }
            let path = entry.path(index);
            if !path
                .to_str()
                .is_ok_and(|path| within.touch(folder_of(path)))
            {
                continue;
            }
            let size = handle.object_size(entry.id)?.unwrap_or_default();
            if size > MAX_GITIGNORE_BYTES {
                left_out.insert(path.to_ascii_lowercase(), (path, size));
            }
        }
        Ok(Gitignores {
            workdir,
            index,
            left_out,
            tracked: None,
            looked: 0,
        })
    }

    /// Fails when the `.gitignore` in `folder` (`""` for the root) is tracked and over the
    /// ceiling. An untracked one is the user's own file.
    pub(super) fn check(&mut self, folder: &str) -> Result<(), Error> {
        let name = if folder.is_empty() {
            ".gitignore".to_owned()
        } else {
            format!("{folder}/.gitignore")
        };
        self.looked += 1;
        let on_disk = std::fs::symlink_metadata(self.workdir.join(&name));
        let (tracked, size) = match on_disk {
            Ok(meta) if meta.is_file() => {
                if meta.len() <= MAX_GITIGNORE_BYTES {
                    return Ok(());
                }
                match self.tracked_as(&name)? {
                    Some(tracked) => (tracked, meta.len()),
                    None => return Ok(()),
                }
            }
            // A FIFO, for one: gix would wait for someone to write to it.
            Ok(meta) if !meta.is_dir() && !meta.is_symlink() => {
                let why = "a .gitignore that is not a file; refusing to open it";
                let source = std::io::Error::new(std::io::ErrorKind::InvalidInput, why);
                return Err(gitignore_io(
                    self.workdir,
                    name.as_bytes().as_bstr(),
                    source,
                ));
            }
            _ => match self.left_out.get(&name.as_bytes().to_ascii_lowercase()) {
                Some((tracked, size)) => {
                    return Err(too_large(
                        &tracked.to_str_lossy(),
                        *size,
                        MAX_GITIGNORE_BYTES,
                    ));
                }
                None => return Ok(()),
            },
        };
        // gix cannot read what this process may not open.
        match gitignore_at(self.workdir, name.as_bytes().as_bstr())? {
            Gitignore::Unreadable => Ok(()),
            _ => Err(too_large(&tracked, size, MAX_GITIGNORE_BYTES)),
        }
    }

    /// The path the index has for the `.gitignore` found on disk at `name`; `None` when it is not
    /// tracked.
    ///
    /// Folders are compared, not the files in them: git and editors replace a file, so looked at
    /// twice it can be two files, while its folder stays.
    fn tracked_as(&mut self, name: &str) -> Result<Option<String>, Error> {
        if self.index.entry_index_by_path(name.into()).is_ok() {
            return Ok(Some(name.to_owned()));
        }
        let workdir = self.workdir;
        let id = |path: &BStr| folder_id(workdir, path).map_err(|e| gitignore_io(workdir, path, e));
        if self.tracked.is_none() {
            let mut found: HashMap<_, Vec<_>> = HashMap::new();
            for entry in tracked_gitignores(self.index) {
                let path = entry.path(self.index);
                self.looked += 1;
                if let Some(id) = id(path)? {
                    found.entry(id).or_default().push(path);
                }
            }
            self.tracked = Some(found);
        }
        self.looked += 1;
        let Some(here) = id(name.into())? else {
            // Gone since the file was found in it: it cannot be told, so it is refused.
            return Ok(Some(name.to_owned()));
        };
        let same_folder = self.tracked.iter().filter_map(|tracked| tracked.get(&here));
        for path in same_folder.flatten() {
            // `.GitIgnore` is this file only where the disk ignores case. If not, it is judged for
            // itself, as a listing does.
            if path.ends_with(b".gitignore")
                || matches!(gitignore_at(workdir, path)?, Gitignore::Size(size) if size > MAX_GITIGNORE_BYTES)
            {
                return Ok(Some(path.to_str_lossy().into_owned()));
            }
        }
        Ok(None)
    }
}

/// Tells folders apart on this disk, whatever name they are reached by.
#[cfg(unix)]
type FolderId = (u64, u64);
#[cfg(not(unix))]
type FolderId = PathBuf;

/// The folder on disk that holds `path`; `None` when there is none, or it cannot be reached.
fn folder_id(workdir: &Path, path: &BStr) -> std::io::Result<Option<FolderId>> {
    let folder = path.rfind_byte(b'/').map_or(&b""[..], |i| &path[..i]);
    let Ok(folder) = gix::path::from_byte_slice(folder) else {
        return Ok(None);
    };
    let folder = workdir.join(folder);
    #[cfg(unix)]
    let id = std::fs::symlink_metadata(folder).map(|meta| {
        use std::os::unix::fs::MetadataExt as _;
        (meta.dev(), meta.ino())
    });
    // Unproven, like everything on non-Unix platforms.
    #[cfg(not(unix))]
    let id = folder.canonicalize();
    match id {
        Ok(id) => Ok(Some(id)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

fn too_large(path: &str, size: u64, limit: u64) -> Error {
    Error::TooLarge {
        what: Oversized::File,
        path: path.to_owned(),
        size,
        limit,
    }
}

/// What a read with a ceiling found.
#[derive(Debug, PartialEq, Eq)]
enum Content {
    /// All of it.
    Whole(Vec<u8>),
    /// More than the ceiling: the size, as far as it is known.
    Over(u64),
}

/// Reads all of `reader`, whose size was `size` when it was opened, unless it is over `max`. A
/// size already over is refused without reading. A file that has grown since is read to one byte
/// past the ceiling, which is enough to know.
fn read_whole(reader: impl Read, size: u64, max: u64) -> std::io::Result<Content> {
    if size > max {
        return Ok(Content::Over(size));
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(size).unwrap_or(usize::MAX))?;
    reader.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Ok(Content::Over(bytes.len() as u64));
    }
    Ok(Content::Whole(bytes))
}

/// [`read_whole`] for an open file. One that grew past the ceiling is reported at the size it
/// has now.
fn read_file(file: &std::fs::File, size: u64, max: u64) -> std::io::Result<Content> {
    match read_whole(file, size, max)? {
        Content::Over(read) => Ok(Content::Over(file.metadata()?.len().max(read))),
        whole => Ok(whole),
    }
}

/// The content of the attributes file in the git directory, following a symbolic link as git
/// does.
fn read_attributes(path: &Path, max: u64) -> std::io::Result<Content> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    read_file(&file, size, max)
}

/// The blob id of `bytes`.
fn hash(bytes: &[u8]) -> Result<BlobId, Error> {
    gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
        .map(BlobId::from_gix)
        .map_err(Error::object)
}

/// The blob id of the first `size` bytes of `reader`, read a piece at a time. `None` when there
/// are fewer.
fn hash_in_pieces(mut reader: impl Read, size: u64) -> std::io::Result<Option<BlobId>> {
    let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
    hasher.update(&gix::objs::encode::loose_header(
        gix::objs::Kind::Blob,
        size,
    ));
    let mut piece = vec![0; HASH_PIECE_BYTES];
    let mut left = size;
    while left > 0 {
        let want = usize::try_from(left).map_or(piece.len(), |left| left.min(piece.len()));
        match reader.read(&mut piece[..want]) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                hasher.update(&piece[..n]);
                left -= n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let id = hasher.try_finalize().map_err(std::io::Error::other)?;
    Ok(Some(BlobId::from_gix(id)))
}

/// The blob id of `path` under `workdir`, for a listing. `None` as for [`read_regular_file`].
///
/// A file over `max` bytes is hashed in pieces, so a large file is listed like any other. The id
/// covers the length it had when it was opened, so a log that keeps growing still lists. One
/// that got shorter is tried again, then reported as [`Error::ChangedSinceListed`].
fn hash_regular_file(workdir: &Path, path: &str, max: u64) -> Result<Option<BlobId>, Error> {
    hash_with(&mut Opener::new(workdir), path, max, true)
}

/// [`hash_regular_file`], opening through `opener`. Without `larger`, a file over `max` bytes is
/// refused with [`Error::TooLarge`].
pub(super) fn hash_with(
    opener: &mut Opener<'_>,
    path: &str,
    max: u64,
    larger: bool,
) -> Result<Option<BlobId>, Error> {
    let workdir = opener.workdir;
    let io = |source| Error::Io {
        path: workdir.join(path),
        source,
    };
    for _ in 0..HASH_ATTEMPTS {
        let Some((file, size)) = opener.open(path.as_bytes()).map_err(io)? else {
            return Ok(None);
        };
        if size > max && !larger {
            return Err(too_large(path, size, max));
        }
        if size > max {
            if let Some(id) = hash_in_pieces(&file, size).map_err(io)? {
                return Ok(Some(id));
            }
        } else if let Content::Whole(bytes) = read_whole(&file, size, max).map_err(io)? {
            return hash(&bytes).map(Some);
        }
        // It got shorter, or grew past the ceiling: start again from what it is now.
    }
    Err(Error::ChangedSinceListed {
        path: path.to_owned(),
    })
}

/// Reads `path` under `workdir` if it is a regular file, with its blob id. `None` when it is
/// missing or is not a regular file, including when it, or a directory on the way to it, is a
/// symbolic link. [`Error::TooLarge`] when it is over `max` bytes.
fn read_regular_file(
    workdir: &Path,
    path: &str,
    max: u64,
) -> Result<Option<(BlobId, Vec<u8>)>, Error> {
    let io = |source| Error::Io {
        path: workdir.join(path),
        source,
    };
    let Some((file, size)) = open_beneath(workdir, path.as_bytes()).map_err(io)? else {
        return Ok(None);
    };
    match read_file(&file, size, max).map_err(io)? {
        Content::Whole(bytes) => Ok(Some((hash(&bytes)?, bytes))),
        Content::Over(size) => Err(too_large(path, size, max)),
    }
}

/// Opens `path` (relative, `/`-separated) under `workdir`: see [`Opener`].
fn open_beneath(workdir: &Path, path: &[u8]) -> std::io::Result<Option<(std::fs::File, u64)>> {
    Opener::new(workdir).open(path)
}

/// How many levels of directories an [`Opener`] keeps open, besides the last one it went into.
#[cfg(unix)]
const LEVELS_KEPT: usize = 32;

/// Opens files under `workdir` one directory at a time, each step relative to the directory
/// opened before it and refusing symbolic links (`O_NOFOLLOW`). The file itself is opened without
/// blocking, so a FIFO cannot hang the read, and must be a regular file. Because each step opens
/// from the previous step's descriptor rather than by name, swapping a directory below `workdir`
/// for a symbolic link at any moment cannot lead outside `workdir`. `workdir` itself is opened by
/// its (resolved) path, so the guarantee holds beneath it, not for a later change to `workdir` or
/// a directory above it.
///
/// It stays in the directory of the last file, and keeps those above it open, so the next file
/// near it takes fewer steps. That holds a directory as it was: use one for a short time.
pub(super) struct Opener<'w> {
    workdir: &'w Path,
    /// How many files and directories were opened, or tried.
    pub(super) opened: usize,
    /// The directory it is in, under `workdir`; `""` for that itself.
    #[cfg(unix)]
    dir: Vec<u8>,
    /// `workdir`, and the first directories on the way to `dir`, each with where it ends in `dir`.
    #[cfg(unix)]
    levels: Vec<(usize, std::os::fd::OwnedFd)>,
    /// `dir`, when it is further down than `levels` go.
    #[cfg(unix)]
    deepest: Option<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl<'w> Opener<'w> {
    pub(super) fn new(workdir: &'w Path) -> Self {
        Opener {
            workdir,
            opened: 0,
            dir: Vec::new(),
            levels: Vec::new(),
            deepest: None,
        }
    }

    /// Opens the file at `path` (relative, `/`-separated). `None` when the path is gone or is not
    /// a regular file reached without symbolic links; otherwise the file and its size.
    pub(super) fn open(&mut self, path: &[u8]) -> std::io::Result<Option<(std::fs::File, u64)>> {
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};

        if path
            .split(|b| *b == b'/')
            .any(|part| matches!(part, b"" | b"." | b".."))
        {
            return Ok(None);
        }
        let (folder, name) = match path.rfind_byte(b'/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => (&b""[..], path),
        };
        if !self.enter(folder)? {
            return Ok(None);
        }
        let Some(dir) = self.here() else {
            return Ok(None);
        };
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = openat(dir, name, flags, Mode::empty());
        self.opened += 1;
        let Some(fd) = unless_gone(file)? else {
            return Ok(None);
        };
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Ok(None);
        }
        let size = u64::try_from(stat.st_size).unwrap_or(u64::MAX);
        Ok(Some((std::fs::File::from(fd), size)))
    }

    /// The directory it is in.
    fn here(&self) -> Option<&std::os::fd::OwnedFd> {
        self.deepest
            .as_ref()
            .or_else(|| self.levels.last().map(|(_, fd)| fd))
    }

    /// Goes to `folder` from the nearest directory above it that is still open. False when a
    /// directory on the way is gone or is not one.
    fn enter(&mut self, folder: &[u8]) -> std::io::Result<bool> {
        use rustix::fs::{CWD, Mode, OFlags, openat};

        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        if self.levels.is_empty() {
            self.opened += 1;
            match unless_gone(openat(CWD, self.workdir, flags, Mode::empty()))? {
                Some(fd) => self.levels.push((0, fd)),
                None => return Ok(false),
            }
        }
        if !is_under(folder, &self.dir) {
            self.deepest = None;
            // The root is above everything, so it stays.
            while let Some((end, _)) = self.levels.last() {
                self.dir.truncate(*end);
                if is_under(folder, &self.dir) {
                    break;
                }
                self.levels.pop();
            }
        }
        let flags = flags | OFlags::NOFOLLOW;
        while self.dir.len() < folder.len() {
            let from = self.dir.len() + usize::from(!self.dir.is_empty());
            let part = &folder[from..];
            let part = &part[..part.find_byte(b'/').unwrap_or(part.len())];
            let Some(dir) = self.here() else {
                return Ok(false);
            };
            let opened = openat(dir, part, flags, Mode::empty());
            self.opened += 1;
            let Some(fd) = unless_gone(opened)? else {
                return Ok(false);
            };
            let end = from + part.len();
            self.dir.clear();
            self.dir.extend_from_slice(&folder[..end]);
            if self.levels.len() <= LEVELS_KEPT {
                self.levels.push((end, fd));
            } else {
                self.deepest = Some(fd);
            }
        }
        Ok(true)
    }
}

/// `None` for an error that means the entry is gone or has changed type: a link refused by
/// `O_NOFOLLOW` (`ELOOP`, or `ENOTDIR` for a directory step), a socket (`ENXIO` on Linux,
/// `EOPNOTSUPP` on macOS).
#[cfg(unix)]
fn unless_gone(
    opened: rustix::io::Result<std::os::fd::OwnedFd>,
) -> std::io::Result<Option<std::os::fd::OwnedFd>> {
    use rustix::io::Errno;

    match opened {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::NXIO | Errno::OPNOTSUPP) => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// Without `openat`, a best effort: refuse a final symbolic link and non-regular files.
/// Unproven, like everything on non-Unix platforms.
#[cfg(not(unix))]
impl<'w> Opener<'w> {
    pub(super) fn new(workdir: &'w Path) -> Self {
        Opener { workdir, opened: 0 }
    }

    pub(super) fn open(&mut self, path: &[u8]) -> std::io::Result<Option<(std::fs::File, u64)>> {
        let Ok(path) = path.to_str() else {
            return Ok(None);
        };
        self.opened += 1;
        let full = self.workdir.join(path);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_file() => {
                let file = std::fs::File::open(full)?;
                let size = file.metadata()?.len();
                Ok(Some((file, size)))
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The file name of `path` if it is directly in `dir`, not deeper.
fn name_directly_in<'p>(dir: &[u8], path: &'p [u8]) -> Option<&'p [u8]> {
    path.strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix(b"/"))
        .filter(|name| !name.is_empty() && !name.contains(&b'/'))
}

/// The longest repository-relative path, in bytes, that is listed or accepted from a caller.
pub(crate) const MAX_PATH_BYTES: usize = 4096;

/// Whether `path` is a normalised repository-relative path, judged from its text alone: not
/// empty, at most [`MAX_PATH_BYTES`], `/`-separated, with no leading or trailing `/`, no empty,
/// `.` or `..` segment, no backslash or NUL, and no segment that is `.git` or that HFS+ or NTFS
/// would treat as `.git` (`.Git`, `.git` with ignorable code points, `git~1`, `.git::$DATA`).
pub(crate) fn is_normal_relative_path(path: &str) -> bool {
    // Windows is not supported; switch `protect_windows` on before it is.
    let options = gix::validate::path::component::Options {
        protect_windows: false,
        protect_hfs: true,
        protect_ntfs: true,
    };
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| gix::validate::path::component(segment.into(), None, options).is_ok())
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Rejects anything but a normalised relative path outside `.git` with no symlinked parent.
fn check_relative_path(workdir: &Path, path: &str) -> Result<(), Error> {
    let invalid = || Error::InvalidPath {
        path: path.to_owned(),
    };
    if !is_normal_relative_path(path) {
        return Err(invalid());
    }
    let parts: Vec<&str> = path.split('/').collect();
    let mut dir = PathBuf::from(workdir);
    for part in &parts[..parts.len() - 1] {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(invalid()),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                break;
            }
            Err(_) => return Err(invalid()),
        }
    }
    Ok(())
}

/// Whether attribute lines set an attribute that transforms content (not just unset it).
fn sets_content_attribute(bytes: &[u8]) -> bool {
    for line in gix::attrs::parse(bytes).filter_map(Result::ok) {
        let (_, assignments, _) = line;
        for assignment in assignments.filter_map(Result::ok) {
            let name = assignment.name.as_str();
            let sets = matches!(
                assignment.state,
                gix::attrs::StateRef::Set | gix::attrs::StateRef::Value(_)
            );
            let transforms = matches!(
                name,
                "text" | "eol" | "crlf" | "filter" | "ident" | "working-tree-encoding"
            );
            if sets && transforms {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(
        clippy::disallowed_methods,
        reason = "the fixture is built with the git command line; the reader under test is not"
    )]

    use super::*;

    /// Fails the test if it is read.
    struct Untouchable;

    impl Read for Untouchable {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("the file was read")
        }
    }

    /// A file of 100,000 bytes that counts how many were taken from it.
    struct Counted(usize);

    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(100_000 - self.0);
            buf[..n].fill(b'x');
            self.0 += n;
            Ok(n)
        }
    }

    /// Asked in path order or not, a path is there only as a regular file under the working
    /// tree, and never past a link or a `..`.
    #[cfg(unix)]
    #[test]
    fn on_disk_stays_under_the_working_tree() {
        let root = std::env::temp_dir().join(format!("arch-core-on-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("work");
        std::fs::create_dir_all(dir.join("a/b/c")).unwrap();
        std::fs::create_dir_all(dir.join("a/bd")).unwrap();
        for file in [
            "work/a/bd/h",
            "work/a/b/c/f",
            "work/a/b/g",
            "work/ab",
            "outside",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::os::unix::fs::symlink("a", dir.join("link")).unwrap();
        std::os::unix::fs::symlink("ab", dir.join("file-link")).unwrap();
        let mut disk = OnDisk {
            workdir: &dir,
            dir: String::new(),
            looked: 0,
        };
        for (path, there) in [
            ("a/b/c/f", true),
            ("a/b/c/none", false),
            ("a/b/g", true),
            ("a/bd/h", true),
            ("a/b", false),
            ("a/none/f", false),
            ("a/b/c/f", true),
            ("ab", true),
            ("ab/f", false),
            ("link/b/g", false),
            ("file-link", false),
            ("a/b/g", true),
            ("../outside", false),
            ("a/../../outside", false),
            ("a//b/g", false),
            ("./ab", false),
            ("", false),
        ] {
            assert_eq!(disk.has(path).unwrap(), there, "{path:?}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// An empty folder for one test, and `git` in it.
    pub(in crate::git_reader) fn scratch(name: &str) -> (PathBuf, impl Fn(&[&str])) {
        let dir = std::env::temp_dir().join(format!("arch-core-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let at = dir.clone();
        let git = move |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&at)
                .args(args)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &at)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        (dir, git)
    }

    fn handle(dir: &Path) -> ReaderHandle {
        crate::git_reader::GitReader::open_isolated(dir)
            .unwrap()
            .handle()
    }

    /// Going to a file far down, or to many files in one folder there, takes one step per level,
    /// not one per level for each level or file.
    #[cfg(unix)]
    #[test]
    fn a_deep_folder_is_opened_once_per_level() {
        const LEVELS: usize = 400;
        let (dir, git) = scratch("deep");
        git(&["init", "-q", "--object-format=sha1"]);
        let deep = "d/".repeat(LEVELS);
        std::fs::create_dir_all(dir.join(&deep)).unwrap();
        // One in every folder on the way too, and one in the root.
        for level in 0..=LEVELS {
            std::fs::write(dir.join("d/".repeat(level)).join("f"), "f").unwrap();
        }
        let files: Vec<String> = (0..50).map(|i| format!("{deep}f{i}")).collect();
        for file in &files {
            std::fs::write(dir.join(file), "f").unwrap();
        }
        let handle = handle(&dir);

        let mut disk = handle.on_disk().unwrap();
        for file in &files {
            assert_eq!(disk.look(file).unwrap(), (file.as_str(), There::File));
        }
        assert_eq!(disk.looked, LEVELS + files.len());
        let found = handle.look_up(files.clone()).unwrap();
        assert_eq!(found.files.len(), files.len());
        // A `.gitignore` in the root and on each level.
        assert_eq!(found.looked, LEVELS + 1);
        let mut hashing = handle.hashing().unwrap();
        for file in &files {
            assert!(hashing.entry(file).unwrap().is_some());
        }
        assert_eq!(hashing.opened(), 1 + LEVELS + files.len());

        // A file on each level, from the top down.
        let mut hashing = handle.hashing().unwrap();
        for level in 0..=LEVELS {
            let path = "d/".repeat(level) + "f";
            assert!(hashing.entry(&path).unwrap().is_some());
        }
        assert_eq!(hashing.opened(), 1 + LEVELS + LEVELS + 1);
        // Back up to a level that was closed, and to one that stayed open.
        let before = hashing.opened();
        let up = |level: usize| "d/".repeat(level) + "f";
        assert!(hashing.entry(&up(100)).unwrap().is_some());
        assert_eq!(hashing.opened() - before, 100 - LEVELS_KEPT + 1);
        assert!(hashing.entry(&up(10)).unwrap().is_some());
        assert_eq!(hashing.opened() - before, 100 - LEVELS_KEPT + 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_lookup_looks_only_at_the_gitignores_above_it() {
        let (dir, git) = scratch("lookup");
        let write = |path: &str, content: &[u8]| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        for i in 0..20 {
            write(&format!("a/beside{i}/.gitignore"), b"*.tmp\n");
        }
        for path in [".gitignore", "a/.gitignore", "a/b/.gitignore"] {
            write(path, b"*.tmp\n");
        }
        git(&["init", "-q", "--object-format=sha1"]);
        git(&["add", "-A"]);
        let handle = handle(&dir);
        let looked = |path: &str| {
            write(path, b"f");
            let found = handle.look_up(vec![path.to_owned()]).unwrap();
            assert_eq!(found.files, [path]);
            found.looked
        };
        // The `.gitignore` in the root, in `a` and in `a/b`.
        assert_eq!(looked("a/b/f"), 3);

        // The folders of two large ones that are not tracked are compared with those of the 23
        // tracked ones, which are looked at once.
        let large = vec![b'#'; MAX_GITIGNORE_BYTES as usize + 1];
        write("c/.gitignore", &large);
        write("c/d/.gitignore", &large);
        assert_eq!(looked("c/d/f"), 3 + 2 + 23);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every way to list the working tree, and to look paths up in it, leaves out the same files. The
    /// limit is lowered, since no system opens a path of 4,096 bytes.
    #[test]
    fn a_long_path_is_left_out_and_counted() {
        let (dir, git) = scratch("long-path");
        git(&["init", "-q", "--object-format=sha1"]);
        let (kept, long) = ("src/f234567890123456", "src/f2345678901234567");
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        for path in [
            kept,
            long,
            "src/deep/567890.1234",
            "src/deep/567890.12345",
            "lib/a",
        ] {
            std::fs::write(dir.join(path), "x").unwrap();
        }
        // Tracked or not makes no difference.
        git(&["add", long]);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let odd = std::ffi::OsStr::from_bytes(b"src/\xff");
            std::fs::write(dir.join(odd), "x").unwrap();
        }
        let odd = usize::from(cfg!(target_os = "linux"));
        let mut handle = handle(&dir);
        handle.longest_path = 20;
        assert_eq!((kept.len(), long.len()), (20, 21));

        let all = ["lib/a", "src/deep/567890.1234", kept];
        let listed = |list: FileList| {
            let paths: Vec<String> = list.entries.into_iter().map(|e| e.path).collect();
            (paths, list.skipped)
        };
        let expected = |paths: &[&str], skipped: usize| {
            let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
            (paths, skipped)
        };
        let whole = handle.worktree_files(&PathFilter::all()).unwrap();
        assert_eq!(listed(whole), expected(&all, 2 + odd));
        assert_eq!(handle.worktree_paths().unwrap(), expected(&all, 2 + odd));
        // The whole path counts, not the name.
        let one = handle.worktree_files_in_dir("src").unwrap();
        assert_eq!(listed(one), expected(&[kept], 1 + odd));

        let look_up = |paths: &[&str]| {
            let paths = paths.iter().map(|p| (*p).to_owned()).collect();
            let found = handle.look_up(paths).unwrap();
            (found.files, found.skipped)
        };
        assert_eq!(look_up(&[""]), expected(&all, 2 + odd));
        assert_eq!(look_up(&["src"]), expected(&all[1..], 2 + odd));
        assert_eq!(look_up(&["src/deep", "lib"]), expected(&all[..2], 1));
        assert_eq!(look_up(&["lib"]), expected(&all[..1], 0));
        assert_eq!(look_up(&[kept, long]), expected(&[kept], 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_size_over_the_ceiling_is_refused_without_reading() {
        assert_eq!(
            read_whole(Untouchable, 101, 100).unwrap(),
            Content::Over(101)
        );
    }

    #[test]
    fn a_read_stops_one_byte_past_the_ceiling() {
        // It was empty when it was opened, and has grown well past the ceiling since.
        let mut grown = Counted(0);
        assert_eq!(
            read_whole(&mut grown, 0, 1000).unwrap(),
            Content::Over(1001)
        );
        assert_eq!(grown.0, 1001);
        // Growth up to the ceiling is read.
        assert_eq!(
            read_whole(&b"grown"[..], 2, 5).unwrap(),
            Content::Whole(b"grown".to_vec())
        );
    }

    #[test]
    fn hash_uses_the_length_it_was_given() {
        // Longer than one piece, and not a whole number of them.
        let bytes: Vec<u8> = (0..HASH_PIECE_BYTES * 2 + 7).map(|i| i as u8).collect();
        let len = bytes.len() as u64;
        let in_pieces = |size| hash_in_pieces(&bytes[..], size).unwrap();
        assert_eq!(in_pieces(len), Some(hash(&bytes).unwrap()));
        assert_eq!(
            in_pieces(len - 10),
            Some(hash(&bytes[..bytes.len() - 10]).unwrap())
        );
        assert_eq!(in_pieces(len + 1), None);
    }
}
