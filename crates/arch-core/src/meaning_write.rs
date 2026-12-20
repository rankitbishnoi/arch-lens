//! Writing meaning-layer files: canonical bytes, and an atomic, locked write that stays inside
//! the working tree.
//!
//! # Guarantees (Unix)
//!
//! - **Confined.** The directories on the way to a file are opened one at a time from the
//!   working tree's descriptor, refusing symbolic links at every step, the same way the git
//!   reader reads. Every later step (read, create, rename) is relative to the last directory's
//!   descriptor, so a directory swapped for a link at any moment cannot lead outside the working
//!   tree. The working-tree root itself is opened by its path, resolved once.
//! - **Atomic.** A file is written to a temporary sibling, flushed to disk, renamed over the
//!   target, and the directory is flushed after the rename. A reader sees the old file or the new
//!   one, never a mix. This is argued from the system calls (`O_EXCL`, `renameat`, `fsync`), not
//!   tested by killing a process mid-write.
//! - **Locked.** [`Dir::lock`] takes an exclusive `flock` on the directory, which every ArchLens
//!   writer holds from reading a file to renaming its replacement. The lock is advisory: an
//!   editor or a script that does not take it is not kept out.
//!
//! Temporary files are named `.<name>.tmp-<pid>-<n>`. A process killed between creating one and
//! renaming it leaves it behind; it is never mistaken for a meaning file, and the next write
//! picks a new name rather than touching it.
//!
//! On other platforms there is no `flock`, so [`Dir::lock`] fails and nothing is written. The
//! by-path versions of the other calls exist so the module builds there; they are unproven.
//!
//! The index uses [`Dir`] too, for its folder in the user's cache: reading and replacing the
//! pointer, opening lock files ([`Dir::open_lock_file`]), and listing, checking and removing
//! its own files when it rebuilds or is cleaned.
//!
//! A directory on the way that git ignores, or that is itself a git repository (`.arch` as a
//! nested repository), is not detected: writes go into it, while the git reader's working-tree
//! listing does not see what is there.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;

/// The largest meaning file read, parsed or written, in bytes.
pub(crate) const MAX_FILE_BYTES: u64 = 1 << 20;

/// How long [`Dir::lock`] waits for another writer before giving up.
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Whether a missing directory is created on the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    /// Create it.
    Create,
    /// Fail with `NotFound`, creating nothing.
    Fail,
}

/// How many temporary names a write tries before giving up.
const TEMPORARY_ATTEMPTS: u64 = 64;

/// Per-process counter for temporary names, so threads of one process never pick the same one.
static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `value` as a meaning file's bytes: keys in alphabetical order at every level, two-space
/// indents, a trailing newline. The same bytes for the same value, every time.
///
/// The order comes from `serde_json::Value`, whose maps are sorted while `serde_json` is built
/// without its `preserve_order` feature; a test fails if that ever changes.
pub(crate) fn canonical_json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let value = serde_json::to_value(value)?;
    let mut text = serde_json::to_string_pretty(&value)?;
    text.push('\n');
    Ok(text)
}

/// A directory under the working tree, opened without following symbolic links.
pub(crate) struct Dir {
    /// Relative to the working tree, for messages.
    path: PathBuf,
    #[cfg(not(unix))]
    abs: PathBuf,
    #[cfg(unix)]
    fd: rustix::fd::OwnedFd,
}

/// What [`Dir::entry`] found at a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Device and inode: the same pair means the same file (zero where unknown).
    pub(crate) id: (u64, u64),
    /// Size in bytes.
    pub(crate) size: u64,
    /// Whether it is a regular file (not a link, a directory or anything else).
    pub(crate) regular: bool,
}

impl std::fmt::Debug for Dir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dir").field("path", &self.path).finish()
    }
}

/// An error for a path component that is a symbolic link or not a directory.
fn not_a_plain_directory(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "{} is a symbolic link or not a directory; refusing to follow it",
            path.display()
        ),
    )
}

impl Dir {
    /// Opens `workdir/<parts…>`, each part a single plain name, one directory at a time and
    /// refusing a symbolic link at every step. A missing directory is created or reported, as
    /// `missing` says.
    #[cfg(unix)]
    pub(crate) fn open(workdir: &Path, parts: &[&str], missing: Missing) -> io::Result<Dir> {
        use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};
        use rustix::io::Errno;

        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut fd = openat(CWD, workdir, flags, Mode::empty())?;
        let mut path = PathBuf::new();
        for part in parts {
            check_name(part)?;
            path.push(part);
            let step = |fd: &rustix::fd::OwnedFd| {
                openat(fd, *part, flags | OFlags::NOFOLLOW, Mode::empty())
            };
            fd = match step(&fd) {
                Ok(next) => next,
                Err(Errno::NOENT) if missing == Missing::Create => {
                    match mkdirat(&fd, *part, Mode::from_raw_mode(0o777)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    step(&fd).map_err(|e| match e {
                        Errno::LOOP | Errno::NOTDIR => not_a_plain_directory(&path),
                        e => e.into(),
                    })?
                }
                Err(Errno::LOOP | Errno::NOTDIR) => return Err(not_a_plain_directory(&path)),
                Err(e) => return Err(e.into()),
            };
        }
        Ok(Dir { path, fd })
    }

    /// Opens `workdir/<parts…>`: the best-effort version for platforms without `openat`.
    #[cfg(not(unix))]
    pub(crate) fn open(workdir: &Path, parts: &[&str], missing: Missing) -> io::Result<Dir> {
        let mut path = PathBuf::new();
        let mut abs = workdir.to_path_buf();
        for part in parts {
            check_name(part)?;
            path.push(part);
            abs.push(part);
            match std::fs::symlink_metadata(&abs) {
                Ok(meta) if meta.file_type().is_dir() => {}
                Ok(_) => return Err(not_a_plain_directory(&path)),
                Err(e) if e.kind() == io::ErrorKind::NotFound && missing == Missing::Create => {
                    std::fs::create_dir(&abs).or_else(|e| match e.kind() {
                        io::ErrorKind::AlreadyExists => Ok(()),
                        _ => Err(e),
                    })?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(Dir { path, abs })
    }

    /// Opens the directory `name` inside this one, from this one's descriptor, refusing a
    /// symbolic link or anything but a directory (`InvalidInput`).
    #[cfg(unix)]
    pub(crate) fn open_child(&self, name: &str) -> io::Result<Dir> {
        use rustix::fs::{Mode, OFlags, openat};
        use rustix::io::Errno;

        check_name(name)?;
        let path = self.path.join(name);
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(&self.fd, name, flags, Mode::empty()) {
            Ok(fd) => Ok(Dir { path, fd }),
            Err(Errno::LOOP | Errno::NOTDIR) => Err(not_a_plain_directory(&path)),
            Err(e) => Err(e.into()),
        }
    }

    /// Opens the directory `name` inside this one: the best-effort version.
    #[cfg(not(unix))]
    pub(crate) fn open_child(&self, name: &str) -> io::Result<Dir> {
        check_name(name)?;
        let abs = self.abs.join(name);
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) if meta.file_type().is_dir() => Ok(Dir {
                path: self.path.join(name),
                abs,
            }),
            Ok(_) => Err(not_a_plain_directory(&self.path.join(name))),
            Err(e) => Err(e),
        }
    }

    /// The directory's path relative to the working tree, for messages.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Takes the exclusive lock every ArchLens writer holds while it reads and replaces a file
    /// here, waiting up to `wait` for another holder. Released when the `Dir` is dropped. Fails
    /// with `WouldBlock` when the wait runs out. This blocks the calling thread.
    #[cfg(unix)]
    pub(crate) fn lock(&self, wait: Duration) -> io::Result<()> {
        use rustix::fs::{FlockOperation, flock};
        use rustix::io::Errno;

        let deadline = std::time::Instant::now() + wait;
        loop {
            match flock(&self.fd, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(()),
                Err(Errno::INTR) => continue,
                Err(Errno::WOULDBLOCK) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(Errno::WOULDBLOCK) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!(
                            "another process has held the lock on {} for over {} s",
                            self.path.display(),
                            wait.as_secs_f32()
                        ),
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Without `flock` there is no lock, and a write without one could overwrite a record that
    /// was finalized meanwhile, so writes are refused.
    #[cfg(not(unix))]
    pub(crate) fn lock(&self, _wait: Duration) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "writing meaning files is supported only on Unix",
        ))
    }

    /// The content of the regular file `name`, or `None` when it is missing. A symbolic link, a
    /// directory or any other kind of file at `name` is an error, never followed or read.
    #[cfg(unix)]
    pub(crate) fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        use std::io::Read as _;

        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
        use rustix::io::Errno;

        check_name(name)?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = match openat(&self.fd, name, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(Errno::LOOP | Errno::NXIO | Errno::OPNOTSUPP) => {
                return Err(self.not_a_regular_file(name));
            }
            Err(e) => return Err(e.into()),
        };
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(self.not_a_regular_file(name));
        }
        if u64::try_from(stat.st_size).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
            return Err(self.too_large(name));
        }
        let mut bytes = Vec::new();
        std::fs::File::from(fd)
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(self.too_large(name));
        }
        Ok(Some(bytes))
    }

    /// The content of the regular file `name`: the best-effort version.
    #[cfg(not(unix))]
    pub(crate) fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        check_name(name)?;
        let path = self.abs.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => std::fs::read(&path).map(Some),
            Ok(_) => Err(self.not_a_regular_file(name)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn too_large(&self, name: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is larger than {MAX_FILE_BYTES} bytes; refusing it",
                self.path.join(name).display()
            ),
        )
    }

    fn not_a_regular_file(&self, name: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is not a regular file; refusing to read or replace it",
                self.path.join(name).display()
            ),
        )
    }

    /// Opens the regular file `name` for locking with [`std::fs::File::lock`], creating it
    /// (mode 0600) when missing. A symbolic link or any other kind of file at `name` is refused,
    /// never followed.
    #[cfg(unix)]
    pub(crate) fn open_lock_file(&self, name: &str) -> io::Result<std::fs::File> {
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
        use rustix::io::Errno;

        check_name(name)?;
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let open = || openat(&self.fd, name, flags, Mode::from_raw_mode(0o600));
        // macOS can fail an `O_CREAT` open with ENOENT while another thread creates the same
        // name (seen with two indexes opened at once); the name exists by the next try.
        let opened = match open() {
            Err(Errno::NOENT) => open().or_else(|_| open()),
            other => other,
        };
        let fd = match opened {
            Ok(fd) => fd,
            Err(Errno::LOOP | Errno::NXIO | Errno::OPNOTSUPP) => {
                return Err(self.not_a_regular_file(name));
            }
            Err(e) => return Err(e.into()),
        };
        if FileType::from_raw_mode(fstat(&fd)?.st_mode) != FileType::RegularFile {
            return Err(self.not_a_regular_file(name));
        }
        Ok(std::fs::File::from(fd))
    }

    /// Opens the lock file `name`: the best-effort version.
    #[cfg(not(unix))]
    pub(crate) fn open_lock_file(&self, name: &str) -> io::Result<std::fs::File> {
        check_name(name)?;
        let path = self.abs.join(name);
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && !meta.file_type().is_file()
        {
            return Err(self.not_a_regular_file(name));
        }
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    }

    /// Replaces `name` with `bytes` atomically: a temporary sibling, flushed, renamed over
    /// `name`, then the directory flushed. On failure before the rename, the temporary file this
    /// call created is removed and `name` is unchanged. An error after the rename (flushing the
    /// directory) means the new content may already be in place.
    pub(crate) fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        check_name(name)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(self.too_large(name));
        }
        let (temporary, file) = self.create_temporary(name)?;
        let written = write_and_flush(file, bytes).and_then(|()| self.rename(&temporary, name));
        if let Err(error) = written {
            // Only the file this call created, by the name it created it under.
            let _ = self.remove(&temporary);
            return Err(error);
        }
        self.flush_directory().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("replaced, but flushing the directory to disk failed: {e}"),
            )
        })
    }

    /// Creates a temporary file next to `name` that did not exist before, skipping names taken
    /// by anything (a stale temporary file, a symbolic link).
    fn create_temporary(&self, name: &str) -> io::Result<(String, std::fs::File)> {
        let pid = std::process::id();
        for _ in 0..TEMPORARY_ATTEMPTS {
            let n = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
            let temporary = format!(".{name}.tmp-{pid}-{n}");
            match self.create_new(&temporary) {
                Ok(file) => return Ok((temporary, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "no free temporary name for {} after {TEMPORARY_ATTEMPTS} tries",
                self.path.join(name).display()
            ),
        ))
    }

    /// Creates `name`, failing if anything exists there, a symbolic link included.
    #[cfg(unix)]
    fn create_new(&self, name: &str) -> io::Result<std::fs::File> {
        use rustix::fs::{Mode, OFlags, openat};

        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = openat(&self.fd, name, flags, Mode::from_raw_mode(0o666))?;
        Ok(std::fs::File::from(fd))
    }

    #[cfg(not(unix))]
    fn create_new(&self, name: &str) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.abs.join(name))
    }

    #[cfg(unix)]
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        rustix::fs::renameat(&self.fd, from, &self.fd, to)?;
        Ok(())
    }

    #[cfg(not(unix))]
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        std::fs::rename(self.abs.join(from), self.abs.join(to))
    }

    #[cfg(unix)]
    fn remove(&self, name: &str) -> io::Result<()> {
        rustix::fs::unlinkat(&self.fd, name, rustix::fs::AtFlags::empty())?;
        Ok(())
    }

    #[cfg(not(unix))]
    fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.abs.join(name))
    }

    /// Removes the file `name` (never a directory, and a symbolic link itself, not its target).
    pub(crate) fn unlink(&self, name: &str) -> io::Result<()> {
        check_name(name)?;
        self.remove(name)
    }

    /// What is at `name`, without following a symbolic link, or `None` when nothing is.
    #[cfg(unix)]
    pub(crate) fn entry(&self, name: &str) -> io::Result<Option<Entry>> {
        use rustix::fs::{AtFlags, FileType, statat};
        use rustix::io::Errno;

        check_name(name)?;
        match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            #[allow(
                clippy::unnecessary_cast,
                reason = "the stat field types differ between platforms"
            )]
            Ok(stat) => Ok(Some(Entry {
                id: (stat.st_dev as u64, stat.st_ino as u64),
                size: u64::try_from(stat.st_size).unwrap_or(0),
                regular: FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile,
            })),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// What is at `name`: the best-effort version, with no file identity.
    #[cfg(not(unix))]
    pub(crate) fn entry(&self, name: &str) -> io::Result<Option<Entry>> {
        check_name(name)?;
        match std::fs::symlink_metadata(self.abs.join(name)) {
            Ok(meta) => Ok(Some(Entry {
                id: (0, 0),
                size: meta.len(),
                regular: meta.file_type().is_file(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The names in the directory, `.` and `..` left out, in no particular order.
    #[cfg(unix)]
    pub(crate) fn names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        use std::os::unix::ffi::OsStrExt as _;

        let mut out = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                out.push(std::ffi::OsStr::from_bytes(name).to_owned());
            }
        }
        Ok(out)
    }

    /// The names in the directory: the best-effort version.
    #[cfg(not(unix))]
    pub(crate) fn names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        std::fs::read_dir(&self.abs)?
            .map(|e| e.map(|e| e.file_name()))
            .collect()
    }

    /// The directory's own permission bits.
    #[cfg(unix)]
    #[allow(
        clippy::unnecessary_cast,
        reason = "the stat field types differ between platforms"
    )]
    pub(crate) fn mode(&self) -> io::Result<u32> {
        Ok(rustix::fs::fstat(&self.fd)?.st_mode as u32 & 0o7777)
    }

    #[cfg(unix)]
    fn flush_directory(&self) -> io::Result<()> {
        rustix::fs::fsync(&self.fd)?;
        Ok(())
    }

    #[cfg(not(unix))]
    fn flush_directory(&self) -> io::Result<()> {
        Ok(())
    }
}

fn write_and_flush(mut file: std::fs::File, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    file.write_all(bytes)?;
    file.sync_all()
}

/// A single plain path component: not empty, `.`, `..` or `.git`, and free of separators and
/// NUL.
fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.eq_ignore_ascii_case(".git")
        || name.contains(['/', '\\', '\0'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} is not a single file or directory name"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by the tests that plant names from the shared temporary-name counter, so no other
    /// test in this module takes names between the planting and the write.
    static COUNTER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("arch-core-meaning-write")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn serde_json_maps_stay_sorted() {
        // Canonical bytes rely on this. If it fails, a dependency turned on serde_json's
        // `preserve_order` feature, and `canonical_json` needs its own sort.
        let mut map = serde_json::Map::new();
        map.insert("b".to_owned(), 1.into());
        map.insert("a".to_owned(), 2.into());
        let keys: Vec<&String> = map.keys().collect();
        assert_eq!(keys, ["a", "b"]);
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        #[derive(Serialize)]
        struct Inner {
            zeta: u8,
            alpha: u8,
        }
        #[derive(Serialize)]
        struct Outer {
            z: Inner,
            a: Option<u8>,
        }
        let text = canonical_json(&Outer {
            z: Inner { zeta: 1, alpha: 2 },
            a: None,
        })
        .unwrap();
        assert_eq!(
            text,
            "{\n  \"a\": null,\n  \"z\": {\n    \"alpha\": 2,\n    \"zeta\": 1\n  }\n}\n"
        );
    }

    #[test]
    fn replace_creates_and_overwrites_leaving_no_temporary() {
        let _only = COUNTER_TESTS.lock().unwrap();
        let root = scratch("replace");
        let dir = Dir::open(&root, &["a", "b"], Missing::Create).unwrap();
        dir.replace("x.json", b"one").unwrap();
        dir.replace("x.json", b"two").unwrap();
        assert_eq!(std::fs::read(root.join("a/b/x.json")).unwrap(), b"two");
        assert_eq!(names(&root.join("a/b")), ["x.json"]);
        assert_eq!(dir.read("x.json").unwrap().unwrap(), b"two");
        assert_eq!(dir.read("missing.json").unwrap(), None);
    }

    #[test]
    fn failed_rename_keeps_old_and_removes_own_temporary() {
        let _only = COUNTER_TESTS.lock().unwrap();
        // The rename fails because the target is a non-empty directory.
        let root = scratch("rename-fails");
        std::fs::create_dir_all(root.join("x.json/inside")).unwrap();
        let dir = Dir::open(&root, &[], Missing::Create).unwrap();
        assert!(dir.replace("x.json", b"new").is_err());
        assert!(root.join("x.json/inside").is_dir());
        assert_eq!(names(&root), ["x.json"]);
    }

    #[test]
    fn names_that_are_paths_are_refused() {
        let root = scratch("names");
        let dir = Dir::open(&root, &[], Missing::Create).unwrap();
        for name in ["", ".", "..", "../x", "a/b", "a\\b", "a\0b"] {
            assert!(dir.replace(name, b"x").is_err(), "{name:?}");
            assert!(dir.read(name).is_err(), "{name:?}");
            assert!(
                Dir::open(&root, &[name], Missing::Create).is_err(),
                "{name:?}"
            );
        }
        assert!(names(&root).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn stale_temporary_is_skipped_and_left() {
        let _only = COUNTER_TESTS.lock().unwrap();
        let root = scratch("stale");
        let dir = Dir::open(&root, &[], Missing::Create).unwrap();
        let pid = std::process::id();
        let next = TEMPORARY_COUNTER.load(Ordering::Relaxed);
        // Take the next few names this process could pick, as a crashed run with the same pid
        // would have.
        // Sixteen, so other tests taking names in parallel cannot step past all of them.
        for n in next..next + 16 {
            std::fs::write(root.join(format!(".x.json.tmp-{pid}-{n}")), b"stale").unwrap();
        }
        dir.replace("x.json", b"new").unwrap();
        assert_eq!(std::fs::read(root.join("x.json")).unwrap(), b"new");
        let stale: Vec<String> = names(&root)
            .into_iter()
            .filter(|n| n.starts_with(".x.json.tmp-"))
            .collect();
        assert_eq!(stale.len(), 16, "{stale:?}");
        for name in stale {
            assert_eq!(std::fs::read(root.join(name)).unwrap(), b"stale");
        }
    }

    #[cfg(unix)]
    #[test]
    fn link_at_temporary_name_is_skipped_and_left() {
        let _only = COUNTER_TESTS.lock().unwrap();
        let root = scratch("temporary-link");
        let outside = root.join("outside.txt");
        std::fs::write(&outside, b"keep").unwrap();
        std::fs::create_dir(root.join("d")).unwrap();
        let dir = Dir::open(&root, &["d"], Missing::Create).unwrap();
        let pid = std::process::id();
        let next = TEMPORARY_COUNTER.load(Ordering::Relaxed);
        let links: Vec<PathBuf> = (next..next + 16)
            .map(|n| root.join(format!("d/.x.json.tmp-{pid}-{n}")))
            .collect();
        for link in &links {
            std::os::unix::fs::symlink(&outside, link).unwrap();
        }
        dir.replace("x.json", b"new").unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        for link in &links {
            assert!(
                std::fs::symlink_metadata(link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
        assert_eq!(std::fs::read(root.join("d/x.json")).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_directories_and_files_are_refused() {
        let root = scratch("links");
        let elsewhere = scratch("links-elsewhere");
        std::fs::write(elsewhere.join("x.json"), b"outside").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("linked")).unwrap();
        let error = Dir::open(&root, &["linked"], Missing::Create).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");

        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("x.json"), root.join("real/x.json")).unwrap();
        let dir = Dir::open(&root, &["real"], Missing::Create).unwrap();
        assert!(dir.read("x.json").is_err());
        assert_eq!(std::fs::read(elsewhere.join("x.json")).unwrap(), b"outside");
    }

    #[test]
    fn open_without_create_creates_nothing() {
        let root = scratch("missing");
        let error = Dir::open(&root, &["a", "b"], Missing::Fail).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(names(&root).is_empty());
    }

    #[test]
    fn dot_git_is_never_a_name() {
        let root = scratch("dot-git");
        for name in [".git", ".GIT"] {
            assert!(
                Dir::open(&root, &[name], Missing::Create).is_err(),
                "{name}"
            );
        }
        assert!(names(&root).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn lock_waits_then_gives_up() {
        let root = scratch("lock");
        let holder = Dir::open(&root, &["d"], Missing::Create).unwrap();
        holder.lock(LOCK_WAIT).unwrap();
        let other = Dir::open(&root, &["d"], Missing::Create).unwrap();
        let error = other.lock(Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
        drop(holder);
        other.lock(Duration::from_millis(100)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn files_over_the_limit_are_refused() {
        let root = scratch("too-large");
        let dir = Dir::open(&root, &[], Missing::Create).unwrap();
        let big = vec![b' '; usize::try_from(MAX_FILE_BYTES).unwrap() + 1];
        std::fs::write(root.join("big.json"), &big).unwrap();
        let error = dir.read("big.json").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}");
        assert!(dir.replace("x.json", &big).is_err());
        assert!(!root.join("x.json").exists());
    }
}
