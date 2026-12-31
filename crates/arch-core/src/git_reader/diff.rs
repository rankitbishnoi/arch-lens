//! Merge-bases, changed files and changed lines.

use std::collections::BTreeMap;

use gix::diff::blob::{Algorithm, Diff, InternedInput, sources::byte_lines};

use super::tree::BlobChange;
use super::{
    ChangeList, CommitId, Error, FileChange, FileEntry, Hunk, LineChanges, Origin, PathFilter,
    ReaderHandle, Source,
};

/// How far git looks for a NUL byte when deciding a file is binary.
const BINARY_SNIFF_BYTES: usize = 8000;

/// The most [`LineWork::Search`] one line diff may take. Up to about 2 s in a
/// release build, which has the diff library built for speed, and 15 times what the largest file changed between two
/// JDK releases takes.
const MAX_SEARCH_WORK: u64 = 1_000_000_000;

/// The most [`LineWork::Tidy`] one line diff may take. Up to about 3 s in a release
/// build, and 370 times what the largest file changed between two JDK releases takes. An ordinary
/// edit takes a small part of the work counted here, so a lower limit would refuse edits that take
/// milliseconds.
const MAX_TIDY_WORK: u64 = 20_000_000_000;

/// The least rounds after which the diff library's search settles for what it has.
const MIN_ROUNDS: u64 = 256;

/// What the next stage of a line diff may cost, worked out before it runs. The diff library can
/// be neither stopped nor asked, so this follows from how it searches: check it, with the tests
/// on hostile files, when `gix-imara-diff` is upgraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineWork {
    /// Finding what changed: the lines from the first change to the last, both sides added,
    /// times the most rounds one search may take. 0 when one side has no lines there.
    Search(u64),
    /// Moving each hunk to where git puts it: the hunks found, times the lines of both files. The
    /// library can look through the rest of a file again for every hunk. The whitespace it reads
    /// to choose a place is not counted; the size of the files bounds that.
    Tidy(u64),
}

impl LineWork {
    /// Whether one line diff may do this much.
    pub(crate) fn is_within_limit(self) -> bool {
        match self {
            LineWork::Search(work) => work <= MAX_SEARCH_WORK,
            LineWork::Tidy(work) => work <= MAX_TIDY_WORK,
        }
    }

    fn search<T: PartialEq>(old: &[T], new: &[T]) -> Self {
        // The library panics on this many lines, which takes a raised file ceiling.
        if old.len().max(new.len()) >= i32::MAX as usize {
            return LineWork::Search(u64::MAX);
        }
        let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[start..], &new[start..]);
        let ends = old.iter().rev().zip(new.iter().rev());
        let end = ends.take_while(|(a, b)| a == b).count();
        let (old, new) = (old.len() - end, new.len() - end);
        if old == 0 || new == 0 {
            return LineWork::Search(0);
        }
        let lines = old as u64 + new as u64;
        // The library's rough square root: a power of two, at most twice the real one.
        let bits = u64::BITS - (lines + 3).leading_zeros();
        let rounds = (1 << bits.div_ceil(2)).max(MIN_ROUNDS);
        LineWork::Search(lines.saturating_mul(rounds))
    }

    fn tidy(hunks: usize, lines: usize) -> Self {
        LineWork::Tidy((hunks as u64).saturating_mul(lines as u64))
    }
}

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
    /// changed paths left out because they are not valid UTF-8 or too long. Either side may be
    /// `WORKTREE`, but not both ([`Error::InvalidSourcePair`]). Only files passing `filter` on
    /// their side count. No rename detection: a move is a deletion and an addition.
    ///
    /// Fails with [`Error::TooLarge`] when the differences between two commits, or either listing
    /// when one side is `WORKTREE`, are over
    /// [`ReadLimits::listing_bytes`](super::ReadLimits::listing_bytes), or when the directories
    /// that differ between two commits come to more than that on either side, each counted every
    /// time it is loaded. There is never a partial list.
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
    ///
    /// When working out the ranges would take too much work, the answer is
    /// [`LineChanges::WholeFile`]. That depends on the two contents only, never on time.
    ///
    /// The search calls itself, deeply for a crafted pair: give the thread at least 1 MiB of stack
    /// in a release build, or the 2 MiB that Rust gives by default.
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
fn line_changes(old: &[u8], new: &[u8]) -> LineChanges {
    line_changes_within(old, new, LineWork::is_within_limit)
}

/// As [`line_changes`], asking `allow` before each stage: first [`LineWork::Search`], then
/// [`LineWork::Tidy`]. When it says no, the stage does not run and the answer is
/// [`LineChanges::WholeFile`].
pub(crate) fn line_changes_within(
    old: &[u8],
    new: &[u8],
    mut allow: impl FnMut(LineWork) -> bool,
) -> LineChanges {
    if looks_binary(old) || looks_binary(new) {
        return LineChanges::Binary;
    }
    let input = InternedInput::new(byte_lines(old), byte_lines(new));
    let whole_file = || {
        LineChanges::WholeFile(Hunk {
            before: 0..input.before.len() as u32,
            after: 0..input.after.len() as u32,
        })
    };
    if !allow(LineWork::search(&input.before, &input.after)) {
        return whole_file();
    }
    let mut diff = Diff::compute(Algorithm::Myers, &input);
    let lines = input.before.len() + input.after.len();
    if !allow(LineWork::tidy(diff.hunks().count(), lines)) {
        return whole_file();
    }
    diff.postprocess_lines(&input);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn work_of(old: &[u8], new: &[u8]) -> Vec<LineWork> {
        let mut asked = Vec::new();
        line_changes_within(old, new, |work| {
            asked.push(work);
            true
        });
        asked
    }

    /// Exactly at each limit the ranges are exact; one past it they are the whole file.
    #[test]
    fn a_line_diff_past_either_limit_is_the_whole_file() {
        let old = b"a\nb\nc\nd\ne\n";
        let new = b"a\nB\nc\nd\nE\nf\n";
        // From `b` to the end: 4 and 5 lines, 256 rounds. 2 hunks in 11 lines.
        let work = [LineWork::Search(9 * 256), LineWork::Tidy(2 * 11)];
        assert_eq!(work_of(old, new), work);

        let within = |search, tidy| {
            line_changes_within(old, new, |work| match work {
                LineWork::Search(n) => n <= search,
                LineWork::Tidy(n) => n <= tidy,
            })
        };
        let exact = LineChanges::Text(vec![
            Hunk {
                before: 1..2,
                after: 1..2,
            },
            Hunk {
                before: 4..5,
                after: 4..6,
            },
        ]);
        let whole = LineChanges::WholeFile(Hunk {
            before: 0..5,
            after: 0..6,
        });
        assert_eq!(within(9 * 256, 22), exact);
        assert_eq!(within(9 * 256 - 1, 22), whole);
        assert_eq!(within(9 * 256, 21), whole);
        assert_eq!(line_changes(old, new), exact);

        for (at, past) in [
            (
                LineWork::Search(1_000_000_000),
                LineWork::Search(1_000_000_001),
            ),
            (
                LineWork::Tidy(20_000_000_000),
                LineWork::Tidy(20_000_000_001),
            ),
        ] {
            assert!(at.is_within_limit());
            assert!(!past.is_within_limit());
        }
    }

    #[test]
    fn search_work_follows_the_lines_between_the_changes() {
        // Nothing to search for: only added, only removed, or the same.
        for (old, new) in [
            (&b""[..], &b"a\nb\n"[..]),
            (b"a\nb\nc\n", b"a\nc\n"),
            (b"a\n", b"a\n"),
        ] {
            assert_eq!(work_of(old, new)[0], LineWork::Search(0));
        }
        // The rounds grow with the lines: 512 up to 262,140 of them, then 1,024.
        let sides = |lines: usize| (vec![0; lines - 1], vec![1; 1]);
        for (lines, rounds) in [
            (65_532, 256),
            (65_533, 512),
            (262_140, 512),
            (262_141, 1024),
        ] {
            let (old, new) = sides(lines);
            assert_eq!(
                LineWork::search(&old, &new),
                LineWork::Search(lines as u64 * rounds),
                "{lines}"
            );
        }
        assert_eq!(LineWork::tidy(usize::MAX, 2), LineWork::Tidy(u64::MAX));
        // More lines than the library takes, though only added. `()` takes no memory.
        let most = i32::MAX as usize;
        assert_eq!(
            LineWork::search(&[], &vec![(); most - 1]),
            LineWork::Search(0)
        );
        assert_eq!(
            LineWork::search(&[], &vec![(); most]),
            LineWork::Search(u64::MAX)
        );
    }
}
