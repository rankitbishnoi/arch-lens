//! Files of the working tree, read from disk.

use std::path::{Component, Path, PathBuf};

use gix::bstr::{BString, ByteSlice};
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::EmissionMode;

use super::{BlobId, Error, FileEntry, FileList, Origin, PathFilter, ReaderHandle};

impl ReaderHandle {
    /// The working tree, if the repository has one that belongs to it (see
    /// [`GitReader::discover`](super::GitReader::discover)).
    pub(crate) fn workdir(&self) -> Result<&Path, Error> {
        if !self.worktree_ok {
            return Err(Error::NoWorktree);
        }
        self.repo.workdir().ok_or(Error::NoWorktree)
    }

    /// Walks the working tree as git does, with `patterns` as pathspecs (none: everything).
    fn walk(&self, patterns: Vec<BString>, filter: &PathFilter) -> Result<FileList, Error> {
        let workdir = self.workdir()?.to_path_buf();
        let index = self.repo.index_or_empty().map_err(Error::object)?;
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
        let mut entries = Vec::new();
        let mut skipped = 0;
        for item in walk {
            let item = item.map_err(Error::object)?;
            let entry = item.entry;
            if entry.disk_kind != Some(Kind::File)
                || !matches!(entry.status, Status::Tracked | Status::Untracked)
            {
                continue;
            }
            let Ok(path) = entry.rela_path.to_str() else {
                skipped += 1;
                continue;
            };
            if !filter.matches(path) {
                continue;
            }
            // Listed as a regular file; if it has gone or changed type since, leave it out. An
            // unreadable file fails the listing with `Io` rather than silently going missing.
            let id = match read_regular_file(&workdir, path)? {
                Some((id, _)) => id,
                None => continue,
            };
            entries.push(FileEntry {
                path: path.to_owned(),
                id,
                origin: Origin::Worktree,
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(FileList { entries, skipped })
    }

    pub(crate) fn worktree_files(&self, filter: &PathFilter) -> Result<FileList, Error> {
        self.walk(Vec::new(), filter)
    }

    /// The working-tree files directly in `dir` (repository-relative, no trailing `/`), by the
    /// same rules as a full listing, walking only `dir`.
    pub(crate) fn worktree_files_in_dir(&self, dir: &str) -> Result<FileList, Error> {
        let literal = BString::from(format!(":(top,literal){dir}"));
        let mut list = self.walk(vec![literal], &PathFilter::all())?;
        list.entries.retain(|e| directly_in(dir, &e.path));
        Ok(list)
    }

    /// The entry for one working-tree path, by the same rules as a full listing, without
    /// walking the whole tree: for a watcher event.
    ///
    /// `path` must be repository-relative and normalised (`src/a.java`, no `.`, `..`, leading
    /// `/` or backslashes), outside any `.git` directory, and with no symbolic link among its
    /// parent directories; otherwise [`Error::InvalidPath`]. Returns `None` when the path is
    /// missing, ignored, a symbolic link, inside a nested repository, or otherwise not listed.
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
        let list = self.walk(vec![literal], &PathFilter::all())?;
        Ok(list.entries.into_iter().find(|e| e.path == path))
    }

    /// Reads and hashes one working-tree file, failing if it is no longer a regular file.
    pub(crate) fn read_worktree_file(&self, path: &str) -> Result<(BlobId, Vec<u8>), Error> {
        let workdir = self.workdir()?;
        match read_regular_file(workdir, path)? {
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
        match std::fs::read(&info) {
            Ok(bytes) if sets_content_attribute(&bytes) => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(Error::Io { path: info, source }),
        }
        let attribute_files = self.walk(Vec::new(), &PathFilter::new(&[".gitattributes"], &[])?)?;
        for entry in attribute_files.entries {
            if let Some((_, bytes)) = read_regular_file(&workdir, &entry.path)?
                && sets_content_attribute(&bytes)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Reads `path` under `workdir` if it is a regular file, with its blob id. `None` when it is
/// missing or is not a regular file, including when it, or a directory on the way to it, is a
/// symbolic link.
fn read_regular_file(workdir: &Path, path: &str) -> Result<Option<(BlobId, Vec<u8>)>, Error> {
    use std::io::Read as _;

    let io = |source| Error::Io {
        path: workdir.join(path),
        source,
    };
    let Some(mut file) = open_beneath(workdir, path).map_err(io)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io)?;
    let id = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, &bytes)
        .map_err(Error::object)?;
    Ok(Some((BlobId::from_gix(id), bytes)))
}

/// Opens `path` (relative, `/`-separated) under `workdir` one directory at a time, each step
/// relative to the directory opened before it and refusing symbolic links (`O_NOFOLLOW`). The
/// file itself is opened without blocking, so a FIFO cannot hang the read, and must be a
/// regular file. Because each step opens from the previous step's descriptor rather than by
/// name, swapping a directory below `workdir` for a symbolic link at any moment cannot lead
/// outside `workdir`. `workdir` itself is opened by its (resolved) path, so the guarantee holds
/// beneath it, not for a later change to `workdir` or a directory above it.
/// `None` when the path is gone or is not a regular file reached without symbolic links.
#[cfg(unix)]
fn open_beneath(workdir: &Path, path: &str) -> std::io::Result<Option<std::fs::File>> {
    use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
    use rustix::io::Errno;

    let parts: Vec<&str> = path.split('/').collect();
    let Some((last, parents)) = parts.split_last() else {
        return Ok(None);
    };
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Ok(None);
    }
    // Errors that mean the entry is gone or has changed type: a link refused by O_NOFOLLOW
    // (ELOOP, or ENOTDIR for a directory step), a socket (ENXIO on Linux, EOPNOTSUPP on macOS).
    let gone = |e: Errno| -> std::io::Result<Option<std::fs::File>> {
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
    Ok(Some(std::fs::File::from(fd)))
}

/// Without `openat`, a best effort: refuse a final symbolic link and non-regular files.
/// Unproven, like everything on non-Unix platforms.
#[cfg(not(unix))]
fn open_beneath(workdir: &Path, path: &str) -> std::io::Result<Option<std::fs::File>> {
    let full = workdir.join(path);
    match std::fs::symlink_metadata(&full) {
        Ok(meta) if meta.file_type().is_file() => std::fs::File::open(full).map(Some),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether `path` is a file directly in `dir`, not deeper.
pub(crate) fn directly_in(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

/// Rejects anything but a normalised relative path outside `.git` with no symlinked parent.
fn check_relative_path(workdir: &Path, path: &str) -> Result<(), Error> {
    let invalid = || Error::InvalidPath {
        path: path.to_owned(),
    };
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.ends_with('/') {
        return Err(invalid());
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == ".." || p.eq_ignore_ascii_case(".git"))
    {
        return Err(invalid());
    }
    if Path::new(path)
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid());
    }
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
