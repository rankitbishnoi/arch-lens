use crate::model::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub struct Sqlite {
    c: Connection,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS blobs(blob_id INTEGER PRIMARY KEY, hash TEXT NOT NULL UNIQUE, pack TEXT NOT NULL,
  classes INTEGER NOT NULL, methods INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS defs(k INTEGER PRIMARY KEY, blob_id INTEGER NOT NULL, id TEXT NOT NULL, kind INTEGER NOT NULL,
  label TEXT NOT NULL, parent TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, sig TEXT NOT NULL, body TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS defs_parent ON defs(parent);
CREATE INDEX IF NOT EXISTS defs_label ON defs(label);
CREATE TABLE IF NOT EXISTS ref_files(ref TEXT NOT NULL, path TEXT NOT NULL, blob_id INTEGER NOT NULL,
  PRIMARY KEY(ref, path)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ref_blob ON ref_files(blob_id, ref);
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(tokens, content='', contentless_delete=1);
";

impl Sqlite {
    pub fn open(path: &str, m: &Mode) -> Sqlite {
        let c = Connection::open(path).expect("open");
        c.busy_timeout(std::time::Duration::from_secs(30)).unwrap();
        c.pragma_update(None, "journal_mode", "WAL").unwrap();
        c.pragma_update(None, "synchronous", if m.sync { "FULL" } else { "NORMAL" }).unwrap();
        c.pragma_update(None, "cache_size", -((m.cache_bytes / 1024) as i64)).unwrap();
        c.pragma_update(None, "mmap_size", 0).unwrap();
        // Synced: match redb Immediate (Rust sync_data on macOS issues F_FULLFSYNC).
        // Relaxed: no full flush anywhere, as redb Durability::None never syncs.
        let full = if m.sync { 1 } else { 0 };
        c.pragma_update(None, "fullfsync", full).unwrap();
        c.pragma_update(None, "checkpoint_fullfsync", full).unwrap();
        c.execute_batch(SCHEMA).expect("schema (FTS5 must be compiled in)");
        Sqlite { c }
    }
}

fn ids(stmt: &mut rusqlite::Statement, p: impl rusqlite::Params) -> Vec<String> {
    stmt.query_map(p, |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
}

impl Store for Sqlite {
    fn name(&self) -> &'static str {
        "sqlite"
    }

    fn write_batch(&mut self, blobs: &[Blob], refs: &[(String, String, String)]) {
        // BEGIN IMMEDIATE: a deferred read-then-write gets SQLITE_BUSY at once beside another writer.
        let tx = self.c.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        {
            let mut find = tx.prepare_cached("SELECT blob_id FROM blobs WHERE hash=?1").unwrap();
            let mut ins_blob = tx
                .prepare_cached("INSERT INTO blobs(hash,pack,classes,methods) VALUES(?1,?2,?3,?4)")
                .unwrap();
            let mut ins_def = tx
                .prepare_cached("INSERT INTO defs VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)")
                .unwrap();
            let mut ins_fts = tx.prepare_cached("INSERT INTO fts(rowid,tokens) VALUES(?1,?2)").unwrap();
            for b in blobs {
                if find.query_row([&b.hash], |_| Ok(())).optional().unwrap().is_some() {
                    continue;
                }
                let classes = b.defs.iter().filter(|d| d.kind == 1).count() as i64;
                ins_blob.execute(params![b.hash, PACK, classes, b.defs.len() as i64 - classes]).unwrap();
                let bid = tx.last_insert_rowid();
                for (i, d) in b.defs.iter().enumerate() {
                    let k = (bid << 8) | i as i64;
                    ins_def
                        .execute(params![k, bid, d.id, d.kind, d.label, d.parent, d.start, d.end, d.sig, d.body])
                        .unwrap();
                    ins_fts.execute(params![k, def_tokens(d).join(" ")]).unwrap();
                }
            }
            let mut ins_ref = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO ref_files(ref,path,blob_id) SELECT ?1,?2,blob_id FROM blobs WHERE hash=?3",
                )
                .unwrap();
            for (r, p, h) in refs {
                assert_eq!(ins_ref.execute(params![r, p, h]).unwrap(), 1, "ref entry to unknown blob");
            }
        }
        tx.commit().unwrap();
    }

    fn copy_ref(&mut self, from: &str, to: &str) {
        // BEGIN IMMEDIATE: a deferred read-then-write gets SQLITE_BUSY at once beside another writer.
        let tx = self.c.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        tx.execute("INSERT OR REPLACE INTO ref_files SELECT ?2,path,blob_id FROM ref_files WHERE ref=?1", [from, to])
            .unwrap();
        tx.commit().unwrap();
    }

    fn flush(&mut self) {}

    fn delete_ref(&mut self, r: &str) -> u64 {
        // BEGIN IMMEDIATE: a deferred read-then-write gets SQLITE_BUSY at once beside another writer.
        let tx = self.c.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS gone(blob_id INTEGER PRIMARY KEY); DELETE FROM gone;")
            .unwrap();
        tx.execute(
            "INSERT INTO gone SELECT DISTINCT a.blob_id FROM ref_files a WHERE a.ref=?1
             AND NOT EXISTS (SELECT 1 FROM ref_files o WHERE o.blob_id=a.blob_id AND o.ref<>?1)",
            [r],
        )
        .unwrap();
        tx.execute("DELETE FROM ref_files WHERE ref=?1", [r]).unwrap();
        tx.execute_batch(
            "DELETE FROM fts WHERE rowid IN (SELECT k FROM defs WHERE blob_id IN (SELECT blob_id FROM gone));
             DELETE FROM defs WHERE blob_id IN (SELECT blob_id FROM gone);
             DELETE FROM blobs WHERE blob_id IN (SELECT blob_id FROM gone);",
        )
        .unwrap();
        let n: i64 = tx.query_row("SELECT count(*) FROM gone", [], |r| r.get(0)).unwrap();
        let n = n as u64;
        tx.commit().unwrap();
        n
    }

    fn reclaim(&mut self) {
        self.c.execute_batch("INSERT INTO fts(fts) VALUES('optimize'); VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    fn integrity(&mut self) -> Result<(), String> {
        let r: String = self.c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        if r != "ok" {
            return Err(r);
        }
        self.c
            .execute("INSERT INTO fts(fts, rank) VALUES('integrity-check', 0)", [])
            .map_err(|e| format!("fts: {e}"))?;
        Ok(())
    }

    fn blob_count(&self) -> u64 {
        self.c.query_row("SELECT count(*) FROM blobs", [], |r| r.get::<_, i64>(0)).unwrap() as u64
    }

    fn summary(&self, r: &str, prefix: &str) -> (u64, u64) {
        let mut s = self
            .c
            .prepare_cached(
                "SELECT coalesce(sum(b.classes),0), coalesce(sum(b.methods),0) FROM ref_files f
                 JOIN blobs b ON b.blob_id=f.blob_id WHERE f.ref=?1 AND f.path>=?2 AND f.path<?3",
            )
            .unwrap();
        let hi = format!("{prefix}\u{10FFFF}");
        s.query_row(params![r, prefix, hi], |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64))).unwrap()
    }

    fn children(&self, r: &str, parent: &str) -> Vec<String> {
        let mut s = self
            .c
            .prepare_cached(
                "SELECT d.id FROM defs d WHERE d.parent=?2
                 AND EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id=d.blob_id AND f.ref=?1) ORDER BY d.id",
            )
            .unwrap();
        ids(&mut s, params![r, parent])
    }

    fn symbol(&self, r: &str, name: &str) -> Vec<String> {
        let mut s = self
            .c
            .prepare_cached(
                "SELECT d.id FROM defs d WHERE d.label=?2
                 AND EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id=d.blob_id AND f.ref=?1) ORDER BY d.id",
            )
            .unwrap();
        ids(&mut s, params![r, name])
    }

    fn search(&self, r: &str, q: &str, prefix: bool) -> Vec<String> {
        let mut s = self
            .c
            .prepare_cached(
                "SELECT d.id FROM fts JOIN defs d ON d.k=fts.rowid WHERE fts MATCH ?2
                 AND EXISTS (SELECT 1 FROM ref_files f WHERE f.blob_id=d.blob_id AND f.ref=?1)
                 ORDER BY d.id LIMIT 50",
            )
            .unwrap();
        let m = if prefix { format!("\"{q}\"*") } else { format!("\"{q}\"") };
        ids(&mut s, params![r, m])
    }
}

/// Library behaviours the page states, run rather than cited.
pub fn claims(path: &str) {
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{s}"));
    }
    drop(Sqlite::open(path, &Mode { sync: false, multi: true, cache_bytes: 8 << 20 }));
    let exe = std::env::current_exe().unwrap();
    // another process holds a write transaction for 2 s
    let mut hold = std::process::Command::new(exe).args(["claims-child", path]).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(400));
    let c = Connection::open(path).unwrap();
    c.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    // deferred: read first, then try to write
    let t = std::time::Instant::now();
    let r = (|| -> rusqlite::Result<()> {
        let tx = c.unchecked_transaction()?;
        let _: i64 = tx.query_row("SELECT count(*) FROM blobs", [], |r| r.get(0))?;
        tx.execute("INSERT INTO blobs(hash,pack,classes,methods) VALUES('deferred','x',0,0)", [])?;
        tx.commit()
    })();
    println!("claims store=sqlite deferred_read_then_write={:?} after_ms={}", r.err().map(|e| e.to_string()), t.elapsed().as_millis());
    let t = std::time::Instant::now();
    let r = (|| -> rusqlite::Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(&c, TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO blobs(hash,pack,classes,methods) VALUES('immediate','x',0,0)", [])?;
        tx.commit()
    })();
    println!("claims store=sqlite immediate_write={} after_ms={}", r.map(|_| "committed".to_string()).unwrap_or_else(|e| e.to_string()), t.elapsed().as_millis());
    hold.wait().unwrap();
}
pub fn claims_child(path: &str) {
    let mut c = Connection::open(path).unwrap();
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
    tx.execute("INSERT INTO blobs(hash,pack,classes,methods) VALUES('holder','x',0,0)", []).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    tx.commit().unwrap();
}
