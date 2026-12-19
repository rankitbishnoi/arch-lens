//! The write-ahead-log policy while indexing (decision log O9h): after every commit, a WAL at
//! or over the trigger is checkpointed with TRUNCATE under a short busy timeout; a checkpoint a
//! reader holds back comes back busy, which is counted and tried again after the next commit;
//! and the run ends with one more TRUNCATE whatever the size.

use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};

use super::IndexError;
use super::schema::BUSY_TIMEOUT;

/// What the policy saw during one run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WalStats {
    /// The largest WAL size seen after a commit, in bytes.
    pub(crate) peak_bytes: u64,
    /// Checkpoints run because the WAL reached the trigger.
    pub(crate) trigger_checkpoints: usize,
    /// How many of those came back busy.
    pub(crate) busy_checkpoints: usize,
}

/// The policy for one run on one connection.
pub(crate) struct Wal {
    file: PathBuf,
    trigger: u64,
    busy_timeout: Duration,
    pub(crate) stats: WalStats,
}

/// Puts the connection's usual busy timeout back however the checkpoint ends.
struct RestoreTimeout<'c>(&'c Connection);

impl Drop for RestoreTimeout<'_> {
    fn drop(&mut self) {
        // Nothing better to do on failure: the next statement keeps the short timeout.
        let _ = self.0.busy_timeout(BUSY_TIMEOUT);
    }
}

impl Wal {
    /// The policy for the database file `database`.
    pub(crate) fn new(database: PathBuf, trigger: u64, busy_timeout: Duration) -> Self {
        let mut file = database.into_os_string();
        file.push("-wal");
        Wal {
            file: PathBuf::from(file),
            trigger,
            busy_timeout,
            stats: WalStats::default(),
        }
    }

    /// The WAL's size now; a missing file is empty.
    fn size(&self) -> u64 {
        std::fs::metadata(&self.file).map_or(0, |m| m.len())
    }

    /// Call after every indexing commit. Only the indexing-lock holder writes, so the size now
    /// is the most the WAL has held since the last checkpoint.
    pub(crate) fn after_commit(&mut self, conn: &Connection) -> Result<(), IndexError> {
        let size = self.size();
        self.stats.peak_bytes = self.stats.peak_bytes.max(size);
        if size >= self.trigger {
            self.stats.trigger_checkpoints += 1;
            if self.truncate(conn)? {
                self.stats.busy_checkpoints += 1;
            }
        }
        Ok(())
    }

    /// Runs `write` in one `BEGIN IMMEDIATE` transaction, commits, and applies the policy.
    pub(crate) fn step<T>(
        &mut self,
        conn: &mut Connection,
        write: impl FnOnce(&Connection) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = write(&tx)?;
        tx.commit()?;
        self.after_commit(conn)?;
        Ok(out)
    }

    /// The last checkpoint of a run. Returns whether it came back busy, which is not an error.
    pub(crate) fn finish(&mut self, conn: &Connection) -> Result<bool, IndexError> {
        self.stats.peak_bytes = self.stats.peak_bytes.max(self.size());
        self.truncate(conn)
    }

    /// One TRUNCATE checkpoint under the short busy timeout. Returns whether a reader held it
    /// back: SQLite reports that in the result's first column, not as an error.
    fn truncate(&self, conn: &Connection) -> Result<bool, IndexError> {
        conn.busy_timeout(self.busy_timeout)?;
        let _restore = RestoreTimeout(conn);
        let (busy, _log, _done): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        Ok(busy != 0)
    }
}
