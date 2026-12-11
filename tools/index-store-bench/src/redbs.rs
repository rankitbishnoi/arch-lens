use crate::model::*;
use redb::{
    Builder, CompactionMode, ConcurrencyMode, Database, Durability, MultimapTableDefinition, ReadableDatabase,
    ReadableMultimapTable, ReadableTable, ReadableTableMetadata, TableDefinition,
};

// blob hash -> blob id
const BLOBS: TableDefinition<&str, u64> = TableDefinition::new("blobs");
// blob id -> (hash, pack, classes, methods)
const BLOB_META: TableDefinition<u64, (&str, &str, u32, u32)> = TableDefinition::new("blob_meta");
// def key (blob << 8 | ord) -> encoded def
const DEFS: TableDefinition<u64, &[u8]> = TableDefinition::new("defs");
const CHILDREN: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("children");
const SYMBOLS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("symbols");
const TOKENS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("tokens");
// (ref, path) -> blob id
const REF_FILES: TableDefinition<(&str, &str), u64> = TableDefinition::new("ref_files");
// (blob id, ref) -> ()  : "is this blob in that ref", and "which refs use this blob"
const BLOB_REFS: TableDefinition<(u64, &str), ()> = TableDefinition::new("blob_refs");
const META: TableDefinition<&str, u64> = TableDefinition::new("meta");

pub struct Redb {
    db: Database,
    sync: bool,
    multi: bool,
}

fn enc(d: &Def) -> Vec<u8> {
    let mut v = Vec::with_capacity(256);
    v.push(d.kind);
    v.extend_from_slice(&d.start.to_le_bytes());
    v.extend_from_slice(&d.end.to_le_bytes());
    for s in [&d.id, &d.label, &d.parent, &d.sig, &d.body] {
        v.extend_from_slice(&(s.len() as u16).to_le_bytes());
        v.extend_from_slice(s.as_bytes());
    }
    v
}
fn dec(b: &[u8]) -> Def {
    let mut p = 9;
    let mut s = || {
        let n = u16::from_le_bytes([b[p], b[p + 1]]) as usize;
        let r = String::from_utf8(b[p + 2..p + 2 + n].to_vec()).unwrap();
        p += 2 + n;
        r
    };
    let (id, label, parent, sig, body) = (s(), s(), s(), s(), s());
    Def {
        kind: b[0],
        start: u32::from_le_bytes(b[1..5].try_into().unwrap()),
        end: u32::from_le_bytes(b[5..9].try_into().unwrap()),
        id,
        label,
        parent,
        sig,
        body,
    }
}
/// Decode only the id (first string) of an encoded def.
fn dec_id(b: &[u8]) -> String {
    let n = u16::from_le_bytes([b[9], b[10]]) as usize;
    String::from_utf8(b[11..11 + n].to_vec()).unwrap()
}

impl Redb {
    pub fn open(path: &str, m: &Mode) -> Redb {
        let mut b = Builder::new();
        b.set_cache_size(m.cache_bytes);
        if m.multi {
            b.set_concurrency_mode(ConcurrencyMode::MultiWriter);
        }
        let db = b.create(path).expect("open redb");
        let r = Redb { db, sync: m.sync, multi: m.multi };
        // An existing index opens with no write: readers must not commit on open.
        let exists = r.db.begin_read().unwrap().open_table(META).is_ok();
        if exists {
            return r;
        }
        let mut w = r.db.begin_write().unwrap();
        w.set_durability(Durability::Immediate).unwrap();
        {
            w.open_table(BLOBS).unwrap();
            w.open_table(BLOB_META).unwrap();
            w.open_table(DEFS).unwrap();
            w.open_multimap_table(CHILDREN).unwrap();
            w.open_multimap_table(SYMBOLS).unwrap();
            w.open_multimap_table(TOKENS).unwrap();
            w.open_table(REF_FILES).unwrap();
            w.open_table(BLOB_REFS).unwrap();
            w.open_table(META).unwrap();
        }
        w.commit().unwrap();
        r
    }

    fn begin(&self) -> redb::WriteTransaction {
        let mut w = self.db.begin_write().unwrap();
        // Durability::None is refused when the file is shared between processes.
        let relaxed = !self.sync && !self.multi;
        w.set_durability(if relaxed { Durability::None } else { Durability::Immediate }).unwrap();
        w
    }

    fn in_ref(t: &impl ReadableTable<(u64, &'static str), ()>, blob: u64, r: &str) -> bool {
        t.get((blob, r)).unwrap().is_some()
    }

    fn ids_in_ref(&self, mm: MultimapTableDefinition<&str, u64>, key: &str, r: &str) -> Vec<String> {
        let rt = self.db.begin_read().unwrap();
        let mm = rt.open_multimap_table(mm).unwrap();
        let br = rt.open_table(BLOB_REFS).unwrap();
        let defs = rt.open_table(DEFS).unwrap();
        let mut out = Vec::new();
        for v in mm.get(key).unwrap() {
            let k = v.unwrap().value();
            if Self::in_ref(&br, k >> 8, r) {
                out.push(dec_id(defs.get(k).unwrap().unwrap().value()));
            }
        }
        out.sort();
        out
    }
}

impl Store for Redb {
    fn name(&self) -> &'static str {
        "redb"
    }

    fn write_batch(&mut self, blobs: &[Blob], refs: &[(String, String, String)]) {
        let w = self.begin();
        {
            let mut bt = w.open_table(BLOBS).unwrap();
            let mut bm = w.open_table(BLOB_META).unwrap();
            let mut dt = w.open_table(DEFS).unwrap();
            let mut ch = w.open_multimap_table(CHILDREN).unwrap();
            let mut sy = w.open_multimap_table(SYMBOLS).unwrap();
            let mut tk = w.open_multimap_table(TOKENS).unwrap();
            let mut rf = w.open_table(REF_FILES).unwrap();
            let mut br = w.open_table(BLOB_REFS).unwrap();
            let mut meta = w.open_table(META).unwrap();
            let mut next = meta.get("next_blob").unwrap().map(|g| g.value()).unwrap_or(1);
            for b in blobs {
                if bt.get(b.hash.as_str()).unwrap().is_some() {
                    continue;
                }
                let bid = next;
                next += 1;
                bt.insert(b.hash.as_str(), bid).unwrap();
                let classes = b.defs.iter().filter(|d| d.kind == 1).count() as u32;
                bm.insert(bid, (b.hash.as_str(), PACK, classes, b.defs.len() as u32 - classes)).unwrap();
                for (i, d) in b.defs.iter().enumerate() {
                    let k = (bid << 8) | i as u64;
                    dt.insert(k, enc(d).as_slice()).unwrap();
                    ch.insert(d.parent.as_str(), k).unwrap();
                    sy.insert(d.label.as_str(), k).unwrap();
                    for t in def_tokens(d) {
                        tk.insert(t.as_str(), k).unwrap();
                    }
                }
            }
            meta.insert("next_blob", next).unwrap();
            for (r, p, h) in refs {
                let bid = bt.get(h.as_str()).unwrap().expect("ref entry to unknown blob").value();
                if let Some(old) = rf.insert((r.as_str(), p.as_str()), bid).unwrap() {
                    let old = old.value();
                    if old != bid {
                        // keep blob_refs exact only when no other path in this ref uses the old blob;
                        // paths map 1:1 to blobs in this corpus, so removing is exact.
                        br.remove((old, r.as_str())).unwrap();
                    }
                }
                br.insert((bid, r.as_str()), ()).unwrap();
            }
        }
        w.commit().unwrap();
    }

    fn copy_ref(&mut self, from: &str, to: &str) {
        let w = self.begin();
        {
            let mut rf = w.open_table(REF_FILES).unwrap();
            let mut br = w.open_table(BLOB_REFS).unwrap();
            let rows: Vec<(String, u64)> = rf
                .range((from, "")..(from, "\u{10FFFF}"))
                .unwrap()
                .map(|e| {
                    let (k, v) = e.unwrap();
                    (k.value().1.to_string(), v.value())
                })
                .collect();
            for (p, b) in rows {
                rf.insert((to, p.as_str()), b).unwrap();
                br.insert((b, to), ()).unwrap();
            }
        }
        w.commit().unwrap();
    }

    fn flush(&mut self) {
        let mut w = self.db.begin_write().unwrap();
        w.set_durability(Durability::Immediate).unwrap();
        w.commit().unwrap();
    }

    fn delete_ref(&mut self, r: &str) -> u64 {
        let w = self.begin();
        let mut freed = 0;
        {
            let mut rf = w.open_table(REF_FILES).unwrap();
            let mut br = w.open_table(BLOB_REFS).unwrap();
            let mut bt = w.open_table(BLOBS).unwrap();
            let mut bm = w.open_table(BLOB_META).unwrap();
            let mut dt = w.open_table(DEFS).unwrap();
            let mut ch = w.open_multimap_table(CHILDREN).unwrap();
            let mut sy = w.open_multimap_table(SYMBOLS).unwrap();
            let mut tk = w.open_multimap_table(TOKENS).unwrap();
            let entries: Vec<(String, u64)> = rf
                .range((r, "")..(r, "\u{10FFFF}"))
                .unwrap()
                .map(|e| {
                    let (k, v) = e.unwrap();
                    (k.value().1.to_string(), v.value())
                })
                .collect();
            for (p, _) in &entries {
                rf.remove((r, p.as_str())).unwrap();
            }
            for (_, bid) in entries {
                br.remove((bid, r)).unwrap();
                let still_used = br.range((bid, "")..(bid, "\u{10FFFF}")).unwrap().next().is_some();
                if still_used {
                    continue;
                }
                freed += 1;
                let hash = bm.remove(bid).unwrap().unwrap().value().0.to_string();
                bt.remove(hash.as_str()).unwrap();
                for i in 0..256u64 {
                    let k = (bid << 8) | i;
                    let Some(g) = dt.remove(k).unwrap() else { break };
                    let d = dec(g.value());
                    drop(g);
                    ch.remove(d.parent.as_str(), k).unwrap();
                    sy.remove(d.label.as_str(), k).unwrap();
                    for t in def_tokens(&d) {
                        tk.remove(t.as_str(), k).unwrap();
                    }
                }
            }
        }
        w.commit().unwrap();
        freed
    }

    fn reclaim(&mut self) {
        self.flush();
        while self.db.compact(CompactionMode::Maximum).unwrap() {}
    }

    fn integrity(&mut self) -> Result<(), String> {
        match self.db.check_integrity() {
            Ok(true) => Ok(()),
            Ok(false) => Err("check_integrity: repaired".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn blob_count(&self) -> u64 {
        let rt = self.db.begin_read().unwrap();
        rt.open_table(BLOBS).unwrap().len().unwrap()
    }

    fn summary(&self, r: &str, prefix: &str) -> (u64, u64) {
        let rt = self.db.begin_read().unwrap();
        let rf = rt.open_table(REF_FILES).unwrap();
        let bm = rt.open_table(BLOB_META).unwrap();
        let hi = format!("{prefix}\u{10FFFF}");
        let (mut c, mut m) = (0u64, 0u64);
        for e in rf.range((r, prefix)..(r, hi.as_str())).unwrap() {
            let bid = e.unwrap().1.value();
            let g = bm.get(bid).unwrap().unwrap();
            let v = g.value();
            c += v.2 as u64;
            m += v.3 as u64;
        }
        (c, m)
    }

    fn children(&self, r: &str, parent: &str) -> Vec<String> {
        self.ids_in_ref(CHILDREN, parent, r)
    }

    fn symbol(&self, r: &str, name: &str) -> Vec<String> {
        self.ids_in_ref(SYMBOLS, name, r)
    }

    fn search(&self, r: &str, q: &str, prefix: bool) -> Vec<String> {
        let rt = self.db.begin_read().unwrap();
        let tk = rt.open_multimap_table(TOKENS).unwrap();
        let br = rt.open_table(BLOB_REFS).unwrap();
        let defs = rt.open_table(DEFS).unwrap();
        let mut keys: Vec<u64> = Vec::new();
        if prefix {
            let hi = format!("{q}\u{10FFFF}");
            for e in tk.range(q..hi.as_str()).unwrap() {
                let (_, vals) = e.unwrap();
                for v in vals {
                    keys.push(v.unwrap().value());
                }
            }
            keys.sort_unstable();
            keys.dedup();
        } else {
            for v in tk.get(q).unwrap() {
                keys.push(v.unwrap().value());
            }
        }
        // Bounded top-50 by id: a max-heap of the 50 smallest ids seen, as SQLite's sorter does.
        let mut heap: std::collections::BinaryHeap<String> = std::collections::BinaryHeap::new();
        for k in keys {
            if !Self::in_ref(&br, k >> 8, r) {
                continue;
            }
            let id = dec_id(defs.get(k).unwrap().unwrap().value());
            if heap.len() < SEARCH_LIMIT {
                heap.push(id);
            } else if id < *heap.peek().unwrap() {
                heap.pop();
                heap.push(id);
            }
        }
        heap.into_sorted_vec()
    }
}

/// Library behaviours the page states, run rather than cited.
pub fn claims(path: &str) {
    let _ = std::fs::remove_file(path);
    let held = Builder::new().create(path).unwrap(); // default mode: ExclusiveWriter
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe).args(["claims-child", path]).output().unwrap();
    println!("claims store=redb {}", String::from_utf8_lossy(&out.stdout).trim());
    drop(held);
    let mut b = Builder::new();
    b.set_concurrency_mode(ConcurrencyMode::MultiWriter);
    let db = b.create(path).unwrap();
    let mut w = db.begin_write().unwrap();
    println!("claims store=redb multiwriter_durability_none={:?}", w.set_durability(Durability::None).err());
    w.abort().unwrap();
    drop(db);
    let _exists = ConcurrencyMode::SingleWriter; // compiles: the mode exists; not measured
}
pub fn claims_child(path: &str) {
    match Builder::new().create(path) {
        Ok(_) => println!("default_mode_second_process=opened"),
        Err(e) => println!("default_mode_second_process=refused({e})"),
    }
    match Builder::new().open_read_only(path) {
        Ok(_) => println!("default_mode_second_process_read_only=opened"),
        Err(e) => println!("default_mode_second_process_read_only=refused({e})"),
    }
}
