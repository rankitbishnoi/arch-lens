//! Which missing ids may be in a source file that could not be fully read.
//!
//! Nothing says what such a file lost, so an id is held against two things that are known of the
//! file: the namespace it declares, and its name. An id's namespace is the longest one any file of
//! the list declares that the id starts with; a file's name counts when it is a word of the id. An
//! id's text is what is between its first `:` and its first `#` or `(`, so that a parameter type
//! never matches.
//!
//! A problem can also make the namespace itself read wrong, so every file that was not fully read is
//! listed too, whether or not an id matches it.
//!
//! The files are walked once and the ids' text is gone through once, so the cost is that of the two
//! together, never of their product.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use xxhash_rust::xxh3::xxh3_64;

use crate::extract::extension;
use crate::index::changes::{NotFullyRead, held_extensions, not_fully_read};
use crate::index::summary::list_files;

use super::super::diff::NotComparable;
use super::super::views::unchanged;
use super::super::{Pair, Query, QueryError};
use super::{DoubtReason, MAX_VALIDATION_READ_BYTES};

/// Why an id may be there all the same, and the file behind it.
pub(in crate::query) type Unsure = (DoubtReason, Arc<str>);

/// The stored files looked at in one read transaction.
const BATCH_FILES: usize = 64;

/// What each stored file looked at counts besides its bytes, so that very many tiny ones are
/// bounded too.
const FILE_COST: usize = 1024;

/// The most bytes of stored files looked at: [`MAX_VALIDATION_READ_BYTES`], or less in tests.
fn read_limit() -> usize {
    #[cfg(test)]
    if let Some(n) = super::super::tests::VALIDATION_READ.with(std::cell::Cell::get) {
        return n;
    }
    MAX_VALIDATION_READ_BYTES
}

/// What the files that could not be fully read leave open.
#[derive(Debug, Default)]
pub(in crate::query) struct Doubts {
    /// For each id asked about, in their order.
    pub(in crate::query) of: Vec<Option<Unsure>>,
    /// Every file that was not fully read, by path. When no id was asked about, only those that the
    /// list lacks.
    pub(in crate::query) unread: Vec<Unread>,
    /// Files not looked at because the limit was reached.
    pub(in crate::query) unchecked: u64,
}

/// A file that was not fully read.
#[derive(Debug)]
pub(in crate::query) struct Unread {
    place: Place,
    pub(in crate::query) path: String,
    pub(in crate::query) reason: NotComparable,
}

/// Where a path comes among all of them, in path order: comparing two paths by it never reads them,
/// however long they are. The source's path at `i` has `i`, and one that only the list has, since its
/// file went after it was indexed, that of the next path the source has and then its own in the
/// list, which comes before `usize::MAX`.
type Place = (usize, usize);

fn in_source(i: usize) -> Place {
    (i, usize::MAX)
}

/// The part of `id` that says where it is: after the language, before what is in the type.
fn text_of(id: &str) -> &str {
    let id = &id[..id.find(['#', '(']).unwrap_or(id.len())];
    id.split_once(':').map_or(id, |(_, text)| text)
}

/// Whether `c` can be part of a name. `$` joins two names.
fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii()
}

/// The names in `text`.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| !in_name(c)).filter(|w| !w.is_empty())
}

/// Whether the first `len` bytes of `text` end where a name does.
fn ends_a_name(text: &str, len: usize) -> bool {
    text[len..].chars().next().is_none_or(|c| !in_name(c))
}

/// A word by its hash. Two that share one could only add a doubt.
type Word = u64;

/// The word of the file name of `path`, without the extension, that an id has to have: the longest,
/// of a name with several (`Outer$Inner`).
fn name_of(path: &str) -> Option<Word> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = extension(name).map_or(name, |e| &name[..name.len() - e.len() - 1]);
    // `max_by_key` gives the last of several; any one of them will do, as long as it is fixed.
    let longest = words(stem).max_by_key(|w| w.len())?;
    Some(xxh3_64(longest.as_bytes()))
}

/// A namespace that some id's text starts with: the first such text, and the length. Sorting these
/// sorts the namespaces.
type Space = (u32, u32);

/// The texts of the missing ids, sorted, each once.
struct Texts<'i>(Vec<&'i str>);

impl<'i> Texts<'i> {
    fn of(ids: &[&'i str]) -> Self {
        let mut texts: Vec<&str> = ids.iter().map(|id| text_of(id)).collect();
        texts.sort_unstable();
        texts.dedup();
        Texts(texts)
    }

    fn position(&self, text: &str) -> usize {
        self.0.partition_point(|t| *t < text)
    }

    /// `namespace`, when a text starts with it.
    fn space(&self, namespace: &str) -> Option<Space> {
        let at = self.position(namespace);
        let starts = self.0.get(at)?.starts_with(namespace);
        starts.then_some((at as u32, namespace.len() as u32))
    }

    /// For each text, the longest of `spaces` (sorted, each once) that it starts with and that ends
    /// where a name does. Each text is gone through once.
    fn longest(&self, spaces: &[Space]) -> Vec<Option<Space>> {
        let mut out = Vec::with_capacity(self.0.len());
        // Those the current text starts with, shortest first.
        let mut open: Vec<Space> = Vec::new();
        let mut next = spaces.iter().copied().peekable();
        let mut last = "";
        for (at, &text) in self.0.iter().enumerate() {
            let shared = last
                .bytes()
                .zip(text.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while open.last().is_some_and(|&(_, len)| len as usize > shared) {
                open.pop();
            }
            while let Some(space) = next.next_if(|&(first, _)| first as usize == at) {
                open.push(space);
            }
            let fits = |&&(_, len): &&Space| ends_a_name(text, len as usize);
            out.push(open.iter().rev().find(fits).copied());
            last = text;
        }
        out
    }
}

/// A file of the list, which may hold a missing id if it was not fully read.
#[derive(Debug)]
struct Candidate {
    place: Place,
    path: String,
    blob_id: i64,
    space: Option<Space>,
    /// The word of its name, when a missing id has it.
    name: Option<Word>,
    has_namespace: bool,
}

/// What is known of the files that share a key, a name or a namespace: the first in path order that
/// was not fully read, or else one that was not looked at.
type Known<K> = HashMap<K, Behind>;

/// The file behind a doubt.
#[derive(Debug, Clone)]
struct Behind {
    reason: DoubtReason,
    place: Place,
    path: Arc<str>,
}

impl Behind {
    /// What the best one has least of.
    fn rank(&self) -> (bool, Place) {
        (self.reason == DoubtReason::NotChecked, self.place)
    }
}

fn note<K: std::hash::Hash + Eq>(
    known: &mut Known<K>,
    key: K,
    reason: DoubtReason,
    place: Place,
    path: &str,
) {
    let rank = (reason == DoubtReason::NotChecked, place);
    if known.get(&key).is_none_or(|b| rank < b.rank()) {
        let path = path.into();
        known.insert(
            key,
            Behind {
                reason,
                place,
                path,
            },
        );
    }
}

/// What the walk over the list found.
struct Walked {
    /// In path order.
    candidates: Vec<Candidate>,
    /// Every namespace that a missing id's text starts with, sorted.
    spaces: Vec<Space>,
    /// The positions of the source's paths that the list lacks.
    unlisted: Vec<usize>,
    extensions: HashSet<String>,
}

impl Doubts {
    /// Looks through the source and the list of `pair` for files that may hold one of `ids`. With no
    /// id, only the paths are compared and no stored file is read. `None` when a list has moved.
    pub(in crate::query) fn find(
        q: &mut Query<'_>,
        pair: &Pair,
        ids: &[&str],
    ) -> Result<Option<Doubts>, QueryError> {
        let (mut paths, _) = q.handle.paths(&pair.compare.source()?)?;
        paths.dedup();
        let texts = Texts::of(ids);
        let wanted: HashSet<Word> = texts
            .0
            .iter()
            .flat_map(|t| words(t))
            .map(|w| xxh3_64(w.as_bytes()))
            .collect();
        let Some(walked) = walk(q, pair, &paths, &texts, &wanted)? else {
            return Ok(None);
        };
        #[cfg(test)]
        super::super::tests::after_walk();
        let longest = texts.longest(&walked.spaces);
        let used: HashSet<Space> = longest.iter().flatten().copied().collect();

        let mut out = Doubts::default();
        let mut names: Known<Word> = HashMap::new();
        let mut spaces: Known<Space> = HashMap::new();
        let Some(unlisted) = claimed(q, pair, &paths, walked.unlisted, walked.extensions)? else {
            return Ok(None);
        };
        for i in unlisted {
            let (place, path) = (in_source(i), &paths[i]);
            if let Some(name) = name_of(path).filter(|n| wanted.contains(n)) {
                note(&mut names, name, DoubtReason::NotIndexed, place, path);
            }
            out.unread.push(Unread {
                place,
                path: path.clone(),
                reason: NotComparable::NotIndexed,
            });
        }

        if ids.is_empty() {
            return Ok(Some(out));
        }

        // All of them are looked at, since a problem can also make a file's namespace read wrong. Those
        // that match an id come first, then those with no namespace, so that the limit is spent on
        // them.
        let mut candidates = walked.candidates;
        for c in &mut candidates {
            c.space = c.space.filter(|s| used.contains(s));
        }
        candidates.sort_by_key(|c| {
            match (c.space.is_some() || c.name.is_some(), c.has_namespace) {
                (true, _) => 0,
                (_, false) => 1,
                _ => 2,
            }
        });
        if !look_at(q, pair, &candidates, &mut names, &mut spaces, &mut out)? {
            return Ok(None);
        }
        out.unread.sort_by_key(|f| f.place);

        let of_text: Vec<Option<Unsure>> = texts
            .0
            .iter()
            .zip(longest)
            .map(|(text, space)| {
                let by_name = words(text)
                    .filter_map(|w| names.get(&xxh3_64(w.as_bytes())))
                    .min_by_key(|b| b.rank());
                let by_space = space.and_then(|s| spaces.get(&s));
                let behind = match (by_name, by_space) {
                    (Some(b), Some(known)) if b.reason == DoubtReason::NotChecked => Some(known),
                    (name, space) => name.or(space),
                };
                behind.map(|b| (b.reason, Arc::clone(&b.path)))
            })
            .collect();
        let of = ids.iter().map(|id| texts.position(text_of(id)));
        out.of = of.map(|at| of_text[at].clone()).collect();
        Ok(Some(out))
    }
}

/// Goes through the list's summaries once, beside `paths`, the source's in the same order.
fn walk(
    q: &mut Query<'_>,
    pair: &Pair,
    paths: &[String],
    texts: &Texts<'_>,
    wanted: &HashSet<Word>,
) -> Result<Option<Walked>, QueryError> {
    Ok(q.index.read(|conn, _| {
        if !unchanged(conn, &pair.compare)? {
            return Ok(None);
        }
        let mut out = Walked {
            candidates: Vec::new(),
            spaces: Vec::new(),
            unlisted: Vec::new(),
            extensions: HashSet::new(),
        };
        let mut spaces: HashSet<Space> = HashSet::new();
        // One stored file can be at any number of paths: its namespace is looked up once.
        let mut found: HashMap<i64, Option<Space>> = HashMap::new();
        let mut next = 0;
        list_files(conn, &pair.compare.list, &mut |f| {
            while paths.get(next).is_some_and(|p| *p < f.path) {
                out.unlisted.push(next);
                next += 1;
            }
            let place = match paths.get(next) == Some(&f.path) {
                true => {
                    next += 1;
                    in_source(next - 1)
                }
                false => (next, out.candidates.len()),
            };
            if let Some(e) = extension(&f.path)
                && !out.extensions.contains(e)
            {
                out.extensions.insert(e.to_owned());
            }
            let namespace = f.namespace.filter(|n| !n.is_empty());
            let space = namespace
                .as_ref()
                .and_then(|n| *found.entry(f.blob_id).or_insert_with(|| texts.space(n)));
            spaces.extend(space);
            let name = name_of(&f.path).filter(|n| wanted.contains(n));
            out.candidates.push(Candidate {
                place,
                path: f.path,
                blob_id: f.blob_id,
                space,
                name,
                has_namespace: namespace.is_some(),
            });
            Ok(())
        })?;
        out.unlisted.extend(next..paths.len());
        out.spaces = spaces.into_iter().collect();
        out.spaces.sort_unstable();
        Ok(Some(out))
    })?)
}

/// Of the paths the list lacks, those a pack would claim: a file of either list has their
/// extension. `None` when the base list has moved.
fn claimed(
    q: &mut Query<'_>,
    pair: &Pair,
    paths: &[String],
    unlisted: Vec<usize>,
    mut extensions: HashSet<String>,
) -> Result<Option<Vec<usize>>, QueryError> {
    let unlisted: Vec<(usize, &str)> = unlisted
        .into_iter()
        .filter_map(|i| Some((i, extension(&paths[i])?)))
        .collect();
    if let Some(base) = &pair.base {
        let unknown: HashSet<&str> = unlisted
            .iter()
            .map(|&(_, e)| e)
            .filter(|&e| !extensions.contains(e))
            .collect();
        if !unknown.is_empty() {
            let held = q.index.read(|conn, _| {
                if !unchanged(conn, base)? {
                    return Ok(None);
                }
                held_extensions(conn, &[&base.list], &unknown).map(Some)
            })?;
            let Some(held) = held else {
                return Ok(None);
            };
            extensions.extend(held);
        }
    }
    let claimed = unlisted
        .into_iter()
        .filter(|(_, e)| extensions.contains(*e));
    Ok(Some(claimed.map(|(i, _)| i).collect()))
}

/// Looks at `candidates` in turn until the limit is reached, and notes those that were not fully
/// read. Returns `false` when the list has moved.
fn look_at(
    q: &mut Query<'_>,
    pair: &Pair,
    candidates: &[Candidate],
    names: &mut Known<Word>,
    spaces: &mut Known<Space>,
    out: &mut Doubts,
) -> Result<bool, QueryError> {
    let limit = read_limit();
    let mut read = 0usize;
    let mut seen: HashMap<i64, Option<NotFullyRead>> = HashMap::new();
    for batch in candidates.chunks(BATCH_FILES) {
        // In the candidates' order, so that the limit is spent on the first of them.
        let mut wanted: Vec<i64> = Vec::with_capacity(batch.len());
        for c in batch {
            if !seen.contains_key(&c.blob_id) && !wanted.contains(&c.blob_id) {
                wanted.push(c.blob_id);
            }
        }
        if !wanted.is_empty() && read < limit {
            let looked = q.index.read(|conn, checked| {
                if !unchanged(conn, &pair.compare)? {
                    return Ok(None);
                }
                let mut read = read;
                let mut found = Vec::with_capacity(wanted.len());
                for &blob_id in &wanted {
                    if read >= limit {
                        break;
                    }
                    let (why, bytes) = not_fully_read(conn, checked, blob_id)?;
                    read = read.saturating_add(bytes + FILE_COST);
                    found.push((blob_id, why));
                }
                Ok(Some((found, read)))
            })?;
            let Some((found, now)) = looked else {
                return Ok(false);
            };
            read = now;
            seen.extend(found);
        }
        for c in batch {
            let why = match seen.get(&c.blob_id) {
                Some(None) => continue,
                Some(Some(NotFullyRead::Failed)) => Some(NotComparable::PackFailed),
                Some(Some(NotFullyRead::Flagged)) => Some(NotComparable::Flagged),
                None => None,
            };
            let reason = why.map_or(DoubtReason::NotChecked, DoubtReason::from);
            if let Some(name) = c.name {
                note(names, name, reason, c.place, &c.path);
            }
            if let Some(space) = c.space {
                note(spaces, space, reason, c.place, &c.path);
            }
            match why {
                None => out.unchecked += 1,
                Some(reason) => out.unread.push(Unread {
                    place: c.place,
                    path: c.path.clone(),
                    reason,
                }),
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ids_text_leaves_out_the_language_and_what_is_in_the_type() {
        assert_eq!(
            text_of("java:com.acme.Order#place(com.x.Y)"),
            "com.acme.Order"
        );
        assert_eq!(text_of("java:com.acme.Order$Line"), "com.acme.Order$Line");
        assert_eq!(text_of("go:pkg.f(a:b)"), "pkg.f");
        assert_eq!(text_of("plain"), "plain");
        assert_eq!(text_of("f(a:b)"), "f");
        assert_eq!(text_of(""), "");
    }

    #[test]
    fn a_file_name_counts_by_its_longest_word() {
        let word = |w: &str| Some(xxh3_64(w.as_bytes()));
        assert_eq!(name_of("a/b/Order.java"), word("Order"));
        assert_eq!(name_of("Order$LineItem.java"), word("LineItem"));
        assert_eq!(name_of("a/order-service.test.ts"), word("service"));
        assert_eq!(name_of("Größe.java"), word("Größe"));
        assert_eq!(name_of("a/$.java"), None);
        assert_eq!(name_of("Makefile"), word("Makefile"));
    }

    /// The longest namespace of each text, found the plain way, for every set drawn from texts that
    /// share starts in every way.
    #[test]
    fn the_longest_namespace_is_the_one_a_plain_search_finds() {
        let ids = [
            "t:a.b.C",
            "t:a.b.c.D",
            "t:a.bc.D",
            "t:a",
            "t:ab.C",
            "t:a.b",
            "t:b.C$D",
            "t:é.C",
            "t:éa.C",
        ];
        let all = [
            "a", "a.b", "a.b.c", "a.bc", "ab", "b", "b.C", "é", "éa", "z", "a.b.C", "a.",
        ];
        let texts = Texts::of(&ids);
        for set in 0u32..1 << all.len() {
            let chosen: Vec<&str> = (0..all.len())
                .filter(|i| set & (1 << i) != 0)
                .map(|i| all[i])
                .collect();
            let mut spaces: Vec<Space> = chosen.iter().filter_map(|n| texts.space(n)).collect();
            spaces.sort_unstable();
            let got = texts.longest(&spaces);
            for (text, got) in texts.0.iter().zip(got) {
                let want = chosen
                    .iter()
                    .filter(|n| text.starts_with(**n) && ends_a_name(text, n.len()))
                    .max_by_key(|n| n.len());
                let got = got.map(|(at, len)| &texts.0[at as usize][..len as usize]);
                assert_eq!(got, want.copied(), "{text} among {chosen:?}");
            }
        }
    }
}
