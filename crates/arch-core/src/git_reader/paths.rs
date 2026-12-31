//! Sets of paths, and the orders they are gone through in.

use std::borrow::Cow;
use std::cmp::Ordering;

/// `path` as a listing gives it: `None` for one that is not UTF-8 or longer than `longest` bytes,
/// which every listing leaves out and counts.
pub(super) fn listable(path: &[u8], longest: usize) -> Option<&str> {
    if path.len() > longest {
        return None;
    }
    std::str::from_utf8(path).ok()
}

/// Whether `path` is `dir` or under it; everything is under `""`.
pub(super) fn is_under(path: &[u8], dir: &[u8]) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| dir.is_empty() || rest.is_empty() || rest.starts_with(b"/"))
}

/// Orders paths so that everything under a folder comes right after the folder itself. Plain
/// text order does not: `a-b` comes between `a` and `a/b`.
fn tree_order(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let next = |path: &[u8]| {
        path.get(same)
            .map(|&c| if c == b'/' { 0 } else { u16::from(c) + 1 })
    };
    next(a).cmp(&next(b))
}

/// The folder `path` is in; `""` for the root.
pub(super) fn folder_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// Orders files by their folder, a folder before those under it, so that going through them
/// goes down into each folder once.
pub(crate) fn folder_order(a: &str, b: &str) -> Ordering {
    tree_order(folder_of(a), folder_of(b)).then_with(|| a.cmp(b))
}

/// Some paths, each with everything under it.
pub(crate) struct Subtrees {
    /// In [`tree_order`], none under another, and in lower case with `fold`.
    keys: Vec<String>,
    fold: bool,
}

impl Subtrees {
    /// Drops from `paths` each that is under another, and returns the set they make. With
    /// `fold`, two paths that differ only in ASCII case are the same one, as git and gix compare
    /// them with `core.ignoreCase`.
    pub(crate) fn of(paths: &mut Vec<String>, fold: bool) -> Self {
        let mut keyed: Vec<(String, String)> = std::mem::take(paths)
            .into_iter()
            .map(|path| {
                let key = if fold {
                    path.to_ascii_lowercase()
                } else {
                    path.clone()
                };
                (key, path)
            })
            .collect();
        keyed.sort_unstable_by(|a, b| tree_order(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
        let mut keys: Vec<String> = Vec::with_capacity(keyed.len());
        for (key, path) in keyed {
            let above = keys.last();
            if !above.is_some_and(|above| is_under(key.as_bytes(), above.as_bytes())) {
                keys.push(key);
                paths.push(path);
            }
        }
        Subtrees { keys, fold }
    }

    fn key<'p>(&self, path: &'p str) -> Cow<'p, str> {
        if self.fold {
            path.to_ascii_lowercase().into()
        } else {
            path.into()
        }
    }

    /// Whether `path` is one of the paths or under one.
    pub(crate) fn hold(&self, path: &str) -> bool {
        let path = self.key(path);
        // Only the last one before it can be above it: what comes between a path and something
        // under it is under it too, and none of these is under another.
        let after = self
            .keys
            .partition_point(|key| tree_order(key, &path).is_le());
        after > 0 && is_under(path.as_bytes(), self.keys[after - 1].as_bytes())
    }

    /// Whether going to all of these paths, and through what is under them, goes into `folder`.
    pub(super) fn touch(&self, folder: &str) -> bool {
        self.lead_through(folder) || self.hold(folder)
    }

    /// Whether one of the paths is `folder` or under it.
    fn lead_through(&self, folder: &str) -> bool {
        let folder = self.key(folder);
        let at = self
            .keys
            .partition_point(|key| tree_order(key, &folder).is_lt());
        self.keys
            .get(at)
            .is_some_and(|key| is_under(key.as_bytes(), folder.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtrees_hold_what_is_under_them() {
        let mut paths: Vec<String> = ["a/b/c", "a-b", "a/b", "x", "a/b", "A/b/d", "a/bc/e"]
            .map(String::from)
            .to_vec();
        let set = Subtrees::of(&mut paths, false);
        assert_eq!(paths, ["A/b/d", "a/b", "a/bc/e", "a-b", "x"]);
        for (path, held) in [
            ("a/b", true),
            ("a/b/c/d", true),
            ("a/b-c", false),
            ("a/bc", false),
            ("a/bc/e", true),
            ("a", false),
            ("a-b/z", true),
            ("A/b", false),
            ("x/y", true),
            ("xy", false),
        ] {
            assert_eq!(set.hold(path), held, "{path}");
        }
        for (folder, leads) in [
            ("", true),
            ("a", true),
            ("a/b", true),
            ("a/b/c", false),
            ("a/bc", true),
            ("b", false),
            ("A", true),
        ] {
            assert_eq!(set.lead_through(folder), leads, "{folder:?}");
        }

        let mut paths = vec!["Src/A".to_owned(), "src/a/b".to_owned()];
        let set = Subtrees::of(&mut paths, true);
        assert_eq!(paths, ["Src/A"]);
        assert!(set.hold("sRC/a/x") && set.lead_through("SRC"));
        assert!(!Subtrees::of(&mut Vec::new(), true).lead_through(""));
    }

    #[test]
    fn folder_order_goes_into_each_folder_once() {
        let mut paths = ["a/a/f", "a/f", "f", "a-b/f", "a/a/a/f", "a/a/g"];
        paths.sort_unstable_by(|a, b| folder_order(a, b));
        assert_eq!(paths, ["f", "a/f", "a/a/f", "a/a/g", "a/a/a/f", "a-b/f"]);
    }
}
