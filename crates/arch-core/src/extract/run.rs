//! Running the registered packs over the files of a ref or the working tree.

use std::error::Error as _;

use crate::git_reader::{self, BlobId, FileEntry, Origin, PathFilter, ReaderHandle, Source};

use super::registry::extract_with;
use super::{Definition, FileExtraction, PackError, PackRegistry, PackStamp};

/// The files of one source, split into those a pack claims and the rest. Nothing has been
/// extracted yet: pass each claimed entry to [`extract_entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePlan {
    /// Where the files were listed from. A ref is resolved once, so every entry comes from the
    /// same commit.
    pub origin: Origin,
    /// The files a pack claims, sorted by path, each with the stamp of its pack.
    pub claimed: Vec<(FileEntry, PackStamp)>,
    /// How many listed files no pack claims. They are never extracted.
    pub unclaimed: usize,
    /// How many paths the reader left out because they are not valid UTF-8 or longer than 4,096
    /// bytes, as [`FileList::skipped`](crate::git_reader::FileList::skipped) counts them.
    pub skipped: usize,
}

/// Why a claimed file could not be read, as the reader reported it. Never store a result with
/// this outcome: the next run should try the file again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ReadFailure {
    /// The reader's error, with its causes.
    pub message: String,
}

impl ReadFailure {
    /// A failure with this message, for a caller that reads files itself.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    fn from_error(error: &git_reader::Error) -> Self {
        let mut message = error.to_string();
        let mut cause = error.source();
        while let Some(err) = cause {
            message.push_str(": ");
            message.push_str(&err.to_string());
            cause = err.source();
        }
        Self { message }
    }
}

/// What became of one claimed file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileOutcome {
    /// The pack returned what the file declares. The file is flagged when it has problems.
    Extracted(FileExtraction),
    /// The pack could not extract anything. The file is flagged.
    Failed(PackError),
    /// The file could not be read (for example, it changed on disk after it was listed). The
    /// file is flagged.
    Unreadable(ReadFailure),
}

impl FileOutcome {
    /// Whether the file is flagged: the pack failed, the file could not be read, or the
    /// extraction has problems.
    pub fn is_flagged(&self) -> bool {
        match self {
            FileOutcome::Extracted(x) => x.is_flagged(),
            FileOutcome::Failed(_) | FileOutcome::Unreadable(_) => true,
        }
    }
}

/// The result for one claimed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileResult {
    /// The repository-relative path.
    pub path: String,
    /// The blob id of the bytes that were extracted (for an unreadable file, the id it was
    /// listed with).
    pub blob: BlobId,
    /// The pack that ran, and its version.
    pub pack: PackStamp,
    /// What came of it.
    pub outcome: FileOutcome,
}

/// How many files of a run came to each outcome.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutcomeCounts {
    /// Extracted with no problems.
    pub clean: usize,
    /// Extracted, with problems.
    pub with_problems: usize,
    /// The pack failed.
    pub failed: usize,
    /// Could not be read.
    pub unreadable: usize,
}

/// A whole run, held in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InMemoryRun {
    /// Where the files were listed from.
    pub origin: Origin,
    /// One result per claimed file, sorted by path.
    pub files: Vec<FileResult>,
    /// How many listed files no pack claims.
    pub unclaimed: usize,
    /// How many paths the reader left out because they are not valid UTF-8 or longer than 4,096
    /// bytes.
    pub skipped: usize,
}

impl InMemoryRun {
    /// How many files came to each outcome. When nothing came out clean, something may be
    /// wrong with the repository as a whole (for example, a partial clone with no blobs).
    pub fn counts(&self) -> OutcomeCounts {
        let mut counts = OutcomeCounts::default();
        for file in &self.files {
            match &file.outcome {
                FileOutcome::Extracted(x) if x.is_flagged() => counts.with_problems += 1,
                FileOutcome::Extracted(_) => counts.clean += 1,
                FileOutcome::Failed(_) => counts.failed += 1,
                FileOutcome::Unreadable(_) => counts.unreadable += 1,
            }
        }
        counts
    }

    /// Every extracted definition, with the path of its file, in path order and then in each
    /// file's canonical order. Definitions of flagged files that were extracted are included;
    /// files that failed or could not be read add nothing, so check [`counts`](Self::counts) or
    /// [`flagged`](Self::flagged) before taking an empty result as an empty source.
    pub fn definitions(&self) -> impl Iterator<Item = (&str, &Definition)> {
        self.files.iter().flat_map(|file| {
            let definitions: &[Definition] = match &file.outcome {
                FileOutcome::Extracted(x) => &x.definitions,
                _ => &[],
            };
            definitions.iter().map(|d| (file.path.as_str(), d))
        })
    }

    /// The flagged files, in path order.
    pub fn flagged(&self) -> impl Iterator<Item = &FileResult> {
        self.files.iter().filter(|f| f.outcome.is_flagged())
    }
}

/// Lists the files of `source` that pass `filter`, and splits them into those a pack claims and
/// the rest. Nothing is extracted, and at a ref no blob is read.
///
/// For [`Source::Worktree`] the reader hashes every file while listing, and one file it cannot
/// read fails the listing (see the [git reader](crate::git_reader)). For any source, a listing
/// over its ceiling fails rather than being cut short, which would look like deleted files. A
/// single file over its ceiling is listed, and flagged when [`extract_entry`] reads it.
pub fn plan_source(
    handle: &ReaderHandle,
    source: &Source,
    filter: &PathFilter,
    registry: &PackRegistry,
) -> Result<SourcePlan, git_reader::Error> {
    let (origin, pinned) = match source {
        Source::Worktree => (Origin::Worktree, Source::Worktree),
        other => {
            let commit = handle.commit_of(other)?;
            (Origin::Commit(commit), Source::Commit(commit))
        }
    };
    let list = handle.files(&pinned, filter)?;
    let mut claimed = Vec::new();
    let mut unclaimed = 0;
    for entry in list.entries {
        match registry.pack_for(entry.path()) {
            Some(pack) => claimed.push((entry, PackStamp::of(pack))),
            None => unclaimed += 1,
        }
    }
    Ok(SourcePlan {
        origin,
        claimed,
        unclaimed,
        skipped: list.skipped,
    })
}

/// Reads one listed file and extracts it with the pack that claims its path. Returns `None`
/// when no pack claims it. A read error or a pack error flags the file in the result rather
/// than failing.
pub fn extract_entry(
    handle: &ReaderHandle,
    registry: &PackRegistry,
    entry: &FileEntry,
) -> Option<FileResult> {
    let pack = registry.pack_for(entry.path())?;
    let (blob, outcome) = match handle.read(entry) {
        Ok((blob, bytes)) => {
            let outcome = match extract_with(pack, &bytes) {
                Ok(extraction) => FileOutcome::Extracted(extraction),
                Err(error) => FileOutcome::Failed(error),
            };
            (blob, outcome)
        }
        Err(error) => (
            entry.id(),
            FileOutcome::Unreadable(ReadFailure::from_error(&error)),
        ),
    };
    Some(FileResult {
        path: entry.path().to_owned(),
        blob,
        pack: PackStamp::of(pack),
        outcome,
    })
}

/// Extracts every file of `source` that passes `filter` and that a pack claims, one after the
/// other, and keeps the results in memory. Fails only when the source cannot be listed; a file
/// that cannot be read or extracted is flagged and the run goes on.
pub fn run_in_memory(
    handle: &ReaderHandle,
    source: &Source,
    filter: &PathFilter,
    registry: &PackRegistry,
) -> Result<InMemoryRun, git_reader::Error> {
    let plan = plan_source(handle, source, filter, registry)?;
    let files = plan
        .claimed
        .iter()
        .filter_map(|(entry, _)| extract_entry(handle, registry, entry))
        .collect();
    Ok(InMemoryRun {
        origin: plan.origin,
        files,
        unclaimed: plan.unclaimed,
        skipped: plan.skipped,
    })
}
