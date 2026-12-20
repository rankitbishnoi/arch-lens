//! Removing indexes from the cache, as `arch-lens cache clean` does: only files no process has
//! open, decided from the lock files alone.
//!
//! Nothing here opens a database file. Closing any descriptor to an SQLite file drops the locks
//! SQLite holds on it in this process, so even a read would be unsafe. Each folder is opened
//! once, its last step without following a symbolic link, and every name in it is reached
//! through that handle. A link, or anything but a regular file, at one of the index's names is
//! never followed or removed: it is listed as left.

use std::io;
use std::path::{Path, PathBuf};

use crate::meaning_write::{Dir, Missing};

use super::generations::{
    Hold, lock_generation, lock_is_regular, pointer_bytes, remove_file, remove_files,
    remove_generation, try_lock_indexing,
};
use super::location::{
    INDEXING_LOCK, database_name, generation_of, is_pointer_temporary, parse_pointer, pointer_name,
};
use super::{IndexError, io_error};

/// What cleaning one repository's index folder did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CleanReport {
    /// The repository's index folder.
    pub folder: PathBuf,
    /// Each file removed, with its size in bytes.
    pub removed: Vec<(PathBuf, u64)>,
    /// What was left because a process has it open: a generation's database file, or the
    /// whole folder while an indexing run or a check holds it.
    pub in_use: Vec<PathBuf>,
    /// Files left because they are not this version's index files (another version's, or
    /// anything else).
    pub left: Vec<PathBuf>,
}

impl CleanReport {
    fn new(folder: &Path) -> Self {
        CleanReport {
            folder: folder.to_path_buf(),
            removed: Vec::new(),
            in_use: Vec::new(),
            left: Vec::new(),
        }
    }
}

/// Removes the index in `folder` (usually from [`repo_folder`](super::repo_folder)), except
/// what another process has open, and reports what it did. A missing folder has nothing to
/// remove.
///
/// While an indexing run or a check holds the repository, nothing is removed and the folder is
/// reported in use. Otherwise every generation whose lock no process holds is removed: the
/// pointer first, when it is the live one, so a process opening the index meanwhile makes a new
/// one rather than find a pointer to a missing file. The folder and its indexing lock file
/// stay, so a process opening the index meanwhile never loses its way to them.
///
/// The folder must be a folder only its owner can use, as [`Index::open`](super::Index::open)
/// requires.
pub fn clean(folder: impl AsRef<Path>) -> Result<CleanReport, IndexError> {
    let folder = folder.as_ref();
    match open_folder(folder)? {
        Some(dir) => clean_dir(&dir, folder),
        None => Ok(CleanReport::new(folder)),
    }
}

/// Opens `folder` once, its last step without following a symbolic link; every later step
/// goes through the handle. `None` when it is missing.
fn open_folder(folder: &Path) -> Result<Option<Dir>, IndexError> {
    let (Some(parent), Some(name)) = (folder.parent(), folder.file_name().and_then(|n| n.to_str()))
    else {
        return Err(not_a_folder(folder));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    match Dir::open(parent, &[name], Missing::Fail) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Err(not_a_folder(folder)),
        Err(e) => Err(io_error(folder)(e)),
    }
}

/// Cleans every repository's index folder under `root` (usually from
/// [`default_cache_root`](super::default_cache_root)): each folder named with 16 hex digits.
/// Anything else under `root` is left alone and not reported. A missing root has nothing to
/// remove. A folder that cannot be cleaned gives its error in its place, and the others are
/// still cleaned.
pub fn clean_all(
    root: impl AsRef<Path>,
) -> Result<Vec<Result<CleanReport, IndexError>>, IndexError> {
    let root = root.as_ref();
    let Some(top) = open_folder(root)? else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = top
        .names()
        .map_err(io_error(root))?
        .into_iter()
        .filter_map(|n| n.into_string().ok())
        .filter(|n| n.len() == 16 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .collect();
    names.sort();
    let mut reports = Vec::new();
    for name in names {
        let folder = root.join(&name);
        // One step from the root's handle, refusing a symbolic link.
        let dir = match top.open_child(&name) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => continue,
            Err(e) => {
                reports.push(Err(io_error(&folder)(e)));
                continue;
            }
        };
        reports.push(clean_dir(&dir, &folder));
    }
    Ok(reports)
}

fn not_a_folder(path: &Path) -> IndexError {
    IndexError::Io {
        path: path.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::InvalidInput,
            "a symbolic link or not a folder; refusing it",
        ),
    }
}

#[cfg(unix)]
fn check_private(dir: &Dir, folder: &Path) -> Result<(), IndexError> {
    let mode = dir.mode().map_err(io_error(folder))?;
    if mode & 0o077 != 0 {
        return Err(IndexError::Io {
            path: folder.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the index folder has mode {:o}; others may use it, so it is refused",
                    mode & 0o777
                ),
            ),
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_dir: &Dir, _folder: &Path) -> Result<(), IndexError> {
    Ok(())
}

fn clean_dir(dir: &Dir, folder: &Path) -> Result<CleanReport, IndexError> {
    check_private(dir, folder)?;
    let mut report = CleanReport::new(folder);
    let Some(lock) = try_lock_indexing(dir, folder)? else {
        report.in_use.push(folder.to_path_buf());
        return Ok(report);
    };
    // A pointer that is damaged (not a regular file, or too large) names nothing, and stops
    // nothing: it is dealt with below.
    let (pointer_there, live) = match pointer_bytes(dir, folder) {
        Ok(bytes) => (bytes.is_some(), bytes.as_deref().and_then(parse_pointer)),
        Err(IndexError::Damaged { .. }) => (true, None),
        Err(e) => return Err(e),
    };
    let mut generations = std::collections::BTreeSet::new();
    let mut temporaries = Vec::new();
    for name in dir.names().map_err(io_error(folder))? {
        let Some(text) = name.to_str() else {
            report.left.push(folder.join(&name));
            continue;
        };
        let generation = generation_of(text);
        let temporary = is_pointer_temporary(text);
        if generation.is_none() && !temporary {
            if text != pointer_name() && text != INDEXING_LOCK {
                report.left.push(folder.join(text));
            }
            continue;
        }
        // Only names of this index's own are looked at more closely.
        let Some(entry) = dir.entry(text).map_err(io_error(&folder.join(text)))? else {
            // Gone since the listing (SQLite removes a closed file's `-wal` and `-shm`).
            continue;
        };
        let regular = entry.regular;
        match generation {
            // Never this index's own: it only writes regular files.
            _ if !regular => report.left.push(folder.join(text)),
            Some(g) => {
                generations.insert(g);
            }
            None => temporaries.push(text.to_owned()),
        }
    }
    report.left.sort();
    for &g in &generations {
        if Some(g) == live {
            continue;
        }
        // With a link or folder at its lock's name, no lock can show the generation is free.
        if !lock_is_regular(dir, folder, g)? {
            report.in_use.push(folder.join(database_name(g)));
            continue;
        }
        match remove_generation(dir, folder, g)? {
            Some(removed) => report.removed.extend(removed),
            None => report.in_use.push(folder.join(database_name(g))),
        }
    }
    let name = pointer_name();
    match live {
        Some(g) if !lock_is_regular(dir, folder, g)? => {
            report.in_use.push(folder.join(database_name(g)));
        }
        Some(g) => match lock_generation(dir, folder, g, Hold::TryExclusive)? {
            Some(held) => {
                // The pointer first: from here on an opener makes a new generation.
                if let Some(size) = remove_file(dir, folder, &name)? {
                    report.removed.push((folder.join(&name), size));
                }
                report.removed.extend(remove_files(dir, folder, g)?);
                drop(held);
            }
            None => report.in_use.push(folder.join(database_name(g))),
        },
        // A pointer that names no generation is of no use to anyone.
        None if pointer_there && report.in_use.is_empty() => {
            match remove_file(dir, folder, &name)? {
                Some(size) => report.removed.push((folder.join(&name), size)),
                // A link or folder at the pointer's name: never this index's own.
                None if dir
                    .entry(&name)
                    .map_err(io_error(&folder.join(&name)))?
                    .is_some() =>
                {
                    report.left.push(folder.join(&name));
                }
                None => {}
            }
        }
        // Something else is in use: a link or folder at the pointer's name is still listed.
        None if pointer_there
            && dir
                .entry(&name)
                .map_err(io_error(&folder.join(&name)))?
                .is_some_and(|e| !e.regular) =>
        {
            report.left.push(folder.join(&name));
        }
        None => {}
    }
    for name in temporaries {
        if let Some(size) = remove_file(dir, folder, &name)? {
            report.removed.push((folder.join(&name), size));
        }
    }
    drop(lock);
    Ok(report)
}
