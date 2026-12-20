//! Generations on disk: the locks, the pointer, opening a generation, making a new one, the
//! hourly limit on rebuilds, and sweeping away generations no process holds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::meaning_write::Dir;

use super::location::{
    GENERATION_SUFFIXES, INDEXING_LOCK, MAX_GENERATION, SCHEMA_VERSION, database_name,
    generation_lock_name, generation_of, parse_pointer, pointer_name, pointer_text,
};
use super::store::Checked;
use super::{IndexError, Live, Phase, Reporter, io_error, schema};

/// How many times opening follows a pointer that moves, or a lock file that is replaced, while
/// it opens.
const OPEN_ATTEMPTS: usize = 8;

/// The repository's indexing lock, held exclusively for an indexing run, a rebuild, a sweep or a
/// clean, and shared for a check. Released when dropped.
pub(crate) struct IndexingLock(#[allow(dead_code, reason = "held for its lock")] File);

/// Retries a blocking lock call that a signal interrupted.
fn retry_interrupted(mut lock: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match lock() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn indexing_lock_file(dir: &Dir, folder: &Path) -> Result<File, IndexError> {
    dir.open_lock_file(INDEXING_LOCK)
        .map_err(io_error(&folder.join(INDEXING_LOCK)))
}

/// Takes the indexing lock exclusively, waiting for as long as another run holds it. When it is
/// held, says so once through `reporter` before waiting.
pub(crate) fn lock_indexing(
    dir: &Dir,
    folder: &Path,
    reporter: Option<&mut Reporter<'_>>,
) -> Result<IndexingLock, IndexError> {
    let file = indexing_lock_file(dir, folder)?;
    let path = folder.join(INDEXING_LOCK);
    match file.try_lock() {
        Ok(()) => return Ok(IndexingLock(file)),
        Err(std::fs::TryLockError::WouldBlock) => {
            if let Some(reporter) = reporter {
                reporter.phase(Phase::Waiting);
            }
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(io_error(&path)(e)),
    }
    retry_interrupted(|| file.lock()).map_err(io_error(&path))?;
    Ok(IndexingLock(file))
}

/// Takes the indexing lock exclusively if no one holds it; `None` when someone does.
pub(crate) fn try_lock_indexing(
    dir: &Dir,
    folder: &Path,
) -> Result<Option<IndexingLock>, IndexError> {
    let file = indexing_lock_file(dir, folder)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(IndexingLock(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(io_error(&folder.join(INDEXING_LOCK))(e)),
    }
}

/// Takes the indexing lock shared, waiting while an indexing run holds it.
pub(crate) fn lock_indexing_shared(dir: &Dir, folder: &Path) -> Result<IndexingLock, IndexError> {
    let file = indexing_lock_file(dir, folder)?;
    retry_interrupted(|| file.lock_shared()).map_err(io_error(&folder.join(INDEXING_LOCK)))?;
    Ok(IndexingLock(file))
}

/// How a generation's lock is taken.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// Shared, waiting for an exclusive holder (a sweep or a clean) to finish.
    Shared,
    /// Exclusive, without waiting: to delete the generation.
    TryExclusive,
}

/// Whether `file` is still the file at `name`. A lock file can be removed (by a sweep or a
/// clean) and created again while a process waits on the old one; a lock on the old one guards
/// nothing.
#[cfg(unix)]
fn same_file(dir: &Dir, name: &str, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    Ok(dir
        .entry(name)?
        .is_some_and(|e| e.regular && e.id == (meta.dev(), meta.ino())))
}

#[cfg(not(unix))]
fn same_file(_dir: &Dir, _name: &str, _file: &File) -> io::Result<bool> {
    Ok(true)
}

/// Locks generation `g`'s lock file as `hold` says, checking that the file locked is still the
/// one its name leads to, and taking the new one when it is not. `None` when an exclusive lock
/// is not free.
pub(crate) fn lock_generation(
    dir: &Dir,
    folder: &Path,
    g: u64,
    hold: Hold,
) -> Result<Option<File>, IndexError> {
    let name = generation_lock_name(g);
    let path = folder.join(&name);
    for _ in 0..OPEN_ATTEMPTS {
        let file = dir.open_lock_file(&name).map_err(io_error(&path))?;
        match hold {
            Hold::Shared => retry_interrupted(|| file.lock_shared()).map_err(io_error(&path))?,
            Hold::TryExclusive => match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(e)) => return Err(io_error(&path)(e)),
            },
        }
        if same_file(dir, &name, &file).map_err(io_error(&path))? {
            return Ok(Some(file));
        }
    }
    Err(IndexError::Io {
        path,
        source: io::Error::other(format!(
            "the lock file was replaced {OPEN_ATTEMPTS} times while it was being locked"
        )),
    })
}

/// The pointer's bytes, or `None` when there is no pointer. Something at its name that is not
/// a regular file (a link, a folder), or a file over the size limit, is damage: this index
/// only ever writes a short regular file there. It is never followed or read.
pub(crate) fn pointer_bytes(dir: &Dir, folder: &Path) -> Result<Option<Vec<u8>>, IndexError> {
    let name = pointer_name();
    let path = folder.join(&name);
    dir.read(&name).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => IndexError::Damaged {
            message: format!("{}: {e}", path.display()),
        },
        _ => io_error(&path)(e),
    })
}

/// The generation `bytes` names; damage when they are not a generation number.
pub(crate) fn parse_generation(bytes: &[u8], folder: &Path) -> Result<u64, IndexError> {
    parse_pointer(bytes).ok_or_else(|| IndexError::Damaged {
        message: format!(
            "{} does not hold a generation number",
            folder.join(pointer_name()).display()
        ),
    })
}

/// What [`open_generation`] found.
pub(crate) enum Opened {
    /// Generation open, with the pointer's bytes that named it.
    Live(Live, Vec<u8>),
    /// The pointer was removed while it opened (the cache was cleaned).
    NoPointer,
}

/// Opens the generation the pointer names now, holding its lock shared. When the pointer moves
/// while this waits for the lock, the generation it names then is opened instead.
pub(crate) fn open_generation(dir: &Dir, folder: &Path) -> Result<Opened, IndexError> {
    let Some(mut bytes) = pointer_bytes(dir, folder)? else {
        return Ok(Opened::NoPointer);
    };
    for _ in 0..OPEN_ATTEMPTS {
        let generation = parse_generation(&bytes, folder)?;
        let lock = lock_generation(dir, folder, generation, Hold::Shared)?
            .expect("a shared lock waits rather than failing");
        match pointer_bytes(dir, folder)? {
            None => return Ok(Opened::NoPointer),
            Some(now) if now != bytes => {
                bytes = now;
                continue;
            }
            Some(_) => {}
        }
        let conn = schema::open(&folder.join(database_name(generation)), false)?;
        return Ok(Opened::Live(
            Live {
                generation,
                conn,
                checked: Checked::default(),
                _lock: lock,
            },
            bytes,
        ));
    }
    Err(IndexError::Io {
        path: folder.join(pointer_name()),
        source: io::Error::other(format!(
            "the pointer moved {OPEN_ATTEMPTS} times while the index was being opened"
        )),
    })
}

/// The number for a new generation: one more than the largest among the pointer and every
/// generation file in the folder, so a number is never used twice while any of its files is
/// left. A number past what a pointer can hold is refused.
pub(crate) fn next_generation(dir: &Dir, folder: &Path) -> Result<u64, IndexError> {
    // A pointer that is damaged names nothing.
    let pointer = match pointer_bytes(dir, folder) {
        Ok(bytes) => bytes.and_then(|b| parse_pointer(&b)).unwrap_or(0),
        Err(IndexError::Damaged { .. }) => 0,
        Err(e) => return Err(e),
    };
    // A link, or anything but a file, at a generation file's name counts too: it is never
    // followed or removed, and a new generation never lands on its names.
    let largest = generations_on_disk(dir, folder)?
        .into_iter()
        .fold(pointer, u64::max);
    largest
        .checked_add(1)
        .filter(|g| *g <= MAX_GENERATION)
        .ok_or_else(|| IndexError::Io {
            path: folder.to_path_buf(),
            source: io::Error::other(format!(
                "no generation number is left after {largest}; run `arch-lens cache clean`"
            )),
        })
}

/// Every generation with at least one file in the folder.
pub(crate) fn generations_on_disk(dir: &Dir, folder: &Path) -> Result<BTreeSet<u64>, IndexError> {
    Ok(dir
        .names()
        .map_err(io_error(folder))?
        .iter()
        .filter_map(|n| n.to_str().and_then(generation_of))
        .collect())
}

/// Creates generation `g` with its tables, and checkpoints them into the database file itself,
/// so nothing depends on its write-ahead log once the pointer names it.
pub(crate) fn create_generation(folder: &Path, g: u64) -> Result<(), IndexError> {
    let path = folder.join(database_name(g));
    let conn = schema::open(&path, true)?;
    let (busy, _, _): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if busy != 0 {
        return Err(IndexError::Io {
            path,
            source: io::Error::other("the new generation could not be checkpointed"),
        });
    }
    Ok(())
}

/// Creates generation `g` and points the pointer at it; call it holding the indexing lock. On
/// failure, the new generation's files are removed, so failed tries do not pile up: nothing
/// can have it open yet. They are kept when the pointer names it after all (the rename went
/// through, and only flushing the folder failed) or cannot be read to tell.
fn make_live(dir: &Dir, folder: &Path, g: u64) -> Result<(), IndexError> {
    let Err(error) = create_generation(folder, g).and_then(|()| write_pointer(dir, folder, g))
    else {
        return Ok(());
    };
    let named = match pointer_bytes(dir, folder) {
        Ok(pointer) => pointer.as_deref().and_then(parse_pointer) == Some(g),
        // Not a regular file this index wrote, so the new pointer did not land.
        Err(IndexError::Damaged { .. }) => false,
        // Cannot tell: leave the files for a sweep.
        Err(_) => true,
    };
    if !named {
        let _ = remove_files(dir, folder, g);
    }
    Err(error)
}

/// Writes the pointer to name generation `g`.
pub(crate) fn write_pointer(dir: &Dir, folder: &Path, g: u64) -> Result<(), IndexError> {
    let name = pointer_name();
    dir.replace(&name, pointer_text(g).as_bytes())
        .map_err(io_error(&folder.join(&name)))
}

/// Writes the first pointer, to a new generation, if there is still none; call it holding the
/// indexing lock. The generation is created first, so a pointer never names a missing file.
pub(crate) fn first_pointer(
    dir: &Dir,
    folder: &Path,
    _lock: &IndexingLock,
) -> Result<(), IndexError> {
    if pointer_bytes(dir, folder)?.is_some() {
        return Ok(());
    }
    let g = next_generation(dir, folder)?;
    make_live(dir, folder, g)?;
    sweep(dir, folder, g, _lock)
}

/// When this process last rebuilt each repository's index, by folder.
static LAST_REBUILD: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

/// Whether a rebuild of `folder` is allowed now: at most one per `interval` in this process.
pub(crate) fn rebuild_allowed(folder: &Path, interval: Duration) -> bool {
    let last = LAST_REBUILD.lock().unwrap_or_else(|e| e.into_inner());
    last.get(folder)
        .is_none_or(|at| Instant::now().duration_since(*at) >= interval)
}

/// Counts a rebuild of `folder` as done now.
fn record_rebuild(folder: &Path) {
    let mut last = LAST_REBUILD.lock().unwrap_or_else(|e| e.into_inner());
    last.insert(folder.to_path_buf(), Instant::now());
}

/// Replaces the live generation with a new, empty one: the next number, created and
/// checkpointed, then named by the pointer. Returns its number. The caller holds the indexing
/// lock exclusively and has found the damage again under it.
pub(crate) fn rebuild(
    dir: &Dir,
    folder: &Path,
    interval: Duration,
    damage: &str,
    _lock: &IndexingLock,
) -> Result<u64, IndexError> {
    if !rebuild_allowed(folder, interval) {
        return Err(IndexError::Damaged {
            message: format!(
                "{damage}; not rebuilt, since this process rebuilt the index less than {} s ago",
                interval.as_secs()
            ),
        });
    }
    let g = next_generation(dir, folder)?;
    make_live(dir, folder, g)?;
    // Counted only once it is done, so a rebuild that failed does not hold back the next.
    record_rebuild(folder);
    Ok(g)
}

/// Deletes every generation but `live` whose lock no process holds: its database, write-ahead
/// log and shared memory, then its lock file, while still holding that lock. A generation still
/// held is left for a later sweep. Call it holding the indexing lock exclusively.
pub(crate) fn sweep(
    dir: &Dir,
    folder: &Path,
    live: u64,
    _lock: &IndexingLock,
) -> Result<(), IndexError> {
    for g in generations_on_disk(dir, folder)? {
        // A link, or anything but a regular file, at the lock's name: no process can hold the
        // generation through it, and one that opened it earlier may still hold the file it
        // replaced. Step past it and leave everything of that generation on disk.
        if g == live || !lock_is_regular(dir, folder, g)? {
            continue;
        }
        remove_generation(dir, folder, g)?;
    }
    Ok(())
}

/// Whether generation `g`'s lock file is missing or a regular file.
pub(crate) fn lock_is_regular(dir: &Dir, folder: &Path, g: u64) -> Result<bool, IndexError> {
    let name = generation_lock_name(g);
    Ok(dir
        .entry(&name)
        .map_err(io_error(&folder.join(&name)))?
        .is_none_or(|e| e.regular))
}

/// Removes generation `g` if no process holds it, returning what was removed and its size;
/// `None` when it is held.
pub(crate) fn remove_generation(
    dir: &Dir,
    folder: &Path,
    g: u64,
) -> Result<Option<Vec<(PathBuf, u64)>>, IndexError> {
    let Some(lock) = lock_generation(dir, folder, g, Hold::TryExclusive)? else {
        return Ok(None);
    };
    let removed = remove_files(dir, folder, g)?;
    drop(lock);
    Ok(Some(removed))
}

/// Removes generation `g`'s files, the lock file last; call it holding that lock exclusively.
pub(crate) fn remove_files(
    dir: &Dir,
    folder: &Path,
    g: u64,
) -> Result<Vec<(PathBuf, u64)>, IndexError> {
    let mut removed = Vec::new();
    for suffix in GENERATION_SUFFIXES {
        let name = format!("index-v{SCHEMA_VERSION}-g{g}{suffix}");
        debug_assert_eq!(generation_of(&name), Some(g));
        if let Some(size) = remove_file(dir, folder, &name)? {
            removed.push((folder.join(&name), size));
        }
    }
    Ok(removed)
}

/// Removes the regular file `name`, returning its size, or `None` when it is not there. Anything
/// else at `name` (a link, a folder) is left alone, and `None` returned.
pub(crate) fn remove_file(dir: &Dir, folder: &Path, name: &str) -> Result<Option<u64>, IndexError> {
    let path = folder.join(name);
    let Some(entry) = dir
        .entry(name)
        .map_err(io_error(&path))?
        .filter(|e| e.regular)
    else {
        return Ok(None);
    };
    match dir.unlink(name) {
        Ok(()) => Ok(Some(entry.size)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(&path)(e)),
    }
}
