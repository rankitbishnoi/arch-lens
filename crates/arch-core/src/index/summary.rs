//! Summaries of a file list: each file's type and callable counts and namespace, read from its
//! stored file's row alone, without its definition rows.
//!
//! The summary columns have a checksum of their own, checked on every read here, since the main
//! checksum covers the definition rows and is checked only when a whole file is loaded.

use rusqlite::{Connection, params};

use super::schema::MAX_DEFINITIONS;
use super::store::{Counts, MAX_BLOB_ID, summary_checksum};
use super::{IndexError, lists};

/// One file of a list, summarised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileSummary {
    /// The repository-relative path.
    pub(crate) path: String,
    /// The stored file's row.
    pub(crate) blob_id: i64,
    /// How many of its definitions are types.
    pub(crate) types: u32,
    /// How many are callables.
    pub(crate) callables: u32,
    /// The namespace it declares, if any.
    pub(crate) namespace: Option<String>,
}

fn damaged(message: String) -> IndexError {
    IndexError::Damaged { message }
}

fn count(value: i64, blob_id: i64) -> Result<u32, IndexError> {
    u32::try_from(value)
        .ok()
        .filter(|&n| (n as usize) < MAX_DEFINITIONS)
        .ok_or_else(|| damaged(format!("stored file {blob_id}: a count is out of range")))
}

/// Calls `each` with every file of list `name`, in path order, inside the caller's read
/// transaction. Returns `false`, calling nothing, when the list is not stored. A file whose
/// stored row is missing, or whose summary does not match its checksum, is
/// [`IndexError::Damaged`].
pub(crate) fn list_files(
    conn: &Connection,
    name: &str,
    each: &mut dyn FnMut(FileSummary) -> Result<(), IndexError>,
) -> Result<bool, IndexError> {
    let Some(ref_id) = lists::find(conn, name)? else {
        return Ok(false);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT f.path, f.blob_id, b.hash, b.types, b.callables, b.namespace, b.sck
         FROM ref_files f LEFT JOIN blobs b ON b.blob_id = f.blob_id
         WHERE f.ref_id = ?1 ORDER BY f.path",
    )?;
    let mut rows = stmt.query(params![ref_id])?;
    while let Some(r) = rows.next()? {
        let path: String = r.get(0).map_err(super::typed)?;
        let blob_id: i64 = r.get(1).map_err(super::typed)?;
        // Whoever reads this file's definitions computes their keys from it.
        if !(0..MAX_BLOB_ID).contains(&blob_id) {
            return Err(damaged(format!(
                "a list points at stored file {blob_id}, whose id is out of range"
            )));
        }
        let Some(hash) = r.get::<_, Option<Vec<u8>>>(2).map_err(super::typed)? else {
            return Err(damaged(format!(
                "a list points at stored file {blob_id}, which is missing"
            )));
        };
        let types: i64 = r.get(3).map_err(super::typed)?;
        let callables: i64 = r.get(4).map_err(super::typed)?;
        let namespace: Option<String> = r.get(5).map_err(super::typed)?;
        let sck: i64 = r.get(6).map_err(super::typed)?;
        let counts = Counts {
            types,
            callables,
            namespace: namespace.as_deref(),
        };
        if summary_checksum(&hash, counts) != sck {
            return Err(damaged(format!(
                "stored file {blob_id}: the summary checksum does not match"
            )));
        }
        each(FileSummary {
            path,
            blob_id,
            types: count(types, blob_id)?,
            callables: count(callables, blob_id)?,
            namespace,
        })?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{Definition, DefinitionKind, FileExtraction, PackError, Visibility};
    use crate::index::call_names::CallNames;
    use crate::index::store::{self, BlobKey};

    fn scratch(name: &str) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!(
            "arch-core-index-summary-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let conn = super::super::schema::open(&dir.join("t.sqlite"), true).unwrap();
        (dir, conn)
    }

    fn def(id: &str, kind: DefinitionKind) -> Definition {
        Definition::new(id, kind, "k", id, 0..1, id, Visibility::Public)
    }

    /// Stores two extractions and a failed file, and lists them as `refs/heads/main` with the
    /// paths out of order.
    fn listed(conn: &Connection) -> (i64, i64, i64) {
        let key = |n: u8| [n; 20];
        let (ka, kb, kc) = (key(1), key(2), key(3));
        let blob = |hash| BlobKey {
            hash,
            pack: "toy",
            pack_version: 1,
            format_version: 1,
        };
        let mut a = FileExtraction::new().with_namespace("acme");
        a.definitions.push(def("t:A", DefinitionKind::Type));
        a.definitions.push(def("t:A#m", DefinitionKind::Callable));
        a.definitions.push(def("t:A#n", DefinitionKind::Callable));
        let mut b = FileExtraction::new();
        b.definitions.push(def("t:B", DefinitionKind::Type));
        let a = store::insert(conn, blob(&ka), Ok(&a), &CallNames::default()).unwrap();
        let b = store::insert(conn, blob(&kb), Ok(&b), &CallNames::default()).unwrap();
        let c = store::insert(
            conn,
            blob(&kc),
            Err(&PackError::new("boom")),
            &CallNames::default(),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO refs(ref_id, name, indexed_at, version) VALUES(1, 'refs/heads/main', 0, 5)",
            [],
        )
        .unwrap();
        for (path, id) in [("z/c.toy", c), ("a.toy", a), ("m/b.toy", b)] {
            conn.execute(
                "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(1, ?1, ?2)",
                params![path, id],
            )
            .unwrap();
        }
        (a, b, c)
    }

    fn all(conn: &Connection, name: &str) -> Result<Option<Vec<FileSummary>>, IndexError> {
        let mut out = Vec::new();
        let found = list_files(conn, name, &mut |f| {
            out.push(f);
            Ok(())
        })?;
        Ok(found.then_some(out))
    }

    #[test]
    fn each_file_in_path_order_with_its_counts() {
        let (dir, conn) = scratch("order");
        let (a, b, c) = listed(&conn);
        let summary = |path: &str, blob_id, types, callables, ns: Option<&str>| FileSummary {
            path: path.to_owned(),
            blob_id,
            types,
            callables,
            namespace: ns.map(str::to_owned),
        };
        assert_eq!(
            all(&conn, "refs/heads/main").unwrap().unwrap(),
            [
                summary("a.toy", a, 1, 2, Some("acme")),
                summary("m/b.toy", b, 1, 0, None),
                summary("z/c.toy", c, 0, 0, None),
            ]
        );
        assert_eq!(
            lists::state(&conn, "refs/heads/main").unwrap(),
            Some(lists::ListState {
                version: 5,
                commit: None
            })
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_list_that_is_not_stored_is_none() {
        let (dir, conn) = scratch("none");
        listed(&conn);
        assert_eq!(all(&conn, "refs/heads/other").unwrap(), None);
        assert_eq!(lists::state(&conn, "refs/heads/other").unwrap(), None);
        // Lists being written or deleted are not found either.
        conn.execute("UPDATE refs SET name = 'staging:1'", [])
            .unwrap();
        assert_eq!(all(&conn, "staging:1").unwrap(), None);
        assert_eq!(lists::state(&conn, "staging:1").unwrap(), None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_summary_column_is_damage() {
        for (what, change) in [
            (
                "types",
                "UPDATE blobs SET types = types + 1 WHERE blob_id = ?1",
            ),
            (
                "callables",
                "UPDATE blobs SET callables = 0 WHERE blob_id = ?1",
            ),
            (
                "namespace",
                "UPDATE blobs SET namespace = 'acmf' WHERE blob_id = ?1",
            ),
            (
                "no namespace",
                "UPDATE blobs SET namespace = NULL WHERE blob_id = ?1",
            ),
            (
                "hash",
                "UPDATE blobs SET hash = zeroblob(20) WHERE blob_id = ?1",
            ),
            (
                "checksum",
                "UPDATE blobs SET sck = sck + 1 WHERE blob_id = ?1",
            ),
        ] {
            let (dir, conn) = scratch("changed");
            let (a, _, _) = listed(&conn);
            conn.execute(change, [a]).unwrap();
            let result = all(&conn, "refs/heads/main");
            assert!(
                matches!(&result, Err(IndexError::Damaged { message }) if message.contains("summary checksum")),
                "{what}: {result:?}"
            );
            drop(conn);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_count_out_of_range_is_damage_even_under_a_matching_checksum() {
        for (types, callables) in [(-1, 2), (1, MAX_DEFINITIONS as i64)] {
            let (dir, conn) = scratch("range");
            let (a, _, _) = listed(&conn);
            let hash: Vec<u8> = conn
                .query_row("SELECT hash FROM blobs WHERE blob_id = ?1", [a], |r| {
                    r.get(0)
                })
                .unwrap();
            let counts = Counts {
                types,
                callables,
                namespace: Some("acme"),
            };
            conn.execute(
                "UPDATE blobs SET types = ?1, callables = ?2, sck = ?3 WHERE blob_id = ?4",
                params![types, callables, summary_checksum(&hash, counts), a],
            )
            .unwrap();
            let result = all(&conn, "refs/heads/main");
            assert!(
                matches!(&result, Err(IndexError::Damaged { message }) if message.contains("out of range")),
                "{types} {callables}: {result:?}"
            );
            drop(conn);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_stored_file_id_out_of_range_is_damage() {
        for far in [-1_i64, MAX_BLOB_ID, i64::MAX] {
            let (dir, conn) = scratch("blob-range");
            let (a, _, _) = listed(&conn);
            // The row and the list both moved, so only the range check can tell.
            conn.execute_batch(&format!(
                "UPDATE blobs SET blob_id = {far} WHERE blob_id = {a};
                 UPDATE ref_files SET blob_id = {far} WHERE blob_id = {a};"
            ))
            .unwrap();
            let result = all(&conn, "refs/heads/main");
            assert!(
                matches!(&result, Err(IndexError::Damaged { message }) if message.contains("out of range")),
                "{far}: {result:?}"
            );
            drop(conn);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_missing_stored_file_is_damage() {
        let (dir, conn) = scratch("missing");
        listed(&conn);
        conn.execute(
            "INSERT INTO ref_files(ref_id, path, blob_id) VALUES(1, 'n.toy', 99)",
            [],
        )
        .unwrap();
        let result = all(&conn, "refs/heads/main");
        assert!(
            matches!(&result, Err(IndexError::Damaged { message }) if message.contains("stored file 99, which is missing")),
            "{result:?}"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stop_from_the_caller_ends_the_read() {
        let (dir, conn) = scratch("stop");
        listed(&conn);
        let mut seen = 0;
        let result = list_files(&conn, "refs/heads/main", &mut |_| {
            seen += 1;
            Err(IndexError::Damaged {
                message: "stop".to_owned(),
            })
        });
        assert!(result.is_err());
        assert_eq!(seen, 1);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
