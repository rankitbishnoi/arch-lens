//! Damaged stored rows are never served: each file version's checksum is checked the first time
//! a connection reads it, and damage replaces the index with an empty one.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::index::{CheckOutcome, Index};
use support::index::{
    branch, folder, generation, index, is_rebuilt, open, raw, rebuild_often, settled,
};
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
        ("defs", "ALTER TABLE defs DROP COLUMN generated_members"),
    ] {
        let at = indexed(&format!("index-damage-columns-{name}"));
        raw(&at).execute(change, []).unwrap();
        let before = generation(&at);
        let mut idx = settled(|| Index::open(&at)).unwrap();
        rebuilt_once(&at, &mut idx, before);
    }
}

/// The fixture's repository and index folder, for the screens' narrow read of definition rows.
fn screened(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = init(name);
    write(
        &dir,
        "a.toy",
        "type t:Alpha Alpha pub 3\nfn t:Alpha#run run pub 3 run() parent=t:Alpha\n",
    );
    write(&dir, "b.toy", "type t:Beta Beta pub 1\n");
    commit_all(&dir, "base");
    let at = folder(name);
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    (dir, at)
}

/// The Unassigned screen, which orders `a.toy` and `b.toy` by a narrow read of their rows and
/// then loads both, with a fresh query cache on `idx`'s connection.
fn unassigned_screen(
    dir: &std::path::Path,
    idx: &mut Index,
) -> Result<arch_core::query::GroupScreen, arch_core::index::IndexError> {
    let handle = open(dir);
    let mut cache = arch_core::query::QueryCache::new();
    arch_core::query::Query::new(idx, &handle, &mut cache)
        .group(&branch("main"), arch_core::query::UNASSIGNED, None, None)
        .map_err(|e| match e {
            arch_core::query::QueryError::Index(e) => e,
            other => panic!("{other:?}"),
        })
}

/// On a connection that has already checked both files (so their checksum is not computed
/// again), a kind that no longer matches the summary counts is caught by the narrow read.
#[test]
fn type_rows_that_disagree_with_the_summary_are_damage() {
    let (dir, at) = screened("index-damage-narrow-counts");
    let mut idx = Index::open(&at).unwrap();
    assert_eq!(unassigned_screen(&dir, &mut idx).unwrap().boxes.len(), 2);
    raw(&at)
        .execute("UPDATE defs SET kind = 0 WHERE id = 't:Alpha#run'", [])
        .unwrap();
    let before = generation(&at);
    let first = settled(|| unassigned_screen(&dir, &mut idx));
    assert!(is_rebuilt(&first), "{first:?}");
    assert_eq!(generation(&at), before + 1);
}

/// A row moved to another parent changes the order, and the file it is in is then shown and
/// loaded whole, whose checksum covers every parent.
#[test]
fn a_reparented_row_in_a_shown_file_is_damage() {
    let (dir, at) = screened("index-damage-narrow-reparented");
    raw(&at)
        .execute(
            "UPDATE defs SET parent_ord = NULL WHERE id = 't:Alpha#run'",
            [],
        )
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let before = generation(&at);
    let first = settled(|| unassigned_screen(&dir, &mut idx));
    assert!(is_rebuilt(&first), "{first:?}");
    assert_eq!(generation(&at), before + 1);
}

/// A parent at or after its child is caught by the narrow read itself, checksum or not.
#[test]
fn a_parent_after_its_child_is_damage() {
    let (dir, at) = screened("index-damage-narrow-parent");
    let mut idx = Index::open(&at).unwrap();
    assert!(unassigned_screen(&dir, &mut idx).is_ok());
    raw(&at)
        .execute(
            "UPDATE defs SET parent_ord = 1 WHERE id = 't:Alpha#run'",
            [],
        )
        .unwrap();
    let before = generation(&at);
    let first = settled(|| unassigned_screen(&dir, &mut idx));
    assert!(is_rebuilt(&first), "{first:?}");
    assert_eq!(generation(&at), before + 1);
}

/// A box in both lists from two different stored files is checked in both: a label changed in
/// the base list's rows alone is damage once its box is shown.
#[test]
fn a_box_in_both_lists_is_checked_in_the_base_list_too() {
    let dir = init("index-damage-narrow-base");
    write(
        &dir,
        "a.toy",
        "type t:Alpha Alpha pub 3\nfn t:Alpha#run run pub 3 run() parent=t:Alpha\n",
    );
    commit_all(&dir, "base");
    support::git(&dir, &["branch", "base"]);
    write(&dir, "a.toy", "type t:Alpha Alpha pub 3\n");
    commit_all(&dir, "main");
    let at = folder("index-damage-narrow-base");
    let mut idx = Index::open(&at).unwrap();
    index(&mut idx, &open(&dir), &branch("main"));
    index(&mut idx, &open(&dir), &branch("base"));
    let screen = |idx: &mut Index| {
        let handle = open(&dir);
        let mut cache = arch_core::query::QueryCache::new();
        arch_core::query::Query::new(idx, &handle, &mut cache)
            .group(
                &branch("main"),
                arch_core::query::UNASSIGNED,
                None,
                Some(&branch("base")),
            )
            .map_err(|e| match e {
                arch_core::query::QueryError::Index(e) => e,
                other => panic!("{other:?}"),
            })
    };
    // Both files are checked on this connection, so their checksums are not computed again.
    assert_eq!(screen(&mut idx).unwrap().boxes.len(), 1);
    raw(&at)
        .execute(
            "UPDATE defs SET label = 'Alphb' WHERE id = 't:Alpha' AND k >> 24 = \
             (SELECT f.blob_id FROM ref_files f JOIN refs r ON r.ref_id = f.ref_id \
              WHERE r.name = 'refs/heads/base' AND f.path = 'a.toy')",
            [],
        )
        .unwrap();
    let before = generation(&at);
    let first = settled(|| screen(&mut idx));
    assert!(is_rebuilt(&first), "{first:?}");
    assert_eq!(generation(&at), before + 1);
}

#[test]
fn a_file_without_call_names_is_damage() {
    // The list of names a file calls is under its checksum, however it was changed.
    for (name, change) in [
        (
            "index-damage-names-lost",
            "UPDATE blobs SET call_names = x''",
        ),
        (
            "index-damage-names-odd",
            "UPDATE blobs SET call_names = x'00'",
        ),
        (
            "index-damage-names-number",
            "UPDATE blobs SET call_names = 5",
        ),
    ] {
        let dir = init(name);
        write(&dir, "a.toy", "fn t:a a pub 2 a()\ncall 0 b 0\n");
        commit_all(&dir, "base");
        let at = folder(name);
        index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
        raw(&at).execute(change, []).unwrap();
        let mut idx = Index::open(&at).unwrap();
        let first = settled(|| idx.file(MAIN, "a.toy"));
        assert!(is_rebuilt(&first), "{name}: {first:?}");
    }
    // A file of this version with no table of names, or no column for them, is not opened.
    for (name, change) in [
        ("index-damage-names-table", "DROP TABLE call_names"),
        (
            "index-damage-names-column",
            "ALTER TABLE blobs DROP COLUMN call_names",
        ),
    ] {
        let at = indexed(name);
        let before = generation(&at);
        raw(&at).execute_batch(change).unwrap();
        let mut idx = settled(|| Index::open(&at)).unwrap();
        rebuilt_once(&at, &mut idx, before);
    }
}

#[test]
fn a_changed_or_missing_row_of_imports_is_damage() {
    let changes = [
        (
            "types",
            "UPDATE links SET types = zeroblob(length(types)) WHERE blob_id = ?1",
        ),
        (
            "types-odd",
            "UPDATE links SET types = zeroblob(13) WHERE blob_id = ?1",
        ),
        (
            "imports",
            "UPDATE links SET imports = zeroblob(8) WHERE blob_id = ?1",
        ),
        (
            "imports-short",
            "UPDATE links SET imports = x'00' WHERE blob_id = ?1",
        ),
        (
            "imports-lost",
            "UPDATE links SET imports = x'' WHERE blob_id = ?1",
        ),
        (
            "imports-text",
            "UPDATE links SET imports = 5 WHERE blob_id = ?1",
        ),
        (
            "packages",
            "UPDATE links SET packages = imports, imports = x'' WHERE blob_id = ?1",
        ),
        (
            "not-told",
            "UPDATE links SET not_told = 1 WHERE blob_id = ?1",
        ),
        (
            "checksum",
            "UPDATE links SET lck = lck + 1 WHERE blob_id = ?1",
        ),
        (
            "other-row",
            "UPDATE links SET (types, imports, packages, not_told, lck) =
             (SELECT types, imports, packages, not_told, lck FROM links WHERE blob_id <> ?1)
             WHERE blob_id = ?1",
        ),
        ("missing", "DELETE FROM links WHERE blob_id = ?1"),
    ];
    for (name, change) in changes {
        // Found when the file is read, and by a check of the whole index.
        for check in [false, true] {
            let at = indexed(&format!("index-damage-links-{name}"));
            let of_a = "SELECT blob_id FROM ref_files WHERE path = 'a.toy'";
            let conn = raw(&at);
            let id: i64 = conn.query_row(of_a, [], |r| r.get(0)).unwrap();
            assert_eq!(conn.execute(change, [id]).unwrap(), 1, "{name}");
            let mut idx = Index::open_with(&at, rebuild_often()).unwrap();
            if check {
                let found = idx.check().unwrap();
                assert!(
                    matches!(&found, CheckOutcome::Rebuilt { damage } if damage.contains("imports") || damage.contains("types")),
                    "{name}: {found:?}"
                );
            } else {
                let first = settled(|| idx.file(MAIN, "a.toy"));
                assert!(is_rebuilt(&first), "{name}: {first:?}");
            }
        }
    }
    // A row for a file that is not stored: only the check looks for one, and the run that would
    // give a new file its id finds it there.
    let at = indexed("index-damage-links-extra");
    let extra =
        "INSERT INTO links SELECT 77, types, imports, packages, not_told, lck FROM links LIMIT 1";
    raw(&at).execute(extra, []).unwrap();
    let found = Index::open_with(&at, rebuild_often())
        .unwrap()
        .check()
        .unwrap();
    assert!(matches!(found, CheckOutcome::Rebuilt { .. }), "{found:?}");
    // A file of this version without the table is not opened.
    let at = indexed("index-damage-links-table");
    let before = generation(&at);
    raw(&at).execute_batch("DROP TABLE links").unwrap();
    let mut idx = settled(|| Index::open_with(&at, rebuild_often())).unwrap();
    rebuilt_once(&at, &mut idx, before);
}

#[test]
fn a_row_of_imports_for_a_file_not_stored_yet_is_damage() {
    let name = "index-damage-links-early";
    let dir = init(name);
    write(&dir, "a.toy", "type t:A A pub 1\n");
    commit_all(&dir, "base");
    let at = folder(name);
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    let next = "INSERT INTO links SELECT s.seq + 1, types, imports, packages, not_told, lck
                FROM links, sqlite_sequence s WHERE s.name = 'blobs'";
    raw(&at).execute(next, []).unwrap();
    write(&dir, "a.toy", "type t:B B pub 1\n");
    commit_all(&dir, "change");
    // The run rebuilds the index and goes on, rather than fail each time.
    let mut idx = Index::open(&at).unwrap();
    assert!(index(&mut idx, &open(&dir), &branch("main")).rebuilt);
    assert_eq!(idx.symbol_by_id(MAIN, "t:B", 9).unwrap().len(), 1);
}
