//! Damaged stored rows are reported, never served: each file version's checksum is checked the
//! first time a connection reads it. Acting on damage (a rebuild) is not part of the store.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::index::{Index, IndexError};
use support::index::{branch, folder, index, open, raw};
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

fn is_damage<T: std::fmt::Debug>(result: Result<T, IndexError>) -> bool {
    matches!(result, Err(IndexError::Damaged { .. }))
}

#[test]
fn changed_letter_in_an_id_is_reported_as_damage() {
    let at = indexed("index-damage-id");
    raw(&at)
        .execute("UPDATE defs SET id = 't:Alphb' WHERE id = 't:Alpha'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    assert!(is_damage(idx.symbol_by_id(MAIN, "t:Alphb", 10)));
    assert!(is_damage(idx.search(MAIN, "alpha")));
    assert!(is_damage(idx.children(MAIN, "t:Alphb", 10)));
    assert!(is_damage(idx.file(MAIN, "a.toy")));
    // The other file is untouched and still served.
    assert_eq!(idx.symbol_by_id(MAIN, "t:Beta", 10).unwrap().len(), 1);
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
    assert!(is_damage(idx.file(MAIN, "a.toy")));
    assert!(idx.file(MAIN, "b.toy").unwrap().is_some());
}

#[test]
fn missing_or_extra_rows_are_reported_as_damage() {
    let at = indexed("index-damage-rows");
    raw(&at)
        .execute("DELETE FROM defs WHERE id = 't:Alpha#run'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    assert!(is_damage(idx.symbol_by_id(MAIN, "t:Alpha", 10)));
    assert!(is_damage(idx.file(MAIN, "a.toy")));
}

#[test]
fn another_schema_version_is_damage() {
    let at = indexed("index-damage-schema");
    raw(&at)
        .execute("UPDATE meta SET value = '2' WHERE key = 'schema'", [])
        .unwrap();
    assert!(is_damage(Index::open(&at)));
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
    assert!(is_damage(Index::open(&at).unwrap().file(MAIN, "a.toy")));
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
    // window decision log O9i accepts), while a new connection checks it and reports it.
    let served = early.symbol_by_id(MAIN, "t:Beta", 10).unwrap();
    assert_eq!(served[0].definition.label, "Betb");
    assert!(is_damage(
        Index::open(&at).unwrap().symbol_by_id(MAIN, "t:Beta", 10)
    ));
}
