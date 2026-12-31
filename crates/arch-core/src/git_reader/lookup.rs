//! Looking up some paths of the working tree by the rules of a full listing, and finding the
//! folders to watch.

use std::sync::atomic::AtomicBool;

use gix::bstr::{BString, ByteSlice};
use gix::dir::EntryRef;
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::{Action, Delegate, EmissionMode, ForDeletionMode};
use gix::index::entry::Flags;
use xxhash_rust::xxh3::Xxh3Default;

use super::limits::ENTRY_BYTES;
use super::paths::{Subtrees, listable};
use super::worktree::{Gitignores, Opener, hash_with};
use super::{Error, FileEntry, Origin, Oversized, ReaderHandle};

/// Stack for the thread gix's walk runs on. The walk calls itself for each level of folders, and
/// a path of 4,096 bytes can have 2,048 of them.
const WALK_STACK: usize = 16 << 20;

/// The most paths given to gix as patterns. With them it skips what is beside the paths, where it
/// would check every untracked file against the ignore rules; but it compares each entry with each
/// pattern, so many of them cost more than they save.
const MAX_PATTERNS: usize = 16;

/// The most folders a [`WatchPlan`] holds.
const MAX_WATCHED: usize = 100_000;

/// The most ignored folders a [`WatchPlan`] names.
const MAX_IGNORED: usize = 10_000;

/// The folders of the working tree that a watcher should watch
/// ([`ReaderHandle::watch_plan`]). Paths are repository-relative.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WatchPlan {
    /// Every folder that is not ignored, sorted, with `""` for the root. An ignored folder that
    /// holds tracked files is among them, and so is the top folder of a nested repository, whose
    /// `.git` can go. Never a `.git` folder, or one whose name is not UTF-8.
    pub folders: Vec<String>,
    /// The ignored folders, sorted, each without those under it: at most 10,000. Looking up a
    /// path under one that was left out finds that it is not listed.
    pub ignored: Vec<String>,
    /// The nested repositories among `folders`, sorted. Nothing in them is listed.
    pub repositories: Vec<String>,
    /// Whether `folders` holds them all. The plan stops at 100,000 folders, or when the paths
    /// come to more than a listing may ([`ReadLimits::listing_bytes`](super::ReadLimits)).
    pub complete: bool,
}

/// What git tracked at one time ([`ReaderHandle::tracked_files`]), as hashes: two that are equal
/// mean that nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackedFiles {
    /// Of which files git tracks. When these change, a file can come into a listing of the working
    /// tree, or leave it, with no change of its own.
    pub paths: u128,
    /// Of those and the content git has staged for each. `git add`, a commit and a switch change it,
    /// and `git status` does not.
    pub contents: u128,
}

/// What [`ReaderHandle::look_up`] found.
pub(crate) struct LookedUp {
    /// The files a listing would include, sorted.
    pub(crate) files: Vec<String>,
    /// Files at or under the paths asked for that a listing leaves out, because their path is not
    /// UTF-8 or too long. Those in a folder whose name is not UTF-8 are not among them: the walk
    /// does not go in.
    pub(crate) skipped: usize,
    /// How many files and folders were looked at to keep gix from reading a large `.gitignore`.
    pub(crate) looked: usize,
}

impl ReaderHandle {
    /// Which files at or under `paths` (`""` for all) a listing of the working tree would include, from one
    /// walk that goes only into the folders above and under them, and into no ignored one. Opens
    /// none of the files.
    ///
    /// Fails with [`Error::TooLarge`] when a tracked `.gitignore` in one of those folders is over
    /// 1 MiB, before gix reads it, and when the files come to more than a listing may.
    pub(crate) fn look_up(&self, mut paths: Vec<String>) -> Result<LookedUp, Error> {
        let workdir = self.workdir()?;
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        let within = Subtrees::of(&mut paths, self.folds_case()?);
        let gitignores = Gitignores::new(self, workdir, &index, &within)?;
        let mut look = Look {
            within: &within,
            gitignores,
            counted: 0,
            limit: self.limits.listing_bytes,
            longest_path: self.longest_path,
            files: Vec::new(),
            skipped: 0,
            refused: None,
        };
        self.walk_folders(&index, patterns(&paths), None, &mut look)?;
        if let Some(error) = look.refused {
            return Err(error);
        }
        look.files.sort_unstable();
        Ok(LookedUp {
            files: look.files,
            skipped: look.skipped,
            looked: look.gitignores.looked,
        })
    }

    /// The folders to watch to notice every change to a listing of the working tree, from one
    /// walk that reads no file but `.gitignore` files. A folder made after the walk passed is not
    /// in the plan, so watch the folders, then plan again until nothing new is in it. Plan again
    /// too when a folder is made, and when an ignore rule or the set of tracked files changes.
    ///
    /// Fails with [`Error::TooLarge`] when a tracked `.gitignore` in one of the folders is over 1
    /// MiB, and with [`Error::Io`] when one is not a file, such as a FIFO. The caller makes sure that git is not writing the working tree meanwhile.
    pub fn watch_plan(&self) -> Result<WatchPlan, Error> {
        self.watch_plan_of(vec![String::new()], MAX_WATCHED)
    }

    /// The part of [`watch_plan`](Self::watch_plan) at and under `paths`, from a walk that goes only
    /// into the folders above and under them. An ignored folder that a path is in is in
    /// [`WatchPlan::ignored`]. A path that is a file, or gone, adds nothing.
    pub fn watch_plan_under(&self, paths: &[String]) -> Result<WatchPlan, Error> {
        self.watch_plan_of(self.as_listed(paths)?, MAX_WATCHED)
    }

    fn watch_plan_of(&self, mut paths: Vec<String>, most: usize) -> Result<WatchPlan, Error> {
        let workdir = self.workdir()?;
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        let within = Subtrees::of(&mut paths, self.folds_case()?);
        let mut plan = Plan {
            gitignores: Gitignores::new(self, workdir, &index, &within)?,
            within: &within,
            refused: None,
            found: WatchPlan {
                complete: true,
                ..WatchPlan::default()
            },
            most,
            bytes: 0,
            limit: self.limits.listing_bytes,
        };
        let ignored = Some(EmissionMode::Matching);
        self.walk_folders(&index, patterns(&paths), ignored, &mut plan)?;
        if let Some(error) = plan.refused {
            return Err(error);
        }
        let mut found = plan.found;
        found.folders.sort_unstable();
        found.ignored.sort_unstable();
        found.repositories.sort_unstable();
        Ok(found)
    }

    /// What git tracks now, to compare with an earlier answer. Reads git's index, and no file of the
    /// working tree.
    pub fn tracked_files(&self) -> Result<TrackedFiles, Error> {
        let index = self.repo.index_or_empty().map_err(Error::object)?;
        let (mut paths, mut contents) = (Xxh3Default::new(), Xxh3Default::new());
        for entry in index.entries() {
            let path = entry.path(&index);
            // Whether a sparse checkout leaves the file out changes what is listed, too.
            let left_out = entry.flags.contains(Flags::SKIP_WORKTREE);
            paths.update(&(path.len() as u64).to_le_bytes());
            paths.update(path);
            paths.update(&entry.mode.bits().to_le_bytes());
            paths.update(&[u8::from(left_out)]);
            contents.update(entry.id.as_bytes());
        }
        let paths = paths.digest128();
        contents.update(&paths.to_le_bytes());
        Ok(TrackedFiles {
            paths,
            contents: contents.digest128(),
        })
    }

    /// Whether paths that differ only in case are one path here (`core.ignoreCase`).
    pub(crate) fn folds_case(&self) -> Result<bool, Error> {
        let options = self.repo.filesystem_options().map_err(Error::object)?;
        Ok(options.ignore_case)
    }

    /// `paths` as a listing spells them: on macOS, git and gix turn decomposed characters into
    /// composed ones (`core.precomposeUnicode`), whatever the name on disk is.
    pub fn as_listed(&self, paths: &[String]) -> Result<Vec<String>, Error> {
        let options = self.repo.filesystem_options().map_err(Error::object)?;
        if !options.precompose_unicode {
            return Ok(paths.to_vec());
        }
        // Name by name, as a listing does it.
        let compose = |path: &String| {
            let names = path.split('/');
            let names = names.map(|name| gix::utils::str::precompose(name.into()));
            names.collect::<Vec<_>>().join("/")
        };
        Ok(paths.iter().map(compose).collect())
    }

    /// Hashes files one after the other: see [`Hashing`].
    pub(crate) fn hashing(&self) -> Result<Hashing<'_>, Error> {
        Ok(Hashing {
            opener: Opener::new(self.workdir()?),
            max: self.limits.file_bytes,
        })
    }

    /// Runs gix's walk, as `git status` walks, with `delegate`, on a thread with room for the
    /// deepest folders.
    fn walk_folders(
        &self,
        index: &gix::worktree::Index,
        patterns: Vec<BString>,
        ignored: Option<EmissionMode>,
        delegate: &mut (dyn Delegate + Send),
    ) -> Result<(), Error> {
        let options = self
            .repo
            .dirwalk_options()
            .map_err(Error::object)?
            .emit_tracked(true)
            .emit_untracked(EmissionMode::Matching)
            .emit_ignored(ignored)
            .recurse_repositories(false);
        let index = self.walk_index(index)?;
        // The delegate ignores case itself, which patterns then do not.
        let patterns = if index.exact { Vec::new() } else { patterns };
        let repo = self.walk_repo(&index)?.into_sync();
        std::thread::scope(|scope| {
            let walk = std::thread::Builder::new()
                .name("arch-lens-walk".to_owned())
                .stack_size(WALK_STACK)
                .spawn_scoped(scope, move || {
                    let never = AtomicBool::new(false);
                    repo.to_thread_local()
                        .dirwalk(index.state(), patterns, &never, options, delegate)
                        .map(drop)
                        .map_err(Error::object)
                });
            match walk {
                Ok(walk) => walk
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(source) => Err(Error::Io {
                    path: self.path.clone(),
                    source,
                }),
            }
        })
    }
}

/// `paths` as patterns for gix's walk; none, for everything, when that is less work.
fn patterns(paths: &[String]) -> Vec<BString> {
    if paths.len() > MAX_PATTERNS || paths.iter().any(String::is_empty) {
        return Vec::new();
    }
    // `top`: relative to the working tree, not to the process's current directory.
    let literal = |path| BString::from(format!(":(top,literal){path}"));
    paths.iter().map(literal).collect()
}

/// Files of the working tree being hashed, best in [`folder_order`](super::paths::folder_order):
/// the folders it went into stay open, so a folder of many files is opened once.
pub(crate) struct Hashing<'w> {
    opener: Opener<'w>,
    max: u64,
}

impl Hashing<'_> {
    /// The entry for the regular file at `path`; `None` when there is none. Unlike a listing, it
    /// refuses a file over the ceiling, which nothing could read, with [`Error::TooLarge`].
    pub(crate) fn entry(&mut self, path: &str) -> Result<Option<FileEntry>, Error> {
        let id = hash_with(&mut self.opener, path, self.max, false)?;
        Ok(id.map(|id| FileEntry {
            path: path.to_owned(),
            id,
            origin: Origin::Worktree,
        }))
    }

    /// How many folders and files were opened so far.
    pub(crate) fn opened(&self) -> usize {
        self.opener.opened
    }
}

/// Whether gix's walk goes into `entry` when it lists the working tree.
fn is_listed_folder(entry: &EntryRef<'_>, root_is_repository: bool) -> bool {
    entry
        .status
        .can_recurse(entry.disk_kind, None, None, root_is_repository)
}

/// The walk of [`ReaderHandle::look_up`].
struct Look<'a> {
    within: &'a Subtrees,
    gitignores: Gitignores<'a>,
    counted: u64,
    limit: u64,
    longest_path: usize,
    files: Vec<String>,
    skipped: usize,
    /// Why the walk was stopped.
    refused: Option<Error>,
}

impl Delegate for Look<'_> {
    fn emit(&mut self, entry: EntryRef<'_>, _: Option<Status>) -> Action {
        if self.refused.is_some() {
            return Action::Break(());
        }
        if entry.disk_kind == Some(Kind::File)
            && matches!(entry.status, Status::Tracked | Status::Untracked)
            // One that is not UTF-8 is only counted, so what stands in for its odd bytes is no matter.
            && self.within.hold(&entry.rela_path.to_str_lossy())
        {
            let path = entry.rela_path.as_ref();
            self.counted = self.counted.saturating_add(path.len() as u64 + ENTRY_BYTES);
            if self.counted > self.limit {
                self.refused = Some(Error::TooLarge {
                    what: Oversized::Listing,
                    path: String::new(),
                    size: self.counted,
                    limit: self.limit,
                });
                return Action::Break(());
            }
            match listable(path, self.longest_path) {
                Some(path) => self.files.push(path.to_owned()),
                None => self.skipped += 1,
            }
        }
        Action::Continue(())
    }

    /// gix reads a folder's `.gitignore` once it is in the folder, so that is checked here. Left
    /// to itself, gix also goes into folders beside the paths, for one when a path has a `*` in it.
    fn can_recurse(
        &mut self,
        entry: EntryRef<'_>,
        _: Option<ForDeletionMode>,
        root_is_repository: bool,
    ) -> bool {
        // Nothing under a folder whose name is not UTF-8 is listed.
        let Ok(folder) = entry.rela_path.to_str() else {
            return false;
        };
        if self.refused.is_some()
            || !is_listed_folder(&entry, root_is_repository)
            || !self.within.touch(folder)
        {
            return false;
        }
        match self.gitignores.check(folder) {
            Ok(()) => true,
            Err(error) => {
                self.refused = Some(error);
                false
            }
        }
    }
}

/// The walk of [`ReaderHandle::watch_plan`].
struct Plan<'a> {
    within: &'a Subtrees,
    gitignores: Gitignores<'a>,
    /// Why the walk was stopped.
    refused: Option<Error>,
    found: WatchPlan,
    most: usize,
    bytes: u64,
    limit: u64,
}

impl Plan<'_> {
    /// Counts a path against the ceiling of a listing; false when it does not fit.
    fn fits(&mut self, path: &str) -> bool {
        self.bytes = self.bytes.saturating_add(path.len() as u64 + ENTRY_BYTES);
        self.bytes <= self.limit
    }

    /// Adds a folder to watch; false once the plan is full.
    fn watch(&mut self, folder: &str) -> bool {
        let found = &self.found;
        let room = found.complete && found.folders.len() < self.most && self.fits(folder);
        self.found.complete = room;
        if room {
            self.found.folders.push(folder.to_owned());
        }
        room
    }
}

impl Delegate for Plan<'_> {
    fn emit(&mut self, entry: EntryRef<'_>, _: Option<Status>) -> Action {
        if entry.disk_kind.is_some_and(|kind| kind.is_dir())
            && let Ok(path) = entry.rela_path.to_str()
        {
            if matches!(entry.status, Status::Ignored(_)) {
                if self.within.touch(path)
                    && self.found.ignored.len() < MAX_IGNORED
                    && self.fits(path)
                {
                    self.found.ignored.push(path.to_owned());
                }
            } else if entry.disk_kind == Some(Kind::Repository)
                && self.within.hold(path)
                && self.watch(path)
            {
                self.found.repositories.push(path.to_owned());
            }
        }
        if self.found.complete && self.refused.is_none() {
            Action::Continue(())
        } else {
            Action::Break(())
        }
    }

    fn can_recurse(
        &mut self,
        entry: EntryRef<'_>,
        _: Option<ForDeletionMode>,
        root_is_repository: bool,
    ) -> bool {
        let Ok(folder) = entry.rela_path.to_str() else {
            return false;
        };
        if self.refused.is_some()
            || !is_listed_folder(&entry, root_is_repository)
            || !self.within.touch(folder)
            || (self.within.hold(folder) && !self.watch(folder))
        {
            return false;
        }
        self.refused = self.gitignores.check(folder).err();
        self.refused.is_none()
    }
}

#[cfg(test)]
mod tests {
    use crate::git_reader::GitReader;
    use crate::git_reader::worktree::tests::scratch;

    #[cfg(unix)]
    #[test]
    fn watch_plan_leaves_out_ignored_folders() {
        let (dir, git) = scratch("watch-plan");
        git(&["init", "-q", "--object-format=sha1"]);
        let write = |path: &str, content: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(".gitignore", "target/\n*.log\nout/\n");
        write("src/a/x", "x");
        write("target/debug/x", "x");
        write("logs/only.log", "x");
        write("out/kept/x", "x");
        write("out/gone/x", "x");
        write("nested/deep/x", "x");
        std::fs::create_dir_all(dir.join("empty/inside")).unwrap();
        std::os::unix::fs::symlink("src", dir.join("link")).unwrap();
        git(&["init", "-q", "--object-format=sha1", "nested"]);
        git(&["add", "-f", "out/kept/x"]);
        let handle = GitReader::open_isolated(&dir).unwrap().handle();
        let plan = handle.watch_plan().unwrap();
        assert_eq!(
            plan.folders,
            [
                "",
                "empty",
                "empty/inside",
                "logs",
                "nested",
                "out",
                "out/kept",
                "src",
                "src/a"
            ]
        );
        assert_eq!(plan.ignored, ["out/gone", "target"]);
        assert_eq!(plan.repositories, ["nested"]);
        assert!(plan.complete);

        // All of them fit in a plan of that size, and one fewer says it is not whole.
        let all = || vec![String::new()];
        assert_eq!(handle.watch_plan_of(all(), 9).unwrap(), plan);
        let cut = handle.watch_plan_of(all(), 8).unwrap();
        assert!(!cut.complete && cut.folders.len() == 8, "{cut:?}");

        // Under some paths: what the whole plan has there.
        let under = |paths: &[&str]| {
            let paths: Vec<_> = paths.iter().map(|p| (*p).to_owned()).collect();
            let plan = handle.watch_plan_under(&paths).unwrap();
            assert!(plan.complete);
            (plan.folders, plan.ignored)
        };
        assert_eq!(
            under(&["src", "nested", "empty/inside", "gone", "src/a/x"]),
            (
                ["empty/inside", "nested", "src", "src/a"]
                    .map(String::from)
                    .to_vec(),
                vec![]
            )
        );
        let ignored = |path: &str| (Vec::new(), vec![path.to_owned()]);
        assert_eq!(under(&["target"]), ignored("target"));
        assert_eq!(under(&["target/debug"]), ignored("target"));
        assert_eq!(
            under(&["out"]),
            (
                vec!["out".into(), "out/kept".into()],
                vec!["out/gone".into()]
            )
        );
        assert_eq!(under(&[]), (vec![], vec![]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
