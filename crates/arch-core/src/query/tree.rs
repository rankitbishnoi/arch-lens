//! One container's files as a directory tree, built from the claims of one list or of a list
//! and its base list together, with single-child chains folded (decision 2026-12-20, B3 (a);
//! KB 02 "Grouping" until build units arrive). Each group's ordered boxes are worked out once
//! and kept with the tree, so pages never read the rows again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::Presence;
use super::claims::{Claims, Tally};
use super::screens::Entry;

/// One list's stored file at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileSide {
    pub(crate) blob_id: i64,
    pub(crate) types: u32,
    pub(crate) callables: u32,
}

/// One path of the container, with its stored file in the list (`sides[0]`) and in the base
/// list (`sides[1]`).
#[derive(Debug)]
pub(crate) struct TreeFile {
    /// Shared with every box worked out for the file.
    pub(crate) path: Arc<str>,
    pub(crate) sides: [Option<FileSide>; 2],
}

/// One directory: its name, its files and child directories, and what is under it in each
/// list. It keeps its name only, so a chain of directories thousands deep costs its length,
/// not its square; its full path is worked out when asked for ([`Tree::path_of`]).
#[derive(Debug)]
pub(crate) struct Dir {
    /// The last part of its path; `""` for the root.
    pub(crate) name: Box<str>,
    pub(crate) parent: Option<usize>,
    /// In name order (which is path order among siblings).
    pub(crate) children: Vec<usize>,
    /// Files directly in it, in path order.
    pub(crate) files: Vec<usize>,
    /// What is under it in the list and in the base list.
    pub(crate) tally: [Tally; 2],
}

impl Dir {
    /// Which lists hold files under it.
    pub(crate) fn presence(&self) -> Presence {
        presence(self.tally[0].files > 0, self.tally[1].files > 0)
    }
}

/// Which lists something is in.
pub(crate) fn presence(compare: bool, base: bool) -> Presence {
    match (compare, base) {
        (true, true) => Presence::Both,
        (false, true) => Presence::Base,
        _ => Presence::Compare,
    }
}

/// Bytes counted per directory on top of its name: the directory, and its place in its
/// parent's children.
pub(crate) const DIR_BYTES: usize = std::mem::size_of::<Dir>() + std::mem::size_of::<usize>();

/// Bytes counted per file on top of its path: the file, its place in its directory's files, and
/// its entry while the two lists are joined.
pub(crate) const FILE_BYTES: usize = std::mem::size_of::<TreeFile>()
    + std::mem::size_of::<usize>()
    + std::mem::size_of::<(&str, FileSide)>();

/// The most bytes one container's directory tree may take while it is built (counted as above,
/// not as the allocator counts them).
pub const MAX_TREE_BYTES: usize = 256 << 20;

/// What a tree may take: [`MAX_TREE_BYTES`], or less in tests.
pub(crate) fn tree_budget() -> usize {
    #[cfg(test)]
    if let Some(bytes) = tests::TREE_BUDGET.with(std::cell::Cell::get) {
        return bytes;
    }
    MAX_TREE_BYTES
}

/// Why a tree was not built.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TreeTooLarge {
    /// Past its budget.
    Budget,
    /// A list's files did not come in path order, which the build relies on: damage.
    OutOfOrder,
}

/// The ordered boxes kept for each screen, and the bytes they hold.
type Orders = (HashMap<usize, Arc<Vec<Entry>>>, usize);

#[derive(Debug)]
pub(crate) struct Tree {
    pub(crate) dirs: Vec<Dir>,
    pub(crate) files: Vec<TreeFile>,
    /// The container's top: the root with its single-child chain folded. `None` when the
    /// container has no files.
    pub(crate) top: Option<usize>,
    /// Each group's boxes in the one order, once worked out, and what they hold in bytes: at
    /// most one screen budget, older orders dropped to make room.
    ordered: Mutex<Orders>,
    /// What the tree itself holds, counted while it was built.
    bytes: AtomicUsize,
}

/// The files `owner` claims in `side`'s claims, in path order.
fn pick(side: Option<(&Claims, u32)>) -> Vec<(&str, FileSide)> {
    let Some((claims, owner)) = side else {
        return Vec::new();
    };
    claims
        .files
        .iter()
        .filter(|f| f.owner == owner)
        .map(|f| {
            (
                f.path.as_str(),
                FileSide {
                    blob_id: f.blob_id,
                    types: f.types,
                    callables: f.callables,
                },
            )
        })
        .collect()
}

/// What one screen's ordered boxes hold: each box, and a group box's own path (a node or file
/// box shares its file's, which the tree counts).
pub(crate) fn ordered_bytes(entries: &[Entry]) -> usize {
    entries
        .iter()
        .map(|e| e.bytes() + if e.is_group() { e.path.len() } else { 0 })
        .sum()
}

impl Tree {
    /// The tree of the files `owner` claims in each of `sides` (the list, then the base list),
    /// counted while it is built; past [`tree_budget`], `Err`.
    pub(crate) fn build(sides: [Option<(&Claims, u32)>; 2]) -> Result<Tree, TreeTooLarge> {
        let limit = tree_budget();
        let mut used = 0usize;
        let mut spend = |bytes: usize| -> Result<(), TreeTooLarge> {
            used = used.saturating_add(bytes);
            if used > limit {
                Err(TreeTooLarge::Budget)
            } else {
                Ok(())
            }
        };
        let mut tree = Tree {
            dirs: Vec::new(),
            files: Vec::new(),
            top: None,
            ordered: Mutex::new((HashMap::new(), 0)),
            bytes: AtomicUsize::new(0),
        };
        // Both lists' files are in path order: join them on the path. A directory's files are
        // next to each other in path order, so the directories open along the current path are
        // kept as a stack (index, name), and none is ever opened twice.
        let (a, b) = (pick(sides[0]), pick(sides[1]));
        // The order comes from the list's query (`ORDER BY path`, bytewise); were it ever
        // otherwise, a directory could be opened twice, so it is checked rather than assumed.
        if [&a, &b]
            .iter()
            .any(|side| side.windows(2).any(|w| w[0].0 >= w[1].0))
        {
            return Err(TreeTooLarge::OutOfOrder);
        }
        let mut open: Vec<usize> = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            let take_a = j >= b.len() || (i < a.len() && a[i].0 <= b[j].0);
            let take_b = i >= a.len() || (j < b.len() && b[j].0 <= a[i].0);
            let path = if take_a { a[i].0 } else { b[j].0 };
            spend(FILE_BYTES + path.len())?;
            let sides = [take_a.then(|| a[i].1), take_b.then(|| b[j].1)];
            if take_a {
                i += 1;
            }
            if take_b {
                j += 1;
            }
            let dir = tree.open_dirs(&mut open, path, &mut spend)?;
            tree.add(
                dir,
                TreeFile {
                    path: path.into(),
                    sides,
                },
            );
        }
        for d in 0..tree.dirs.len() {
            let mut children = std::mem::take(&mut tree.dirs[d].children);
            children.sort_by(|x, y| tree.dirs[*x].name.cmp(&tree.dirs[*y].name));
            tree.dirs[d].children = children;
        }
        if !tree.dirs.is_empty() {
            tree.top = Some(tree.fold(0));
        }
        tree.bytes = AtomicUsize::new(used);
        Ok(tree)
    }

    /// The directory `path` is in, opening the directories along it that are not open yet and
    /// closing those it has left. `open` holds the root, then each directory down the last
    /// path.
    fn open_dirs(
        &mut self,
        open: &mut Vec<usize>,
        path: &str,
        spend: &mut impl FnMut(usize) -> Result<(), TreeTooLarge>,
    ) -> Result<usize, TreeTooLarge> {
        if self.dirs.is_empty() {
            spend(DIR_BYTES)?;
            self.dirs.push(Dir {
                name: "".into(),
                parent: None,
                children: Vec::new(),
                files: Vec::new(),
                tally: [Tally::default(); 2],
            });
            open.push(0);
        }
        let parts: Vec<&str> = match path.rfind('/') {
            Some(at) => path[..at].split('/').collect(),
            None => Vec::new(),
        };
        // How far the open directories still match.
        let mut keep = 1;
        while keep < open.len()
            && keep - 1 < parts.len()
            && *self.dirs[open[keep]].name == *parts[keep - 1]
        {
            keep += 1;
        }
        open.truncate(keep);
        for name in &parts[keep - 1..] {
            spend(DIR_BYTES + name.len())?;
            let parent = *open.last().expect("the root is open");
            let d = self.dirs.len();
            self.dirs.push(Dir {
                name: (*name).into(),
                parent: Some(parent),
                children: Vec::new(),
                files: Vec::new(),
                tally: [Tally::default(); 2],
            });
            self.dirs[parent].children.push(d);
            open.push(d);
        }
        Ok(*open.last().expect("the root is open"))
    }

    fn add(&mut self, dir: usize, file: TreeFile) {
        let at = self.files.len();
        let mut up = Some(dir);
        while let Some(d) = up {
            for (side, tally) in file.sides.iter().zip(&mut self.dirs[d].tally) {
                if let Some(s) = side {
                    tally.add(s.types, s.callables);
                }
            }
            up = self.dirs[d].parent;
        }
        self.dirs[dir].files.push(at);
        self.files.push(file);
    }

    /// `to`'s path relative to `from`, which is `to` or above it (`""` for the same).
    pub(crate) fn relative(&self, from: usize, to: usize) -> String {
        let mut names: Vec<&str> = Vec::new();
        let mut at = Some(to);
        while let Some(d) = at {
            if d == from {
                break;
            }
            names.push(&self.dirs[d].name);
            at = self.dirs[d].parent;
        }
        names.reverse();
        names.join("/")
    }

    /// Directory `d`'s path, repository-relative (`""` for the root).
    pub(crate) fn path_of(&self, d: usize) -> String {
        self.relative(0, d)
    }

    /// `d` with its single-child chain folded: down while a directory holds no files and one
    /// child directory.
    pub(crate) fn fold(&self, mut d: usize) -> usize {
        while self.dirs[d].files.is_empty() && self.dirs[d].children.len() == 1 {
            d = self.dirs[d].children[0];
        }
        d
    }

    /// The screen for directory `path`: the directory folded, if it holds any of the files.
    pub(crate) fn screen(&self, path: &str) -> Option<usize> {
        if self.dirs.is_empty() {
            return None;
        }
        let mut at = 0;
        if !path.is_empty() {
            for name in path.split('/') {
                let children = &self.dirs[at].children;
                let found = children
                    .binary_search_by(|&c| (*self.dirs[c].name).cmp(name))
                    .ok()?;
                at = children[found];
            }
        }
        Some(self.fold(at))
    }

    /// The labels of each screen from the top down to `screen`, the top's relative to the
    /// root.
    pub(crate) fn crumbs(&self, screen: usize) -> Vec<String> {
        let Some(top) = self.top else {
            return Vec::new();
        };
        // The directories from `screen` up to the top.
        let mut chain = Vec::new();
        let mut up = Some(screen);
        while let Some(d) = up {
            if d == top {
                break;
            }
            chain.push(d);
            up = self.dirs[d].parent;
        }
        let mut out = vec![self.path_of(top)];
        let mut at = top;
        while at != screen {
            let Some(child) = chain
                .iter()
                .copied()
                .find(|&c| self.dirs[c].parent == Some(at))
            else {
                break;
            };
            let folded = self.fold(child);
            out.push(self.relative(at, folded));
            at = folded;
        }
        out
    }

    /// The ordered boxes of screen `dir`, if worked out.
    pub(crate) fn ordered(&self, dir: usize) -> Option<Arc<Vec<Entry>>> {
        self.ordered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
            .get(&dir)
            .cloned()
    }

    /// Keeps the ordered boxes of screen `dir`. The orders kept stay within one screen
    /// budget: when this one would pass it, the others are dropped first (a later page of one
    /// of them works its order out again).
    pub(crate) fn keep_ordered(&self, dir: usize, entries: Arc<Vec<Entry>>) {
        let added = ordered_bytes(&entries);
        let mut kept = self
            .ordered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.0.contains_key(&dir) {
            return;
        }
        if kept.1.saturating_add(added) > super::screens::screen_budget() {
            kept.0.clear();
            kept.1 = 0;
        }
        kept.0.insert(dir, entries);
        kept.1 += added;
    }

    /// Roughly what the tree holds, in bytes, its kept orders included: what the cache counts.
    pub(crate) fn bytes(&self) -> usize {
        let ordered = self
            .ordered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1;
        self.bytes.load(Ordering::Relaxed) + ordered
    }
}

#[cfg(test)]
pub(crate) mod tests {
    thread_local! {
        /// A smaller tree budget for this thread's tests.
        pub(crate) static TREE_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
}
