//! Which names a stored file calls: the hashes of the labels its calls can reach, stored in the
//! file's row and, one row each, in the `call_names` table, which finds a definition's callers.

use std::collections::HashMap;
use std::marker::PhantomData;

use crate::extract::{FileExtraction, LanguagePack};

use super::encode::Bad;

/// The most different names stored for one file. A file with more is a candidate for every
/// name, so no caller is lost and its commit stays bounded: a row that splits a full page writes
/// four, so 4,096 rows are about 64 MiB of write-ahead log at most. The most measured in a real file is
/// 356.
pub(crate) const MAX_NAMES: usize = 4_096;

/// The hash that stands for every name.
pub(crate) const ANY: i64 = 0;

/// The hash a label is stored under. It has one size whatever the label is. Two labels with the
/// same hash only make a file a candidate for both.
pub(crate) fn hash(label: &str) -> i64 {
    match xxhash_rust::xxh3::xxh3_64(label.as_bytes()) as i64 {
        ANY => 1,
        h => h,
    }
}

/// What is worked out for a label, kept for each text: many calls can share one long label, such
/// as `this(..)` calls the name of their class, and reading it through for each would cost far
/// more than the file's size. The labels live as long as this does, so two that differ are never at
/// the same place.
pub(super) struct PerText<'a, T> {
    known: HashMap<(usize, usize), T>,
    labels: PhantomData<&'a str>,
}

impl<'a, T: Copy> PerText<'a, T> {
    pub(super) fn new() -> Self {
        PerText {
            known: HashMap::new(),
            labels: PhantomData,
        }
    }

    /// `of(label)`, worked out once for all labels that are the same piece of memory.
    pub(super) fn get(&mut self, label: &'a str, of: impl FnOnce(&str) -> T) -> T {
        if label.len() <= 64 {
            return of(label);
        }
        let place = (label.as_ptr() as usize, label.len());
        *self.known.entry(place).or_insert_with(|| of(label))
    }
}

/// The hashes one file is stored under: sorted, each once, or only [`ANY`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CallNames(Vec<i64>);

impl CallNames {
    /// The bytes one hash takes in a file's row.
    pub(crate) const ENTRY: usize = 8;

    /// The names `file` calls, by the labels `pack` gives. A call outside every definition
    /// starts no edge, so it does not count.
    pub(crate) fn of(pack: &dyn LanguagePack, file: &FileExtraction) -> Self {
        let labels = pack.call_labels(file);
        if labels.len() != file.calls.len() {
            // Not what the pack was asked for: search the file for every name.
            return CallNames(vec![ANY]);
        }
        let mut hash_of = PerText::new();
        let mut hashes: Vec<i64> = file
            .calls
            .iter()
            .zip(&labels)
            .filter(|(call, _)| call.caller.is_some())
            .filter_map(|(_, label)| label.as_deref())
            .map(|label| hash_of.get(label, hash))
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        if hashes.len() > MAX_NAMES {
            return CallNames(vec![ANY]);
        }
        CallNames(hashes)
    }

    /// The hashes the file has a row for.
    pub(crate) fn rows(&self) -> &[i64] {
        &self.0
    }

    /// Whether the file has a row for `h`.
    pub(crate) fn has(&self, h: i64) -> bool {
        self.0.binary_search(&h).is_ok()
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        self.0.iter().flat_map(|h| h.to_le_bytes()).collect()
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Bad> {
        let (entries, rest) = bytes.as_chunks::<{ Self::ENTRY }>();
        if !rest.is_empty() || entries.len() > MAX_NAMES {
            return Err(Bad("the list of called names has a wrong length"));
        }
        let hashes: Vec<i64> = entries.iter().map(|b| i64::from_le_bytes(*b)).collect();
        if !hashes.is_sorted_by(|a, b| a < b) {
            return Err(Bad("the list of called names is not sorted"));
        }
        if hashes.len() > 1 && hashes.contains(&ANY) {
            return Err(Bad(
                "the list of called names mixes one name with every name",
            ));
        }
        Ok(CallNames(hashes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hashes: &[i64]) -> Vec<u8> {
        hashes.iter().flat_map(|h| h.to_le_bytes()).collect()
    }

    #[test]
    fn hashes_are_pinned() {
        // A change to the hash makes every stored name a wrong one: it needs a new schema
        // version. The value for no text is xxh3-64's own.
        assert_eq!(hash("") as u64, 0x2d06_8005_38d3_94c2);
        assert_eq!(hash("get"), xxhash_rust::xxh3::xxh3_64(b"get") as i64);
        assert_ne!(hash("get"), hash("Get"));
    }

    #[test]
    fn a_long_text_is_worked_through_once() {
        let (long, short) = ("x".repeat(65), "x".repeat(64));
        let mut per_text = PerText::new();
        let mut worked = 0;
        for _ in 0..5 {
            for text in [&long, &long[..64], &short] {
                let len = per_text.get(text, |text| {
                    worked += 1;
                    text.len()
                });
                assert_eq!(len, text.len());
            }
        }
        // The long one once, and the two short ones each time.
        assert_eq!(worked, 1 + 2 * 5);
    }

    #[test]
    fn lists_read_back_or_are_refused() {
        for good in [&[][..], &[ANY], &[i64::MIN, -1, 1, i64::MAX]] {
            let names = CallNames::decode(&bytes(good)).unwrap();
            assert_eq!(names.rows(), good);
            assert_eq!(names.encode(), bytes(good));
            assert!(good.iter().all(|&h| names.has(h)) && !names.has(7));
        }
        for bad in [&[2, 1][..], &[1, 1], &[-1, ANY, 1], &[ANY, 1]] {
            assert!(CallNames::decode(&bytes(bad)).is_err(), "{bad:?}");
        }
        assert!(CallNames::decode(&[0; 7]).is_err());
        let most: Vec<i64> = (1..=MAX_NAMES as i64 + 1).collect();
        assert!(CallNames::decode(&bytes(&most[..MAX_NAMES])).is_ok());
        assert!(CallNames::decode(&bytes(&most)).is_err());
    }
}
