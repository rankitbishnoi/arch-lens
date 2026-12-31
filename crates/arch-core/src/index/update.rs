//! Updating the working tree's file list for only the files that changed
//! ([`Index::update_worktree`]).

use std::collections::HashSet;
use std::time::Duration;

use rusqlite::Connection;

use crate::extract::{PackRegistry, PackStamp};
use crate::git_reader::{
    self, FileEntry, PathFilter, ReaderHandle, Source, Subtrees, There, folder_order,
};

use super::lists::{self, Change};
use super::wal::Wal;
use super::{
    Index, IndexError, IndexOptions, IndexReport, Reporter, clean_up, list_name, parallel,
};

/// The most changed paths looked up by themselves. More cost about as much as listing every
/// name.
const MAX_LOOKED_UP: usize = 200;

/// How many files are hashed, or parsed, between two questions whether reading is still allowed.
const FILES_PER_QUESTION: usize = 200;

/// How often one run walks the working tree again because git was writing it during the walk.
const WALKS: usize = 3;

/// How many times the longest wait for one answer a run may wait in all.
const WAITS: u32 = 6;

/// How long to wait before asking again whether reading is allowed.
const ASK_AGAIN: Duration = Duration::from_millis(20);

/// The longest path looked up, in bytes. No longer one is listed.
const MAX_PATH_BYTES: usize = git_reader::MAX_PATH_BYTES;

/// What bounds one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UpdateLimits {
    /// The most files and folders looked at to find what the paths are, and the most opened to
    /// hash files.
    pub(super) steps: usize,
    /// How long to wait for reading to be allowed, each time.
    pub(super) wait: Duration,
}

impl Default for UpdateLimits {
    fn default() -> Self {
        UpdateLimits {
            steps: 20_000,
            wait: Duration::from_secs(5),
        }
    }
}

/// What changed in the working tree since its list was last brought up to date
/// ([`Index::update_worktree`]).
///
/// Paths are repository-relative and `/`-separated. Give both names of something that was
/// renamed. What changed can be anything: files, folders, things no longer there. Names are to be
/// spelled as on disk; where git ignores case or composes characters, as on macOS, ASCII letters
/// may differ in case, and characters may be composed or not.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorktreeChange {
    /// These files, and everything under these folders.
    Paths(Vec<String>),
    /// These paths, as in `Paths`, and any file elsewhere may have come or gone with no change of
    /// its own: an ignore rule changed, git tracks other files than before, or a nested
    /// repository came or went. Files elsewhere that were listed before are not read again.
    PathsAndNames(Vec<String>),
    /// Anything. Reads every file a pack claims.
    Everything,
}

/// Whether the working tree may be read now. [`Index::update_worktree`] asks this again and
/// again during a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MayRead {
    /// Yes, and git has not been writing the working tree since the question was last asked.
    Yes,
    /// git is writing the working tree, or was at some time since the question was last asked.
    Wait,
    /// No: end the run.
    Stop,
}

/// What one [`Index::update_worktree`] run did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UpdateReport {
    /// The counts of an indexing run, for the files this one dealt with: `listed` counts those
    /// it hashed and a pack claims, and `unreadable` those in [`unreadable`](Self::unreadable) and
    /// [`too_large`](Self::too_large).
    pub index: IndexReport,
    /// Whether every file was read, because that was asked for or because the index had no list
    /// of this working tree.
    pub whole_tree: bool,
    /// What is still to do: give it to the next run, with whatever changed since. Give it as
    /// [`Paths`](WorktreeChange::Paths) when it is that: asked for new names each time, runs can keep
    /// starting with the same files that cannot be read.
    pub left_over: Option<WorktreeChange>,
    /// Files that could not be read, or changed while they were read, sorted. The list keeps what
    /// it had for them. Give them to a later run to try again.
    pub unreadable: Vec<String>,
    /// Files over the size a read allows ([`ReadLimits::file_bytes`](crate::git_reader::ReadLimits)),
    /// sorted. They are not in the list, as after a full run. There is no use in trying again
    /// before they change.
    pub too_large: Vec<String>,
    /// Whether the run ended early, because [`MayRead::Stop`] was answered or git kept writing.
    /// The list is as it was, unless the index was damaged and is now a new, empty one, which the
    /// next call reports. [`left_over`](Self::left_over) is all that was given.
    pub stopped: bool,
    /// How many times the working tree was walked.
    pub walks: usize,
    /// How many files and folders were looked at to find what the changed paths are and to check
    /// the `.gitignore` files above and under them. Listing every name is not counted.
    pub looked_at: usize,
    /// How many files and folders were opened to hash files.
    pub opened: usize,
}

impl UpdateReport {
    fn of(list: String) -> Self {
        UpdateReport {
            index: IndexReport::of(list, 0),
            whole_tree: false,
            left_over: None,
            unreadable: Vec::new(),
            too_large: Vec::new(),
            stopped: false,
            walks: 0,
            looked_at: 0,
            opened: 0,
        }
    }

    fn stopped(mut self, change: &WorktreeChange) -> Self {
        self.stopped = true;
        self.left_over = Some(change.clone());
        self
    }
}

/// Asks whether reading is allowed, and waits for it.
struct Gate<'a> {
    ask: &'a mut dyn FnMut() -> MayRead,
    /// The longest wait for one answer.
    most: Duration,
    /// How much longer this run may wait in all.
    in_all: Duration,
    stopped: bool,
}

impl Gate<'_> {
    /// Asks once. True for [`MayRead::Yes`].
    fn ask(&mut self) -> bool {
        let answer = (self.ask)();
        self.stopped |= answer == MayRead::Stop;
        !self.stopped && answer == MayRead::Yes
    }

    /// Waits until reading is allowed. False when the run should end instead.
    fn wait(&mut self) -> bool {
        let mut left = self.most.min(self.in_all);
        while !self.ask() {
            if self.stopped || left.is_zero() {
                return false;
            }
            let pause = left.min(ASK_AGAIN);
            std::thread::sleep(pause);
            left -= pause;
            self.in_all -= pause;
        }
        true
    }

    /// Does `walk` while git is not writing the working tree: again when git was writing during
    /// it, whatever came of it. `None` when the run should end.
    fn walk<T>(
        &mut self,
        mut walk: impl FnMut() -> Result<T, IndexError>,
    ) -> Result<Option<T>, IndexError> {
        for _ in 0..WALKS {
            if !self.wait() {
                return Ok(None);
            }
            let found = walk();
            if self.ask() {
                return found.map(Some);
            }
        }
        Ok(None)
    }
}

/// What a run is to do.
enum Work {
    /// Look these up.
    LookUp(Vec<String>),
    /// List every name, and read the files at or under these paths. If `new`, also those not
    /// listed before.
    Names { paths: Vec<String>, new: bool },
    /// List every name and read every file.
    Everything,
}

impl Work {
    fn of(handle: &ReaderHandle, change: &WorktreeChange) -> Result<Self, IndexError> {
        let (given, mut names) = match change {
            WorktreeChange::Paths(paths) => (paths, false),
            WorktreeChange::PathsAndNames(paths) => (paths, true),
            WorktreeChange::Everything => return Ok(Work::Everything),
        };
        let mut paths = handle.as_listed(given)?;
        for path in &paths {
            if path.is_empty() {
                // The root, with everything under it.
                return Ok(Work::Everything);
            }
            if path.contains('\0') || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return Err(git_reader::Error::InvalidPath { path: path.clone() }.into());
            }
        }
        // Nothing in a `.git` is ever listed. One below the root coming or going makes its folder
        // another repository or stops it being one, and a `.gitignore` is about other files too.
        paths.retain(|path| {
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
            // What git looks for in a `.git` can come after the folder itself.
            let git = match name {
                "HEAD" | "objects" | "refs" => folder.strip_suffix("/.git"),
                ".git" => Some(folder),
                _ => None,
            };
            names |= name.eq_ignore_ascii_case(".gitignore")
                || git.is_some_and(|within| !within.is_empty());
            path.len() <= MAX_PATH_BYTES && !path.split('/').any(|part| part == ".git")
        });
        // Only the same spelling for now: on disk, two that differ in case can be two files.
        Subtrees::of(&mut paths, false);
        Ok(if names || paths.len() > MAX_LOOKED_UP {
            // Without being asked for, new names elsewhere are not read: one that cannot be read
            // never gets a row, and many of those would use up every run.
            Work::Names { paths, new: names }
        } else {
            Work::LookUp(paths)
        })
    }
}

/// What the working tree holds of what a run deals with.
struct Found {
    /// The files that a listing would include and a pack claims, sorted.
    files: Vec<String>,
    /// Those to read.
    read: Vec<String>,
    /// The rows of the list to compare `files` with, sorted by path.
    rows: Vec<(String, i64)>,
    /// Paths given that there was no room for.
    left: Vec<String>,
}

/// One run on an open index, under the indexing lock.
struct Update<'a> {
    handle: &'a ReaderHandle,
    filter: &'a PathFilter,
    registry: &'a PackRegistry,
    options: &'a IndexOptions,
}

impl Update<'_> {
    /// The pack that claims `path`, if the filter lets it through.
    fn claimed(&self, path: &str) -> Option<PackStamp> {
        let pack = self.registry.pack_for(path)?;
        self.filter.matches(path).then(|| PackStamp::of(pack))
    }

    fn run(
        &self,
        conn: &mut Connection,
        wal: &mut Wal,
        change: &WorktreeChange,
        list: String,
        gate: &mut Gate<'_>,
    ) -> Result<UpdateReport, IndexError> {
        let mut report = UpdateReport::of(list);
        lists::clear_leftovers(conn, wal, self.options.list_batch())?;
        let stored = lists::find(conn, &report.index.list)?;
        let work = match stored {
            Some(_) => Work::of(self.handle, change)?,
            None => Work::Everything,
        };
        report.whole_tree = matches!(work, Work::Everything);

        let found = match work {
            Work::LookUp(paths) => gate.walk(|| self.look_up(conn, stored, &paths, &mut report))?,
            Work::Names { paths, new } => {
                gate.walk(|| self.names(conn, stored, Some((&paths, new)), &mut report))?
            }
            Work::Everything => gate.walk(|| self.names(conn, stored, None, &mut report))?,
        };
        let Some(mut found) = found else {
            return Ok(report.stopped(change));
        };
        let Some(hashed) = self.hash(&mut found, gate, &mut report)? else {
            return Ok(report.stopped(change));
        };

        report.index.listed = hashed.claimed.len();
        let mut quiet = |_: &super::Progress| {};
        let mut reporter = Reporter::new(&mut quiet);
        let mut entries = Vec::with_capacity(hashed.claimed.len());
        for some in hashed.claimed.chunks(FILES_PER_QUESTION) {
            if !gate.wait() {
                return Ok(report.stopped(change));
            }
            entries.extend(parallel::index_files(
                conn,
                self.handle,
                self.registry,
                some,
                self.options,
                wal,
                &mut report.index,
                &mut reporter,
            )?);
        }
        let is_entry = |path: &str| {
            entries
                .binary_search_by(|(e, _)| e.as_str().cmp(path))
                .is_ok()
        };
        let claimed = hashed.claimed.iter().map(|(entry, _)| entry.path());
        report
            .unreadable
            .extend(claimed.filter(|path| !is_entry(path)).map(str::to_owned));
        report.unreadable.sort_unstable();
        report.too_large.sort_unstable();
        report.index.unreadable = report.unreadable.len() + report.too_large.len();

        if !gate.wait() {
            return Ok(report.stopped(change));
        }
        let (changes, replaced) = changes(&found, &hashed.gone, &entries);
        if stored.is_some() {
            lists::change(
                conn,
                wal,
                &report.index.list,
                &changes,
                self.options.list_batch(),
            )?;
        } else {
            let batch = self.options.list_batch();
            lists::replace(conn, wal, &report.index.list, None, &entries, batch)?;
        }
        if report.whole_tree {
            clean_up(
                conn,
                self.handle,
                self.options,
                wal,
                &mut report.index,
                &mut reporter,
            )?;
        } else {
            let among = Some(&replaced[..]);
            let commit_bytes = self.options.commit_bytes;
            report.index.deleted =
                lists::delete_unused(conn, wal, commit_bytes, among, &mut reporter)?;
            report.index.count_wal(wal);
        }
        if !found.left.is_empty() {
            report.left_over = Some(WorktreeChange::Paths(found.left));
        }
        Ok(report)
    }

    /// Finds what is at and under `paths`, with one walk.
    fn look_up(
        &self,
        conn: &Connection,
        list: Option<i64>,
        paths: &[String],
        report: &mut UpdateReport,
    ) -> Result<Found, IndexError> {
        let fold = self.handle.folds_case()?;
        let mut disk = self.handle.on_disk()?;
        let (mut dealt_with, mut to_walk, mut left) = (Vec::new(), Vec::new(), Vec::new());
        for (i, path) in paths.iter().enumerate() {
            if i > 0 && disk.looked >= self.options.update.steps {
                left = paths[i..].to_vec();
                break;
            }
            // What cannot be looked at, a listing may still include: the walk tells.
            let (at, there) = disk.look(path).unwrap_or((path, There::Folder));
            dealt_with.push(at.to_owned());
            let listed = match there {
                // In another case than on disk, its pack may not know it: the walk has the name.
                There::File => fold || self.claimed(at).is_some(),
                There::Folder => true,
                There::Neither => false,
            };
            if listed {
                to_walk.push(at.to_owned());
            }
        }
        report.looked_at += disk.looked;

        let mut files = Vec::new();
        // Set, not added to: this may be done again.
        report.index.skipped = 0;
        if !to_walk.is_empty() {
            report.walks += 1;
            let found = self.handle.look_up(to_walk)?;
            report.looked_at += found.looked;
            report.index.skipped = found.skipped;
            files = found.files;
            files.retain(|path| self.claimed(path).is_some());
        }

        let within = Subtrees::of(&mut dealt_with, fold);
        let mut rows = Vec::new();
        if let Some(list) = list {
            let mut other_spelling = false;
            for path in &dealt_with {
                let at = lists::rows_at(conn, list, path)?;
                // A row with exactly this path rules out one that differs in case.
                other_spelling |= fold && !at.iter().any(|(row, _)| row == path);
                rows.extend(at);
            }
            if other_spelling {
                rows = lists::rows(conn, list)?;
                rows.retain(|(path, _)| within.hold(path));
            }
            rows.sort_unstable();
        }
        Ok(Found {
            read: files.clone(),
            files,
            rows,
            left,
        })
    }

    /// Lists every name. The files to read are those at or under the paths of `some`, and with its
    /// flag those not listed before; without `some`, all of them.
    fn names(
        &self,
        conn: &Connection,
        list: Option<i64>,
        some: Option<(&[String], bool)>,
        report: &mut UpdateReport,
    ) -> Result<Found, IndexError> {
        report.walks += 1;
        let found = self.handle.look_up(vec![String::new()])?;
        report.index.skipped = found.skipped;
        let mut files = found.files;
        files.retain(|path| self.claimed(path).is_some());
        let rows = match list {
            Some(list) => lists::rows(conn, list)?,
            None => Vec::new(),
        };
        let mut read = files.clone();
        if let Some((paths, new)) = some {
            let changed = Subtrees::of(&mut paths.to_vec(), self.handle.folds_case()?);
            let is_new = |path: &str| {
                rows.binary_search_by(|(row, _)| row.as_str().cmp(path))
                    .is_err()
            };
            read.retain(|path| (new && is_new(path)) || changed.hold(path));
        }
        Ok(Found {
            files,
            read,
            rows,
            left: Vec::new(),
        })
    }

    /// Hashes the files to read. Unless the whole tree is read, those past the bound on what one
    /// run opens are left over. `None` when the run should end.
    fn hash(
        &self,
        found: &mut Found,
        gate: &mut Gate<'_>,
        report: &mut UpdateReport,
    ) -> Result<Option<Hashed>, IndexError> {
        let mut read = std::mem::take(&mut found.read);
        read.sort_unstable_by(|a, b| folder_order(a, b));
        let mut hashed = Hashed::default();
        let mut done = 0;
        let bounded = !report.whole_tree;
        let full = |opened| bounded && opened >= self.options.update.steps;
        for some in read.chunks(FILES_PER_QUESTION) {
            if done > 0 && full(report.opened) {
                break;
            }
            if !gate.wait() {
                return Ok(None);
            }
            // A new one each time: it holds folders as they were, and this may have waited.
            let mut hashing = self.handle.hashing()?;
            for path in some {
                if done > 0 && full(report.opened + hashing.opened()) {
                    break;
                }
                done += 1;
                match (hashing.entry(path), self.claimed(path)) {
                    (Ok(Some(entry)), Some(pack)) => hashed.claimed.push((entry, pack)),
                    (Ok(_), _) => {
                        hashed.gone.insert(path.clone());
                    }
                    (Err(git_reader::Error::TooLarge { .. }), _) => {
                        hashed.gone.insert(path.clone());
                        report.too_large.push(path.clone());
                    }
                    (Err(_), _) => report.unreadable.push(path.clone()),
                }
            }
            report.opened += hashing.opened();
        }
        found.left.extend(read.drain(done..));
        hashed
            .claimed
            .sort_unstable_by(|(a, _), (b, _)| a.path().cmp(b.path()));
        Ok(Some(hashed))
    }
}

#[derive(Default)]
struct Hashed {
    /// The files hashed, sorted by path.
    claimed: Vec<(FileEntry, PackStamp)>,
    /// The files that were gone by then, or too large to have a place in the list.
    gone: HashSet<String>,
}

/// The changes that bring the list's rows up to date with `entries`, the files read, and the
/// stored files that the rows changed or removed pointed at. A file that is there and was not
/// read, or could not be, keeps its row.
fn changes<'a>(
    found: &'a Found,
    gone: &HashSet<String>,
    entries: &'a [(String, i64)],
) -> (Vec<Change<'a>>, Vec<i64>) {
    let (mut changes, mut replaced) = (Vec::new(), Vec::new());
    let row = |path: &str| {
        let at = found
            .rows
            .binary_search_by(|(row, _)| row.as_str().cmp(path));
        at.ok().map(|at| found.rows[at].1)
    };
    for (path, blob) in entries {
        let old = row(path);
        if old != Some(*blob) {
            changes.push(Change::Upsert(path, *blob));
            replaced.extend(old);
        }
    }
    for (path, blob) in &found.rows {
        if found.files.binary_search(path).is_err() || gone.contains(path) {
            changes.push(Change::Delete(path));
            replaced.push(*blob);
        }
    }
    (changes, replaced)
}

impl Index {
    /// Brings the working tree's file list up to date with `change`, reading only what changed:
    /// for a watcher. The result is the list [`Index::index_source`] would make of
    /// [`Source::Worktree`], if `change` names everything that changed since the list was last
    /// brought up to date and `filter` and `registry` are the ones it was made with. Start with
    /// [`WorktreeChange::Everything`]; without a stored list, any change is taken as that.
    ///
    /// Up to 200 paths are looked up with one walk that goes only into the folders above and under
    /// them. For more, and when names are to be listed again, one walk lists every name, and only
    /// the changed files are read, in the second case with the files not listed before. A path named `.gitignore`, or `.git` below the
    /// root, has names listed again by itself. A path that git would never list, such as one
    /// inside `.git`, changes nothing.
    ///
    /// One run looks at and opens at most about 20,000 files and folders each, and returns the
    /// rest as [`UpdateReport::left_over`]; each run gets further. Not counted is the walk itself:
    /// it goes into every folder under a folder given, and into all of them to list names, once
    /// each. Reading everything has no such bound. A file that cannot be read does not stop the
    /// others.
    ///
    /// `may_read` is asked again and again: once this holds the indexing lock, before and after
    /// each walk, before every 200 files that are hashed or parsed, and before the list is
    /// written. A walk that met a [`MayRead::Wait`] is made again, at most three times in all;
    /// anywhere else the run waits. When one wait takes over 5 s, or all of them 30 s, it ends with nothing written to
    /// the list ([`UpdateReport::stopped`]), though the files it parsed stay stored. So git's writes
    /// can be kept out of a run, except for those that start after an answer: a `.gitignore` that
    /// git makes larger than 1 MiB between the check of its folder and gix's read of it is read.
    ///
    /// The list gets a new version even when none of its files changed, since an edit to a file
    /// no pack claims, such as an `.arch` file, shows only there. Stored files the change replaced
    /// are deleted when no list uses them; the rest of the cleaning up is left to a full run, and
    /// `Everything` is one.
    ///
    /// Waits, damage and errors are as for [`Index::index_source`]. A tracked `.gitignore` over 1
    /// MiB in a folder that has to be looked into fails the run with
    /// [`IndexError::Reader`]. So does a `.gitignore` there that is not a file, such as a FIFO, for
    /// which `index_source` would wait without end, and a path that is absolute or has an empty, `.` or `..`
    /// segment.
    pub fn update_worktree(
        &mut self,
        handle: &ReaderHandle,
        change: &WorktreeChange,
        filter: &PathFilter,
        registry: &PackRegistry,
        may_read: &mut dyn FnMut() -> MayRead,
    ) -> Result<UpdateReport, IndexError> {
        let lock = self.hold(None)?;
        let list = list_name(handle, &Source::Worktree)?;
        let mut gate = Gate {
            ask: may_read,
            most: self.options.update.wait,
            in_all: self.options.update.wait * WAITS,
            stopped: false,
        };
        let mut run = |index: &mut Self| {
            index.with_indexing_cache(|conn, options, wal| {
                let update = Update {
                    handle,
                    filter,
                    registry,
                    options,
                };
                update.run(conn, wal, change, list.clone(), &mut gate)
            })
        };
        let mut report = match run(self) {
            Ok(report) => report,
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
                run(self)?
            }
        };
        if !report.stopped {
            // Told here; otherwise the next call tells it.
            report.index.rebuilt = self.unreported.take().is_some();
        }
        Ok(report)
    }
}
