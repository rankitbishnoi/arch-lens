//! Where an index lives: the cache root, one folder per repository, and the names of the files
//! in it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git_reader::ReaderHandle;

use super::IndexError;

/// The version of the index's tables. It is in every file name, so binaries with different
/// versions sharing a cache never open each other's files.
pub(crate) const SCHEMA_VERSION: u32 = 1;

/// Held exclusively for a whole indexing run, and while the pointer is first written.
pub(crate) const INDEXING_LOCK: &str = "index-v1.indexing.lock";
const _: () = assert!(
    SCHEMA_VERSION == 1,
    "rename INDEXING_LOCK with the schema version"
);

/// The file that names the live generation.
pub(crate) fn pointer_name() -> String {
    format!("index-v{SCHEMA_VERSION}.current")
}

/// The database file of generation `g`.
pub(crate) fn database_name(g: u64) -> String {
    format!("index-v{SCHEMA_VERSION}-g{g}.sqlite")
}

/// The lock file of generation `g`, held shared by every process that has it open.
pub(crate) fn generation_lock_name(g: u64) -> String {
    format!("index-v{SCHEMA_VERSION}-g{g}.lock")
}

/// The pointer's content for generation `g`.
pub(crate) fn pointer_text(g: u64) -> String {
    format!("{g}\n")
}

/// Reads a pointer: a decimal generation number from 1 up, without leading zeros, and an
/// optional final newline. Anything else is refused.
pub(crate) fn parse_pointer(bytes: &[u8]) -> Option<u64> {
    let digits = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if digits.is_empty()
        || digits.len() > 19
        || digits[0] == b'0'
        || !digits.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// The folder ArchLens keeps every repository's index under, from the environment:
///
/// - macOS: `~/Library/Caches/arch-lens`;
/// - Linux and other Unix: `$XDG_CACHE_HOME/arch-lens` when that is an absolute path, otherwise
///   `~/.cache/arch-lens`;
/// - Windows (not supported in this release): `%LOCALAPPDATA%\arch-lens`.
///
/// `None` when the variable it needs is unset or not an absolute path.
pub fn default_cache_root() -> Option<PathBuf> {
    cache_root_for(std::env::consts::OS, |name| std::env::var_os(name))
}

pub(crate) fn cache_root_for(os: &str, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = match os {
        "macos" => absolute("HOME")?.join("Library").join("Caches"),
        "windows" => absolute("LOCALAPPDATA")?,
        _ => match absolute("XDG_CACHE_HOME") {
            Some(dir) => dir,
            None => absolute("HOME")?.join(".cache"),
        },
    };
    Some(base.join("arch-lens"))
}

/// The folder under `root` for the repository `handle` reads: named by the xxh3-64 of the
/// canonical path of the repository's common git directory, so every linked worktree of a
/// repository shares one index. Moving the repository starts a new one.
pub fn repo_folder(root: &Path, handle: &ReaderHandle) -> Result<PathBuf, IndexError> {
    let common = handle.common_dir();
    let canonical = common.canonicalize().map_err(|source| IndexError::Io {
        path: common.to_path_buf(),
        source,
    })?;
    Ok(root.join(format!("{:016x}", path_hash(&canonical))))
}

#[cfg(unix)]
fn path_hash(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt as _;
    xxhash_rust::xxh3::xxh3_64(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_hash(path: &Path) -> u64 {
    xxhash_rust::xxh3::xxh3_64(path.to_string_lossy().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn cache_root_per_os() {
        let home = [("HOME", "/Users/a")];
        assert_eq!(
            cache_root_for("macos", env(&home)),
            Some(PathBuf::from("/Users/a/Library/Caches/arch-lens"))
        );
        // XDG_CACHE_HOME is a Linux convention; macOS ignores it.
        let both = [("HOME", "/home/a"), ("XDG_CACHE_HOME", "/var/cache/a")];
        assert_eq!(
            cache_root_for("macos", env(&both)),
            Some(PathBuf::from("/home/a/Library/Caches/arch-lens"))
        );
        assert_eq!(
            cache_root_for("linux", env(&both)),
            Some(PathBuf::from("/var/cache/a/arch-lens"))
        );
        assert_eq!(
            cache_root_for("linux", env(&[("HOME", "/home/a")])),
            Some(PathBuf::from("/home/a/.cache/arch-lens"))
        );
        // A relative XDG_CACHE_HOME is ignored, as the XDG spec says.
        assert_eq!(
            cache_root_for(
                "freebsd",
                env(&[("HOME", "/home/a"), ("XDG_CACHE_HOME", "rel")])
            ),
            Some(PathBuf::from("/home/a/.cache/arch-lens"))
        );
        assert_eq!(cache_root_for("linux", env(&[])), None);
        assert_eq!(cache_root_for("linux", env(&[("HOME", "rel")])), None);
    }

    #[test]
    fn pointer_accepts_only_a_generation_number() {
        assert_eq!(parse_pointer(b"1\n"), Some(1));
        assert_eq!(parse_pointer(b"42"), Some(42));
        assert_eq!(parse_pointer(pointer_text(7).as_bytes()), Some(7));
        for bad in [
            &b""[..],
            b"\n",
            b"0\n",
            b"01\n",
            b"-1\n",
            b"1\n\n",
            b" 1\n",
            b"../x\n",
            b"index-v1-g1.sqlite",
            b"99999999999999999999",
        ] {
            assert_eq!(
                parse_pointer(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn names_carry_the_schema_version() {
        assert_eq!(pointer_name(), "index-v1.current");
        assert_eq!(database_name(3), "index-v1-g3.sqlite");
        assert_eq!(generation_lock_name(3), "index-v1-g3.lock");
    }
}
