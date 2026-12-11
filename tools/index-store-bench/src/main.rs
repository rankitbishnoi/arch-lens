mod model;
#[cfg(feature = "redb")]
mod redbs;
#[cfg(feature = "sqlite")]
mod sqlite;

use model::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn env_flag(k: &str) -> bool {
    std::env::var(k).map(|v| v == "1").unwrap_or(false)
}
fn mode() -> Mode {
    Mode {
        sync: env_flag("SYNC"),
        multi: env_flag("MULTI"),
        cache_bytes: std::env::var("CACHE_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(64usize) << 20,
    }
}

#[cfg(feature = "sqlite")]
fn open(path: &str) -> Box<dyn Store> {
    Box::new(sqlite::Sqlite::open(path, &mode()))
}
#[cfg(feature = "redb")]
fn open(path: &str) -> Box<dyn Store> {
    Box::new(redbs::Redb::open(path, &mode()))
}
#[cfg(feature = "sqlite")]
use sqlite::{claims, claims_child};
#[cfg(feature = "redb")]
use redbs::{claims, claims_child};
#[cfg(not(any(feature = "sqlite", feature = "redb")))]
fn claims(_: &str) {}
#[cfg(not(any(feature = "sqlite", feature = "redb")))]
fn claims_child(_: &str) {}
#[cfg(not(any(feature = "sqlite", feature = "redb")))]
fn open(_path: &str) -> Box<dyn Store> {
    // Baseline binary for size comparison: the harness without a store.
    let _ = mode();
    eprintln!("no store compiled in");
    std::process::exit(3)
}

fn disk_size(path: &str) -> u64 {
    ["", "-wal", "-shm"].iter().map(|s| std::fs::metadata(format!("{path}{s}")).map(|m| m.len()).unwrap_or(0)).sum()
}
fn rm_db(path: &str) {
    for s in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{path}{s}"));
    }
}
fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return 0.0;
    }
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn ref_entry(r: &str, f: u32) -> (String, String, String) {
    (r.to_string(), path_of(f), blob_hash(f, version_in(r, f)))
}

/// Index a ref in batches of `batch` files. `only_new` skips generating blobs that an earlier ref
/// already holds (the indexer knows them by hash), as an incremental index of a second ref would.
fn index_ref(s: &mut dyn Store, r: &str, batch: u32, only_new: bool) -> u32 {
    let mut commits = 0;
    let mut f = 0;
    while f < FILES {
        let end = (f + batch).min(FILES);
        let blobs: Vec<Blob> = (f..end)
            .filter(|&i| !only_new || version_in(r, i) != 0)
            .map(|i| gen_blob(i, version_in(r, i)))
            .collect();
        let refs: Vec<_> = (f..end).map(|i| ref_entry(r, i)).collect();
        s.write_batch(&blobs, &refs);
        commits += 1;
        f = end;
    }
    s.flush();
    commits
}

struct Keys {
    pkgs: Vec<String>,
    tops: Vec<String>,
    classes: Vec<String>,
    labels: Vec<String>,
    tokens: Vec<String>,
    prefixes: Vec<String>,
}
fn keys(seed: u64, n: usize) -> Keys {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut k = Keys { pkgs: vec![], tops: vec![], classes: vec![], labels: vec![], tokens: vec![], prefixes: vec![] };
    for _ in 0..n {
        let p = rng.u32(0..FILES / FILES_PER_PKG);
        k.pkgs.push(format!("{}p{}/", top_prefix(p / PKGS_PER_TOP), p));
        k.tops.push(top_prefix(rng.u32(0..FILES / FILES_PER_PKG / PKGS_PER_TOP)));
        k.classes.push(class_id(rng.u32(0..FILES)));
        k.labels.push(random_label(&mut rng));
        let t = noun_token(rng.usize(0..200));
        k.prefixes.push(t[..3].to_string());
        k.tokens.push(t);
    }
    k
}

const QTYPES: [&str; 6] = ["summary_pkg", "summary_top", "children", "symbol", "search_token", "search_prefix"];

fn run_query(s: &dyn Store, r: &str, k: &Keys, qt: usize, i: usize) -> usize {
    match qt {
        0 => s.summary(r, &k.pkgs[i]).1 as usize,
        1 => s.summary(r, &k.tops[i]).1 as usize,
        2 => s.children(r, &k.classes[i]).len(),
        3 => s.symbol(r, &k.labels[i]).len(),
        4 => s.search(r, &k.tokens[i], false).len(),
        _ => s.search(r, &k.prefixes[i], true).len(),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let cmd = a.get(1).map(String::as_str).unwrap_or("");
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    match cmd {
        "load" => {
            // load <db> <ref> <batch>
            let (db, r) = (arg(2), arg(3));
            let batch: u32 = arg(4).parse().unwrap_or(1000);
            rm_db(&db);
            let mut s = open(&db);
            let t = Instant::now();
            let commits = index_ref(s.as_mut(), &r, batch, false);
            let el = t.elapsed().as_secs_f64();
            drop(s);
            println!(
                "load store={} ref={r} batch={batch} commits={commits} secs={el:.2} defs_per_sec={:.0} {}",
                open_name(),
                (FILES as f64 * DEFS_PER_FILE as f64) / el,
                sizes(&db)
            );
        }
        "addref" => {
            // addref <db> <ref> <batch> : index a second ref whose blobs are mostly known
            let (db, r) = (arg(2), arg(3));
            let batch: u32 = arg(4).parse().unwrap_or(1000);
            let mut s = open(&db);
            let t = Instant::now();
            let commits = index_ref(s.as_mut(), &r, batch, true);
            let el = t.elapsed().as_secs_f64();
            let blobs = s.blob_count();
            drop(s);
            println!(
                "addref store={} ref={r} commits={commits} secs={el:.2} blobs={blobs} {}",
                open_name(),
                sizes(&db)
            );
        }
        "incr" => {
            // incr <db> <files_per_commit> <reps> : WORKTREE-style updates to ref "WT"
            let db = arg(2);
            let k: u32 = arg(3).parse().unwrap();
            let reps: u32 = arg(4).parse().unwrap();
            let mut s = open(&db);
            if s.summary("WT", "src/").1 == 0 {
                s.copy_ref("A", "WT");
                s.flush();
            }
            let mut rng = fastrand::Rng::with_seed(k as u64 * 7919 + env_flag("SYNC") as u64 + 2 * env_flag("MULTI") as u64);
            let mut lat = vec![];
            for rep in 0..reps {
                let files: Vec<u32> = (0..k).map(|_| rng.u32(0..FILES)).collect();
                // fresh blob versions per run: never reuse a blob an earlier run already stored
                let variant = env_flag("SYNC") as u32 + 2 * env_flag("MULTI") as u32;
                let v = 10_000 + variant * 1_000_000 + rep * 1000 + k;
                let blobs: Vec<Blob> = files.iter().map(|&f| gen_blob(f, v)).collect();
                let refs: Vec<_> = files.iter().map(|&f| ("WT".to_string(), path_of(f), blob_hash(f, v))).collect();
                let t = Instant::now();
                s.write_batch(&blobs, &refs);
                lat.push(t.elapsed().as_secs_f64() * 1e3);
            }
            s.flush();
            let mean = lat.iter().sum::<f64>() / lat.len() as f64;
            println!(
                "incr store={} files={k} reps={reps} sync={} ms_mean={mean:.2} ms_p50={:.2} ms_p99={:.2}",
                open_name(),
                env_flag("SYNC"),
                pct(&mut lat.clone(), 0.5),
                pct(&mut lat, 0.99)
            );
        }
        "query" => {
            // query <db> <ref> <n> <seed> [stopfile [gatefile]]
            // With a stopfile: loop until it exists, checking before every query. With a gatefile:
            // keep a sample only if the gate existed when the query started (writer running).
            let (db, r) = (arg(2), arg(3));
            let n: usize = arg(4).parse().unwrap();
            let seed: u64 = arg(5).parse().unwrap();
            let stop = a.get(6).cloned();
            let gate = a.get(7).cloned();
            let k = keys(seed, n);
            let t0 = Instant::now();
            let s = open(&db);
            let first = run_query(s.as_ref(), &r, &k, 2, 0);
            let cold_ms = t0.elapsed().as_secs_f64() * 1e3;
            let mut lat: Vec<Vec<f64>> = vec![vec![]; QTYPES.len()];
            let (mut ran, mut dropped) = (0u64, 0u64);
            let exists = |p: &Option<String>| p.as_ref().map(|p| std::path::Path::new(p).exists());
            'outer: loop {
                for i in 0..n {
                    for (qt, l) in lat.iter_mut().enumerate() {
                        if stop.is_some() && exists(&stop) == Some(true) {
                            break 'outer;
                        }
                        let keep = gate.is_none() || exists(&gate) == Some(true);
                        let t = Instant::now();
                        std::hint::black_box(run_query(s.as_ref(), &r, &k, qt, i));
                        let us = t.elapsed().as_secs_f64() * 1e6;
                        ran += 1;
                        if keep {
                            l.push(us);
                        } else {
                            dropped += 1;
                        }
                    }
                }
                if stop.is_none() {
                    break;
                }
            }
            let mut line = format!(
                "query store={} ref={r} n={n} queries={ran} kept={} cold_open_first_ms={cold_ms:.1} first_rows={first}",
                open_name(),
                ran - dropped
            );
            for (qt, l) in lat.iter_mut().enumerate() {
                let max = l.iter().cloned().fold(0.0, f64::max);
                line += &format!(
                    " {q}_us_p50={:.0} {q}_us_p99={:.0} {q}_us_max={max:.0}",
                    pct(l, 0.5),
                    pct(l, 0.99),
                    q = QTYPES[qt]
                );
            }
            println!("{line}");
        }
        "check" => {
            // check <db> <ref>... : every query type against the generator's ground truth, with keys
            // from the changed files, then a negative control (ref B's answers vs ref A's truth).
            let db = arg(2);
            let s = open(&db);
            let k = check_keys();
            let mut bad = 0;
            let mut checked = 0;
            let refs: Vec<String> = a[3..].to_vec();
            for r in &refs {
                let t = truth(r, 0..FILES, &k);
                let (c, b) = compare(s.as_ref(), r, &k, &t, true);
                checked += c;
                bad += b;
            }
            let mut negctl = String::from("not_run");
            if refs.iter().any(|r| r == "A") && refs.iter().any(|r| r == "B") {
                let ta = truth("A", 0..FILES, &k);
                let (_, diff) = compare(s.as_ref(), "B", &k, &ta, false);
                negctl = format!("ref_B_vs_truth_A_mismatches={diff}");
                if diff == 0 {
                    bad += 1;
                }
            }
            println!("check store={} checked={checked} mismatches={bad} negative_control={negctl}", open_name());
            if bad > 0 {
                std::process::exit(1);
            }
        }
        "crashwrite" => {
            // crashwrite <db> : 100-file batches of ref A, print each batch after its commit
            let db = arg(2);
            let mut s = open(&db);
            let out = std::io::stdout();
            let mut f = 0;
            let mut batch = 0;
            while f < FILES {
                let end = f + 100;
                let blobs: Vec<Blob> = (f..end).map(|i| gen_blob(i, 0)).collect();
                let refs: Vec<_> = (f..end).map(|i| ref_entry("A", i)).collect();
                s.write_batch(&blobs, &refs);
                batch += 1;
                let mut o = out.lock();
                writeln!(o, "{batch}").unwrap();
                o.flush().unwrap();
                f = end;
            }
        }
        "crashverify" => {
            // crashverify <db> <acked> : runs in a fresh process after the kill
            let db = arg(2);
            let acked: u64 = arg(3).parse().unwrap();
            let mut s = open(&db);
            let integ = s.integrity();
            let blobs = s.blob_count();
            let whole = blobs % 100 == 0;
            let batches = blobs / 100;
            let nfiles = (batches as u32 * 100).min(FILES);
            // every committed file: its class's children and one symbol
            let mut struct_bad = 0;
            for f in 0..nfiles {
                let b = gen_blob(f, 0);
                if s.children("A", &b.defs[0].id).len() != DEFS_PER_FILE - 1 {
                    struct_bad += 1;
                }
                if !s.symbol("A", &b.defs[3].label).contains(&b.defs[3].id) {
                    struct_bad += 1;
                }
            }
            // search, summary, children and symbol against ground truth over the committed files only
            let k = keys(5, 10);
            let t = truth("A", 0..nfiles, &k);
            let (search_checked, search_bad) = compare(s.as_ref(), "A", &k, &t, false);
            // nothing beyond the committed batches is visible
            let beyond = (nfiles..(nfiles + 100).min(FILES)).any(|f| !s.children("A", &class_id(f)).is_empty());
            let lost = acked.saturating_sub(batches);
            let atomic = integ.is_ok() && whole && batches <= acked + 1 && struct_bad == 0 && search_bad == 0 && !beyond;
            let plan = atomic && (batches == acked || batches == acked + 1);
            println!(
                "crashverify acked={acked} committed_batches={batches} whole_batches={whole} lost_acked_batches={lost} integrity={} struct_checked_files={nfiles} struct_bad={struct_bad} truth_checked={search_checked} truth_bad={search_bad} beyond={beyond} atomic_ok={atomic} plan_criterion_ok={plan}",
                integ.map(|_| "ok".to_string()).unwrap_or_else(|e| e.replace([' ', '\n'], "_"))
            );
        }
        "crash" => {
            // crash <db> <runs> <seed> : kill crashwrite at random points, verify in a fresh process
            let db = arg(2);
            let runs: u32 = arg(3).parse().unwrap();
            let mut rng = fastrand::Rng::with_seed(arg(4).parse().unwrap_or(7));
            let exe = std::env::current_exe().unwrap();
            for run in 0..runs {
                rm_db(&db);
                let mut child = Command::new(&exe).args(["crashwrite", &db]).stdout(Stdio::piped()).spawn().unwrap();
                let stdout = child.stdout.take().unwrap();
                let (tx, rx) = std::sync::mpsc::channel::<u64>();
                let reader = std::thread::spawn(move || {
                    for l in BufReader::new(stdout).lines() {
                        let Ok(l) = l else { break };
                        if let Ok(n) = l.trim().parse() {
                            let _ = tx.send(n);
                        }
                    }
                });
                std::thread::sleep(Duration::from_millis(rng.u64(300..6000)));
                let _ = child.kill(); // SIGKILL on unix
                let _ = child.wait();
                let _ = reader.join();
                let acked = rx.try_iter().last().unwrap_or(0);
                let out = Command::new(&exe).args(["crashverify", &db, &acked.to_string()]).output().unwrap();
                let txt = String::from_utf8_lossy(&out.stdout);
                let err = String::from_utf8_lossy(&out.stderr);
                println!(
                    "crash store={} run={run} {}{}",
                    open_name(),
                    txt.trim(),
                    if out.status.success() { String::new() } else { format!(" VERIFY_FAILED status={} {}", out.status, err.lines().last().unwrap_or("")) }
                );
            }
        }
        "corrupt" => {
            // corrupt <src_db> <work_db> <truncate|flip:<seed>|payload> : damage a copy, then open,
            // time the integrity check, and run queries. Panics are caught and their text printed.
            let (src, work, how) = (arg(2), arg(3), arg(4));
            rm_db(&work);
            std::fs::copy(&src, &work).unwrap();
            let len = std::fs::metadata(&work).unwrap().len();
            {
                use std::os::unix::fs::FileExt;
                let f = std::fs::OpenOptions::new().read(true).write(true).open(&work).unwrap();
                if how == "truncate" {
                    f.set_len(len * 2 / 3).unwrap();
                } else if let Some(seed) = how.strip_prefix("flip:") {
                    let mut rng = fastrand::Rng::with_seed(seed.parse().unwrap());
                    for _ in 0..16 {
                        let off = rng.u64(len / 4..len * 3 / 4);
                        let mut b = [0u8; 64];
                        f.read_at(&mut b, off).ok();
                        for x in b.iter_mut() {
                            *x ^= 0xFF;
                        }
                        f.write_at(&b, off).unwrap();
                    }
                } else {
                    // payload: change one letter of a stored definition id, at every copy in the file,
                    // leaving page structure intact
                    let needle = gen_blob(25_000, 0).defs[5].id.clone();
                    let data = std::fs::read(&work).unwrap();
                    let hits: Vec<usize> = data
                        .windows(needle.len())
                        .enumerate()
                        .filter(|(_, w)| *w == needle.as_bytes())
                        .map(|(i, _)| i)
                        .collect();
                    assert!(!hits.is_empty(), "needle not found");
                    for p in &hits {
                        f.write_at(b"Q", (p + needle.len() - 3) as u64).unwrap();
                    }
                    eprintln!("payload copies changed: {}", hits.len());
                }
            }
            std::panic::set_hook(Box::new(|_| {}));
            let msg = |e: Box<dyn std::any::Any + Send>| {
                e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            };
            let opened = std::panic::catch_unwind(|| open(&work));
            match opened {
                Err(e) => println!(
                    "corrupt store={} how={how} open=error stage=open_or_first_statement msg={}",
                    open_name(),
                    msg(e).replace([' ', '\n'], "_").chars().take(160).collect::<String>()
                ),
                Ok(mut s) => {
                    let t = Instant::now();
                    let integ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.integrity()));
                    let ims = t.elapsed().as_millis();
                    let integ = match integ {
                        Ok(Ok(())) => "ok(undetected)".to_string(),
                        Ok(Err(e)) => format!("DETECTED:{}", e.replace([' ', '\n'], "_").chars().take(120).collect::<String>()),
                        Err(e) => format!("PANIC:{}", msg(e).replace([' ', '\n'], "_").chars().take(120).collect::<String>()),
                    };
                    let q = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let k = keys(1, 50);
                        for i in 0..50 {
                            for qt in 0..QTYPES.len() {
                                run_query(s.as_ref(), "A", &k, qt, i);
                            }
                        }
                    }));
                    // does a read serve the damaged id as if it were good?
                    let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let b = gen_blob(25_000, 0);
                        let mut want: Vec<String> = b.defs[1..].iter().map(|d| d.id.clone()).collect();
                        want.sort();
                        s.children("A", &b.defs[0].id) == want
                    }));
                    let served = match served {
                        Ok(true) => "correct",
                        Ok(false) => "WRONG_silently",
                        Err(_) => "panicked",
                    };
                    println!(
                        "corrupt store={} how={how} open=ok integrity={integ} integrity_ms={ims} children_of_damaged_class={served} queries={}",
                        open_name(),
                        match q {
                            Ok(()) => "ran".to_string(),
                            Err(e) => format!("panicked:{}", msg(e).replace([' ', '\n'], "_").chars().take(100).collect::<String>()),
                        }
                    );
                }
            }
        }
        "integrity" => {
            // integrity <db> : time a full integrity check on an intact file
            let db = arg(2);
            let mut s = open(&db);
            let t = Instant::now();
            let r = s.integrity();
            println!("integrity store={} ok={} ms={}", open_name(), r.is_ok(), t.elapsed().as_millis());
        }
        "claims" => claims(&arg(2)),
        "claims-child" => claims_child(&arg(2)),
        "delete" => {
            // delete <db> <ref>... : delete refs, then reclaim
            let db = arg(2);
            let mut s = open(&db);
            for r in &a[3..] {
                let before = sizes(&db);
                let t = Instant::now();
                let freed = s.delete_ref(r);
                s.flush();
                let del = t.elapsed().as_secs_f64();
                let mid = sizes(&db);
                let t = Instant::now();
                s.reclaim();
                let rec = t.elapsed().as_secs_f64();
                println!(
                    "delete store={} ref={r} blobs_freed={freed} delete_secs={del:.2} reclaim_secs={rec:.2} before=[{before}] after_delete=[{mid}] after_reclaim=[{}]",
                    open_name(),
                    sizes(&db)
                );
            }
        }
        "write2" => {
            // write2 <db> : a second writer process commits one small batch
            let db = arg(2);
            let t = Instant::now();
            let r = std::panic::catch_unwind(|| {
                let mut s = open(&db);
                let v = 9000;
                s.write_batch(&[gen_blob(1, v)], &[("W2".to_string(), path_of(1), blob_hash(1, v))]);
                s.flush();
            });
            println!(
                "write2 store={} outcome={} secs={:.2}",
                open_name(),
                if r.is_ok() { "committed" } else { "error" },
                t.elapsed().as_secs_f64()
            );
        }
        "mp" => {
            // mp <db> <readers> <ref> : reader processes loop queries while a writer process indexes <ref>
            let db = arg(2);
            let readers: usize = arg(3).parse().unwrap();
            let wref = arg(4);
            let exe = std::env::current_exe().unwrap();
            let stop = format!("{db}.stop");
            let gate = format!("{db}.writing");
            let _ = std::fs::remove_file(&stop);
            let _ = std::fs::remove_file(&gate);
            let mut rs: Vec<_> = (0..readers)
                .map(|i| {
                    Command::new(&exe)
                        .env("MULTI", "1")
                        .args(["query", &db, "A", "200", &(100 + i).to_string(), &stop, &gate])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap()
                })
                .collect();
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(&gate, "").unwrap();
            let t = Instant::now();
            let writer = Command::new(&exe)
                .env("MULTI", "1")
                .args(["addref", &db, &wref, "1000"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let w2 = Command::new(&exe).env("MULTI", "1").args(["write2", &db]).output().unwrap();
            let wout = writer.wait_with_output().unwrap();
            let wsecs = t.elapsed().as_secs_f64();
            let _ = std::fs::remove_file(&gate);
            std::fs::write(&stop, "").unwrap();
            println!("mp store={} writer_ref={wref} writer_status={} writer_secs={wsecs:.2}", open_name(), wout.status);
            println!("mp writer: {}", String::from_utf8_lossy(&wout.stdout).trim());
            if !wout.status.success() {
                println!("mp writer stderr: {}", String::from_utf8_lossy(&wout.stderr).lines().last().unwrap_or(""));
            }
            println!(
                "mp second_writer: {} {}",
                String::from_utf8_lossy(&w2.stdout).trim(),
                String::from_utf8_lossy(&w2.stderr).lines().filter(|l| l.contains("panicked") || l.contains("Error") || l.contains("error")).last().unwrap_or("")
            );
            for (i, r) in rs.drain(..).enumerate() {
                let o = r.wait_with_output().unwrap();
                println!(
                    "mp reader{i} status={} {} {}",
                    o.status,
                    String::from_utf8_lossy(&o.stdout).trim(),
                    String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("")
                );
            }
            let _ = std::fs::remove_file(&stop);
            println!("mp sizes after: {}", sizes(&db));
        }
        _ => {
            eprintln!("commands: load addref incr query check crashwrite crashverify crash corrupt delete write2 mp");
            std::process::exit(2);
        }
    }
}

fn open_name() -> &'static str {
    if cfg!(feature = "sqlite") {
        "sqlite"
    } else if cfg!(feature = "redb") {
        "redb"
    } else {
        "none"
    }
}

struct Truth {
    pkg: Vec<(u64, u64)>,
    top: Vec<(u64, u64)>,
    children: Vec<Vec<String>>,
    sym: Vec<Vec<String>>,
    tok: Vec<Vec<String>>,
    pre: Vec<Vec<String>>,
}

/// Keys for `check`: seeded random keys, with the last 5 classes and labels taken from the files
/// refs B and C change, so a ref that resolves to the wrong blob version is caught.
fn check_keys() -> Keys {
    let mut k = keys(42, 20);
    let changed = [7u32, 13, 1207, 2513, 48007];
    for (j, &f) in changed.iter().enumerate() {
        k.classes[15 + j] = class_id(f);
        let v = if f % 100 == 7 { 1 } else { 2 };
        k.labels[15 + j] = method_label(f, 0, v);
    }
    k
}

/// Brute-force expected answers for ref `r` over the given files.
fn truth(r: &str, files: std::ops::Range<u32>, k: &Keys) -> Truth {
    let n = k.classes.len();
    let mut t = Truth {
        pkg: vec![(0, 0); n],
        top: vec![(0, 0); n],
        children: vec![vec![]; n],
        sym: vec![vec![]; n],
        tok: vec![vec![]; n],
        pre: vec![vec![]; n],
    };
    for f in files {
        let b = gen_blob(f, version_in(r, f));
        let p = path_of(f);
        for i in 0..n {
            if p.starts_with(&k.pkgs[i]) {
                t.pkg[i].0 += 1;
                t.pkg[i].1 += (DEFS_PER_FILE - 1) as u64;
            }
            if p.starts_with(&k.tops[i]) {
                t.top[i].0 += 1;
                t.top[i].1 += (DEFS_PER_FILE - 1) as u64;
            }
        }
        for d in &b.defs {
            let toks = def_tokens(d);
            for i in 0..n {
                if d.parent == k.classes[i] {
                    t.children[i].push(d.id.clone());
                }
                if d.label == k.labels[i] {
                    t.sym[i].push(d.id.clone());
                }
                if toks.iter().any(|x| *x == k.tokens[i]) {
                    t.tok[i].push(d.id.clone());
                }
                if toks.iter().any(|x| x.starts_with(&k.prefixes[i])) {
                    t.pre[i].push(d.id.clone());
                }
            }
        }
    }
    for v in t.children.iter_mut().chain(t.sym.iter_mut()) {
        v.sort();
    }
    for v in t.tok.iter_mut().chain(t.pre.iter_mut()) {
        v.sort();
        v.truncate(SEARCH_LIMIT);
    }
    t
}

/// Compare a store's answers with expected answers. Returns (checked, mismatches).
fn compare(s: &dyn Store, r: &str, k: &Keys, t: &Truth, report: bool) -> (u32, u32) {
    let (mut checked, mut bad) = (0, 0);
    for i in 0..k.classes.len() {
        let res = [
            ("summary_pkg", s.summary(r, &k.pkgs[i]) == t.pkg[i]),
            ("summary_top", s.summary(r, &k.tops[i]) == t.top[i]),
            ("children", s.children(r, &k.classes[i]) == t.children[i]),
            ("symbol", s.symbol(r, &k.labels[i]) == t.sym[i]),
            ("search_token", s.search(r, &k.tokens[i], false) == t.tok[i]),
            ("search_prefix", s.search(r, &k.prefixes[i], true) == t.pre[i]),
        ];
        for (what, ok) in res {
            checked += 1;
            if !ok {
                bad += 1;
                if report {
                    eprintln!("MISMATCH ref={r} {what} key#{i}");
                }
            }
        }
    }
    (checked, bad)
}

fn sizes(path: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    let (mut len, mut alloc) = (0u64, 0u64);
    for s in ["", "-wal", "-shm"] {
        if let Ok(m) = std::fs::metadata(format!("{path}{s}")) {
            len += m.len();
            alloc += m.blocks() * 512;
        }
    }
    let wal = std::fs::metadata(format!("{path}-wal")).map(|m| m.len()).unwrap_or(0);
    format!("len_mb={:.1} alloc_mb={:.1} wal_mb={:.1}", len as f64 / 1e6, alloc as f64 / 1e6, wal as f64 / 1e6)
}
