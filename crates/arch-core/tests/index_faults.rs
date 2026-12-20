//! Damage to the index file itself: each fault ends in a rebuild, no answer ever holds the
//! damaged value, and once the sources are indexed again the answers are what they were.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::index::{Index, IndexError};
use support::index::{
    branch, checkpoint, edit_bytes, folder, generation, index, live_file, open, settled,
};
use support::{commit_all, init, write};

const MAIN: &str = "refs/heads/main";

const PATHS: [&str; 4] = ["a.toy", "b.toy", "c.toy", "d.toy"];
const IDS: [&str; 5] = ["t:Alpha", "t:Alpha#run", "t:Beta", "t:Ga", "t:De"];
const LABELS: [&str; 5] = ["Alpha", "run", "Beta", "Gamma", "Delta"];
const WORDS: [&str; 5] = ["alpha", "run", "beta", "gamma", "delta"];

/// Every answer the fixture gives, as text, in a fixed order.
fn answers(idx: &mut Index, extra_id: &str, extra_label: &str) -> Result<Vec<String>, IndexError> {
    let mut out = Vec::new();
    for path in PATHS {
        out.push(format!("{:?}", idx.file(MAIN, path)?));
    }
    for id in IDS.iter().chain([&extra_id]) {
        out.push(format!("{:?}", idx.symbol_by_id(MAIN, id, 10)?));
        out.push(format!("{:?}", idx.children(MAIN, id, 10)?));
    }
    for label in LABELS.iter().chain([&extra_label]) {
        out.push(format!("{:?}", idx.symbol_by_label(MAIN, label, 10)?));
    }
    for word in WORDS {
        out.push(format!("{:?}", idx.search(MAIN, word)?));
    }
    Ok(out)
}

/// The fixture, indexed, its reference answers, and the folder with no `Index` open and every
/// page in the database file.
fn fixture(name: &str) -> (PathBuf, PathBuf, Vec<String>) {
    let dir = init(name);
    write(
        &dir,
        "a.toy",
        "ns acme\ntype t:Alpha Alpha pub 3\nfn t:Alpha#run run pub 3 run() parent=t:Alpha\n",
    );
    write(&dir, "b.toy", "type t:Beta Beta pub 1\n");
    write(&dir, "c.toy", "type t:Ga Gamma pub 1\n");
    write(&dir, "d.toy", "type t:De Delta pub 1\n");
    commit_all(&dir, "base");
    let at = folder(name);
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    let reference = answers(&mut idx, "", "").unwrap();
    drop(idx);
    checkpoint(&at);
    (dir, at, reference)
}

/// Queries and checks until the index is rebuilt, asserting that no answer holds `bad` (the
/// damaged id or label, if there is one), then indexes again and compares with `reference`.
/// `idx` is an `Index` opened before the damage, if the fault needs one.
fn ends_in_a_rebuild(
    dir: &Path,
    at: &Path,
    reference: &[String],
    bad: Option<(&str, &str)>,
    idx: Option<Index>,
) {
    let (bad_id, bad_label) = bad.unwrap_or(("", ""));
    let mut idx = match idx {
        Some(idx) => idx,
        None => settled(|| Index::open(at)).expect("opening rebuilds or opens"),
    };
    let mut seen = Vec::new();
    for _ in 0..3 {
        if generation(at) > 1 {
            break;
        }
        match settled(|| answers(&mut idx, bad_id, bad_label)) {
            Ok(out) => {
                if let Some((id, label)) = bad {
                    // Nothing is found under the damaged id or label: not even an intact row
                    // that a damaged key points at.
                    for found in [
                        idx.symbol_by_id(MAIN, id, 10),
                        idx.symbol_by_label(MAIN, label, 10),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        assert!(found.is_empty(), "found under a damaged key: {found:?}");
                    }
                    for answer in &out {
                        assert!(
                            !answer.contains(&format!("{id:?}"))
                                && !answer.contains(&format!("{label:?}")),
                            "a damaged value was served: {answer}"
                        );
                    }
                }
                if generation(at) == 1 {
                    let checked = idx.check();
                    seen.push(format!("check: {checked:?}"));
                }
            }
            Err(IndexError::Rebuilt { .. }) => {}
            Err(other) => seen.push(format!("{other:?}")),
        }
    }
    assert!(generation(at) > 1, "no rebuild; errors seen: {seen:?}");
    assert!(
        seen.iter().all(|s| s.starts_with("check")),
        "an error other than a rebuild: {seen:?}"
    );
    // Told once, if it has not been yet, then the new index takes the sources again.
    let _ = settled(|| idx.lists());
    index(&mut idx, &open(dir), &branch("main"));
    assert_eq!(answers(&mut idx, "", "").unwrap(), reference);
    let mut fresh = Index::open(at).unwrap();
    assert_eq!(answers(&mut fresh, "", "").unwrap(), reference);
}

fn page_size(at: &Path) -> u64 {
    support::index::leaf_pages(at, "defs").0 as u64
}

fn truncate(at: &Path, len: impl FnOnce(u64) -> u64) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(live_file(at))
        .unwrap();
    let now = file.metadata().unwrap().len();
    file.set_len(len(now)).unwrap();
}

#[test]
fn changed_letter_in_an_id() {
    let (dir, at, reference) = fixture("index-fault-id");
    edit_bytes(&at, "defs", b"t:Beta", b"t:Betb");
    ends_in_a_rebuild(&dir, &at, &reference, Some(("t:Betb", "Betb")), None);
}

#[test]
fn truncated_by_one_page() {
    let (dir, at, reference) = fixture("index-fault-page");
    let page = page_size(&at);
    truncate(&at, |len| len - page);
    ends_in_a_rebuild(&dir, &at, &reference, None, None);
}

#[test]
fn truncated_to_two_thirds() {
    let (dir, at, reference) = fixture("index-fault-two-thirds");
    truncate(&at, |len| len * 2 / 3);
    ends_in_a_rebuild(&dir, &at, &reference, None, None);
}

#[test]
fn truncated_to_zero_bytes() {
    let (dir, at, reference) = fixture("index-fault-zero");
    truncate(&at, |_| 0);
    ends_in_a_rebuild(&dir, &at, &reference, None, None);
}

#[test]
fn truncated_to_zero_under_an_open_connection() {
    let (dir, at, reference) = fixture("index-fault-zero-open");
    let mut idx = Index::open(&at).unwrap();
    assert_eq!(answers(&mut idx, "", "").unwrap(), reference);
    truncate(&at, |_| 0);
    ends_in_a_rebuild(&dir, &at, &reference, None, Some(idx));
}

#[test]
fn one_byte_in_a_definition_row() {
    let (dir, at, reference) = fixture("index-fault-row");
    // A letter of a label, in the table's row; the label index keeps the old key.
    edit_bytes(&at, "defs", b"Gamma", b"Gammb");
    ends_in_a_rebuild(&dir, &at, &reference, Some(("t:Gb", "Gammb")), None);
}

#[test]
fn one_byte_in_the_label_index() {
    let (dir, at, reference) = fixture("index-fault-label-index");
    // A letter of a key in the label index; the row keeps its label.
    edit_bytes(&at, "defs_label", b"Delta", b"Deltx");
    ends_in_a_rebuild(&dir, &at, &reference, Some(("t:Dx", "Deltx")), None);
}

#[test]
fn overwritten_header() {
    let (dir, at, reference) = fixture("index-fault-header");
    let file = live_file(&at);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[..100].fill(0x5a);
    std::fs::write(&file, bytes).unwrap();
    ends_in_a_rebuild(&dir, &at, &reference, None, None);
}
