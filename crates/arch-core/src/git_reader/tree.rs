//! Files in a commit's tree, and tree-to-tree changes.

use std::collections::HashSet;
use std::ops::ControlFlow;

use gix::ObjectId;
use gix::bstr::{BStr, ByteSlice};
use gix::diff::tree::visit::{Action, Change};
use gix::diff::tree::{Recorder, Visit};
use gix::objs::tree::{EntryKind, EntryMode};

use super::limits::ENTRY_BYTES;
use super::{
    BlobId, CommitId, Error, FileEntry, FileList, Origin, Oversized, PathFilter, ReaderHandle,
};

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
        let mut entries = Vec::new();
        let skipped = self.diff_trees(None, Some(commit), |change| {
            if let BlobChange::Added(path, id) = change
                && filter.matches(&path)
            {
                entries.push(FileEntry {
                    path,
                    id,
                    origin: Origin::Commit(commit),
                });
            }
        })?;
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
        // One component at a time, so a submodule or a file on the way means "no such
        // directory" rather than an attempt to load an object that is not in this repository.
        let mut sub = self.root_tree(commit)?;
        let mut path = String::new();
        for part in dir.split('/') {
            let Some(entry) = sub.find_entry(part) else {
                return Ok(empty);
            };
            if !entry.mode().is_tree() {
                return Ok(empty);
            }
            let id = entry.object_id();
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
            let (what, limit) = if path == dir {
                (Oversized::Directory, self.limits.directory_bytes)
            } else {
                (Oversized::Listing, self.limits.listing_bytes)
            };
            self.check_object_size(id, what, &path, limit)?;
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

    /// The root tree of `commit`, unless it is over the ceiling for a whole listing.
    fn root_tree(&self, commit: CommitId) -> Result<gix::Tree<'_>, Error> {
        let id = self
            .repo
            .find_commit(commit.to_gix())
            .map_err(Error::object)?
            .tree_id()
            .map_err(Error::object)?
            .detach();
        self.check_object_size(id, Oversized::Listing, "", self.limits.listing_bytes)?;
        self.repo.find_tree(id).map_err(Error::object)
    }

    /// Passes each change from tree `a` to tree `b` (`None` is the empty tree) to `sink`, and
    /// returns the number of paths left out because they are not valid UTF-8.
    ///
    /// Only regular and executable files count: a mode-only change (same content) is not a
    /// change; a file that becomes a symlink, submodule or directory is a deletion (plus the
    /// additions under the new directory), and the reverse an addition.
    ///
    /// The walk stops with [`Error::TooLarge`] at the ceiling for a whole listing. Everything
    /// that differs counts towards it, directories, links and submodules included: a small
    /// repository can describe a billion directories.
    pub(crate) fn diff_trees(
        &self,
        a: Option<CommitId>,
        b: Option<CommitId>,
        sink: impl FnMut(BlobChange),
    ) -> Result<usize, Error> {
        let hash = self.repo.object_hash();
        let tree_data = |c: Option<CommitId>| -> Result<Vec<u8>, Error> {
            match c {
                None => Ok(Vec::new()),
                Some(c) => Ok(self.root_tree(c)?.detach().data),
            }
        };
        let (left, right) = (tree_data(a)?, tree_data(b)?);
        let mut walk = CountingWalk {
            reader: self,
            path: Recorder::default(),
            counted: 0,
            checked: HashSet::new(),
            stopped: None,
            skipped: 0,
            sink,
        };
        let walked = gix::diff::tree(
            gix::objs::TreeRefIter::from_bytes(&left, hash),
            gix::objs::TreeRefIter::from_bytes(&right, hash),
            gix::diff::tree::State::default(),
            &self.repo.objects,
            &mut walk,
        );
        // A walk this stopped ends in gix's own "cancelled" error.
        match walk.stopped {
            Some(error) => Err(error),
            None => walked.map(|()| walk.skipped).map_err(Error::object),
        }
    }
}

/// Receives each entry of a tree walk, counts it, and stops the walk at the ceiling for a whole
/// listing. Files go to `sink` one by one.
struct CountingWalk<'r, S> {
    reader: &'r ReaderHandle,
    /// Only tracks the path of the current entry; nothing is recorded in it.
    path: Recorder,
    counted: u64,
    /// Trees whose size was checked. The same tree can appear any number of times, and looking
    /// it up each time is slow when it is a loose object.
    checked: HashSet<ObjectId>,
    stopped: Option<Error>,
    skipped: usize,
    sink: S,
}

impl<S: FnMut(BlobChange)> CountingWalk<'_, S> {
    /// Counts the current entry, and checks the trees gix loads after this call, before it does.
    fn check(&mut self, change: &Change) -> Result<(), Error> {
        let limit = self.reader.limits.listing_bytes;
        let path = self.path.path();
        self.counted = self.counted.saturating_add(path.len() as u64 + ENTRY_BYTES);
        let over = |path: &BStr, size| Error::TooLarge {
            what: Oversized::Listing,
            path: path.to_str_lossy().into_owned(),
            size,
            limit,
        };
        if self.counted > limit {
            return Err(over("".into(), self.counted));
        }
        match *change {
            Change::Addition {
                entry_mode, oid, ..
            }
            | Change::Deletion {
                entry_mode, oid, ..
            } => {
                // Everything in the tree will be counted, so it has to fit in what is left.
                let size = self.tree_size_once(entry_mode, oid)?;
                let total = self.counted.saturating_add(size);
                if total > limit {
                    return Err(over("".into(), total));
                }
            }
            Change::Modification {
                previous_entry_mode,
                previous_oid,
                entry_mode,
                oid,
            } => {
                // Only what differs will be counted, which can be far less than is loaded, so
                // each tree only has to fit in the whole ceiling.
                let before = self.tree_size_once(previous_entry_mode, previous_oid)?;
                let after = self.tree_size_once(entry_mode, oid)?;
                let size = before.max(after);
                if size > limit {
                    return Err(over(self.path.path(), size));
                }
            }
        }
        Ok(())
    }

    /// The size of the tree `id` the first time it is asked for, or 0: later, when it is
    /// missing (loading it reports that), and for anything that is not a tree.
    fn tree_size_once(&mut self, mode: EntryMode, id: ObjectId) -> Result<u64, Error> {
        if !mode.is_tree() || !self.checked.insert(id) {
            return Ok(0);
        }
        Ok(self.reader.object_size(id)?.unwrap_or_default())
    }

    /// Passes the current entry on if a regular or executable file changed in it.
    fn pass_on(&mut self, change: &Change) {
        let file = |mode: EntryMode, id| {
            matches!(mode.kind(), EntryKind::Blob | EntryKind::BlobExecutable)
                .then(|| BlobId::from_gix(id))
        };
        let (deleted, added) = match *change {
            Change::Addition {
                entry_mode, oid, ..
            } => (None, file(entry_mode, oid)),
            Change::Deletion {
                entry_mode, oid, ..
            } => (file(entry_mode, oid), None),
            Change::Modification {
                previous_entry_mode,
                previous_oid,
                entry_mode,
                oid,
            } => (
                file(previous_entry_mode, previous_oid),
                file(entry_mode, oid),
            ),
        };
        if deleted.is_none() && added.is_none() {
            return;
        }
        let Ok(path) = self.path.path().to_str() else {
            self.skipped += 1;
            return;
        };
        let path = path.to_owned();
        match (deleted, added) {
            (Some(old), Some(new)) if old != new => {
                (self.sink)(BlobChange::Modified(path, old, new));
            }
            (Some(_), Some(_)) | (None, None) => {}
            (Some(old), None) => (self.sink)(BlobChange::Deleted(path, old)),
            (None, Some(new)) => (self.sink)(BlobChange::Added(path, new)),
        }
    }
}

impl<S: FnMut(BlobChange)> Visit for CountingWalk<'_, S> {
    fn pop_front_tracked_path_and_set_current(&mut self) {
        self.path.pop_front_tracked_path_and_set_current();
    }

    fn push_back_tracked_path_component(&mut self, component: &BStr) {
        self.path.push_back_tracked_path_component(component);
    }

    fn push_path_component(&mut self, component: &BStr) {
        self.path.push_path_component(component);
    }

    fn pop_path_component(&mut self) {
        self.path.pop_path_component();
    }

    fn visit(&mut self, change: Change) -> Action {
        if let Err(error) = self.check(&change) {
            self.stopped = Some(error);
            return ControlFlow::Break(());
        }
        self.pass_on(&change);
        ControlFlow::Continue(())
    }
}
