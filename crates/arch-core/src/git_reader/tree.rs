//! Files in a commit's tree, and tree-to-tree changes.

use gix::bstr::ByteSlice;
use gix::diff::tree::recorder::Change;
use gix::objs::tree::EntryKind;

use super::{BlobId, CommitId, Error, FileEntry, FileList, Origin, PathFilter, ReaderHandle};

/// One change between two trees, limited to regular and executable files.
pub(crate) enum BlobChange {
    Added(String, BlobId),
    Deleted(String, BlobId),
    Modified(String, BlobId, BlobId),
}

impl ReaderHandle {
    pub(crate) fn tree_files(
        &self,
        commit: CommitId,
        filter: &PathFilter,
    ) -> Result<FileList, Error> {
        let (changes, skipped) = self.diff_trees(None, Some(commit))?;
        let mut entries = Vec::new();
        for change in changes {
            if let BlobChange::Added(path, id) = change
                && filter.matches(&path)
            {
                entries.push(FileEntry {
                    path,
                    id,
                    origin: Origin::Commit(commit),
                });
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(FileList { entries, skipped })
    }

    /// The files directly in `dir` (repository-relative, no trailing `/`) at `commit`, looked up
    /// in the tree rather than listing the whole commit. Same rules as [`Self::tree_files`]:
    /// regular and executable files only, names that are not UTF-8 counted as skipped.
    pub(crate) fn tree_files_in_dir(&self, commit: CommitId, dir: &str) -> Result<FileList, Error> {
        let empty = FileList {
            entries: Vec::new(),
            skipped: 0,
        };
        let tree = self
            .repo
            .find_commit(commit.to_gix())
            .map_err(Error::object)?
            .tree()
            .map_err(Error::object)?;
        // One component at a time, so a submodule or a file on the way means "no such
        // directory" rather than an attempt to load an object that is not in this repository.
        let mut sub = tree;
        for part in dir.split('/') {
            let Some(entry) = sub.find_entry(part) else {
                return Ok(empty);
            };
            if !entry.mode().is_tree() {
                return Ok(empty);
            }
            let id = entry.object_id();
            sub = self.repo.find_tree(id).map_err(Error::object)?;
        }
        let mut entries = Vec::new();
        let mut skipped = 0;
        for item in sub.iter() {
            let item = item.map_err(Error::object)?;
            if !matches!(
                item.mode().kind(),
                EntryKind::Blob | EntryKind::BlobExecutable
            ) {
                continue;
            }
            match item.filename().to_str() {
                Ok(name) => entries.push(FileEntry {
                    path: format!("{dir}/{name}"),
                    id: BlobId::from_gix(item.object_id()),
                    origin: Origin::Commit(commit),
                }),
                Err(_) => skipped += 1,
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(FileList { entries, skipped })
    }

    /// Changes from tree `a` to tree `b` (`None` is the empty tree), plus the number of paths
    /// left out because they are not valid UTF-8.
    ///
    /// Only regular and executable files count: a mode-only change (same content) is not a
    /// change; a file that becomes a symlink, submodule or directory is a deletion (plus the
    /// additions under the new directory), and the reverse an addition.
    pub(crate) fn diff_trees(
        &self,
        a: Option<CommitId>,
        b: Option<CommitId>,
    ) -> Result<(Vec<BlobChange>, usize), Error> {
        let hash = self.repo.object_hash();
        let tree_data = |c: Option<CommitId>| -> Result<Vec<u8>, Error> {
            match c {
                None => Ok(Vec::new()),
                Some(c) => {
                    let commit = self.repo.find_commit(c.to_gix()).map_err(Error::object)?;
                    let tree = commit.tree().map_err(Error::object)?;
                    Ok(tree.data.clone())
                }
            }
        };
        let (left, right) = (tree_data(a)?, tree_data(b)?);
        let mut recorder = gix::diff::tree::Recorder::default();
        gix::diff::tree(
            gix::objs::TreeRefIter::from_bytes(&left, hash),
            gix::objs::TreeRefIter::from_bytes(&right, hash),
            gix::diff::tree::State::default(),
            &self.repo.objects,
            &mut recorder,
        )
        .map_err(Error::object)?;

        let is_file = |kind: EntryKind| matches!(kind, EntryKind::Blob | EntryKind::BlobExecutable);
        let mut out = Vec::new();
        let mut skipped = 0;
        for change in recorder.records {
            let (path, added, deleted) = match change {
                Change::Addition {
                    entry_mode,
                    oid,
                    path,
                    ..
                } => (path, is_file(entry_mode.kind()).then_some(oid), None),
                Change::Deletion {
                    entry_mode,
                    oid,
                    path,
                    ..
                } => (path, None, is_file(entry_mode.kind()).then_some(oid)),
                Change::Modification {
                    previous_entry_mode,
                    previous_oid,
                    entry_mode,
                    oid,
                    path,
                } => (
                    path,
                    is_file(entry_mode.kind()).then_some(oid),
                    is_file(previous_entry_mode.kind()).then_some(previous_oid),
                ),
            };
            let change = |path: String| match (deleted, added) {
                (Some(old), Some(new)) if old != new => Some(BlobChange::Modified(
                    path,
                    BlobId::from_gix(old),
                    BlobId::from_gix(new),
                )),
                (Some(_), Some(_)) | (None, None) => None,
                (Some(old), None) => Some(BlobChange::Deleted(path, BlobId::from_gix(old))),
                (None, Some(new)) => Some(BlobChange::Added(path, BlobId::from_gix(new))),
            };
            if added.is_none() && deleted.is_none() {
                continue;
            }
            match path.to_str() {
                Ok(path) => out.extend(change(path.to_owned())),
                Err(_) => skipped += 1,
            }
        }
        Ok((out, skipped))
    }
}
