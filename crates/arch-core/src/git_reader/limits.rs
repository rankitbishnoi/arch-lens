//! How much the reader will hold in memory for one file or one listing.

/// What a listing counts for each file beside its name: the mode, the two separators and the id
/// that a git tree stores with it.
pub(crate) const ENTRY_BYTES: u64 = 28;

/// The largest tracked `.gitignore` that gix is allowed to read. It reads the file whole and
/// keeps about 47 times its size in patterns.
pub(crate) const MAX_GITIGNORE_BYTES: u64 = 1 << 20;

/// The least gix may allocate for one object or the index, whatever the ceilings are.
const MIN_ALLOC_LIMIT: u64 = 64 << 20;

/// The sizes above which the reader refuses with
/// [`Error::TooLarge`](super::Error::TooLarge). Set once, when the repository is opened: see
/// [`GitReader::discover_with`](super::GitReader::discover_with).
///
/// ```
/// use arch_core::git_reader::ReadLimits;
///
/// let limits = ReadLimits::default().with_file_bytes(16 << 20);
/// assert_eq!(limits.file_bytes, 16 << 20);
/// assert_eq!(limits.listing_bytes, 64 << 20);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ReadLimits {
    /// The content of one file. 4 MiB by default.
    pub file_bytes: u64,
    /// The listing of one directory: for each entry, its name plus 28 bytes. 4 MiB by default.
    pub directory_bytes: u64,
    /// The listing of a whole source: for each entry, its full path plus 28 bytes. 64 MiB by
    /// default.
    pub listing_bytes: u64,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            file_bytes: 4 << 20,
            directory_bytes: 4 << 20,
            listing_bytes: 64 << 20,
        }
    }
}

impl ReadLimits {
    /// These limits with another [`file_bytes`](Self::file_bytes).
    pub fn with_file_bytes(self, file_bytes: u64) -> Self {
        Self { file_bytes, ..self }
    }

    /// These limits with another [`directory_bytes`](Self::directory_bytes).
    pub fn with_directory_bytes(self, directory_bytes: u64) -> Self {
        Self {
            directory_bytes,
            ..self
        }
    }

    /// These limits with another [`listing_bytes`](Self::listing_bytes).
    pub fn with_listing_bytes(self, listing_bytes: u64) -> Self {
        Self {
            listing_bytes,
            ..self
        }
    }

    /// The most gix may allocate at once for an object or the index. It catches what an object's
    /// own size does not show: a small file stored as a delta needs twice the largest object it
    /// is built from, plus the delta. A longer listing needs a larger index.
    ///
    /// gix reads the value as a signed 64-bit number, then as a `usize`, and drops one that does
    /// not fit, which would leave no limit at all.
    pub(crate) fn alloc_limit(&self) -> u64 {
        MIN_ALLOC_LIMIT
            .max(self.file_bytes.saturating_mul(4))
            .max(self.directory_bytes.saturating_mul(4))
            .max(self.listing_bytes)
            .min(i64::MAX as u64)
            .min(isize::MAX as u64)
    }

    /// [`alloc_limit`](Self::alloc_limit) as a git configuration override. It wins over the
    /// repository's and the user's configuration, and over gix's lower limit for a repository
    /// owned by another user.
    pub(crate) fn config_override(&self) -> String {
        format!("gitoxide.objects.allocLimit={}", self.alloc_limit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn defaults_and_allocation_limit() {
        let default = ReadLimits::default();
        assert_eq!(default.file_bytes, 4 * MIB);
        assert_eq!(default.directory_bytes, 4 * MIB);
        assert_eq!(default.listing_bytes, 64 * MIB);
        assert_eq!(default.alloc_limit(), 64 * MIB);

        // Lower ceilings keep the floor; raising any one raises the limit.
        let low = default
            .with_file_bytes(1)
            .with_directory_bytes(1)
            .with_listing_bytes(1);
        assert_eq!(low.alloc_limit(), 64 * MIB);
        assert_eq!(default.with_file_bytes(20 * MIB).alloc_limit(), 80 * MIB);
        assert_eq!(
            default.with_directory_bytes(20 * MIB).alloc_limit(),
            80 * MIB
        );
        assert_eq!(
            default.with_listing_bytes(100 * MIB).alloc_limit(),
            100 * MIB
        );

        // Never a value gix would drop.
        for limits in [
            default.with_file_bytes(u64::MAX),
            default.with_directory_bytes(u64::MAX),
            default.with_listing_bytes(u64::MAX),
        ] {
            assert_eq!(limits.alloc_limit(), i64::MAX as u64);
        }
    }
}
