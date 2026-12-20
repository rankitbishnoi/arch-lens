//! Which errors are damage, from real triggers: damage replaces the index, every other error
//! is reported and leaves it where it is.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::path::{Path, PathBuf};

use arch_core::index::{CheckOutcome, Index, IndexError};
use support::index::{
    branch, checkpoint, edit_bytes, folder, generation, index, live_file, open, raw, settled,
};
use support::{commit_all, init, write};

const MAIN: &str = "refs/heads/main";

fn indexed(name: &str) -> PathBuf {
    let dir = init(name);
    write(&dir, "a.toy", "type t:Alpha Alpha pub 1\n");
    for i in 0..60 {
        write(
            &dir,
            &format!("m/f{i:02}.toy"),
            format!("type t:m.Item{i:02} Item{i:02} pub 1\n"),
        );
    }
    commit_all(&dir, "base");
    let at = folder(name);
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    checkpoint(&at);
    at
}

/// The damage a rebuild reports.
fn rebuilt_for<T: std::fmt::Debug>(result: Result<T, IndexError>) -> String {
    match result {
        Err(IndexError::Rebuilt { damage }) => damage,
        other => panic!("not rebuilt: {other:?}"),
    }
}

/// What opening finds, while a run holds the repository so it is returned, not rebuilt; then
/// asserts that opening once the run is over rebuilds.
fn found_at_open(at: &Path) -> String {
    let held = std::fs::File::options()
        .read(true)
        .write(true)
        .open(at.join("index-v2.indexing.lock"))
        .unwrap();
    held.lock().unwrap();
    let damage = match Index::open(at) {
        Err(IndexError::RebuildWaiting { damage }) => damage,
        other => panic!("{other:?}"),
    };
    drop(held);
    assert_eq!(settled(|| Index::open(at)).unwrap().generation(), 2);
    damage
}

#[test]
fn corrupt_from_truncation_is_damage() {
    let at = indexed("index-classify-corrupt");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(live_file(&at))
        .unwrap();
    let len = file.metadata().unwrap().len();
    file.set_len(len / 2).unwrap();
    let damage = found_at_open(&at);
    assert!(damage.contains("(code 11)"), "{damage}");
}

#[test]
fn corrupt_vtab_from_fts_damage_is_damage() {
    let at = indexed("index-classify-vtab");
    raw(&at)
        .execute(
            "UPDATE fts_data SET block = zeroblob(length(block)) WHERE id NOT IN (1, 10)",
            [],
        )
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let damage = rebuilt_for(settled(|| idx.search(MAIN, "item")));
    assert!(damage.contains("(code 267)"), "{damage}");
    assert_eq!(generation(&at), 2);
}

#[test]
fn notadb_from_the_header_is_damage() {
    let at = indexed("index-classify-notadb");
    let file = live_file(&at);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[..16].fill(0);
    std::fs::write(&file, bytes).unwrap();
    let damage = found_at_open(&at);
    assert!(damage.contains("(code 26)"), "{damage}");
}

#[test]
fn checksum_failure_is_damage() {
    let at = indexed("index-classify-checksum");
    raw(&at)
        .execute("UPDATE defs SET label = 'Alphx' WHERE id = 't:Alpha'", [])
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let damage = rebuilt_for(settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10)));
    assert!(damage.contains("checksum"), "{damage}");
    assert_eq!(generation(&at), 2);
}

#[test]
fn failed_check_is_damage() {
    let at = indexed("index-classify-check");
    edit_bytes(&at, "defs_label", b"Item07", b"Item0x");
    let mut idx = Index::open(&at).unwrap();
    match idx.check().unwrap() {
        CheckOutcome::Rebuilt { damage } => assert!(damage.contains("integrity"), "{damage}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_list_row_of_the_wrong_type_is_damage() {
    let at = indexed("index-classify-type");
    // A path's stored file as text: only a damaged file can hold that.
    raw(&at)
        .execute(
            "UPDATE ref_files SET blob_id = 'x' WHERE path = 'a.toy'",
            [],
        )
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let damage = rebuilt_for(settled(|| idx.file(MAIN, "a.toy")));
    assert!(damage.contains("wrong type"), "{damage}");
    assert_eq!(generation(&at), 2);
}

#[test]
fn busy_is_reported() {
    let at = indexed("index-classify-busy");
    let mut idx = Index::open(&at).unwrap();
    // Another connection holds SQLite's write lock until the write has returned.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let writer_at = at.clone();
    let writer = std::thread::spawn(move || {
        let conn = raw(&writer_at);
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        // Bounded, so a call that never gives up fails the test rather than hanging it.
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(120));
        conn.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().unwrap();
    // A write waits 5 s for SQLite's write lock, then gives up.
    let dropped = idx.drop_list(MAIN);
    release_tx.send(()).unwrap();
    match dropped {
        Err(IndexError::Database { code: Some(c), .. }) => assert_eq!(c & 0xff, 5),
        other => panic!("{other:?}"),
    }
    assert_eq!(generation(&at), 1);
    writer.join().unwrap();
    assert!(idx.drop_list(MAIN).unwrap());
}

/// Whether this process runs as root, which may write to any file: a file it creates is
/// owned by its effective user.
#[cfg(unix)]
fn running_as_root(at: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let probe = at.join("owner-probe");
    std::fs::write(&probe, b"").unwrap();
    let root = std::fs::metadata(&probe).unwrap().uid() == 0;
    std::fs::remove_file(&probe).unwrap();
    root
}

#[cfg(unix)]
#[test]
fn read_only_is_reported() {
    use std::os::unix::fs::PermissionsExt as _;
    let at = indexed("index-classify-read-only");
    assert!(
        !running_as_root(&at),
        "root may write to a read-only file; run the tests as another user"
    );
    let file = live_file(&at);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    // SQLite opens it for reading only; the first write is refused.
    let written = Index::open(&at).and_then(|mut idx| idx.drop_list(MAIN));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    match written {
        Err(IndexError::Database { code: Some(c), .. }) => assert_eq!(c & 0xff, 8),
        other => panic!("{other:?}"),
    }
    assert_eq!(generation(&at), 1);
    assert!(live_file(&at).exists());
}

#[test]
fn tables_gone_under_an_open_connection_are_damage() {
    let at = indexed("index-classify-no-tables");
    let mut idx = Index::open(&at).unwrap();
    assert_eq!(idx.symbol_by_id(MAIN, "t:Alpha", 10).unwrap().len(), 1);
    // Every table goes while the `Index` has the file open: its next query gets SQLite's
    // "no such table", a plain error, which is damage only because the file, opened afresh,
    // has no index tables.
    raw(&at)
        .execute_batch(
            "DROP TABLE fts; DROP TABLE ref_files; DROP TABLE refs; DROP TABLE defs;
             DROP TABLE blobs; DROP TABLE meta;",
        )
        .unwrap();
    let damage = rebuilt_for(settled(|| idx.symbol_by_id(MAIN, "t:Alpha", 10)));
    assert!(damage.contains("no such table"), "{damage}");
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_schema_row_of_the_wrong_type_is_damage() {
    let at = indexed("index-classify-schema-type");
    raw(&at)
        .execute("UPDATE meta SET value = x'31' WHERE key = 'schema'", [])
        .unwrap();
    let damage = found_at_open(&at);
    assert!(damage.contains("wrong type"), "{damage}");
}
