//! The query layer at full scale: a million definitions in 50,000 files, timed cold (a fresh
//! index connection and query cache for every sample) and warm (one cache, many calls), and
//! once more beside an indexing writer; and diffs of 10, 500 and 5,000 changed files over the same
//! corpus, with the most memory each held; and validation with nothing, a thousand and half a million
//! ids missing; and the callers of 1,500 definitions of a corpus with calls. Slow; run by hand in release, and the figures go into
//! 09 · Tech Stack and Resource Budget. One test at a time:
//! `cargo test -p arch-core --locked --release --test query_bench full_scale -- --ignored --nocapture`
//! `cargo test -p arch-core --locked --release --test query_bench diffs_at_scale -- --ignored --nocapture`
//! `cargo test -p arch-core --locked --release --test query_bench validation_at_scale -- --ignored --nocapture`
//! `cargo test -p arch-core --locked --release --test query_bench callers_at_scale -- --ignored --nocapture`.

#![allow(
    clippy::disallowed_methods,
    reason = "the fixture is built with git; the queries under test are not"
)]

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use arch_core::git_reader::{PathFilter, Source};
use arch_core::index::Index;
use arch_core::query::{
    BaseCommit, Query, QueryCache, QueryError, ScreenRef, Snapshots, check_inputs,
};
use support::index::{branch, folder, open, registry};
use support::{git, git_command, init};

/// Counts what Rust code holds (not SQLite, which counts for itself).
struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        // SAFETY: the caller's layout, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let now = NOW.fetch_add(size, Relaxed) + size;
        PEAK.fetch_max(now - layout.size(), Relaxed);
        NOW.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller's pointer, layout and size, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Files and directories of the main corpus.
const FILES: usize = 50_000;
const SPREAD_DIRS: usize = 2_000;
const CLASSES_200: usize = 200;
const FLAT_5K: usize = 5_000;
const FLAT_50K: usize = 50_000;
const CONTAINERS: usize = 20;
const COLD_SAMPLES: usize = 30;
const WARM_CALLS: usize = 1_000;

/// One fast-import stream that writes commits with inline files.
struct Stream {
    out: Vec<u8>,
    mark: usize,
}

impl Stream {
    fn new() -> Self {
        Stream {
            out: Vec::new(),
            mark: 0,
        }
    }

    fn commit(&mut self, branch: &str, from: Option<&str>, files: &[(String, String)]) {
        self.mark += 1;
        let message = format!("{branch} {}", self.mark);
        write!(
            self.out,
            "commit refs/heads/{branch}\nmark :{}\ncommitter Fixture <fixture@example.com> 1767225600 +0000\ndata {}\n{message}\n",
            self.mark,
            message.len()
        )
        .unwrap();
        if let Some(from) = from {
            writeln!(self.out, "from {from}").unwrap();
        }
        for (path, text) in files {
            write!(
                self.out,
                "M 100644 inline {path}\ndata {}\n{text}\n",
                text.len()
            )
            .unwrap();
        }
    }

    fn run(self, dir: &Path) {
        let mut child = git_command(dir)
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&self.out).unwrap();
        assert!(child.wait().unwrap().success());
    }
}

/// The package directory of spread directory `d`, and the container that claims it (`None`
/// for the unclaimed `tools` folders).
fn spread_dir(d: usize) -> (String, Option<usize>) {
    let n = d % (CONTAINERS - 1);
    if n == CONTAINERS - 2 {
        (format!("tools/t{d}/src/main/java/com/acme/m{d}"), None)
    } else {
        (format!("svc{n}/src/main/java/com/acme/m{d}"), Some(n))
    }
}

/// A class of 20 definitions: the type and 19 members, one in ten with a nested type among
/// them.
fn class(id: &str, label: &str, nested: bool) -> String {
    let mut text = format!("type {id} {label} pub 30\n");
    let members = if nested { 18 } else { 19 };
    if nested {
        text.push_str(&format!("type {id}$In In pub 20 parent={id}\n"));
    }
    for m in 0..members {
        text.push_str(&format!("fn {id}#m{m} m{m} pub 29 m{m}() parent={id}\n"));
    }
    text
}

/// The main corpus at `total` files, [`FILES`] at full scale: (path, text) of every code file,
/// and each class's id.
fn corpus(total: usize) -> (Vec<(String, String)>, Vec<String>) {
    let mut files = Vec::with_capacity(total);
    let mut ids = Vec::with_capacity(total);
    let mut add = |dir: &str, f: usize, files: &mut Vec<(String, String)>| {
        let pkg = dir.replace('/', ".");
        let id = format!("t:{pkg}.C{f}");
        files.push((
            format!("{dir}/C{f}.toy"),
            class(&id, &format!("C{f}"), f.is_multiple_of(10)),
        ));
        ids.push(id);
    };
    for f in 0..CLASSES_200 {
        add("big200/src/com/acme/two", f, &mut files);
    }
    for f in 0..FLAT_5K {
        add("flat5k/src/com/acme/flat", f, &mut files);
    }
    let spread = total - CLASSES_200 - FLAT_5K;
    for f in 0..spread {
        let (dir, _) = spread_dir(f % SPREAD_DIRS);
        add(&dir, f, &mut files);
    }
    (files, ids)
}

fn system(with_flat: bool) -> String {
    let mut containers = vec![
        r#"{ "id": "c:two", "label": "Two hundred", "paths": ["big200/**"] }"#.to_owned(),
        r#"{ "id": "c:flat5k", "label": "Flat 5k", "paths": ["flat5k/**"] }"#.to_owned(),
    ];
    for n in 0..CONTAINERS - 2 {
        containers.push(format!(
            r#"{{ "id": "c:svc{n}", "label": "Service {n}", "paths": ["svc{n}/**"] }}"#
        ));
    }
    if with_flat {
        containers.push(
            r#"{ "id": "c:flat50k", "label": "Flat 50k", "paths": ["flat50k/**"] }"#.to_owned(),
        );
    }
    format!(r#"{{ "containers": [{}] }}"#, containers.join(",\n"))
}

/// 1,000 annotations in module files, 20 flows of 200 steps, 100 ticket records of 50 nodes.
fn meaning(ids: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for n in 0..CONTAINERS - 2 {
        let annotated: Vec<String> = ids
            .iter()
            .filter(|id| id.starts_with(&format!("t:svc{n}.")))
            .take(56)
            .map(|id| format!(r#""{id}": {{ "description": "Annotated {id}", "tags": ["core"] }}"#))
            .collect();
        out.push((
            format!("svc{n}/.arch.json"),
            format!(
                r#"{{ "module": "svc{n}", "annotations": {{ {} }} }}"#,
                annotated.join(", ")
            ),
        ));
    }
    for f in 0..20 {
        let steps: Vec<String> = (0..200)
            .map(|s| {
                let a = &ids[(f * 997 + s * 31) % ids.len()];
                let b = &ids[(f * 991 + s * 37 + 1) % ids.len()];
                format!(r#"{{ "from": "{a}#m1", "to": "{b}" }}"#)
            })
            .collect();
        out.push((
            format!(".arch/flows/f{f:02}.arch.json"),
            format!(
                r#"{{ "flows": [{{ "id": "api:f{f}", "type": "api", "steps": [{}] }}] }}"#,
                steps.join(", ")
            ),
        ));
    }
    for t in 0..100 {
        let nodes: Vec<String> = (0..50)
            .map(|i| format!("\"{}\"", ids[(t * 499 + i * 101) % ids.len()]))
            .collect();
        out.push((
            format!(".arch/tickets/BEN-{t}.json"),
            format!(
                r#"{{ "id": "BEN-{t}", "kind": "ticket", "title": "Bench {t}", "plan": {{ "nodes": {{ "modify": [{}] }} }}, "result": null }}"#,
                nodes.join(", ")
            ),
        ));
    }
    out
}

/// p50, p99 and the largest of `samples`.
fn stats(mut samples: Vec<Duration>) -> (Duration, Duration, Duration) {
    samples.sort_unstable();
    let n = samples.len();
    (
        samples[n / 2],
        samples[(n * 99 / 100).min(n - 1)],
        samples[n - 1],
    )
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

fn load_average() -> String {
    std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| std::fs::read_to_string("/proc/loadavg").ok())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// One call to time: what it asks, given a fresh or shared query.
type Call<'a> = Box<dyn Fn(&mut Query<'_>, usize) + 'a>;

#[test]
#[ignore = "slow: the query layer at a million definitions"]
fn full_scale() {
    let dir = init("query-bench-full-scale");
    let (code, ids) = corpus(FILES);
    let meaning_files = meaning(&ids);
    let mut main_files = code.clone();
    main_files.extend(meaning_files.iter().cloned());
    main_files.push((".arch/system.json".to_owned(), system(false)));
    // The base list: the same tree with 500 classes one member short.
    let mut base_files = main_files.clone();
    for (path, text) in base_files.iter_mut().take(5_200).skip(4_700) {
        assert!(path.ends_with(".toy"));
        let cut = text.trim_end().rfind('\n').unwrap();
        text.truncate(cut + 1);
    }
    let mut flat = Vec::with_capacity(FLAT_50K + 1);
    for i in 0..FLAT_50K {
        flat.push((
            format!("flat50k/F{i:05}.toy"),
            format!("type t:flat.F{i} F{i} pub 2\nfn t:flat.F{i}#run run pub 1 run() parent=t:flat.F{i}\n"),
        ));
    }
    flat.push((".arch/system.json".to_owned(), system(true)));
    // Writer branches: 2,000 files each, indexed in turn beside the queries.
    let mut stream = Stream::new();
    stream.commit("base", None, &base_files);
    stream.commit("main", Some("refs/heads/base"), &main_files[4_700..5_200]);
    stream.commit("flat", Some("refs/heads/main"), &flat);
    for w in 0..4 {
        let files: Vec<(String, String)> = (0..2_000)
            .map(|i| {
                (
                    format!("w/W{w}F{i}.toy"),
                    class(&format!("t:w{w}.F{i}"), &format!("F{i}"), false),
                )
            })
            .collect();
        stream.commit(&format!("w{w}"), None, &files);
    }
    let started = Instant::now();
    stream.run(&dir);
    git(&dir, &["checkout", "-q", "main"]);
    println!("fixture written in {:?}", started.elapsed());

    let at = folder("query-bench-full-scale");
    let handle = open(&dir);
    {
        let mut idx = Index::open(&at).unwrap();
        for name in ["main", "base", "flat"] {
            let started = Instant::now();
            let report = idx
                .index_source(&handle, &branch(name), &PathFilter::all(), &registry())
                .unwrap();
            println!(
                "indexed {name}: {} parsed in {:?}",
                report.parsed,
                started.elapsed()
            );
        }
    }

    let main = branch("main");
    let base = branch("base");
    let flat_list = branch("flat");
    let typical = spread_dir(7).0;
    let typical_container = format!("c:svc{}", spread_dir(7).1.expect("claimed"));
    let flat5k_snap: Snapshots = {
        let mut idx = Index::open(&at).unwrap();
        let mut cache = QueryCache::new();
        Query::new(&mut idx, &handle, &mut cache)
            .group(&main, "c:flat5k", None, None)
            .unwrap()
            .snapshots
    };
    let flat5k_ref = ScreenRef::Group {
        container: "c:flat5k".to_owned(),
        dir: Some("flat5k/src/com/acme/flat".to_owned()),
    };
    let last_page = ((FLAT_5K - 30) / 100 * 100) as u64;

    let pick = |i: usize| ids[(i * 7_919) % ids.len()].clone();
    let calls: Vec<(&str, Call)> = vec![
        (
            "level1",
            Box::new(|q, _| {
                let l = q.level1(&main, None).unwrap();
                // 18 service containers, the two flat ones and the unclaimed `tools` folders.
                assert_eq!(l.containers.len(), CONTAINERS + 1);
            }),
        ),
        (
            "level1 + base",
            Box::new(|q, _| drop(q.level1(&main, Some(&base)).unwrap())),
        ),
        (
            "group: container top (c:svc3)",
            Box::new(|q, _| drop(q.group(&main, "c:svc3", None, None).unwrap())),
        ),
        (
            "group: typical directory (22 files)",
            Box::new(|q, i| {
                // Cold: always directory 7; warm: a different one each call.
                let d = if i == usize::MAX {
                    7
                } else {
                    (i * 13) % SPREAD_DIRS
                };
                let (dir, owner) = spread_dir(d);
                let container = owner.map_or_else(
                    || arch_core::query::UNASSIGNED.to_owned(),
                    |n| format!("c:svc{n}"),
                );
                drop(q.group(&main, &container, Some(&dir), None).unwrap())
            }),
        ),
        (
            "group: typical directory + base",
            Box::new(|q, _| {
                drop(
                    q.group(&main, &typical_container, Some(&typical), Some(&base))
                        .unwrap(),
                )
            }),
        ),
        (
            "group: 200-class container",
            Box::new(|q, _| {
                let g = q.group(&main, "c:two", None, None).unwrap();
                assert_eq!(g.boxes.len(), 30);
                assert_eq!(g.more.map(|m| m.boxes), Some(CLASSES_200 as u64 - 30));
            }),
        ),
        (
            "group: 5,000-file directory",
            Box::new(|q, _| {
                let g = q.group(&main, "c:flat5k", None, None).unwrap();
                assert_eq!(g.more.map(|m| m.boxes), Some(FLAT_5K as u64 - 30));
            }),
        ),
        (
            "group: 50,000-file directory",
            Box::new(|q, _| {
                let g = q.group(&flat_list, "c:flat50k", None, None).unwrap();
                assert_eq!(g.more.map(|m| m.boxes), Some(FLAT_50K as u64 - 30));
            }),
        ),
        (
            "members: a class",
            Box::new(|q, i| {
                let id = if i == usize::MAX { pick(3) } else { pick(i) };
                drop(q.members(&main, &id, None).unwrap())
            }),
        ),
        (
            "members: a class + base",
            Box::new(|q, _| drop(q.members(&main, &pick(3), Some(&base)).unwrap())),
        ),
        (
            "more: 5,000-file directory, first page",
            Box::new(|q, _| {
                let page = q.more(&main, None, &flat5k_snap, &flat5k_ref, 0).unwrap();
                assert_eq!(page.boxes.len(), 100);
            }),
        ),
        (
            "more: 5,000-file directory, last page",
            Box::new(|q, _| {
                drop(
                    q.more(&main, None, &flat5k_snap, &flat5k_ref, last_page)
                        .unwrap(),
                )
            }),
        ),
        (
            "flow (200 steps)",
            Box::new(|q, i| {
                let f = if i == usize::MAX { 0 } else { i % 20 };
                drop(q.flow(&main, &format!("api:f{f}")).unwrap())
            }),
        ),
        (
            "ticket (50 nodes)",
            Box::new(|q, i| {
                let t = if i == usize::MAX { 0 } else { i % 100 };
                drop(q.ticket(&main, &format!("BEN-{t}")).unwrap())
            }),
        ),
        (
            "search",
            Box::new(|q, i| {
                let word = if i == usize::MAX {
                    "m3".to_owned()
                } else {
                    format!("C{}", i * 37 % 1000)
                };
                drop(q.search(&main, &word).unwrap())
            }),
        ),
    ];

    let cold = |call: &Call| -> (Duration, Duration, Duration) {
        let mut samples = Vec::with_capacity(COLD_SAMPLES);
        for _ in 0..COLD_SAMPLES {
            let mut idx = Index::open(&at).unwrap();
            let mut cache = QueryCache::new();
            let mut q = Query::new(&mut idx, &handle, &mut cache);
            let t = Instant::now();
            call(&mut q, usize::MAX);
            samples.push(t.elapsed());
        }
        stats(samples)
    };
    // Also what the cache holds after the warm calls, in MB.
    let warm = |call: &Call| -> (Duration, Duration, Duration, f64) {
        let mut idx = Index::open(&at).unwrap();
        let mut cache = QueryCache::new();
        let mut q = Query::new(&mut idx, &handle, &mut cache);
        call(&mut q, usize::MAX);
        let mut samples = Vec::with_capacity(WARM_CALLS);
        for i in 0..WARM_CALLS {
            let t = Instant::now();
            call(&mut q, i);
            samples.push(t.elapsed());
        }
        let (p50, p99, max) = stats(samples);
        (p50, p99, max, cache.bytes() as f64 / 1e6)
    };

    println!("load average before: {}", load_average());
    println!(
        "{:<42} {:>24} {:>24} {:>10}",
        "query", "cold p50/p99/max ms", "warm p50/p99/max ms", "cache MB"
    );
    for (label, call) in &calls {
        let c = cold(call);
        let w = warm(call);
        println!(
            "{label:<42} {:>24} {:>24} {:>10.1}",
            format!("{}/{}/{}", ms(c.0), ms(c.1), ms(c.2)),
            format!("{}/{}/{}", ms(w.0), ms(w.1), ms(w.2)),
            w.3
        );
    }
    println!("load average after: {}", load_average());

    // Once more beside a writer indexing other branches in turn. The writer stops however the
    // scope ends, so a failed query fails the test rather than leaving it running.
    struct Stop<'s>(&'s std::sync::atomic::AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let guard = Stop(&stop);
        let writer = s.spawn(|| {
            let mut idx = Index::open(&at).unwrap();
            let handle = open(&dir);
            let mut runs = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let w = runs % 4;
                idx.index_source(
                    &handle,
                    &branch(&format!("w{w}")),
                    &PathFilter::all(),
                    &registry(),
                )
                .unwrap();
                runs += 1;
            }
            runs
        });
        println!("beside a writer (load average {}):", load_average());
        for (label, call) in calls.iter().filter(|(l, _)| {
            [
                "level1",
                "group: typical directory (22 files)",
                "group: 5,000-file directory",
                "members: a class",
                "search",
            ]
            .contains(l)
        }) {
            let c = cold(call);
            let w = warm(call);
            println!(
                "{label:<42} {:>24} {:>24}",
                format!("{}/{}/{}", ms(c.0), ms(c.1), ms(c.2)),
                format!("{}/{}/{}", ms(w.0), ms(w.1), ms(w.2))
            );
        }
        drop(guard);
        println!("writer runs: {}", writer.join().unwrap());
    });
}

/// Diffs over the main corpus, against `main` indexed: `n` files with one method's signature
/// changed, 5,000 files with every definition changed, and every annotation changed with no code,
/// each between two commits and with the branch checked out as the working tree. Cold is a fresh
/// index connection and cache for each sample, warm the same ones again (a diff itself is not kept).
/// Each has a row for Level 1 with the change counts too, which are kept, beside one for Level 1
/// without them.
#[test]
#[ignore = "slow: diffs at a million definitions"]
fn diffs_at_scale() {
    const SAMPLES: usize = 15;
    let dir = init("query-bench-diffs");
    // Fewer files (6,000 at least) prove that the rows run; only full scale gives figures.
    let total = std::env::var("ARCH_LENS_BENCH_FILES")
        .map_or(FILES, |n| n.parse().expect("a number of files"));
    let (code, ids) = corpus(total);
    println!("{total} files");
    let mut main_files = code.clone();
    let meaning_files = meaning(&ids);
    main_files.extend(meaning_files.iter().cloned());
    main_files.push((".arch/system.json".to_owned(), system(false)));
    let mut stream = Stream::new();
    stream.commit("main", None, &main_files);
    let annotated: Vec<(String, String)> = meaning_files
        .into_iter()
        .filter(|(path, _)| path.ends_with("/.arch.json"))
        .map(|(path, text)| (path, text.replace("Annotated", "Changed")))
        .collect();
    // Spread over the whole corpus, not one directory.
    let some = |n: usize| (0..n).map(move |i| i * (total / n));
    let one_each = |n: usize| -> Vec<(String, String)> {
        some(n)
            .map(|f| {
                let (path, text) = &code[f];
                assert!(text.contains(" m1() "));
                (path.clone(), text.replacen(" m1() ", " m1(int) ", 1))
            })
            .collect()
    };
    let every: Vec<(String, String)> = some(5_000)
        .map(|f| {
            let (path, text) = &code[f];
            let text: Vec<String> = text.lines().map(|l| format!("{l} body=new")).collect();
            (path.clone(), text.join("\n") + "\n")
        })
        .collect();
    let branches = [
        ("d10", one_each(10)),
        ("d500", one_each(500)),
        ("d5000", one_each(5_000)),
        ("every", every),
        ("annotated", annotated),
    ];
    for (name, files) in &branches {
        stream.commit(name, Some("refs/heads/main"), files);
    }
    stream.run(&dir);

    let at = folder("query-bench-diffs");
    let handle = open(&dir);
    let index = |source: &Source| {
        Index::open(&at)
            .unwrap()
            .index_source(&handle, source, &PathFilter::all(), &registry())
            .unwrap();
    };
    let main = branch("main");
    index(&main);
    println!("load average before: {}", load_average());
    println!(
        "{:<34} {:>8} {:>22} {:>22} {:>9} {:>10}",
        "diff", "nodes", "cold p50/p99/max ms", "warm p50/p99/max ms", "peak MB", "SQLite MB"
    );
    for (name, files) in &branches {
        git(&dir, &["checkout", "-q", name]);
        let commit = branch(name);
        index(&commit);
        index(&Source::Worktree);
        // The module files are not code, so no list holds them.
        let code_files = files.iter().filter(|(p, _)| p.ends_with(".toy")).count();
        let rows = [("commits", &commit), ("WORKTREE", &Source::Worktree)]
            .into_iter()
            .flat_map(|side| ["", "level1 ", "plain level1 "].map(|what| (what, side)));
        for (what, (side, source)) in rows {
            let (mut cold, mut warm) = (Vec::new(), Vec::new());
            let mut nodes = String::new();
            // SAFETY: plain calls into SQLite's memory statistics.
            unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) };
            let mut peak = 0;
            for _ in 0..SAMPLES {
                let before = NOW.load(Relaxed);
                PEAK.store(before, Relaxed);
                let mut idx = Index::open(&at).unwrap();
                let mut cache = QueryCache::new();
                let mut q = Query::new(&mut idx, &handle, &mut cache);
                for samples in [&mut cold, &mut warm] {
                    let t = Instant::now();
                    if !what.is_empty() {
                        let l = match what {
                            "level1 " => q.level1_with_changes(source, &main),
                            _ => q.level1(source, Some(&main)),
                        }
                        .unwrap();
                        samples.push(t.elapsed());
                        nodes = l
                            .changes
                            .map_or("-".to_owned(), |c| c.nodes.modified.to_string());
                        continue;
                    }
                    let got = q.diff(source, &main);
                    samples.push(t.elapsed());
                    nodes = match got {
                        Ok(d) => {
                            assert_eq!(d.files.len(), code_files);
                            d.nodes.len().to_string()
                        }
                        Err(QueryError::DiffTooLarge { .. }) => "refused".to_owned(),
                        Err(e) => panic!("{e}"),
                    };
                }
                peak = peak.max(PEAK.load(Relaxed) - before);
            }
            // SAFETY: as above.
            let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) };
            let (c, w) = (stats(cold), stats(warm));
            println!(
                "{:<34} {nodes:>8} {:>22} {:>22} {:>9.1} {:>10.1}",
                format!("{what}{name}, {side}"),
                format!("{}/{}/{}", ms(c.0), ms(c.1), ms(c.2)),
                format!("{}/{}/{}", ms(w.0), ms(w.1), ms(w.2)),
                peak as f64 / 1e6,
                sqlite as f64 / 1e6,
            );
        }
    }
    println!("load average after: {}", load_average());
}

/// Validation over the main corpus, whose files each declare their package, as Java's do. `main` has
/// everything its annotations and steps name. `renamed` gave 500 classes another name, which leaves
/// 1,000 annotated ids missing (and the steps that name them). `plain` is the same with no package
/// declared, and `one` with a single one, so that every file may hold what is missing. `short` names
/// as many short ids as the meaning layer's 16 MiB hold. Cold is a fresh index connection and cache
/// for each sample, warm the same ones again.
#[test]
#[ignore = "slow: validation at a million definitions"]
fn validation_at_scale() {
    const SAMPLES: usize = 15;
    const RENAMED: usize = 500;
    let dir = init("query-bench-validation");
    // Fewer files (6,000 at least) prove that the rows run; only full scale gives figures.
    let total = std::env::var("ARCH_LENS_BENCH_FILES")
        .map_or(FILES, |n| n.parse().expect("a number of files"));
    let (code, ids) = corpus(total);
    println!("{total} files");
    let chosen: Vec<usize> = (0..RENAMED).map(|i| i * (total / RENAMED)).collect();
    let mut meaning_files = meaning(&ids);
    let annotated: Vec<String> = chosen
        .iter()
        .flat_map(|&f| [ids[f].clone(), format!("{}#m1", ids[f])])
        .map(|id| format!(r#""{id}": {{ "description": "Annotated {id}" }}"#))
        .collect();
    let all = annotated.join(", ");
    meaning_files.push((
        "tools/.arch.json".to_owned(),
        format!(r#"{{ "module": "tools", "annotations": {{ {all} }} }}"#),
    ));
    meaning_files.push((".arch/system.json".to_owned(), system(false)));
    let with_namespace = |of: &dyn Fn(&str) -> String| -> Vec<(String, String)> {
        let each = code.iter().map(|(path, text)| {
            let package = path.rsplit_once('/').unwrap().0.replace('/', ".");
            (path.clone(), of(&package) + text)
        });
        each.chain(meaning_files.iter().cloned()).collect()
    };
    let rename = |files: &[(String, String)]| -> Vec<(String, String)> {
        let each = chosen.iter().map(|&f| {
            let (path, text) = &files[f];
            let new = ids[f].replace(".C", ".R");
            (path.clone(), text.replace(&ids[f], &new))
        });
        each.collect()
    };
    let main_files = with_namespace(&|package| format!("ns {package}\n"));
    let plain = with_namespace(&|_| String::new());
    let one = with_namespace(&|_| "ns svc0\n".to_owned());
    let mut stream = Stream::new();
    stream.commit("main", None, &main_files);
    stream.commit("renamed", Some("refs/heads/main"), &rename(&main_files));
    for (name, files) in [("plain", &plain), ("one", &one)] {
        let mut files = files.clone();
        for (path, text) in rename(&files) {
            let at = files.iter().position(|(p, _)| *p == path).unwrap();
            files[at].1 = text;
        }
        stream.commit(name, None, &files);
    }
    // Four letters each, written so that a file stays under its 1 MiB.
    let letters = |mut n: usize| -> String {
        let mut out = String::new();
        for _ in 0..4 {
            out.push(char::from(b'a' + (n % 26) as u8));
            n /= 26;
        }
        out
    };
    let short: Vec<(String, String)> = (0..17)
        .map(|f| {
            let steps: Vec<String> = (0..36_000)
                .map(|s| {
                    let n = (f * 36_000 + s) * 2;
                    format!(r#"{{"from":"{}","to":"{}"}}"#, letters(n), letters(n + 1))
                })
                .collect();
            let steps = steps.join(",");
            (
                format!(".arch/flows/a{f:02}.arch.json"),
                format!(r#"{{"flows":[{{"id":"s{f}","type":"api","steps":[{steps}]}}]}}"#),
            )
        })
        .collect();
    stream.commit("short", Some("refs/heads/main"), &short);
    stream.run(&dir);
    git(&dir, &["checkout", "-q", "renamed"]);

    let at = folder("query-bench-validation");
    let handle = open(&dir);
    let branches = ["main", "renamed", "plain", "one", "short"].map(branch);
    for source in branches.iter().chain([&Source::Worktree]) {
        Index::open(&at)
            .unwrap()
            .index_source(&handle, source, &PathFilter::all(), &registry())
            .unwrap();
    }
    let [main, renamed, plain, one, short] = &branches;
    let rows: [(&str, &Source, Option<&Source>); 8] = [
        ("nothing missing", main, None),
        ("nothing missing, with a base", main, Some(renamed)),
        ("1,000 missing, no base", renamed, None),
        ("1,000 missing, 500 files changed", renamed, Some(main)),
        ("the same, WORKTREE", &Source::Worktree, Some(main)),
        ("1,000 missing, no namespaces", plain, None),
        ("1,000 missing, one namespace", one, None),
        ("16 MiB of short ids", short, None),
    ];
    println!("load average before: {}", load_average());
    println!(
        "{:<34} {:>8} {:>9} {:>9} {:>24} {:>24} {:>9} {:>10}",
        "validate",
        "findings",
        "in doubt",
        "unchecked",
        "cold p50/p99/max ms",
        "warm p50/p99/max ms",
        "peak MB",
        "SQLite MB"
    );
    for (what, source, base) in rows {
        let (mut cold, mut warm) = (Vec::new(), Vec::new());
        // SAFETY: plain calls into SQLite's memory statistics.
        unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) };
        let mut peak = 0;
        let mut found = (0, 0, 0);
        for _ in 0..SAMPLES {
            let before = NOW.load(Relaxed);
            PEAK.store(before, Relaxed);
            let mut idx = Index::open(&at).unwrap();
            let mut cache = QueryCache::new();
            let mut q = Query::new(&mut idx, &handle, &mut cache);
            for samples in [&mut cold, &mut warm] {
                let t = Instant::now();
                let v = q.validate(source, base).unwrap();
                samples.push(t.elapsed());
                let s = &v.summary;
                found = (
                    s.steps + s.annotations,
                    s.steps_in_doubt + s.annotations_in_doubt,
                    v.unchecked_sources,
                );
                assert_eq!(found.0 == 0, what.starts_with("nothing"), "{what}");
            }
            peak = peak.max(PEAK.load(Relaxed) - before);
        }
        // SAFETY: as above.
        let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) };
        let (c, w) = (stats(cold), stats(warm));
        println!(
            "{what:<34} {:>8} {:>9} {:>9} {:>24} {:>24} {:>9.1} {:>10.1}",
            found.0,
            found.1,
            found.2,
            format!("{}/{}/{}", ms(c.0), ms(c.1), ms(c.2)),
            format!("{}/{}/{}", ms(w.0), ms(w.1), ms(w.2)),
            peak as f64 / 1e6,
            sqlite as f64 / 1e6,
        );
    }
    println!("load average after: {}", load_average());
}

/// A check of a branch that changed 1,000 files, over the main corpus with each file declaring its
/// package. The plan names 1,000 of its changes; `lost` also names an id that is nowhere, so every
/// stored file is looked at.
#[test]
#[ignore = "slow: a check at a million definitions"]
fn check_at_scale() {
    const SAMPLES: usize = 15;
    const CHANGED: usize = 1_000;
    let dir = init("query-bench-check");
    let total = std::env::var("ARCH_LENS_BENCH_FILES")
        .map_or(FILES, |n| n.parse().expect("a number of files"));
    let (code, ids) = corpus(total);
    println!("{total} files");
    let with_package = |(path, text): &(String, String)| {
        let package = path.rsplit_once('/').unwrap().0.replace('/', ".");
        (path.clone(), format!("ns {package}\n{text}"))
    };
    let mut files: Vec<(String, String)> = code.iter().map(with_package).collect();
    let chosen: Vec<usize> = (0..CHANGED).map(|i| i * (total / CHANGED)).collect();
    let edited: Vec<(String, String)> = chosen
        .iter()
        .map(|&f| {
            let (path, text) = &files[f];
            let id = &ids[f];
            let more = format!("fn {id}#extra extra pub 29 extra() parent={id}\n");
            (path.clone(), format!("{text}{more}"))
        })
        .collect();
    files.extend(meaning(&ids));
    files.push((".arch/system.json".to_owned(), system(false)));
    let plan = |more: &str| {
        let adds: Vec<String> = chosen
            .iter()
            .map(|&f| format!("\"{}#extra\"", ids[f]))
            .collect();
        let text = format!(
            r#"{{ "id": "ABC-1", "kind": "ticket", "title": "T", "result": null,
                "plan": {{ "nodes": {{ "add": [{}{more}] }} }} }}"#,
            adds.join(", ")
        );
        (".arch/tickets/ABC-1.json".to_owned(), text)
    };
    let mut stream = Stream::new();
    stream.commit("main", None, &files);
    for (name, more) in [("planned", ""), ("lost", ", \"t:nowhere\"")] {
        let mut changes = edited.clone();
        changes.push(plan(more));
        stream.commit(name, Some("refs/heads/main"), &changes);
    }
    stream.run(&dir);
    let at = folder("query-bench-check");
    let handle = open(&dir);
    println!("load average before: {}", load_average());
    for name in ["planned", "lost"] {
        let source = branch(name);
        let inputs = check_inputs(&handle, &source, Some("main"), Some("ABC-1")).unwrap();
        let BaseCommit::Found { commit } = &inputs.base else {
            panic!("{inputs:?}")
        };
        for source in [&Source::Commit(commit.parse().unwrap()), &source] {
            Index::open(&at)
                .unwrap()
                .index_source(&handle, source, &PathFilter::all(), &registry())
                .unwrap();
        }
        let mut idx = Index::open(&at).unwrap();
        let mut cache = QueryCache::new();
        let mut times = Vec::new();
        let before = NOW.load(Relaxed);
        PEAK.store(before, Relaxed);
        for _ in 0..SAMPLES {
            let t = Instant::now();
            let c = Query::new(&mut idx, &handle, &mut cache)
                .check(&source, &inputs)
                .unwrap();
            times.push(t.elapsed());
            assert_eq!(c.summary.built, CHANGED as u64);
            assert_eq!(c.summary.not_built, u64::from(name == "lost"));
        }
        let peak = PEAK.load(Relaxed) - before;
        let (p50, p99, max) = stats(times);
        println!(
            "check, {name:<8} {}/{}/{} ms, peak {:.1} MB",
            ms(p50),
            ms(p99),
            ms(max),
            peak as f64 / 1e6
        );
    }
    println!("load average after: {}", load_average());
}

/// How many files of 50,000 call the name of rank `rank`, about as in spring-framework: 30% of
/// them the most common one, 4% the hundredth, and few files each of the 24,000 there are.
fn files_calling_rank(rank: usize) -> f64 {
    let r = rank as f64;
    let share = if rank <= 100 {
        0.30 * r.powf(-0.45)
    } else {
        2.5 / r
    };
    share * FILES as f64
}

/// Names called in the corpus of [`callers_at_scale`].
const CALLED_NAMES: usize = 24_000;

/// SplitMix64, so that every run has the same corpus.
struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) as f64 / u64::MAX as f64
    }

    fn below(&mut self, n: usize) -> usize {
        ((self.next() * n as f64) as usize).min(n - 1)
    }
}

/// [`FILES`] classes of 20 definitions. A method's name is called in as many files as in
/// spring-framework: 0.5% of the files or more for a tenth of the methods, 7% or more for a
/// hundredth, and by next to none for half. Each name a file calls is called three times, half
/// of them on a class that is named.
fn calling_corpus() -> (Vec<(String, String)>, Vec<String>) {
    let mut random = Random(172);
    let mut calls: Vec<Vec<usize>> = vec![Vec::new(); FILES];
    for rank in 1..=CALLED_NAMES {
        for _ in 0..files_calling_rank(rank).ceil() as usize {
            calls[random.below(FILES)].push(rank);
        }
    }
    let mut files = Vec::with_capacity(FILES);
    let mut ids = Vec::new();
    for (f, called) in calls.iter().enumerate() {
        let dir = spread_dir(f % SPREAD_DIRS).0;
        let class = format!("t:{}.C{f}", dir.replace('/', "."));
        let mut text = format!("type {class} C{f} pub 9999\n");
        for m in 0..19 {
            let rank = 350.0 * (random.next() / 0.1).powf(1.0 / 0.648);
            let name = if rank < CALLED_NAMES as f64 {
                format!("n{}", (rank as usize).max(1))
            } else {
                format!("quiet{f}x{m}")
            };
            text.push_str(&format!(
                "fn {class}#{m}{name} {name} pub 9999 {name}(String,int) parent={class}\n"
            ));
            ids.push(format!("{class}#{m}{name}"));
        }
        for (i, rank) in called.iter().enumerate() {
            for again in 0..3 {
                let from = 1 + (i + again) % 19;
                let on = if random.next() < 0.5 {
                    let c = random.below(FILES);
                    let dir = spread_dir(c % SPREAD_DIRS).0.replace('/', ".");
                    format!(" recv=x type=t:{dir}.C{c}")
                } else {
                    String::new()
                };
                text.push_str(&format!("call {from} n{rank} 2{on}\n"));
            }
        }
        files.push((format!("{dir}/C{f}.lnk"), text));
    }
    (files, ids)
}

#[test]
#[ignore = "slow: callers in a corpus of a million definitions"]
fn callers_at_scale() {
    let name = "query-bench-callers";
    let dir = init(name);
    let (files, ids) = calling_corpus();
    // One more file, with as many names as one file may store.
    let mut most = String::from("fn t:most most pub 99999 most()\n");
    for i in 0..4_096 {
        most.push_str(&format!("call 0 most{i} 0\n"));
    }
    let mut stream = Stream::new();
    stream.commit("main", None, &files);
    stream.commit(
        "most",
        Some("refs/heads/main"),
        &[("most.lnk".to_owned(), most)],
    );
    stream.run(&dir);
    drop(files);
    let (at, handle, registry) = (folder(name), open(&dir), support::link::registry(1));
    println!("load average {}", load_average());
    let mut idx = Index::open(&at).unwrap();
    for name in ["main", "most"] {
        let started = Instant::now();
        let report = idx
            .index_source(&handle, &branch(name), &PathFilter::all(), &registry)
            .unwrap();
        println!(
            "indexed {name}: {} parsed in {:?}, write-ahead log at most {:.1} MiB",
            report.parsed,
            started.elapsed(),
            report.wal_peak_bytes as f64 / f64::from(1 << 20)
        );
    }
    drop(idx);
    let conn = support::index::raw(&at);
    let size = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    println!(
        "{} definitions, {} names in {:.1} MiB of {:.1}, and {:.1} MiB of lists in the files' rows",
        size("SELECT count(*) FROM defs"),
        size("SELECT count(*) FROM call_names"),
        size("SELECT sum(pgsize) FROM dbstat WHERE name = 'call_names'") as f64
            / f64::from(1 << 20),
        size("SELECT sum(pgsize) FROM dbstat") as f64 / f64::from(1 << 20),
        size("SELECT sum(length(call_names)) FROM blobs") as f64 / f64::from(1 << 20),
    );
    drop(conn);

    let mut idx = Index::open(&at).unwrap();
    let started = Instant::now();
    idx.check().unwrap();
    println!("checked the whole index in {:?}", started.elapsed());
    for pass in ["first reads", "read before"] {
        let (mut whole, mut pages) = (Vec::new(), Vec::new());
        let (mut searched, mut callers, mut cut) = (0, 0, 0);
        PEAK.store(NOW.load(Relaxed), Relaxed);
        let held = NOW.load(Relaxed);
        for i in 0..1_500 {
            let id = &ids[(i * 7_919) % ids.len()];
            let started = Instant::now();
            let mut after = None;
            loop {
                let page_started = Instant::now();
                let page = idx
                    .callers(&registry, "refs/heads/main", id, after.as_ref())
                    .unwrap()
                    .unwrap();
                pages.push(page_started.elapsed());
                searched += page.files_searched;
                callers += page.callers.len();
                cut += page.files_cut;
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            whole.push(started.elapsed());
        }
        let p90 = {
            let mut sorted = whole.clone();
            sorted.sort_unstable();
            sorted[sorted.len() * 9 / 10]
        };
        let count = pages.len();
        let (p50, p99, worst) = stats(whole);
        let (_, page_p99, page_worst) = stats(pages);
        println!(
            "{pass}: whole answer p50 {} p90 {} p99 {} worst {} ms; {count} pages, p99 {} worst {} ms; \
             {searched} files searched, {cut} cut, {callers} callers; {:.0} MiB held at most",
            ms(p50),
            ms(p90),
            ms(p99),
            ms(worst),
            ms(page_p99),
            ms(page_worst),
            (PEAK.load(Relaxed) - held) as f64 / f64::from(1 << 20)
        );
    }
    println!("load average {}", load_average());
}
