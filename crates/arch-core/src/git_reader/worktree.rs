//! Files of the working tree, read from disk.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::EmissionMode;

use super::limits::{ENTRY_BYTES, MAX_GITIGNORE_BYTES};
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
}

impl OnDisk<'_> {
    /// Whether there is one at `path` (repository-relative, `/`-separated). A path that is not
    /// plainly under the working tree, such as one with a `..`, has none.
    pub(crate) fn has(&mut self, path: &str) -> std::io::Result<bool> {
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Ok(false);
        }
        let parent = path.rfind('/').map_or("", |i| &path[..i]);
        while !is_under(parent, &self.dir) {
            let up = self.dir.rfind('/').unwrap_or(0);
            self.dir.truncate(up);
        }
        let rest = parent[self.dir.len()..].trim_start_matches('/').to_owned();
        for part in rest.split('/').filter(|part| !part.is_empty()) {
            let before = self.dir.len();
            if before > 0 {
                self.dir.push('/');
            }
            self.dir.push_str(part);
            let is_dir = self.kind(&self.dir).map(|k| k.is_some_and(|k| k.is_dir()));
            if !matches!(is_dir, Ok(true)) {
                self.dir.truncate(before);
                return is_dir;
            }
        }
        Ok(self.kind(path)?.is_some_and(|k| k.is_file()))
    }

    /// What is at `path`, a link itself and not what it leads to; `None` when nothing is.
    fn kind(&self, path: &str) -> std::io::Result<Option<std::fs::FileType>> {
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

/// Whether directory `path` is `dir` or under it; every one is under `""`.
fn is_under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| dir.is_empty() || rest.is_empty() || rest.starts_with('/'))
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
    /// how many were left out because they are not UTF-8. Opens none of the files.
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
        let walk = self
            .repo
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
            match entry.rela_path.to_str() {
                Ok(path) if filter.matches(path) => paths.push(path.to_owned()),
                Ok(_) => {}
                Err(_) => skipped += 1,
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

    /// [`Self::check_tracked_gitignores`] for a walk to the one file `path`: gix then reads only
    /// the `.gitignore` files in the root and the folders above it.
    ///
    /// It goes from the path to the disk, not through the names in the index: the index can spell
    /// a folder in a way that differs as text but is the same folder on this disk.
    fn check_gitignores_above(
        &self,
        workdir: &Path,
        index: &gix::index::State,
        path: &str,
    ) -> Result<(), Error> {
        // The mark first: it is at hand, and the names of a large index are not.
        let left_out: Vec<_> = index
            .entries()
            .iter()
            .filter(|entry| is_left_out(entry) && is_gitignore(index, entry))
            .collect();
        let mut tracked_folders = None;
        let above = path.match_indices('/').map(|(i, _)| &path[..=i]);
        for folder in std::iter::once("").chain(above) {
            let name = format!("{folder}.gitignore");
            match gitignore_at(workdir, name.as_bytes().as_bstr())? {
                Gitignore::Size(size) if size > MAX_GITIGNORE_BYTES => {
                    if let Some(tracked) = tracked_as(workdir, index, &name, &mut tracked_folders)?
                    {
                        return Err(too_large(&tracked, size, MAX_GITIGNORE_BYTES));
                    }
                }
                Gitignore::Size(_) | Gitignore::Unreadable => {}
                // gix reads one left out by a sparse checkout from the repository instead.
                Gitignore::Missing => {
                    for entry in &left_out {
                        let tracked = entry.path(index);
                        if !tracked.eq_ignore_ascii_case(name.as_bytes()) {
                            continue;
                        }
                        let size = self.object_size(entry.id)?.unwrap_or_default();
                        if size > MAX_GITIGNORE_BYTES {
                            let tracked = tracked.to_str_lossy();
                            return Err(too_large(&tracked, size, MAX_GITIGNORE_BYTES));
                        }
                    }
                }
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
        // Only a regular file can be an entry; a directory would make the pathspec below match
        // (and hash) everything under it.
        match std::fs::symlink_metadata(workdir.join(path)) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Ok(None),
        }
        // `top`: relative to the working tree, not to the process's current directory.
        let literal = BString::from(format!(":(top,literal){path}"));
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        self.check_gitignores_above(&workdir, &index, path)?;
        let (found, _) = self.walk_checked(index, vec![literal], &PathFilter::all(), None)?;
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

/// The folders that hold a tracked `.gitignore`, each with its path in the index.
type TrackedFolders<'a> = Vec<(FolderId, &'a BStr)>;

/// The path the index has for the `.gitignore` found on disk at `name`; `None` when it is not
/// tracked. `folders` is filled when first needed, once for a lookup, and opens no file.
///
/// Folders are compared, not the files in them: git and editors replace a file, so looked at
/// twice it can be two files, while its folder stays.
fn tracked_as<'a>(
    workdir: &Path,
    index: &'a gix::index::State,
    name: &str,
    folders: &mut Option<TrackedFolders<'a>>,
) -> Result<Option<String>, Error> {
    if index.entry_index_by_path(name.into()).is_ok() {
        return Ok(Some(name.to_owned()));
    }
    let id = |path: &BStr| folder_id(workdir, path).map_err(|e| gitignore_io(workdir, path, e));
    if folders.is_none() {
        let mut found = Vec::new();
        for entry in tracked_gitignores(index) {
            let path = entry.path(index);
            if let Some(id) = id(path)? {
                found.push((id, path));
            }
        }
        *folders = Some(found);
    }
    let Some(here) = id(name.into())? else {
        // Gone since the file was found in it: it cannot be told, so it is refused.
        return Ok(Some(name.to_owned()));
    };
    for (_, path) in folders.iter().flatten().filter(|(id, _)| *id == here) {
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

/// Tells folders apart on this disk, whatever name they are reached by.
#[cfg(unix)]
type FolderId = (u64, u64);
#[cfg(not(unix))]
type FolderId = PathBuf;

/// The folder on disk that holds `path`; `None` when there is none, or it cannot be reached.
fn folder_id(workdir: &Path, path: &BStr) -> std::io::Result<Option<FolderId>> {
    #[cfg(all(test, unix))]
    OPENS.with(|opens| opens.set(opens.get() + 1));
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
    let io = |source| Error::Io {
        path: workdir.join(path),
        source,
    };
    for _ in 0..HASH_ATTEMPTS {
        let Some((file, size)) = open_beneath(workdir, path.as_bytes()).map_err(io)? else {
            return Ok(None);
        };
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

/// Opens `path` (relative, `/`-separated) under `workdir` one directory at a time, each step
/// relative to the directory opened before it and refusing symbolic links (`O_NOFOLLOW`). The
/// file itself is opened without blocking, so a FIFO cannot hang the read, and must be a
/// regular file. Because each step opens from the previous step's descriptor rather than by
/// name, swapping a directory below `workdir` for a symbolic link at any moment cannot lead
/// outside `workdir`. `workdir` itself is opened by its (resolved) path, so the guarantee holds
/// beneath it, not for a later change to `workdir` or a directory above it.
/// `None` when the path is gone or is not a regular file reached without symbolic links;
/// otherwise the file and its size.
#[cfg(unix)]
fn open_beneath(workdir: &Path, path: &[u8]) -> std::io::Result<Option<(std::fs::File, u64)>> {
    use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
    use rustix::io::Errno;

    #[cfg(test)]
    OPENS.with(|opens| opens.set(opens.get() + 1));
    let parts: Vec<&[u8]> = path.split(|b| *b == b'/').collect();
    let Some((last, parents)) = parts.split_last() else {
        return Ok(None);
    };
    if parts.iter().any(|p| matches!(*p, b"" | b"." | b"..")) {
        return Ok(None);
    }
    // Errors that mean the entry is gone or has changed type: a link refused by O_NOFOLLOW
    // (ELOOP, or ENOTDIR for a directory step), a socket (ENXIO on Linux, EOPNOTSUPP on macOS).
    let gone = |e: Errno| -> std::io::Result<Option<(std::fs::File, u64)>> {
        if matches!(
            e,
            Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::NXIO | Errno::OPNOTSUPP
        ) {
            Ok(None)
        } else {
            Err(e.into())
        }
    };
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = match openat(CWD, workdir, dir_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => return gone(e),
    };
    for part in parents {
        dir = match openat(&dir, *part, dir_flags | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(fd) => fd,
            Err(e) => return gone(e),
        };
    }
    let file_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match openat(&dir, *last, file_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) => return gone(e),
    };
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    let size = u64::try_from(stat.st_size).unwrap_or(u64::MAX);
    Ok(Some((std::fs::File::from(fd), size)))
}

/// Without `openat`, a best effort: refuse a final symbolic link and non-regular files.
/// Unproven, like everything on non-Unix platforms.
#[cfg(not(unix))]
fn open_beneath(workdir: &Path, path: &[u8]) -> std::io::Result<Option<(std::fs::File, u64)>> {
    let Ok(path) = path.to_str() else {
        return Ok(None);
    };
    let full = workdir.join(path);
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

/// The file name of `path` if it is directly in `dir`, not deeper.
fn name_directly_in<'p>(dir: &[u8], path: &'p [u8]) -> Option<&'p [u8]> {
    path.strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix(b"/"))
        .filter(|name| !name.is_empty() && !name.contains(&b'/'))
}

/// The longest repository-relative path accepted from a caller, in bytes.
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

#[cfg(all(test, unix))]
thread_local! {
    /// How often this thread called [`open_beneath`] or [`folder_id`].
    static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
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

    #[cfg(unix)]
    #[test]
    fn a_lookup_opens_only_the_gitignores_above_it() {
        let dir = std::env::temp_dir().join(format!("arch-core-lookup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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
        for args in [&["init", "-q", "--object-format=sha1"][..], &["add", "-A"]] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        let handle = crate::git_reader::GitReader::open_isolated(&dir)
            .unwrap()
            .handle();
        let opens = |path: &str| {
            write(path, b"f");
            let before = OPENS.get();
            assert!(handle.worktree_entry(path).unwrap().is_some());
            OPENS.get() - before
        };
        // The `.gitignore` in the root, in `a` and in `a/b`, then the file.
        assert_eq!(opens("a/b/f"), 4);

        // The folders of two large ones that are not tracked are compared with those of the 23
        // tracked ones, which are looked at once.
        let large = vec![b'#'; MAX_GITIGNORE_BYTES as usize + 1];
        write("c/.gitignore", &large);
        write("c/d/.gitignore", &large);
        assert_eq!(opens("c/d/f"), 4 + 2 + 23);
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
