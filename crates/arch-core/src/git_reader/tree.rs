//! Files in a commit's tree, and tree-to-tree changes.

use std::collections::{HashMap, hash_map};
use std::ops::ControlFlow;

use gix::ObjectId;
use gix::bstr::{BStr, ByteSlice, ByteVec};
use gix::diff::tree::visit::{Action, Change};
use gix::diff::tree::{Recorder, Visit};
use gix::objs::tree::{EntryKind, EntryMode};

use super::limits::ENTRY_BYTES;
use super::paths::listable;
use super::{
    BlobId, CommitId, Error, FileEntry, FileList, Origin, Oversized, PathFilter, ReaderHandle,
};

/// One change between two trees, limited to regular and executable files.
pub(crate) enum BlobChange {
    Added(String, BlobId),
    Deleted(String, BlobId),
    Modified(String, BlobId, BlobId),
}

/// What a walk over the changes between two trees did not pass on.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LeftOut {
    /// Files whose path is not valid UTF-8 or over 4,096 bytes.
    pub(crate) skipped: usize,
    /// Changes with a symbolic link or a submodule on a side.
    pub(crate) links: usize,
}

impl ReaderHandle {
    pub(crate) fn tree_files(
        &self,
        commit: CommitId,
        filter: &PathFilter,
    ) -> Result<FileList, Error> {
        let mut entries = Vec::new();
        let LeftOut { skipped, .. } = self.diff_trees(None, Some(commit), |change| {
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
    /// regular and executable files only, and a path that is not UTF-8 or too long counted as
    /// skipped.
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
        let mut path = path.into_bytes();
        for item in sub.iter() {
            let item = item.map_err(Error::object)?;
            if !matches!(
                item.mode().kind(),
                EntryKind::Blob | EntryKind::BlobExecutable
            ) {
                continue;
            }
            path.truncate(dir.len());
            path.push_byte(b'/');
            path.push_str(item.filename());
            match listable(&path, self.longest_path) {
                Some(path) => entries.push(FileEntry {
                    path: path.to_owned(),
                    id: BlobId::from_gix(item.object_id()),
                    origin: Origin::Commit(commit),
                }),
                None => skipped += 1,
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(FileList { entries, skipped })
    }

    /// The root tree of `commit`, unless it is over the ceiling for a whole listing.
    fn root_tree(&self, commit: CommitId) -> Result<gix::Tree<'_>, Error> {
        self.tree(self.root_tree_id(commit)?)
    }

    fn root_tree_id(&self, commit: CommitId) -> Result<ObjectId, Error> {
        Ok(self
            .repo
            .find_commit(commit.to_gix())
            .map_err(Error::object)?
            .tree_id()
            .map_err(Error::object)?
            .detach())
    }

    /// The tree `id`, unless it is over the ceiling for a whole listing.
    fn tree(&self, id: ObjectId) -> Result<gix::Tree<'_>, Error> {
        self.check_object_size(id, Oversized::Listing, "", self.limits.listing_bytes)?;
        self.repo.find_tree(id).map_err(Error::object)
    }

    /// Whether `commit` holds a regular or executable file at each of `paths`, in their order;
    /// `None` where a tree on the way cannot be read, or names the next step twice. Each directory is loaded once, however
    /// many of the paths are under it, and nothing else is.
    pub(crate) fn tree_holds(&self, commit: CommitId, paths: &[&str]) -> Vec<Option<bool>> {
        let mut out = vec![Some(false); paths.len()];
        let all: Vec<usize> = (0..paths.len()).collect();
        let root = match self.root_tree_id(commit) {
            Ok(id) => id,
            Err(_) => return vec![None; paths.len()],
        };
        // (a tree, the length of its path with the `/` after it, the paths under it).
        let mut work = vec![(root, 0, all)];
        while let Some((id, start, under)) = work.pop() {
            // (how often the name was seen in the tree, the paths that go through it).
            let mut by_name: HashMap<&[u8], (u8, Vec<usize>)> = HashMap::new();
            for &i in &under {
                let rest = &paths[i].as_bytes()[start..];
                let end = rest.find_byte(b'/').unwrap_or(rest.len());
                by_name.entry(&rest[..end]).or_default().1.push(i);
            }
            let Ok(tree) = self.tree(id) else {
                under.iter().for_each(|&i| out[i] = None);
                continue;
            };
            for item in tree.iter() {
                let Ok(item) = item else {
                    // What was not found yet may be in the part that cannot be read.
                    for &i in &under {
                        if out[i] == Some(false) {
                            out[i] = None;
                        }
                    }
                    break;
                };
                let name: &[u8] = item.filename();
                let Some((seen, wanted)) = by_name.get_mut(name) else {
                    continue;
                };
                *seen = seen.saturating_add(1);
                match *seen {
                    1 => {}
                    // A crafted tree can name one entry any number of times. Which one counts is
                    // not said, so what the first does not show to be there is unknown.
                    2 => {
                        for &i in wanted.iter() {
                            if out[i] == Some(false) {
                                out[i] = None;
                            }
                        }
                        continue;
                    }
                    _ => continue,
                }
                let mode = item.mode();
                let is_file = matches!(mode.kind(), EntryKind::Blob | EntryKind::BlobExecutable);
                let end = start + name.len();
                let (here, below): (Vec<usize>, Vec<usize>) =
                    wanted.iter().partition(|&&i| paths[i].len() == end);
                if is_file {
                    here.iter().for_each(|&i| out[i] = Some(true));
                } else if mode.is_tree() && !below.is_empty() {
                    work.push((item.object_id(), end + 1, below));
                }
            }
        }
        out
    }

    /// Passes each change from tree `a` to tree `b` (`None` is the empty tree) to `sink`, and
    /// returns what it left out.
    ///
    /// Only regular and executable files count: a mode-only change (same content) is not a
    /// change; a file that becomes a symlink, submodule or directory is a deletion (plus the
    /// additions under the new directory), and the reverse an addition.
    ///
    /// The walk stops with [`Error::TooLarge`] at the ceiling for a whole listing. Everything
    /// that differs counts towards it, directories, links and submodules included: a small
    /// repository can describe a billion directories. The directories loaded to compare them
    /// have the same ceiling on each side, each counted every time it is loaded: a listing counts
    /// more than its directories take, so this one refuses no two commits that can be listed.
    pub(crate) fn diff_trees(
        &self,
        a: Option<CommitId>,
        b: Option<CommitId>,
        sink: impl FnMut(BlobChange),
    ) -> Result<LeftOut, Error> {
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
            loaded: [0; 2],
            sizes: HashMap::new(),
            stopped: None,
            left_out: LeftOut::default(),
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
            None => walked.map(|()| walk.left_out).map_err(Error::object),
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
    /// The size of the changed trees loaded so far, before and after. Only what differs in them
    /// is counted above, which can be nothing however often they are loaded.
    loaded: [u64; 2],
    /// The sizes of the trees seen. The same tree can appear any number of times, and looking it
    /// up each time is slow when it is a loose object.
    sizes: HashMap<ObjectId, u64>,
    stopped: Option<Error>,
    left_out: LeftOut,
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
                // Everything in the tree will be counted, so it has to fit in what is left. One
                // seen before is left to that count.
                let (size, first) = self.tree_size(entry_mode, oid)?;
                let size = if first { size } else { 0 };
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
                // each tree has to fit in the whole ceiling, and so do all on one side together.
                let (before, _) = self.tree_size(previous_entry_mode, previous_oid)?;
                let (after, _) = self.tree_size(entry_mode, oid)?;
                let size = before.max(after);
                if size > limit {
                    return Err(over(self.path.path(), size));
                }
                for (loaded, size) in self.loaded.iter_mut().zip([before, after]) {
                    *loaded = loaded.saturating_add(size);
                }
                let loaded = self.loaded[0].max(self.loaded[1]);
                if loaded > limit {
                    return Err(over("".into(), loaded));
                }
            }
        }
        Ok(())
    }

    /// The size of the tree `id`, 0 for anything that is not a tree, and whether this is the first
    /// time it is asked for. Fails on a missing tree: the walk would too, but only after it had
    /// looked for every other one in the directory, and a miss is slow.
    fn tree_size(&mut self, mode: EntryMode, id: ObjectId) -> Result<(u64, bool), Error> {
        if !mode.is_tree() {
            return Ok((0, false));
        }
        match self.sizes.entry(id) {
            hash_map::Entry::Occupied(known) => Ok((*known.get(), false)),
            hash_map::Entry::Vacant(new) => {
                let size = match self.reader.object_size(id)? {
                    Some(size) => size,
                    None => {
                        let tree = self.reader.repo.find_tree(id).map_err(Error::object)?;
                        tree.data.len() as u64
                    }
                };
                Ok((*new.insert(size), true))
            }
        }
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
        let link = |mode: EntryMode| matches!(mode.kind(), EntryKind::Link | EntryKind::Commit);
        let links = match *change {
            Change::Addition { entry_mode, .. } | Change::Deletion { entry_mode, .. } => {
                link(entry_mode)
            }
            Change::Modification {
                previous_entry_mode,
                entry_mode,
                ..
            } => link(previous_entry_mode) || link(entry_mode),
        };
        self.left_out.links += usize::from(links);
        if deleted.is_none() && added.is_none() {
            return;
        }
        let Some(path) = listable(self.path.path(), self.reader.longest_path) else {
            self.left_out.skipped += 1;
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
