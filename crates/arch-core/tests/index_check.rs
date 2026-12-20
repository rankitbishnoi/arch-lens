//! The whole-index check: SQLite's integrity check and the text-search table's own, and what
//! a failed one leads to.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::time::Duration;

use arch_core::index::{CheckOutcome, Index};
use support::index::{
    branch, checkpoint, edit_bytes, folder, generation, index, open, raw, settled,
};
use support::{commit_all, init, write};

const MAIN: &str = "refs/heads/main";

/// A repository with two files, indexed into `name`'s folder, with no `Index` left open.
fn indexed(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = init(name);
    write(
        &dir,
        "a.toy",
        "ns acme\ntype t:Alpha Alpha pub 3\nfn t:Alpha#run run pub 3 run() parent=t:Alpha\n",
    );
    write(&dir, "b.toy", "type t:Beta Beta pub 1\n");
    commit_all(&dir, "base");
    let at = folder(name);
    index(&mut Index::open(&at).unwrap(), &open(&dir), &branch("main"));
    (dir, at)
}

#[test]
fn an_intact_index_checks_clean() {
    let (_dir, at) = indexed("index-check-clean");
    let mut idx = Index::open(&at).unwrap();
    assert_eq!(idx.check().unwrap(), CheckOutcome::Clean);
    assert_eq!(generation(&at), 1);
    assert_eq!(idx.symbol_by_id(MAIN, "t:Beta", 10).unwrap().len(), 1);
}

#[test]
fn fts_damage_fails_the_check() {
    let (dir, at) = indexed("index-check-fts");
    // Zero the text-search table's data blocks, leaving its structure record (id 1) and its
    // averages (id 10).
    raw(&at)
        .execute(
            "UPDATE fts_data SET block = zeroblob(length(block)) WHERE id NOT IN (1, 10)",
            [],
        )
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    // Plain queries do not read the text-search table and still answer.
    assert_eq!(idx.symbol_by_id(MAIN, "t:Beta", 10).unwrap().len(), 1);
    let outcome = idx.check().unwrap();
    assert!(
        matches!(outcome, CheckOutcome::Rebuilt { .. }),
        "{outcome:?}"
    );
    assert_eq!(generation(&at), 2);
    assert!(idx.symbol_by_id(MAIN, "t:Beta", 10).unwrap().is_empty());
    index(&mut idx, &open(&dir), &branch("main"));
    assert_eq!(idx.search(MAIN, "beta").unwrap().len(), 1);
    assert_eq!(idx.check().unwrap(), CheckOutcome::Clean);
}

#[test]
fn label_index_damage_fails_the_check() {
    let (_dir, at) = indexed("index-check-label");
    checkpoint(&at);
    // One letter of a key in the label index; the table row keeps its label.
    edit_bytes(&at, "defs_label", b"Beta", b"Betx");
    let mut idx = Index::open(&at).unwrap();
    let outcome = idx.check().unwrap();
    assert!(
        matches!(outcome, CheckOutcome::Rebuilt { .. }),
        "{outcome:?}"
    );
    assert_eq!(generation(&at), 2);
}

#[test]
fn a_busy_fts_check_is_reported_not_rebuilt() {
    let (_dir, at) = indexed("index-check-busy");
    let mut idx = Index::open(&at).unwrap();
    // Another connection holds SQLite's write lock past the busy timeout, twice over.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let writer_at = at.clone();
    let writer = std::thread::spawn(move || {
        let conn = raw(&writer_at);
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_secs(12));
        conn.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().unwrap();
    let outcome = settled(|| idx.check()).unwrap();
    assert!(
        matches!(outcome, CheckOutcome::FtsCheckSkipped { .. }),
        "{outcome:?}"
    );
    assert_eq!(generation(&at), 1, "nothing was rebuilt");
    writer.join().unwrap();
    assert_eq!(idx.check().unwrap(), CheckOutcome::Clean);
}
