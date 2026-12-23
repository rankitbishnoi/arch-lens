//! Merge-bases, changed files and changed lines.

use std::collections::BTreeMap;

use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics, sources::byte_lines};

use super::tree::BlobChange;
use super::{
    ChangeList, CommitId, Error, FileChange, FileEntry, Hunk, LineChanges, Origin, PathFilter,
    ReaderHandle, Source,
};

/// How far git looks for a NUL byte when deciding a file is binary.
const BINARY_SNIFF_BYTES: usize = 8000;

impl ReaderHandle {
    /// The best common ancestor of two commit-like sources.
    ///
    /// When there are several equally good merge-bases, the first one gix finds is returned.
    /// No merge-base gives [`Error::ShallowMergeBase`] in a shallow clone (the history may just
    /// not be fetched) and [`Error::NoMergeBase`] otherwise.
    pub fn merge_base(&self, a: &Source, b: &Source) -> Result<CommitId, Error> {
        let (ca, cb) = (self.commit_of(a)?, self.commit_of(b)?);
        let missing = || {
            let (a, b) = (describe(a), describe(b));
            if self.is_shallow() {
                Error::ShallowMergeBase { a, b }
            } else {
                Error::NoMergeBase { a, b }
            }
        };
        match self.repo.merge_base(ca.to_gix(), cb.to_gix()) {
            Ok(Some(id)) => Ok(CommitId::from_gix(id.detach())),
            Ok(None) => Err(missing()),
            Err(e) => Err(Error::object(e)),
        }
    }

    /// The files that differ between `base` and `head`, sorted by path, with the count of
    /// changed paths left out because they are not valid UTF-8. Either side may be
    /// `WORKTREE`, but not both ([`Error::InvalidSourcePair`]). Only files passing `filter` on
    /// their side count. No rename detection: a move is a deletion and an addition.
    ///
    /// Fails with [`Error::TooLarge`] when the differences between two commits, or either listing
    /// when one side is `WORKTREE`, are over
    /// [`ReadLimits::listing_bytes`](super::ReadLimits::listing_bytes).
    pub fn changed_files(
        &self,
        base: &Source,
        head: &Source,
        filter: &PathFilter,
    ) -> Result<ChangeList, Error> {
        let mut links = None;
        let (mut changes, skipped): (Vec<FileChange>, usize) = match (base, head) {
            (Source::Worktree, Source::Worktree) => return Err(Error::InvalidSourcePair),
            (Source::Worktree, commit) => {
                let (changes, skipped) = self.commit_to_worktree(commit, filter)?;
                (changes.into_iter().map(invert).collect(), skipped)
            }
            (commit, Source::Worktree) => self.commit_to_worktree(commit, filter)?,
            (a, b) => {
                let (ca, cb) = (self.commit_of(a)?, self.commit_of(b)?);
                let entry = |path: &str, id, commit| FileEntry {
                    path: path.to_owned(),
                    id,
                    origin: Origin::Commit(commit),
                };
                let mut changes = Vec::new();
                let left_out = self.diff_trees(Some(ca), Some(cb), |change| {
                    changes.extend(match change {
                        BlobChange::Added(p, id) => filter
                            .matches(&p)
                            .then(|| FileChange::Added(entry(&p, id, cb))),
                        BlobChange::Deleted(p, id) => filter
                            .matches(&p)
                            .then(|| FileChange::Deleted(entry(&p, id, ca))),
                        BlobChange::Modified(p, old, new) => {
                            filter.matches(&p).then(|| FileChange::Modified {
                                old: entry(&p, old, ca),
                                new: entry(&p, new, cb),
                            })
                        }
                    });
                })?;
                links = Some(left_out.links);
                (changes, left_out.skipped)
            }
        };
        changes.sort_by(|a, b| a.path().cmp(b.path()));
        Ok(ChangeList {
            changes,
            skipped,
            links,
        })
    }

    fn commit_to_worktree(
        &self,
        commit: &Source,
        filter: &PathFilter,
    ) -> Result<(Vec<FileChange>, usize), Error> {
        let commit = self.commit_of(commit)?;
        let at_commit = self.tree_files(commit, filter)?;
        let on_disk = self.worktree_files(filter)?;
        let skipped = at_commit.skipped + on_disk.skipped;
        let at_commit = at_commit.entries;
        let mut on_disk: BTreeMap<String, FileEntry> = on_disk
            .entries
            .into_iter()
            .map(|e| (e.path.clone(), e))
            .collect();
        let mut out = Vec::new();
        for old in at_commit {
            match on_disk.remove(&old.path) {
                Some(new) if new.id != old.id => out.push(FileChange::Modified { old, new }),
                Some(_) => {}
                None => out.push(FileChange::Deleted(old)),
            }
        }
        out.extend(on_disk.into_values().map(FileChange::Added));
        Ok((out, skipped))
    }

    /// The changed line ranges of one change from [`ReaderHandle::changed_files`]. A
    /// `WORKTREE` side is re-read and must still match its listed id, else
    /// [`Error::ChangedSinceListed`]. A side over
    /// [`ReadLimits::file_bytes`](super::ReadLimits::file_bytes) gives [`Error::TooLarge`].
    pub fn changed_lines(&self, change: &FileChange) -> Result<LineChanges, Error> {
        let (old, new) = match change {
            FileChange::Added(new) => (Vec::new(), self.read(new)?.1),
            FileChange::Deleted(old) => (self.read(old)?.1, Vec::new()),
            FileChange::Modified { old, new } => (self.read(old)?.1, self.read(new)?.1),
        };
        Ok(line_changes(&old, &new))
    }
}

/// Line hunks between two byte strings, as `git diff` computes them.
pub(crate) fn line_changes(old: &[u8], new: &[u8]) -> LineChanges {
    if looks_binary(old) || looks_binary(new) {
        return LineChanges::Binary;
    }
    let input = InternedInput::new(byte_lines(old), byte_lines(new));
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &input);
    LineChanges::Text(
        diff.hunks()
            .map(|h| Hunk {
                before: h.before,
                after: h.after,
            })
            .collect(),
    )
}

fn looks_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

fn invert(change: FileChange) -> FileChange {
    match change {
        FileChange::Added(e) => FileChange::Deleted(e),
        FileChange::Deleted(e) => FileChange::Added(e),
        FileChange::Modified { old, new } => FileChange::Modified { old: new, new: old },
    }
}

fn describe(source: &Source) -> String {
    match source {
        Source::Ref(name) => name.clone(),
        Source::Commit(id) => id.to_string(),
        Source::Worktree => "WORKTREE".to_owned(),
    }
}
