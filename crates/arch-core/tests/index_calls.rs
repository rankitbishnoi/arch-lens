//! Call edges: one file's call sites joined to its list's definitions by the pack that stored
//! the file, at query time.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::collections::BTreeSet;

use arch_core::extract::{
    CallLabel, CallLinker, CallSite, CallTarget, DefinitionKind, FileExtraction, LanguagePack,
    PackError, PackRegistry, Stop, Symbols,
};
use arch_core::index::{CallEdges, Index, IndexOptions};
use support::index::{branch, folder, index_with, is_rebuilt, open, raw, settled};
use support::toy::{TOY, ToyPack};
use support::{commit_all, git, init, write};

/// The toy syntax, on `.lnk` files, with simple joining rules:
///
/// - a call with a receiver type: the children of that type with the call's name, `Resolved`
///   when there is one and `Guessed` for each when there are more;
/// - a call without one: `Guessed` when exactly one callable in the list has that name;
/// - a call named `spin`: looks up new labels until the lookups stop;
/// - a call named `hammer`: looks up the same id until the lookups stop;
/// - a call named `fan`: names 10,000 targets with ids of 8 KiB, without looking them up;
/// - a call named `quit`: stops on its own, with no lookup;
/// - `longkeys` and `sweep`: look up long keys, and many labels under one parent;
/// - `each`: reads its caller's id through, counting it, then guesses `t:B#go`;
/// - `once`: the same, but reads each caller's id once for all of its calls;
/// - a call whose name starts with `idle`: finds nothing, with no lookup.
struct LinkPack(u32);

const LINK: ToyPack = ToyPack {
    name: "link",
    version: 1,
    extensions: &["lnk"],
};

impl LanguagePack for LinkPack {
    fn name(&self) -> &'static str {
        "link"
    }

    fn version(&self) -> u32 {
        self.0
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lnk"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        LINK.extract(bytes)
    }

    fn call_linker<'a>(&'a self, file: &'a FileExtraction) -> Option<Box<dyn CallLinker + 'a>> {
        Some(Box::new(Linker {
            file,
            read: BTreeSet::new(),
        }))
    }
}

/// The linker for one file.
struct Linker<'a> {
    file: &'a FileExtraction,
    /// The callers whose ids `once` has read.
    read: BTreeSet<u32>,
}

impl Linker<'_> {
    /// Reads the caller's id through, counting it.
    fn read_caller(&self, call: &CallSite, symbols: &mut dyn Symbols) -> Result<(), Stop> {
        let caller = call.caller.expect("core joins calls with a caller");
        symbols.spend(self.file.definitions[caller as usize].id.len())
    }
}

impl CallLinker for Linker<'_> {
    fn link(
        &mut self,
        call: &CallSite,
        symbols: &mut dyn Symbols,
    ) -> Result<Vec<CallTarget>, Stop> {
        match call.name.as_str() {
            "spin" => {
                for i in 0.. {
                    symbols.by_label(&format!("nothing{i}"), 2)?;
                }
            }
            "longkeys" => {
                let key = "k".repeat(100_000);
                for _ in 0..50 {
                    symbols.by_id(&key)?;
                }
                return Ok(Vec::new());
            }
            "sweep" => {
                for i in 0..100 {
                    symbols.children("t:B", &format!("l{i}"))?;
                }
                return Ok(Vec::new());
            }
            "quit" => return Err(Stop::new()),
            "hammer" => loop {
                symbols.by_id("t:B")?;
            },
            "once" => {
                if self.read.insert(call.caller.expect("a caller")) {
                    self.read_caller(call, symbols)?;
                }
                return Ok(vec![CallTarget::new("t:B#go", CallLabel::Guessed)]);
            }
            "each" => {
                self.read_caller(call, symbols)?;
                return Ok(vec![CallTarget::new("t:B#go", CallLabel::Guessed)]);
            }
            "fan" => {
                let long = "x".repeat(8 << 10);
                return Ok((0..10_000)
                    .map(|i| CallTarget::new(format!("t:{i:05}{long}"), CallLabel::Guessed))
                    .collect());
            }
            name if name.starts_with("idle") => return Ok(Vec::new()),
            _ => {}
        }
        if let Some(t) = &call.receiver_type {
            let found = symbols.children(&t.name, &call.name)?;
            let label = if found.len() == 1 {
                CallLabel::Resolved
            } else {
                CallLabel::Guessed
            };
            return Ok(found
                .iter()
                .map(|s| CallTarget::new(s.definition.id.clone(), label))
                .collect());
        }
        let all = symbols.by_label(&call.name, 3)?;
        let found: Vec<_> = all
            .iter()
            .filter(|s| s.definition.kind == DefinitionKind::Callable)
            .collect();
        Ok(match found.as_slice() {
            [only] => vec![CallTarget::new(
                only.definition.id.clone(),
                CallLabel::Guessed,
            )],
            _ => Vec::new(),
        })
    }
}

fn registry(version: u32) -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(TOY)).unwrap();
    registry.register(Box::new(LinkPack(version))).unwrap();
    registry
}

const MAIN: &str = "refs/heads/main";

/// The caller: `t:A#run` calls `go` on `t:B` twice (lines 3 and 5), `go` with no receiver
/// type, and `stop` on `t:B`.
const CALLER: &str = "type t:A A pub 7\n\
                      fn t:A#run run pub 7 run() parent=t:A\n\
                      fn t:A#other other pub 7 other() parent=t:A start=2\n\
                      call 1 go 0 type=t:B\n\
                      call 2 stop 0 type=t:B\n\
                      call 1 go 0 type=t:B\n\
                      call 1 go 0\n";

fn edges(idx: &mut Index, registry: &PackRegistry, list: &str, path: &str) -> CallEdges {
    idx.call_edges(registry, list, path)
        .expect("join the calls")
        .expect("the list holds the path")
}

fn triples(edges: &CallEdges) -> Vec<(&str, &str, CallLabel)> {
    edges
        .edges
        .iter()
        .map(|e| (e.from.as_str(), e.to.as_str(), e.label))
        .collect()
}

#[test]
fn the_same_file_resolves_by_what_the_list_holds() {
    let name = "calls-by-list";
    let dir = init(name);
    write(&dir, "a.lnk", CALLER);
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 3\nfn t:B#go go pub 3 go() parent=t:B\nfn t:B#stop stop pub 3 stop() parent=t:B\n",
    );
    commit_all(&dir, "one go");
    git(&dir, &["checkout", "-q", "-b", "two"]);
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 4\nfn t:B#go go pub 4 go() parent=t:B\nfn t:B#go2 go pub 4 go(int) parent=t:B\nfn t:B#stop stop pub 4 stop() parent=t:B\n",
    );
    commit_all(&dir, "two gos");
    git(&dir, &["checkout", "-q", "-b", "none"]);
    git(&dir, &["rm", "-q", "b.lnk"]);
    commit_all(&dir, "no callee");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    let handle = open(&dir);
    for b in ["main", "two", "none"] {
        index_with(&mut idx, &handle, &branch(b), &registry);
    }

    let one = edges(&mut idx, &registry, MAIN, "a.lnk");
    assert_eq!(
        triples(&one),
        [
            ("t:A#other", "t:B#stop", CallLabel::Resolved),
            ("t:A#run", "t:B#go", CallLabel::Resolved),
        ]
    );
    // Two calls with a receiver type and one guess by name, all to the same target: one edge,
    // resolved, with each line under its own label.
    assert_eq!(one.edges[1].resolved_lines, [3, 5]);
    assert_eq!(one.edges[1].guessed_lines, [6]);
    assert!(!one.truncated && !one.unlinked);

    let two = edges(&mut idx, &registry, "refs/heads/two", "a.lnk");
    assert_eq!(
        triples(&two),
        [
            ("t:A#other", "t:B#stop", CallLabel::Resolved),
            ("t:A#run", "t:B#go", CallLabel::Guessed),
            ("t:A#run", "t:B#go2", CallLabel::Guessed),
        ]
    );

    let none = edges(&mut idx, &registry, "refs/heads/none", "a.lnk");
    assert_eq!(none, CallEdges::default());
}

#[test]
fn files_without_edges_and_missing_paths() {
    let name = "calls-no-edges";
    let dir = init(name);
    write(&dir, "a.lnk", CALLER);
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 2\nfn t:B#go go pub 2 go() parent=t:B\n",
    );
    write(&dir, "broken.lnk", "boom\n");
    // The toy pack stores call sites but does not join them, which the answer says.
    write(
        &dir,
        "c.toy",
        "type t:C C pub 3\nfn t:C#x x pub 3 x() parent=t:C\ncall 1 go 0 type=t:B\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);

    let not_joined = edges(&mut idx, &registry, MAIN, "c.toy");
    assert!(not_joined.unlinked && not_joined.edges.is_empty() && !not_joined.truncated);
    let failed = edges(&mut idx, &registry, MAIN, "broken.lnk");
    assert!(failed.unlinked && failed.edges.is_empty() && !failed.truncated);
    assert_eq!(idx.call_edges(&registry, MAIN, "nope.lnk").unwrap(), None);
    assert_eq!(
        idx.call_edges(&registry, "refs/heads/nope", "a.lnk")
            .unwrap(),
        None
    );
    // A registry whose pack has another version did not store the file: no edges.
    let newer = self::registry(2);
    let unlinked = edges(&mut idx, &newer, MAIN, "a.lnk");
    assert!(unlinked.unlinked && unlinked.edges.is_empty() && !unlinked.truncated);
    assert_eq!(
        triples(&edges(&mut idx, &registry, MAIN, "a.lnk")),
        [("t:A#run", "t:B#go", CallLabel::Resolved)]
    );
}

#[test]
fn lookups_past_the_limit_report_truncated() {
    let name = "calls-truncated";
    let dir = init(name);
    write(
        &dir,
        "a.lnk",
        "type t:A A pub 5\n\
         fn t:A#run run pub 5 run() parent=t:A\n\
         call 1 go 0 type=t:B\n\
         call 1 spin 0\n\
         call 1 stop 0 type=t:B\n",
    );
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 3\nfn t:B#go go pub 3 go() parent=t:B\nfn t:B#stop stop pub 3 stop() parent=t:B\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    let found = edges(&mut idx, &registry, MAIN, "a.lnk");
    // The edges before the stop are kept; the call after it is not joined.
    assert!(found.truncated);
    assert_eq!(
        triples(&found),
        [("t:A#run", "t:B#go", CallLabel::Resolved)]
    );
}

#[test]
fn more_definitions_than_a_lookup_returns_report_truncated() {
    let name = "calls-wide";
    let dir = init(name);
    write(&dir, "a.lnk", CALLER);
    let mut wide = String::from("type t:B B pub 100\n");
    for i in 0..70 {
        wide.push_str(&format!("fn t:B#go{i:02} go pub 100 go() parent=t:B\n"));
    }
    write(&dir, "b.lnk", wide);
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    // More than a lookup returns stops the join, rather than handing the pack part of the
    // answer as if it were whole: the first call already needs it.
    let found = edges(&mut idx, &registry, MAIN, "a.lnk");
    assert!(found.truncated);
    assert_eq!(found.edges, []);
}

#[test]
fn damage_in_a_looked_up_file_rebuilds() {
    let name = "calls-damage";
    let dir = init(name);
    write(&dir, "a.lnk", CALLER);
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 2\nfn t:B#go go pub 2 go() parent=t:B\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let at = folder(name);
    let mut idx = Index::open(&at).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    drop(idx);
    raw(&at)
        .execute(
            "UPDATE defs SET signature = 'changed' WHERE id = 't:B#go'",
            [],
        )
        .unwrap();
    let mut idx = Index::open(&at).unwrap();
    let result = settled(|| idx.call_edges(&registry, MAIN, "a.lnk"));
    assert!(is_rebuilt(&result), "{result:?}");
}

#[test]
fn repeated_answers_and_large_answers_report_truncated() {
    let name = "calls-repeated";
    let dir = init(name);
    write(
        &dir,
        "a.lnk",
        "type t:A A pub 6\n\
         fn t:A#run run pub 6 run() parent=t:A\n\
         call 1 go 0 type=t:B\n\
         call 1 hammer 0\n\
         call 1 stop 0 type=t:B\n",
    );
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 3\nfn t:B#go go pub 3 go() parent=t:B\nfn t:B#stop stop pub 3 stop() parent=t:B\n",
    );
    write(
        &dir,
        "c.lnk",
        "type t:C C pub 3\nfn t:C#x x pub 3 x() parent=t:C\ncall 1 fan 0\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    // Answers from what was already looked up still count.
    let hammered = edges(&mut idx, &registry, MAIN, "a.lnk");
    assert!(hammered.truncated);
    assert_eq!(
        triples(&hammered),
        [("t:A#run", "t:B#go", CallLabel::Resolved)]
    );
    // The edges found count towards what a join may hold: 10,000 edges of 8 KiB ids are past
    // a 16 MiB edge budget.
    drop(idx);
    let options = IndexOptions::default().with_join_edge_bytes(16 << 20);
    let mut idx = Index::open_with(folder_of(name), options).unwrap();
    let fanned = edges(&mut idx, &registry, MAIN, "c.lnk");
    assert!(fanned.truncated);
    assert!(fanned.edges.len() < 10_000, "{}", fanned.edges.len());
}

/// The index folder of test `name`, without wiping it.
fn folder_of(name: &str) -> std::path::PathBuf {
    support::root().join("index-folders").join(name)
}

#[test]
fn lookup_keys_and_scanned_files_count_towards_their_limits() {
    let name = "calls-keys";
    let dir = init(name);
    write(
        &dir,
        "a.lnk",
        "type t:A A pub 4\n\
         fn t:A#run run pub 4 run() parent=t:A\n\
         call 1 longkeys 0\n\
         call 1 sweep 0\n",
    );
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 2\nfn t:B#go go pub 2 go() parent=t:B\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    drop(idx);
    // Lookups that find nothing still cost their keys: 50 keys of 100,000 bytes are past 1 MiB.
    let options = IndexOptions::default().with_join_work_bytes(1 << 20);
    let mut idx = Index::open_with(folder_of(name), options).unwrap();
    let keyed = edges(&mut idx, &registry, MAIN, "a.lnk");
    assert!(keyed.truncated);
    drop(idx);
    // A members lookup reads its parent's file through once, to index it: b.lnk's two
    // definitions are past 16 bytes.
    let options = IndexOptions::default().with_join_scanned_bytes(16);
    let mut idx = Index::open_with(folder_of(name), options).unwrap();
    let swept = idx
        .call_edges(&registry, MAIN, "a.lnk")
        .expect("join")
        .expect("the path");
    assert!(swept.truncated);
}

#[test]
fn a_stop_the_pack_makes_itself_reports_truncated() {
    let name = "calls-quit";
    let dir = init(name);
    write(
        &dir,
        "a.lnk",
        "type t:A A pub 5\n\
         fn t:A#run run pub 5 run() parent=t:A\n\
         call 1 go 0 type=t:B\n\
         call 1 quit 0\n\
         call 1 stop 0 type=t:B\n",
    );
    write(
        &dir,
        "b.lnk",
        "type t:B B pub 3\nfn t:B#go go pub 3 go() parent=t:B\nfn t:B#stop stop pub 3 stop() parent=t:B\n",
    );
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open(folder(name)).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    let found = edges(&mut idx, &registry, MAIN, "a.lnk");
    assert!(found.truncated);
    assert_eq!(
        triples(&found),
        [("t:A#run", "t:B#go", CallLabel::Resolved)]
    );
}

/// Indexes `files` as one branch and joins `a.lnk` with `options`.
fn joined(name: &str, files: &[(&str, String)], options: IndexOptions) -> CallEdges {
    let dir = init(name);
    for (path, text) in files {
        write(&dir, path, text);
    }
    commit_all(&dir, "base");
    let registry = registry(1);
    let mut idx = Index::open_with(folder(name), options).unwrap();
    index_with(&mut idx, &open(&dir), &branch("main"), &registry);
    edges(&mut idx, &registry, MAIN, "a.lnk")
}

#[test]
fn a_long_caller_id_costs_once() {
    // An id of 2 MB, longer than any pack writes, and 1,000 calls under it: read at every call
    // it is 2 GB, past the 1 GiB a join may work through; read once per caller it is nothing.
    let caller = |name: &str| {
        let id = format!("t:{}", "a".repeat(2_000_000));
        let mut text = format!("fn {id} run pub 1001 run()\n");
        text.push_str(&format!("call 0 {name} 0\n").repeat(1_000));
        text
    };
    let once = joined(
        "calls-caller-once",
        &[("a.lnk", caller("once"))],
        IndexOptions::default(),
    );
    assert!(!once.truncated);
    assert_eq!(once.edges.len(), 1);
    assert_eq!(once.edges[0].guessed_lines.len(), 1_000);
    let each = joined(
        "calls-caller-each",
        &[("a.lnk", caller("each"))],
        IndexOptions::default(),
    );
    assert!(each.truncated);
    // 536 ids of 2,000,002 bytes fit in 1 GiB, with the calls' own text.
    assert_eq!(each.edges[0].guessed_lines.len(), 536);
}

#[test]
fn the_ids_of_targets_named_are_charged() {
    // 81 MB of ids for one call, with nothing looked up.
    let fan = "fn t:A#run run pub 2 run()\ncall 0 fan 0\n".to_owned();
    let fanned = |name, work| {
        let options = IndexOptions::default().with_join_work_bytes(work);
        joined(name, &[("a.lnk", fan.clone())], options)
    };
    assert!(!fanned("calls-targets", 100 << 20).truncated);
    assert!(fanned("calls-targets-stopped", 1 << 20).truncated);
}

#[test]
fn a_forged_file_of_calls_is_charged() {
    // 300 calls with names of 10,000 bytes that look nothing up: 3 MB of calls.
    let mut text = String::from("fn t:A#run run pub 301 run()\n");
    for i in 0..300 {
        text.push_str(&format!("call 0 idle{}{i:04} 0\n", "n".repeat(10_000)));
    }
    let files = [("a.lnk", text)];
    let whole = joined("calls-many", &files, IndexOptions::default());
    assert!(!whole.truncated);
    let stopped = joined(
        "calls-many-stopped",
        &files,
        IndexOptions::default().with_join_work_bytes(1 << 20),
    );
    assert!(stopped.truncated);
}

#[test]
fn a_forged_argument_count_allocates_nothing() {
    let files = [
        (
            "a.lnk",
            format!(
                "fn t:A#run run pub 2 run()\ncall 0 go {} type=t:B args=-\n",
                u32::MAX
            ),
        ),
        (
            "b.lnk",
            "type t:B B pub 2\nfn t:B#go go pub 2 go() parent=t:B\n".to_owned(),
        ),
    ];
    let found = joined("calls-forged-arity", &files, IndexOptions::default());
    assert_eq!(
        triples(&found),
        [("t:A#run", "t:B#go", CallLabel::Resolved)]
    );
}

#[test]
fn edges_past_the_budget_report_truncated() {
    // Three edges of about 330 bytes each. The join stops at the edge that passes the budget,
    // here the second.
    let files = [
        (
            "a.lnk",
            "fn t:A#run run pub 4 run()\ncall 0 x 0 type=t:B\ncall 0 y 0 type=t:B\ncall 0 z 0 type=t:B\n"
                .to_owned(),
        ),
        (
            "b.lnk",
            "type t:B B pub 4\nfn t:B#x x pub 4 x() parent=t:B\nfn t:B#y y pub 4 y() parent=t:B\nfn t:B#z z pub 4 z() parent=t:B\n"
                .to_owned(),
        ),
    ];
    let whole = joined("calls-edge-budget", &files, IndexOptions::default());
    assert_eq!((whole.edges.len(), whole.truncated), (3, false));
    let cut = joined(
        "calls-edge-budget-cut",
        &files,
        IndexOptions::default().with_join_edge_bytes(600),
    );
    assert!(cut.truncated);
    assert_eq!(cut.edges, whole.edges[..2]);
}
