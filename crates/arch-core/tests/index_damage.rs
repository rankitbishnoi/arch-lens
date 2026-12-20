//! Damaged stored rows are never served: each file version's checksum is checked the first time
//! a connection reads it, and damage replaces the index with an empty one.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::index::Index;
use support::index::{branch, folder, generation, index, is_rebuilt, open, raw, settled};
use support::{commit_all, init, write};

const MAIN: &str = "refs/heads/main";

fn indexed(name: &str) -> std::path::PathBuf {
    let dir = init(name);
    write(
        &dir,
        "a.toy",
        "ns acme\ntype t:Alpha Alpha pub 3\nfn t:Alpha#run run pub 3 run() parent=t:Alpha\nimport x.Y\n",
    );
    write(&dir, "b.toy", "type t:Beta Beta pub 1\n");
    commit_all(&dir, "base");
    let at = folder(name);
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    at
}

/// Asserts that the first call found the damage and replaced the index, and that nothing the
/// damaged file held is served afterwards.
fn rebuilt_once(at: &std::path::Path, idx: &mut Index, before: u64) {
    assert_eq!(
        generation(at),
        before + 1,
        "the pointer moved to a new generation"
    );
    assert_eq!(idx.generation(), before + 1);
    assert!(idx.lists().unwrap().is_empty());
    assert!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().is_empty());
    assert!(idx.file(MAIN, "a.toy").unwrap().is_none());
}

#[test]
fn changed_letter_in_an_id_is_reported_as_damage() {
    let at = indexed("index-damage-id");
    raw(&at)
        .execute("UPDATE defs SET id = 't:Alphb' WHERE id = 't:Alpha'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let before = generation(&at);
    let first = settled(|| idx.symbol_by_id(MAIN, "t:Alphb", 10));
    assert!(is_rebuilt(&first), "{first:?}");
    rebuilt_once(&at, &mut idx, before);
    assert!(idx.search(MAIN, "alph").unwrap().is_empty());
    assert!(idx.children(MAIN, "t:Alphb", 10).unwrap().is_empty());
}

#[test]
fn changed_extras_are_reported_as_damage() {
    let at = indexed("index-damage-extras");
    // Change one letter of the stored namespace: the column still decodes, so only the
    // checksum can tell.
    let conn = raw(&at);
    let (blob_id, mut extras): (i64, Vec<u8>) = conn
        .query_row(
            "SELECT b.blob_id, b.extras FROM blobs b JOIN ref_files f ON f.blob_id = b.blob_id
             WHERE f.path = 'a.toy'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let at_ns = extras
        .windows(4)
        .position(|w| w == b"acme")
        .expect("the namespace is stored");
    extras[at_ns + 3] = b'f';
    conn.execute(
        "UPDATE blobs SET extras = ?1 WHERE blob_id = ?2",
        rusqlite::params![extras, blob_id],
    )
    .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let before = generation(&at);
    let first = settled(|| idx.file(MAIN, "a.toy"));
    assert!(is_rebuilt(&first), "{first:?}");
    rebuilt_once(&at, &mut idx, before);
}

#[test]
fn missing_or_extra_rows_are_reported_as_damage() {
    let at = indexed("index-damage-rows");
    raw(&at)
        .execute("DELETE FROM defs WHERE id = 't:Alpha#run'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let before = generation(&at);
    let first = settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10));
    assert!(is_rebuilt(&first), "{first:?}");
    rebuilt_once(&at, &mut idx, before);
}

#[test]
fn another_schema_version_is_damage() {
    let at = indexed("index-damage-schema");
    raw(&at)
        .execute("UPDATE meta SET value = '1' WHERE key = 'schema'", [])
        .unwrap();
    let before = generation(&at);
    // Opening rebuilds it, and the new one works.
    let mut idx = settled(|| Index::open(&at)).unwrap();
    rebuilt_once(&at, &mut idx, before);
}

#[test]
fn changed_hash_is_reported_as_damage() {
    let at = indexed("index-damage-hash");
    // A byte past the 8 that seed the checksum.
    raw(&at)
        .execute(
            "UPDATE blobs SET hash = substr(hash, 1, 10) || x'00' || substr(hash, 12) \
             WHERE blob_id = (SELECT blob_id FROM ref_files WHERE path = 'a.toy')",
            [],
        )
        .unwrap();
    let before = generation(&at);
    let mut idx = Index::open(&at).unwrap();
    let first = settled(|| idx.file(MAIN, "a.toy"));
    assert!(is_rebuilt(&first), "{first:?}");
    rebuilt_once(&at, &mut idx, before);
}

#[test]
fn checked_once_per_connection() {
    let at = indexed("index-damage-once");
    let mut early = Index::open(&at).unwrap();
    assert_eq!(early.symbol_by_id(MAIN, "t:Beta", 10).unwrap().len(), 1);
    raw(&at)
        .execute("UPDATE defs SET label = 'Betb' WHERE id = 't:Beta'", [])
        .unwrap();
    // The connection checked this file on its first read and does not hash it again (the
    // window decision log O9i accepts), while a new connection checks it and rebuilds.
    let served = early.symbol_by_id(MAIN, "t:Beta", 10).unwrap();
    assert_eq!(served[0].definition.label, "Betb");
    let before = generation(&at);
    let fresh = settled(|| Index::open(&at)?.symbol_by_id(MAIN, "t:Beta", 10));
    assert!(is_rebuilt(&fresh), "{fresh:?}");
    assert_eq!(generation(&at), before + 1);
    // The early connection moves on too, once.
    assert!(is_rebuilt(&settled(
        || early.symbol_by_id(MAIN, "t:Beta", 10)
    )));
    assert!(early.symbol_by_id(MAIN, "t:Beta", 10).unwrap().is_empty());
}

/// The counts and namespace kept beside each file for summaries are damage when changed: a full
/// read of the file checks their own checksum, and that they agree with its definitions and
/// extras (the second check alone is tested in `store.rs`, with a matching checksum).
#[test]
fn summary_columns_that_disagree_with_the_rows_are_damage() {
    for (name, change) in [
        ("types", "UPDATE blobs SET types = types + 1"),
        ("callables", "UPDATE blobs SET callables = 0"),
        ("namespace", "UPDATE blobs SET namespace = 'acmf'"),
        // The columns as written, under a checksum that no longer matches them.
        ("checksum", "UPDATE blobs SET sck = sck + 1"),
    ] {
        let at = indexed(&format!("index-damage-summary-{name}"));
        raw(&at)
            .execute(
                &format!(
                    "{change} WHERE blob_id = (SELECT blob_id FROM ref_files WHERE path = 'a.toy')"
                ),
                [],
            )
            .unwrap();
        let mut idx = Index::open(&at).unwrap();
        let before = generation(&at);
        let first = settled(|| idx.file(MAIN, "a.toy"));
        assert!(is_rebuilt(&first), "{name}: {first:?}");
        rebuilt_once(&at, &mut idx, before);
    }
}

/// A file that says it holds this version of the tables but lacks a column the version added
/// is damage, so it is rebuilt, rather than failing every query with "no such column".
#[test]
fn a_file_without_this_versions_columns_is_damage() {
    for (name, change) in [
        ("blobs", "ALTER TABLE blobs DROP COLUMN sck"),
        ("refs", "ALTER TABLE refs DROP COLUMN version"),
    ] {
        let at = indexed(&format!("index-damage-columns-{name}"));
        raw(&at).execute(change, []).unwrap();
        let before = generation(&at);
        let mut idx = settled(|| Index::open(&at)).unwrap();
        rebuilt_once(&at, &mut idx, before);
    }
}
