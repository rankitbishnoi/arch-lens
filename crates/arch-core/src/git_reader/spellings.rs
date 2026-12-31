//! git's index as gix's walk can use it when it holds many paths that differ only in case.
//!
//! Where git ignores case (`core.ignoreCase`), gix finds a path of the working tree in the index
//! through a hash of its lower-case form, and compares it with every path that has the same hash.
//! In an index with thousands of spellings of one path, each one put in or looked up passes all
//! the others. A repository made on a system that tells case apart can hold them.
//!
//! The hash has no key, so names can also be chosen to have the same place in the table with nothing
//! else in common. One spelling is no help there, and gix is told not to ignore case instead.

use std::collections::HashMap;
use std::collections::hash_map::Entry as Slot;
use std::sync::Arc;

use gix::bstr::{BStr, ByteSlice};
use gix::index::{Entry, State};
use gix::worktree::{Index, IndexPersistedOrInMemory};

use super::{Error, ReaderHandle};

/// How many spellings of one folder or file an index may hold before it is respelled for a walk.
const MAX_SPELLINGS: usize = 64;

/// The index a walk is given: git's own, or a copy with one spelling for each path.
#[derive(Clone)]
pub(super) struct WalkIndex {
    index: Index,
    respelled: Option<Arc<gix::index::File>>,
    /// Whether gix has to tell case apart, because its table for ignoring it would be too slow.
    pub(super) exact: bool,
}

impl WalkIndex {
    pub(super) fn state(&self) -> &State {
        match &self.respelled {
            Some(file) => file,
            None => &self.index,
        }
    }
}

impl From<WalkIndex> for IndexPersistedOrInMemory {
    fn from(walk: WalkIndex) -> Self {
        match walk.respelled {
            Some(file) => Arc::unwrap_or_clone(file).into(),
            None => walk.index.into(),
        }
    }
}

impl ReaderHandle {
    /// `index` as gix's walk can use it. Where git ignores case and one folder or file has more
    /// than [`MAX_SPELLINGS`] spellings, that is a copy in which every path has one spelling. gix
    /// then finds an entry for the same paths on disk as before, since it does not look at case.
    /// The answer can change in two cases. For a name that is a file in one case and a folder in
    /// another, gix leaves it to chance. And the rules of a `.gitignore` that a sparse checkout leaves
    /// out are looked up by its exact path, which is another one if its folder is respelled.
    ///
    /// Kept until the index changes.
    pub(super) fn walk_index(&self, index: &Index) -> Result<WalkIndex, Error> {
        if let Some(kept) = &*self.walk_index.borrow()
            && Arc::ptr_eq(&kept.index, index)
        {
            return Ok(kept.clone());
        }
        let respelled = (self.folds_case()? && most_spellings(index) > MAX_SPELLINGS).then(|| {
            let state = with_one_spelling(index);
            Arc::new(gix::index::File::from_state(state, self.repo.index_path()))
        });
        let mut made = WalkIndex {
            index: index.clone(),
            respelled,
            exact: false,
        };
        made.exact = self.folds_case()? && is_crowded(made.state());
        *self.walk_index.borrow_mut() = Some(made.clone());
        Ok(made)
    }
}

impl ReaderHandle {
    /// The repository to walk `index` with. When that is [`exact`](WalkIndex::exact), a file that git
    /// tracks in another case than it has on disk counts as untracked, so an ignore rule applies to it.
    pub(super) fn walk_repo(&self, index: &WalkIndex) -> Result<gix::Repository, Error> {
        let mut repo = self.repo.clone();
        if index.exact {
            let mut config = repo.config_snapshot_mut();
            let key = &gix::config::tree::Core::IGNORE_CASE;
            config.set_value(key, "false").map_err(Error::object)?;
            config.commit().map_err(Error::object)?;
        }
        Ok(repo)
    }
}

/// Whether many paths of `index` have the same place in the tables gix makes to ignore case: one for
/// the files and one for the folders, by the FNV-1a hash of the path in lower case.
fn is_crowded(index: &State) -> bool {
    const START: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    // The folders above the entry before, each with where its name ends and its hash.
    let mut above: Vec<(usize, u64)> = Vec::new();
    let mut before = BStr::new("");
    for entry in index.entries() {
        let path = entry.path(index);
        let same = before.iter().zip(path.iter()).take_while(|(a, b)| a == b);
        let same = same.count();
        while above.last().is_some_and(|&(end, _)| end >= same) {
            above.pop();
        }
        let (from, mut hash) = above.last().copied().unwrap_or((0, START));
        for (i, byte) in path.iter().enumerate().skip(from) {
            if *byte == b'/' && above.last().is_none_or(|&(end, _)| end != i) {
                above.push((i, hash));
                folders.push(hash);
            }
            hash = (hash ^ u64::from(byte.to_ascii_lowercase())).wrapping_mul(PRIME);
        }
        files.push(hash);
        before = path;
    }
    has_a_crowd(&files) || has_a_crowd(&folders)
}

/// Whether filling a hash table with these `hashes` takes far more steps than there are of them. Found
/// by doing it, with the hashes alone and as gix's table does: the lowest bits say where the search for a
/// free place begins, it looks at some places at a time, and each step is further than the last. On the
/// way, a name is compared with all that share its top seven bits.
fn has_a_crowd(hashes: &[u64]) -> bool {
    /// How many places are looked at together, on ARM. With 16, as on x86, there are fewer steps.
    const GROUP: usize = 8;
    /// By chance it is one or two for each.
    const STEPS: usize = 32;
    let places = (hashes.len() * 8 / 7 + 1).next_power_of_two().max(GROUP);
    let mask = places - 1;
    // The top bits of what is in each place, and zero where nothing is.
    let mut table = vec![0_u8; places];
    let mut left = hashes.len() * STEPS;
    for &hash in hashes {
        let top = (hash >> 57) as u8 | 0x80;
        let (mut at, mut stride) = (hash as usize & mask, 0);
        'search: loop {
            let mut steps = 1;
            for place in (at..at + GROUP).map(|place| place & mask) {
                if table[place] == 0 {
                    table[place] = top;
                    break 'search;
                }
                steps += usize::from(table[place] == top);
            }
            let Some(rest) = left.checked_sub(steps) else {
                return true;
            };
            left = rest;
            stride += GROUP;
            at = (at + stride) & mask;
        }
    }
    false
}

/// Names that are one name when case is ignored, in one folder.
struct Name<'i> {
    /// Stands for the folder of this name in the keys of what is in it.
    id: usize,
    /// How it is spelled where it comes first.
    first: &'i [u8],
    /// How many paths end here, each spelled in another way.
    spellings: usize,
}

/// The names in an index: by the folder they are in, and in lower case.
type Names<'i> = HashMap<(usize, Vec<u8>), Name<'i>>;

/// Counts one more spelling of `name` in the folder `parent`.
fn count<'n, 'i>(names: &'n mut Names<'i>, parent: usize, name: &'i [u8]) -> &'n mut Name<'i> {
    let id = names.len() + 1;
    let found = match names.entry((parent, name.to_ascii_lowercase())) {
        Slot::Occupied(slot) => slot.into_mut(),
        Slot::Vacant(slot) => slot.insert(Name {
            id,
            first: name,
            spellings: 0,
        }),
    };
    found.spellings += 1;
    found
}

/// Goes through the entries of `index` and gives `each` one with its path, spelled as its folders
/// and itself are where they come first, and whether the entry is the first with that path.
/// Returns the most spellings that one folder or file has.
///
/// Its work grows with the length of the paths, not with how deep they are or how many are alike.
fn respell(index: &State, mut each: impl FnMut(&Entry, &BStr, bool)) -> usize {
    let (mut folders, mut files) = (Names::new(), Names::new());
    // The folders above the entry before, each with where its name ends and its id, and that
    // entry's path as `each` got it. A respelled name is as long as before.
    let mut above: Vec<(usize, usize)> = Vec::new();
    let mut spelled = Vec::new();
    let mut before = BStr::new("");
    let mut most = 0;
    for entry in index.entries() {
        let path = entry.path(index);
        // The versions of a file in conflict have one path between them.
        if path == before {
            each(entry, spelled.as_bstr(), false);
            continue;
        }
        // In the order of an index everything under a folder is in one run, so a folder that is
        // not above the entry before is seen for the first time in this spelling.
        let same = before.iter().zip(path.iter()).take_while(|(a, b)| a == b);
        let same = same.count();
        while above.last().is_some_and(|&(end, _)| end >= same) {
            above.pop();
        }
        let (mut from, mut parent) = above.last().map_or((0, 0), |&(end, id)| (end + 1, id));
        spelled.truncate(from);
        while let Some(len) = path[from..].find_byte(b'/') {
            let folder = count(&mut folders, parent, &path[from..from + len]);
            most = most.max(folder.spellings);
            spelled.extend_from_slice(folder.first);
            spelled.push(b'/');
            parent = folder.id;
            above.push((from + len, parent));
            from += len + 1;
        }
        let file = count(&mut files, parent, &path[from..]);
        most = most.max(file.spellings);
        spelled.extend_from_slice(file.first);
        each(entry, spelled.as_bstr(), file.spellings == 1);
        before = path;
    }
    most
}

fn most_spellings(index: &State) -> usize {
    respell(index, |_, _, _| {})
}

/// A copy of `index` in which paths that differ only in case are one path, with one entry.
fn with_one_spelling(index: &State) -> State {
    let mut out = State::new(index.object_hash());
    respell(index, |entry, path, first| {
        if first {
            out.dangerously_push_entry(entry.stat, entry.id, entry.flags, entry.mode, path);
        }
    });
    out.sort_entries();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_reader::GitReader;
    use crate::git_reader::worktree::tests::scratch;

    fn index_of(paths: &[&str]) -> State {
        let mut state = State::new(gix::hash::Kind::Sha1);
        for path in paths {
            state.dangerously_push_entry(
                Default::default(),
                gix::ObjectId::null(gix::hash::Kind::Sha1),
                gix::index::entry::Flags::empty(),
                gix::index::entry::Mode::FILE,
                BStr::new(path),
            );
        }
        state.sort_entries();
        state
    }

    #[test]
    fn one_spelling_for_each_path() {
        let index = index_of(&[
            "A/b/one",
            "A/B/two",
            "a/b/One",
            "a/b/three",
            "a-b",
            "a/x",
            "ab/c",
            "Z",
        ]);
        // `A` twice, `A/b` three times, and `one` twice.
        assert_eq!(most_spellings(&index), 3);
        let out = with_one_spelling(&index);
        let paths: Vec<_> = out.entries().iter().map(|e| e.path(&out)).collect();
        assert_eq!(
            paths,
            ["A/B/one", "A/B/three", "A/B/two", "A/x", "Z", "a-b", "ab/c"]
        );
        assert_eq!(most_spellings(&out), 1);
        assert_eq!(most_spellings(&index_of(&[])), 0);
        assert_eq!(most_spellings(&index_of(&["a/a/a", "a/a/b", "a/b"])), 1);
    }

    /// A repository where git ignores case, with a commit-less index of `paths`, all of one empty
    /// file, put there without touching the disk.
    fn crowded(
        name: &str,
        paths: impl Iterator<Item = String>,
    ) -> (std::path::PathBuf, ReaderHandle) {
        let (dir, git) = scratch(name);
        git(&["init", "-q", "--object-format=sha1"]);
        git(&["config", "core.ignoreCase", "true"]);
        let handle = GitReader::open_isolated(&dir).unwrap().handle();
        let paths: Vec<_> = paths.collect();
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        let state = index_of(&paths);
        let file = gix::index::File::from_state(state, "");
        let mut bytes = Vec::new();
        file.write_to(&mut bytes, Default::default()).unwrap();
        std::fs::write(dir.join(".git/index"), bytes).unwrap();
        (dir, handle)
    }

    /// `name` with its letters in upper case where `bits` has a one.
    fn cased(name: &str, bits: usize) -> String {
        let up = |(i, c): (usize, char)| match bits >> i & 1 {
            1 => c.to_ascii_uppercase(),
            _ => c,
        };
        name.chars().enumerate().map(up).collect()
    }

    #[test]
    fn a_walk_never_sees_thousands_of_spellings() {
        // Half of them spell a file in one folder, half a folder with a file of its own.
        let paths = (0..25_000).flat_map(|n| {
            let name = cased("abcdefghijklmnop", n);
            [format!("src/{name}.toy"), format!("{name}/f{n}.toy")]
        });
        let (dir, handle) = crowded("spellings-many", paths);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/abcdefghijklmnop.toy"), "").unwrap();
        let index = handle.repo.index_or_empty().unwrap();
        assert_eq!(most_spellings(&index), 25_000);
        assert_eq!(
            most_spellings(handle.walk_index(&index).unwrap().state()),
            1
        );

        // Without that, one of these walks takes over ten seconds, also in a release build.
        let start = std::time::Instant::now();
        let file = "src/abcdefghijklmnop.toy".to_owned();
        assert_eq!(handle.look_up(vec![file.clone()]).unwrap().files, [&*file]);
        assert!(handle.worktree_entry(&file).unwrap().is_some());
        assert_eq!(handle.worktree_paths().unwrap().0, [&*file]);
        assert_eq!(handle.watch_plan().unwrap().folders, ["", "src"]);
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_chosen_to_collide_are_found() {
        let hash = |name: &str| {
            name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        // 2,000 folders make a table of 4,096 places. 1,000 of them begin at the same 64, and have the
        // same top bits.
        let ordinary = (0..1_000).map(|n| format!("p{n}/F.toy"));
        let same = |name: &String| (hash(name) & 0xfc0, hash(name) >> 57) == (0x140, 5);
        let chosen = (0..).map(|n| format!("x{n}")).filter(same).take(1_000);
        let chosen = chosen.map(|name| format!("{name}/F.toy"));
        let (dir, handle) = crowded("spellings-collide", ordinary.clone().chain(chosen));
        let index = handle.repo.index_or_empty().unwrap();
        assert_eq!(most_spellings(&index), 1);
        assert!(handle.walk_index(&index).unwrap().exact);
        // Files are found all the same, tracked or not, whatever case they are asked for in.
        for path in ["p7/F.toy", "p7/new.toy", ".gitignore"] {
            std::fs::create_dir_all(dir.join("p7")).unwrap();
            std::fs::write(dir.join(path), "").unwrap();
        }
        let all = [".gitignore", "p7/F.toy", "p7/new.toy"];
        assert_eq!(handle.look_up(vec![String::new()]).unwrap().files, all);
        assert_eq!(handle.worktree_paths().unwrap().0, all);
        let found = handle.look_up(vec!["P7/f.toy".to_owned()]).unwrap().files;
        assert_eq!(found, ["p7/F.toy"]);
        std::fs::remove_dir_all(&dir).unwrap();

        // Spread over a longer stretch, so that never many begin at one place.
        let chosen = |n: u64| (n % 16_384) | 5 << 57;
        let spread: Vec<_> = (0..60_000).map(chosen).collect();
        assert!(has_a_crowd(&spread));

        // Never by chance.
        let names: Vec<_> = ordinary.map(|name| hash(&name)).collect();
        assert!(!has_a_crowd(&names));
        let many: Vec<_> = (0..200_000)
            .map(|n| hash(&format!("src/C{n}.java")))
            .collect();
        assert!(!has_a_crowd(&many));
    }

    #[test]
    fn one_spelling_changes_no_listing() {
        // Folders and files that git tracks under some spellings, and that an ignore rule names: one
        // that gix does not find in the index is left out of the listing.
        let mut seed = 7_usize;
        let mut next = |below: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        let mut listed = 0;
        for round in 0..20 {
            let mut path = |depth: usize| {
                let names: Vec<_> = (0..depth)
                    .map(|_| cased(["ab", "ba", "a"][next(3)], next(4)))
                    .collect();
                names.join("/")
            };
            let mut tracked: Vec<_> = (0..12).map(|i| path(1 + i % 3)).collect();
            // Where a name is a file in one case and a folder in another, which of them gix takes
            // depends on the order in its table.
            let folders: Vec<_> = tracked.iter().map(|p| p.to_ascii_lowercase()).collect();
            tracked.retain(|path| {
                let under = path.to_ascii_lowercase() + "/";
                !folders.iter().any(|other| other.starts_with(&under))
            });
            let on_disk: Vec<_> = (0..25).map(|i| path(1 + i % 3)).collect();
            let (dir, handle) = crowded(&format!("spellings-same-{round}"), tracked.into_iter());
            std::fs::write(dir.join(".gitignore"), "ab\nba/a\n").unwrap();
            for path in on_disk {
                let path = dir.join(path);
                // Where another file or folder is in the way, there is one less.
                if std::fs::create_dir_all(path.parent().unwrap()).is_ok() {
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path);
                }
            }
            let index = handle.repo.index_or_empty().unwrap();
            assert!(handle.walk_index(&index).unwrap().respelled.is_none());
            let as_it_is = (
                handle.look_up(vec![String::new()]).unwrap().files,
                handle.worktree_paths().unwrap(),
                handle.watch_plan().unwrap(),
            );
            let file = gix::index::File::from_state(with_one_spelling(&index), "");
            *handle.walk_index.borrow_mut() = Some(WalkIndex {
                index,
                respelled: Some(Arc::new(file)),
                exact: false,
            });
            let respelled = (
                handle.look_up(vec![String::new()]).unwrap().files,
                handle.worktree_paths().unwrap(),
                handle.watch_plan().unwrap(),
            );
            assert_eq!(respelled, as_it_is, "round {round}");
            listed += as_it_is.0.len();
            std::fs::remove_dir_all(&dir).unwrap();
        }
        assert!(listed > 60, "too little was listed to tell: {listed}");
    }
}
