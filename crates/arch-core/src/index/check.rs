//! Checking the whole index: SQLite's integrity check and the text-search table's own, under
//! the indexing lock held shared, so no indexing checkpoint ever runs beside the check's read.

use rusqlite::{Connection, TransactionBehavior};

use super::call_names::CallNames;
use super::encode::Bad;
use super::generations::{lock_indexing, lock_indexing_shared};
use super::links;
use super::{CheckOutcome, Index, IndexError, MOVED, REMOVED, Refresh};

/// How many times the text-search check tries for SQLite's write lock.
const FTS_ATTEMPTS: usize = 2;

/// SQLite's primary code `SQLITE_BUSY`.
const BUSY: i32 = 5;

/// The number of some (name, file) pairs and a sum over them that does not depend on their
/// order.
#[derive(Default, PartialEq, Eq)]
struct Digest(u64, u64);

impl Digest {
    fn add(&mut self, h: i64, blob_id: i64) {
        let pair = [h.to_le_bytes(), blob_id.to_le_bytes()].concat();
        self.0 += 1;
        self.1 = self.1.wrapping_add(xxhash_rust::xxh3::xxh3_64(&pair));
    }
}

/// The rows of the table of names.
fn rows_digest(conn: &Connection) -> Result<Digest, IndexError> {
    let mut out = Digest::default();
    let mut stmt = conn.prepare("SELECT h, blob_id FROM call_names")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        out.add(
            row.get(0).map_err(super::typed)?,
            row.get(1).map_err(super::typed)?,
        );
    }
    Ok(out)
}

/// The rows that table should have, from the stored files' own lists.
fn lists_digest(conn: &Connection) -> Result<Digest, IndexError> {
    let mut out = Digest::default();
    let mut stmt = conn.prepare("SELECT blob_id, call_names FROM blobs")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let blob_id: i64 = row.get(0).map_err(super::typed)?;
        let list: Vec<u8> = row.get(1).map_err(super::typed)?;
        let names = CallNames::decode(&list).map_err(|Bad(what)| IndexError::Damaged {
            message: format!("stored file {blob_id}: {what}"),
        })?;
        for &h in names.rows() {
            out.add(h, blob_id);
        }
    }
    Ok(out)
}

impl Index {
    /// Checks the whole index: SQLite's `integrity_check`, then that the table of
    /// names holds just what each stored file calls and the table of imports one sound row for
    /// each, then the text-search table's own
    /// integrity check. Blocks for as long as both take (seconds for a large index), so run it
    /// on a thread of its own, with its own `Index`, once the start-up indexing is done.
    ///
    /// It holds the repository's indexing lock shared throughout: checks in several processes
    /// run side by side, an indexing run that starts meanwhile waits for it (and says
    /// [`Phase::Waiting`](super::Phase::Waiting)), and a check waits for a running index to end.
    /// So no indexing checkpoint is ever held back by the check's read.
    ///
    /// The text-search check needs SQLite's write lock; when another connection holds it past
    /// the busy timeout twice, that check is skipped ([`CheckOutcome::FtsCheckSkipped`]), which
    /// is not damage. A failed check is looked at again under the exclusive lock and, if it
    /// still fails, the index is rebuilt, empty ([`CheckOutcome::Rebuilt`]): index the sources
    /// again. [`IndexError::Damaged`] means the check failed but this process rebuilt the
    /// index within the hour, and [`IndexError::Rebuilt`] that another process replaced it.
    pub fn check(&mut self) -> Result<CheckOutcome, IndexError> {
        if let Some(damage) = self.unreported.take() {
            return Err(IndexError::Rebuilt { damage });
        }
        let shared = lock_indexing_shared(&self.dir, &self.folder)?;
        let found = match self.refresh() {
            Ok(Refresh::Same) => self.check_once(),
            Ok(Refresh::Moved) => {
                return Err(IndexError::Rebuilt {
                    damage: MOVED.to_owned(),
                });
            }
            Ok(Refresh::Gone) => Err(IndexError::Damaged {
                message: REMOVED.to_owned(),
            }),
            Err(e) => Err(e),
        };
        drop(shared);
        let damage = match found {
            Ok(outcome) => return Ok(outcome),
            Err(e) => self.damage(&e).ok_or(e)?,
        };
        // Look again, alone: another process may have rebuilt the index meanwhile.
        let lock = lock_indexing(&self.dir, &self.folder, None)?;
        let again = match self.refresh_held(&lock) {
            Ok(true) => return Err(IndexError::Rebuilt { damage }),
            Ok(false) => self.check_once(),
            Err(e) => Err(e),
        };
        match again {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                let damage = self.damage(&e).ok_or(e)?;
                self.rebuild(&lock, &damage)?;
                self.unreported = None;
                Ok(CheckOutcome::Rebuilt { damage })
            }
        }
    }

    /// Both checks on the open generation, each in its own transaction. Damage is an error.
    fn check_once(&mut self) -> Result<CheckOutcome, IndexError> {
        let pause = self.options.check_pause;
        let conn = &mut self.live.conn;
        {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            // Start the read, so a pause for tests is spent inside it.
            tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| {
                r.get::<_, i64>(0)
            })?;
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
            let rows: Vec<String> = tx
                .prepare("PRAGMA integrity_check")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()
                .map_err(super::typed)?;
            // The rows of `call_names` have no checksum, and a missing one would hide a caller.
            let (rows_sum, lists_sum) = (rows_digest(&tx)?, lists_digest(&tx)?);
            let links = links::check_all(&tx);
            tx.commit()?;
            if rows != ["ok"] {
                let found: Vec<String> = rows.into_iter().take(3).collect();
                return Err(IndexError::Damaged {
                    message: format!("SQLite's integrity check: {}", found.join("; ")),
                });
            }
            links?;
            if rows_sum != lists_sum {
                return Err(IndexError::Damaged {
                    message: "the table of names does not hold what the stored files call"
                        .to_owned(),
                });
            }
        }
        // A write: its own transaction, so a read never has to become one.
        let mut busy = String::new();
        for _ in 0..FTS_ATTEMPTS {
            let attempt = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .and_then(|tx| {
                    tx.execute("INSERT INTO fts(fts) VALUES('integrity-check')", [])?;
                    tx.commit()
                });
            match attempt {
                Ok(()) => return Ok(CheckOutcome::Clean),
                Err(rusqlite::Error::SqliteFailure(e, message))
                    if i32::from(e.extended_code) & 0xff == BUSY =>
                {
                    busy = message.unwrap_or_else(|| e.to_string());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(CheckOutcome::FtsCheckSkipped {
            reason: format!("another connection held SQLite's write lock: {busy}"),
        })
    }
}
