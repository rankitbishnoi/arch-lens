//! Writing and listing ticket records: canonical bytes, keys, freezing, the lock, confinement.
//!
//! Unix only: writes need `flock` and are refused elsewhere.
#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use arch_core::git_reader::{Error, GitReader, Oversized, ReadLimits, ReaderHandle, Source};
use arch_core::schema::{
    Approval, ApprovalStatus, ChangeSet, FileKind, MeaningFile, Plan, TicketKind, TicketRecord,
    TicketSettings, parse_file,
};
use arch_core::tickets::{ListProblem, TicketError, TicketStore, TicketUpdate, list_tickets};

fn handle(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the fixture")
        .handle()
}

fn store(dir: &Path) -> TicketStore {
    store_with(dir, TicketSettings::default())
}

fn store_with(dir: &Path, settings: TicketSettings) -> TicketStore {
    TicketStore::new(&handle(dir), &settings).expect("a store")
}

fn pattern(pattern: &str) -> TicketSettings {
    TicketSettings {
        key_pattern: pattern.to_owned(),
        ..TicketSettings::default()
    }
}

fn ticket(id: &str) -> TicketRecord {
    TicketRecord {
        schema_url: None,
        id: id.to_owned(),
        kind: TicketKind::Ticket,
        parent: None,
        title: "Cache article reads".to_owned(),
        external_url: None,
        branch: None,
        status: None,
        plan: None,
        result: None,
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn approval(by: &str) -> Approval {
    Approval {
        status: ApprovalStatus::Approved,
        by: by.to_owned(),
        date: "2026-12-14".to_owned(),
        note: None,
    }
}

fn full_ticket() -> TicketRecord {
    let mut record = ticket("XAP-34");
    record.schema_url = Some("../schema.json".to_owned());
    record.parent = Some("XAP-10".to_owned());
    record.external_url = Some("https://t.example/XAP-34".to_owned());
    record.branch = Some("feat/XAP-34".to_owned());
    record.status = Some("in_progress".to_owned());
    record.plan = Some(Plan {
        nodes: ChangeSet {
            add: ids(&["java:a.B#d()", "java:a.B#c()", "java:a.B#d()"]),
            modify: ids(&["java:a.B#e()"]),
            remove: Vec::new(),
        },
        flows: ChangeSet {
            add: ids(&["api:GET:/articles/:id"]),
            ..ChangeSet::default()
        },
        approvals: [("arch".to_owned(), approval("a@example.com"))].into(),
    });
    record
}

const GOLDEN: &str = r#"{
  "$schema": "../schema.json",
  "branch": "feat/XAP-34",
  "externalUrl": "https://t.example/XAP-34",
  "id": "XAP-34",
  "kind": "ticket",
  "parent": "XAP-10",
  "plan": {
    "approvals": {
      "arch": {
        "by": "a@example.com",
        "date": "2026-12-14",
        "status": "approved"
      }
    },
    "flows": {
      "add": [
        "api:GET:/articles/:id"
      ]
    },
    "nodes": {
      "add": [
        "java:a.B#c()",
        "java:a.B#d()"
      ],
      "modify": [
        "java:a.B#e()"
      ]
    }
  },
  "result": null,
  "status": "in_progress",
  "title": "Cache article reads"
}
"#;

fn record_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!(".arch/tickets/{key}.json"))
}

fn read_text(dir: &Path, key: &str) -> String {
    std::fs::read_to_string(record_path(dir, key)).expect("the record is there")
}

fn parse(text: &str) -> TicketRecord {
    match parse_file(FileKind::Ticket, Path::new("t.json"), text).expect("parses") {
        MeaningFile::Ticket(record) => record,
        other => panic!("not a ticket: {other:?}"),
    }
}

/// Every file under `dir`, repository-relative, outside `.git`.
fn files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, out);
            } else {
                out.push(path.strip_prefix(root).unwrap().display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

#[test]
fn store_golden_bytes() {
    let dir = support::init("tickets_golden");
    let written = store(&dir).create(&full_ticket()).unwrap();
    assert_eq!(read_text(&dir, "XAP-34"), GOLDEN);
    assert_eq!(
        written.plan.unwrap().nodes.add,
        ids(&["java:a.B#c()", "java:a.B#d()"])
    );
    assert_eq!(files_under(&dir), [".arch/tickets/XAP-34.json"]);
}

#[test]
fn store_plan_lists_sorted_and_deduplicated() {
    let dir = support::init("tickets_lists");
    let store = store(&dir);
    store.create(&ticket("XAP-1")).unwrap();
    let change = TicketUpdate {
        plan_nodes: Some(ChangeSet {
            add: ids(&["z", "a", "z", "m"]),
            modify: ids(&["b", "b"]),
            remove: ids(&["y", "x"]),
        }),
        ..TicketUpdate::default()
    };
    let written = store.update("XAP-1", &change).unwrap();
    let nodes = &written.plan.as_ref().unwrap().nodes;
    assert_eq!(nodes.add, ids(&["a", "m", "z"]));
    assert_eq!(nodes.modify, ids(&["b"]));
    assert_eq!(nodes.remove, ids(&["x", "y"]));
    assert_eq!(parse(&read_text(&dir, "XAP-1")), written);
}

#[test]
fn store_written_record_parses_back_equal() {
    let dir = support::init("tickets_round_trip");
    let written = store(&dir).create(&full_ticket()).unwrap();
    assert_eq!(parse(&read_text(&dir, "XAP-34")), written);
}

#[test]
fn store_update_keeps_unchanged_fields() {
    let dir = support::init("tickets_keep");
    let store = store(&dir);
    store.create(&full_ticket()).unwrap();
    let change = TicketUpdate {
        status: Some(Some("in_review".to_owned())),
        ..TicketUpdate::default()
    };
    store.update("XAP-34", &change).unwrap();
    assert_eq!(
        read_text(&dir, "XAP-34"),
        GOLDEN.replace("\"in_progress\"", "\"in_review\"")
    );
}

#[test]
fn store_update_clears_only_what_it_names() {
    let dir = support::init("tickets_clear");
    let store = store(&dir);
    store.create(&full_ticket()).unwrap();
    let change = TicketUpdate {
        branch: Some(None),
        approvals: BTreeMap::from([("arch".to_owned(), None)]),
        ..TicketUpdate::default()
    };
    let written = store.update("XAP-34", &change).unwrap();
    let mut expected = full_ticket();
    expected.branch = None;
    let plan = expected.plan.as_mut().unwrap();
    plan.approvals.clear();
    plan.nodes.add = ids(&["java:a.B#c()", "java:a.B#d()"]);
    assert_eq!(written, expected);
    assert_eq!(parse(&read_text(&dir, "XAP-34")), expected);

    let cleared = store
        .update(
            "XAP-34",
            &TicketUpdate {
                clear_plan: true,
                ..TicketUpdate::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.plan, None);
    assert_eq!(cleared.status.as_deref(), Some("in_progress"));
}

#[cfg(unix)]
#[test]
fn store_empty_update_leaves_file_untouched() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = support::init("tickets_noop");
    let store = store(&dir);
    store.create(&full_ticket()).unwrap();
    let before = std::fs::metadata(record_path(&dir, "XAP-34")).unwrap();
    store.update("XAP-34", &TicketUpdate::default()).unwrap();
    let same_status = TicketUpdate {
        status: Some(Some("in_progress".to_owned())),
        ..TicketUpdate::default()
    };
    store.update("XAP-34", &same_status).unwrap();
    let after = std::fs::metadata(record_path(&dir, "XAP-34")).unwrap();
    // A rename would give the path a new inode.
    assert_eq!(before.ino(), after.ino());
    assert_eq!(read_text(&dir, "XAP-34"), GOLDEN);
}

#[test]
fn store_approval_update_keeps_node_change() {
    let dir = support::init("tickets_merge");
    let store = store(&dir);
    store.create(&ticket("XAP-1")).unwrap();
    let agent = TicketUpdate {
        plan_nodes: Some(ChangeSet {
            add: ids(&["n1"]),
            ..ChangeSet::default()
        }),
        ..TicketUpdate::default()
    };
    let ui = |by: &str| TicketUpdate {
        approvals: BTreeMap::from([("arch".to_owned(), Some(approval(by)))]),
        ..TicketUpdate::default()
    };
    // The UI approves, then the agent changes nodes, then the UI approves again.
    store.update("XAP-1", &ui("first@example.com")).unwrap();
    let after_agent = store.update("XAP-1", &agent).unwrap().plan.unwrap();
    assert_eq!(after_agent.approvals["arch"].by, "first@example.com");
    assert_eq!(after_agent.nodes.add, ids(&["n1"]));
    let written = store.update("XAP-1", &ui("second@example.com")).unwrap();
    let plan = written.plan.unwrap();
    assert_eq!(plan.nodes.add, ids(&["n1"]));
    assert_eq!(plan.approvals["arch"].by, "second@example.com");

    store.update("XAP-1", &ui("third@example.com")).unwrap();
    let flows = TicketUpdate {
        plan_flows: Some(ChangeSet {
            add: ids(&["f1"]),
            ..ChangeSet::default()
        }),
        ..TicketUpdate::default()
    };
    let written = store.update("XAP-1", &flows).unwrap();
    let plan = written.plan.unwrap();
    assert_eq!(plan.nodes.add, ids(&["n1"]));
    assert_eq!(plan.flows.add, ids(&["f1"]));
    assert_eq!(plan.approvals["arch"].by, "third@example.com");
}

#[test]
fn store_parallel_updates_all_land() {
    let dir = support::init("tickets_parallel");
    store(&dir).create(&ticket("XAP-1")).unwrap();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let store = store(&dir);
            std::thread::spawn(move || {
                let change = TicketUpdate {
                    approvals: BTreeMap::from([(
                        format!("gate{i}"),
                        Some(approval("a@example.com")),
                    )]),
                    ..TicketUpdate::default()
                };
                store.update("XAP-1", &change).unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let record = parse(&read_text(&dir, "XAP-1"));
    assert_eq!(record.plan.unwrap().approvals.len(), 8);
    assert_eq!(files_under(&dir), [".arch/tickets/XAP-1.json"]);
}

#[test]
fn store_create_refuses_existing() {
    let dir = support::init("tickets_exists");
    let store = store(&dir);
    store.create(&ticket("XAP-1")).unwrap();
    let mut other = ticket("XAP-1");
    other.title = "Another".to_owned();
    let error = store.create(&other).unwrap_err();
    assert!(
        matches!(error, TicketError::AlreadyExists { .. }),
        "{error}"
    );
    assert_eq!(
        parse(&read_text(&dir, "XAP-1")).title,
        "Cache article reads"
    );
}

#[test]
fn store_update_refuses_missing() {
    let dir = support::init("tickets_missing");
    let error = store(&dir)
        .update("XAP-1", &TicketUpdate::default())
        .unwrap_err();
    assert!(matches!(error, TicketError::NotFound { .. }), "{error}");
    assert!(!dir.join(".arch").exists(), "update created directories");
    // With the directory there but no record, still nothing is created.
    std::fs::create_dir_all(dir.join(".arch/tickets")).unwrap();
    let error = store(&dir)
        .update("XAP-1", &TicketUpdate::default())
        .unwrap_err();
    assert!(matches!(error, TicketError::NotFound { .. }), "{error}");
    assert!(files_under(&dir).is_empty());
}

#[test]
fn store_update_leaves_unparseable_record_alone() {
    let dir = support::init("tickets_unparseable");
    support::write(&dir, ".arch/tickets/XAP-2.json", [0xff, 0xfe, b'{', b'}']);
    let error = store(&dir)
        .update("XAP-2", &TicketUpdate::default())
        .unwrap_err();
    assert!(
        matches!(&error, TicketError::Schema(e) if e.message.contains("UTF-8")),
        "{error}"
    );
    let broken = "{ \"id\": \"XAP-1\", \"kind\": \"ticket\" ";
    support::write(&dir, ".arch/tickets/XAP-1.json", broken);
    let change = TicketUpdate {
        title: Some("t".to_owned()),
        ..TicketUpdate::default()
    };
    let error = store(&dir).update("XAP-1", &change).unwrap_err();
    assert!(matches!(error, TicketError::Schema(_)), "{error}");
    assert_eq!(read_text(&dir, "XAP-1"), broken);
}

#[test]
fn store_update_refuses_id_not_matching_key() {
    let dir = support::init("tickets_id_mismatch");
    let text = r#"{ "id": "XAP-2", "kind": "ticket", "title": "t", "result": null }"#;
    support::write(&dir, ".arch/tickets/XAP-1.json", text);
    let error = store(&dir)
        .update("XAP-1", &TicketUpdate::default())
        .unwrap_err();
    assert!(
        matches!(&error, TicketError::IdMismatch { id, .. } if id == "XAP-2"),
        "{error}"
    );
    assert_eq!(read_text(&dir, "XAP-1"), text);
}

#[test]
fn store_rejects_epic_with_plan() {
    let dir = support::init("tickets_epic");
    let store = store(&dir);
    let mut epic = ticket("XAP-10");
    epic.kind = TicketKind::Epic;
    epic.plan = Some(Plan::default());
    let error = store.create(&epic).unwrap_err();
    assert!(
        matches!(&error, TicketError::Invalid { field, .. } if field == "plan"),
        "{error}"
    );
    assert!(
        !dir.join(".arch").exists(),
        "a refused create made directories"
    );

    epic.plan = None;
    store.create(&epic).unwrap();
    let before = read_text(&dir, "XAP-10");
    let change = TicketUpdate {
        plan_nodes: Some(ChangeSet::default()),
        ..TicketUpdate::default()
    };
    let error = store.update("XAP-10", &change).unwrap_err();
    assert!(
        matches!(&error, TicketError::Invalid { field, .. } if field == "plan"),
        "{error}"
    );
    assert_eq!(read_text(&dir, "XAP-10"), before);
}

#[test]
fn store_traversal_refused_under_any_pattern() {
    let root = support::fresh("tickets_traversal");
    let dir = root.join("repo");
    std::fs::create_dir(&dir).unwrap();
    support::git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    let store = store_with(&dir, pattern(".*"));
    for id in ["../../x", "../x", "a/b", ".x", "..", "x/"] {
        let error = store.create(&ticket(id)).unwrap_err();
        assert!(
            matches!(error, TicketError::InvalidKey { .. }),
            "{id}: {error}"
        );
        let error = store.update(id, &TicketUpdate::default()).unwrap_err();
        assert!(
            matches!(error, TicketError::InvalidKey { .. }),
            "{id}: {error}"
        );
    }
    assert!(files_under(&root).is_empty(), "{:?}", files_under(&root));
}

#[test]
fn store_rejects_bad_id_and_parent() {
    let dir = support::init("tickets_bad_keys");
    let store = store(&dir);
    let error = store.create(&ticket("xap-1")).unwrap_err();
    let TicketError::InvalidKey { key, reason } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(key, "xap-1");
    assert!(reason.contains(r"[A-Z][A-Z0-9]+-\d+"), "{reason}");

    let mut child = ticket("XAP-2");
    child.parent = Some("epic one".to_owned());
    assert!(matches!(
        store.create(&child).unwrap_err(),
        TicketError::InvalidKey { .. }
    ));
    store.create(&ticket("XAP-2")).unwrap();
    let change = TicketUpdate {
        parent: Some(Some("nope".to_owned())),
        ..TicketUpdate::default()
    };
    assert!(matches!(
        store.update("XAP-2", &change).unwrap_err(),
        TicketError::InvalidKey { .. }
    ));
    assert!(files_under(&dir) == [".arch/tickets/XAP-2.json"]);
}

#[test]
fn store_update_survives_pattern_change() {
    let dir = support::init("tickets_pattern_change");
    store(&dir).create(&ticket("XAP-1")).unwrap();
    let later = store_with(&dir, pattern(r"[a-z]+-\d+"));
    let change = TicketUpdate {
        status: Some(Some("done".to_owned())),
        ..TicketUpdate::default()
    };
    assert_eq!(
        later.update("XAP-1", &change).unwrap().status.as_deref(),
        Some("done")
    );
    let new_parent = TicketUpdate {
        parent: Some(Some("XAP-9".to_owned())),
        ..TicketUpdate::default()
    };
    assert!(matches!(
        later.update("XAP-1", &new_parent).unwrap_err(),
        TicketError::InvalidKey { .. }
    ));
}

#[test]
fn store_tracker_url_prefers_explicit_then_template() {
    let settings = TicketSettings {
        url_template: Some("https://t.example/browse/{key}".to_owned()),
        ..TicketSettings::default()
    };
    let mut record = ticket("XAP-34");
    assert_eq!(
        record.tracker_url(&settings).as_deref(),
        Some("https://t.example/browse/XAP-34")
    );
    assert_eq!(record.tracker_url(&TicketSettings::default()), None);
    record.external_url = Some("https://elsewhere.example/1".to_owned());
    assert_eq!(
        record.tracker_url(&settings).as_deref(),
        Some("https://elsewhere.example/1")
    );
    // An id that could not be a file name gets no link from the template.
    assert_eq!(ticket("a b").tracker_url(&settings), None);

    // Nothing is stored: the link is worked out when read.
    let dir = support::init("tickets_url");
    let written = store_with(&dir, settings)
        .create(&ticket("XAP-34"))
        .unwrap();
    assert_eq!(written.external_url, None);
    assert!(!read_text(&dir, "XAP-34").contains("externalUrl"));
}

#[test]
fn store_frozen_record_refuses_update() {
    let dir = support::init("tickets_frozen");
    for (key, result) in [("XAP-1", r#"{"x": 1}"#), ("XAP-2", "{}")] {
        let text =
            format!(r#"{{ "id": "{key}", "kind": "ticket", "title": "t", "result": {result} }}"#);
        support::write(&dir, &format!(".arch/tickets/{key}.json"), &text);
        let change = TicketUpdate {
            status: Some(Some("done".to_owned())),
            ..TicketUpdate::default()
        };
        let error = store(&dir).update(key, &change).unwrap_err();
        assert!(
            matches!(error, TicketError::Frozen { .. }),
            "{key}: {error}"
        );
        let message = error.to_string();
        assert!(
            message.contains(key) && message.contains("finalized"),
            "{message}"
        );
        assert_eq!(read_text(&dir, key), text);
    }
}

#[test]
fn store_create_refuses_result() {
    let dir = support::init("tickets_create_result");
    let mut record = ticket("XAP-1");
    record.result = Some(serde_json::Map::new());
    let error = store(&dir).create(&record).unwrap_err();
    assert!(
        matches!(&error, TicketError::Invalid { field, .. } if field == "result"),
        "{error}"
    );
    assert!(!record_path(&dir, "XAP-1").exists());
}

#[test]
fn store_null_result_is_writable() {
    let dir = support::init("tickets_null_result");
    let text = r#"{ "id": "XAP-1", "kind": "ticket", "title": "t", "result": null }"#;
    support::write(&dir, ".arch/tickets/XAP-1.json", text);
    let change = TicketUpdate {
        title: Some("u".to_owned()),
        ..TicketUpdate::default()
    };
    assert_eq!(store(&dir).update("XAP-1", &change).unwrap().title, "u");
}

#[test]
fn store_needs_a_worktree() {
    let src = support::init("tickets_bare_source");
    support::commit_all(&src, "first");
    let bare = support::fresh("tickets_bare");
    support::git(
        &src,
        &["clone", "-q", "--bare", ".", bare.to_str().unwrap()],
    );
    let error = TicketStore::new(&handle(&bare), &TicketSettings::default()).unwrap_err();
    assert!(matches!(error, TicketError::NoWorktree), "{error}");
}

#[test]
fn store_refuses_a_bad_key_pattern() {
    let dir = support::init("tickets_bad_pattern");
    let error = TicketStore::new(&handle(&dir), &pattern("a)(b")).unwrap_err();
    assert!(
        matches!(error, TicketError::InvalidKeyPattern { .. }),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn store_refuses_symlinked_arch_and_tickets_dirs() {
    let root = support::fresh("tickets_links");
    let outside = root.join("outside");
    std::fs::create_dir(&outside).unwrap();

    let linked_arch = root.join("linked_arch");
    std::fs::create_dir(&linked_arch).unwrap();
    support::git(
        &linked_arch,
        &["init", "-q", "--object-format=sha1", "-b", "main"],
    );
    std::os::unix::fs::symlink(&outside, linked_arch.join(".arch")).unwrap();
    let error = store(&linked_arch).create(&ticket("XAP-1")).unwrap_err();
    assert!(
        matches!(&error, TicketError::Io { .. }) && error.to_string().contains("symbolic link"),
        "{error}"
    );
    // Messages name paths relative to the working tree, never where it is on disk.
    assert!(
        !error.to_string().contains(&root.display().to_string()),
        "{error}"
    );

    let linked_tickets = root.join("linked_tickets");
    std::fs::create_dir_all(linked_tickets.join(".arch")).unwrap();
    support::git(
        &linked_tickets,
        &["init", "-q", "--object-format=sha1", "-b", "main"],
    );
    std::os::unix::fs::symlink(&outside, linked_tickets.join(".arch/tickets")).unwrap();
    let error = store(&linked_tickets).create(&ticket("XAP-1")).unwrap_err();
    assert!(error.to_string().contains("symbolic link"), "{error}");

    let linked_record = root.join("linked_record");
    std::fs::create_dir_all(linked_record.join(".arch/tickets")).unwrap();
    support::git(
        &linked_record,
        &["init", "-q", "--object-format=sha1", "-b", "main"],
    );
    std::fs::write(outside.join("target.json"), "keep").unwrap();
    std::os::unix::fs::symlink(
        outside.join("target.json"),
        linked_record.join(".arch/tickets/XAP-1.json"),
    )
    .unwrap();
    let error = store(&linked_record).create(&ticket("XAP-1")).unwrap_err();
    assert!(error.to_string().contains("not a regular file"), "{error}");
    assert!(
        store(&linked_record)
            .update("XAP-1", &TicketUpdate::default())
            .is_err()
    );

    assert_eq!(
        std::fs::read_dir(&outside).unwrap().count(),
        1,
        "nothing written outside"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("target.json")).unwrap(),
        "keep"
    );
}

fn record_json(id: &str) -> String {
    format!(r#"{{ "id": "{id}", "kind": "ticket", "title": "t", "result": null }}"#)
}

fn listed_paths(listing: &arch_core::tickets::TicketListing) -> Vec<&str> {
    listing.records.iter().map(|r| r.path.as_str()).collect()
}

#[test]
fn list_at_commit_returns_records_and_problems() {
    let dir = support::init("tickets_list_commit");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(&dir, ".arch/tickets/XAP-2.json", record_json("XAP-2"));
    support::write(&dir, ".arch/tickets/XAP-3.json", "{ not json");
    support::write(&dir, ".arch/tickets/XAP-4.json", record_json("XAP-5"));
    support::write(
        &dir,
        ".arch/tickets/nested/XAP-6.json",
        record_json("XAP-6"),
    );
    support::write(&dir, ".arch/tickets/notes.txt", "notes");
    support::write(&dir, ".arch/other/XAP-7.json", record_json("XAP-7"));
    support::write(&dir, "src/Main.java", "class Main {}");
    support::commit_all(&dir, "records");

    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(
        listed_paths(&listing),
        [
            ".arch/tickets/XAP-1.json",
            ".arch/tickets/XAP-2.json",
            ".arch/tickets/XAP-4.json"
        ]
    );
    assert_eq!(listing.records[0].record.id, "XAP-1");
    assert_eq!(listing.problems.len(), 2, "{:?}", listing.problems);
    assert!(
        matches!(&listing.problems[0], ListProblem::Schema(e) if e.file == Path::new(".arch/tickets/XAP-3.json")),
        "{:?}",
        listing.problems[0]
    );
    assert!(
        matches!(&listing.problems[1], ListProblem::IdMismatch { path, id } if path == ".arch/tickets/XAP-4.json" && id == "XAP-5"),
        "{:?}",
        listing.problems[1]
    );
    assert_eq!(listing.skipped, 0);
}

#[test]
fn list_worktree_sees_uncommitted_record() {
    let dir = support::init("tickets_list_worktree");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::commit_all(&dir, "one");
    store(&dir).create(&ticket("XAP-2")).unwrap();

    let at_main = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(listed_paths(&at_main), [".arch/tickets/XAP-1.json"]);
    let on_disk = list_tickets(&handle(&dir), &Source::Worktree).unwrap();
    assert_eq!(
        listed_paths(&on_disk),
        [".arch/tickets/XAP-1.json", ".arch/tickets/XAP-2.json"]
    );
    assert!(on_disk.problems.is_empty(), "{:?}", on_disk.problems);
}

#[test]
fn list_without_tickets_dir_is_empty() {
    let dir = support::init("tickets_list_empty");
    support::write(&dir, "README.md", "hi");
    support::commit_all(&dir, "one");
    for source in [Source::Ref("main".to_owned()), Source::Worktree] {
        let listing = list_tickets(&handle(&dir), &source).unwrap();
        assert!(listing.records.is_empty() && listing.problems.is_empty());
    }
}

#[test]
fn list_lower_case_frozen_record_is_clean() {
    let dir = support::init("tickets_list_pattern");
    let frozen = r#"{ "id": "old-1", "kind": "ticket", "title": "t", "result": {"done": true} }"#;
    support::write(&dir, ".arch/tickets/old-1.json", frozen);
    support::commit_all(&dir, "history");
    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(listed_paths(&listing), [".arch/tickets/old-1.json"]);
    assert!(listing.problems.is_empty());
}

#[test]
fn store_parallel_creates_one_wins() {
    let dir = support::init("tickets_parallel_create");
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let store = store(&dir);
            std::thread::spawn(move || {
                let mut record = ticket("XAP-1");
                record.title = format!("writer {i}");
                store.create(&record)
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    let won: Vec<&TicketRecord> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(won.len(), 1, "{results:?}");
    for lost in results.iter().filter_map(|r| r.as_ref().err()) {
        assert!(matches!(lost, TicketError::AlreadyExists { .. }), "{lost}");
    }
    assert_eq!(parse(&read_text(&dir, "XAP-1")).title, won[0].title);
}

#[test]
fn store_update_resending_parent_survives_pattern_change() {
    let dir = support::init("tickets_same_parent");
    let mut child = ticket("XAP-1");
    child.parent = Some("XAP-10".to_owned());
    store(&dir).create(&child).unwrap();
    let later = store_with(&dir, pattern(r"[a-z]+-\d+"));
    let change = TicketUpdate {
        parent: Some(Some("XAP-10".to_owned())),
        status: Some(Some("done".to_owned())),
        ..TicketUpdate::default()
    };
    let written = later.update("XAP-1", &change).unwrap();
    assert_eq!(written.status.as_deref(), Some("done"));
    assert_eq!(written.parent.as_deref(), Some("XAP-10"));
}

#[test]
fn store_removing_a_gate_never_creates_a_plan() {
    let dir = support::init("tickets_gate_removal");
    let store = store(&dir);
    store.create(&ticket("XAP-1")).unwrap();
    let remove = TicketUpdate {
        approvals: BTreeMap::from([("arch".to_owned(), None)]),
        ..TicketUpdate::default()
    };
    assert_eq!(store.update("XAP-1", &remove).unwrap().plan, None);
    assert!(!read_text(&dir, "XAP-1").contains("plan"));

    let mut epic = ticket("XAP-10");
    epic.kind = TicketKind::Epic;
    store.create(&epic).unwrap();
    assert_eq!(store.update("XAP-10", &remove).unwrap().plan, None);

    store.create(&full_ticket()).unwrap();
    let clear = TicketUpdate {
        clear_plan: true,
        ..remove.clone()
    };
    assert_eq!(store.update("XAP-34", &clear).unwrap().plan, None);
}

#[test]
fn store_links_are_web_links_only() {
    let dir = support::init("tickets_links_web");
    let store = store(&dir);
    for bad in [
        "javascript:alert(1)",
        "data:text/html,x",
        "file:///etc/passwd",
        "https://a.example/x y",
        "https://a.example/\u{1b}[31m",
    ] {
        let mut record = ticket("XAP-1");
        record.external_url = Some(bad.to_owned());
        let error = store.create(&record).unwrap_err();
        assert!(
            matches!(&error, TicketError::Invalid { field, .. } if field == "externalUrl"),
            "{bad}: {error}"
        );
        assert_eq!(
            record.tracker_url(&TicketSettings::default()),
            None,
            "{bad}"
        );
    }
    let mut record = ticket("XAP-1");
    record.external_url = Some("HTTPS://a.example/XAP-1".to_owned());
    store.create(&record).unwrap();
    let change = TicketUpdate {
        external_url: Some(Some("javascript:alert(1)".to_owned())),
        ..TicketUpdate::default()
    };
    assert!(matches!(
        store.update("XAP-1", &change).unwrap_err(),
        TicketError::Invalid { .. }
    ));
    let script_template = TicketSettings {
        url_template: Some("javascript:alert('{key}')".to_owned()),
        ..TicketSettings::default()
    };
    assert_eq!(ticket("XAP-1").tracker_url(&script_template), None);
}

#[test]
fn list_skips_links_temporaries_and_counts_bad_names() {
    let dir = support::init("tickets_list_kinds");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(&dir, ".arch/tickets/.XAP-1.json.tmp-123-0", "{ half");
    support::write(&dir, ".arch/tickets/XAP-9.json", [0xff, 0xfe, b'{', b'}']);
    #[cfg(unix)]
    support::symlink(&dir, "XAP-1.json", ".arch/tickets/XAP-2.json");
    support::commit_all(&dir, "records");
    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(listed_paths(&listing), [".arch/tickets/XAP-1.json"]);
    assert_eq!(listing.problems.len(), 1, "{:?}", listing.problems);
    assert!(
        matches!(&listing.problems[0], ListProblem::Schema(e) if e.message.contains("UTF-8")),
        "{:?}",
        listing.problems[0]
    );

    assert_eq!(listing.skipped, 0);

    // A file name that is not UTF-8, committed through the index, is counted, not listed.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;

        let blob = support::git(&dir, &["rev-parse", "HEAD:.arch/tickets/XAP-1.json"]);
        let mut info = format!("100644,{blob},.arch/tickets/bad").into_bytes();
        info.extend_from_slice(b"\xff.json");
        let status = support::git_command(&dir)
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(std::ffi::OsStr::from_bytes(&info))
            .status()
            .unwrap();
        assert!(status.success());
        support::git(&dir, &["commit", "-q", "-m", "name"]);
        let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
        assert_eq!(listed_paths(&listing), [".arch/tickets/XAP-1.json"]);
        assert_eq!(listing.skipped, 1);
    }
}

/// The whole path counts, not the name alone.
#[test]
fn a_long_path_is_left_out_and_counted() {
    let dir = support::init("tickets_list_long_path");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::commit_all(&dir, "records");
    let path = |length: usize| {
        let digits = length - ".arch/tickets/XAP-.json".len();
        format!(".arch/tickets/XAP-{}.json", "2".repeat(digits))
    };
    let (kept, long) = (path(4096), path(4097));
    assert!(long.len() - ".arch/tickets/".len() < 4096);
    support::commit_beside(&dir, &[(&kept, "{"), (&long, "{")]);
    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(listed_paths(&listing), [".arch/tickets/XAP-1.json"]);
    assert!(
        matches!(&listing.problems[..], [ListProblem::Schema(e)] if e.file == Path::new(&kept)),
        "{:?}",
        listing.problems
    );
    assert_eq!(listing.skipped, 1);
}

#[test]
fn list_reports_an_unreadable_object_beside_the_others() {
    let dir = support::init("tickets_list_missing_object");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(&dir, ".arch/tickets/XAP-2.json", record_json("XAP-2"));
    support::commit_all(&dir, "records");
    let blob = support::git(&dir, &["rev-parse", "HEAD:.arch/tickets/XAP-2.json"]);
    std::fs::remove_file(dir.join(format!(".git/objects/{}/{}", &blob[..2], &blob[2..]))).unwrap();
    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert_eq!(listed_paths(&listing), [".arch/tickets/XAP-1.json"]);
    assert!(
        matches!(&listing.problems[..], [ListProblem::Read { path, .. }] if path == ".arch/tickets/XAP-2.json"),
        "{:?}",
        listing.problems
    );
}

/// `record_json` with spaces at the end, `len` bytes in all.
fn padded_record(id: &str, len: usize) -> String {
    let record = record_json(id);
    let spaces = " ".repeat(len - record.len());
    record + &spaces
}

#[test]
fn list_reports_an_oversized_record_beside_the_others() {
    const MAX: usize = 1 << 20;
    let dir = support::init("tickets_list_oversized");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(
        &dir,
        ".arch/tickets/XAP-2.json",
        padded_record("XAP-2", MAX),
    );
    support::write(
        &dir,
        ".arch/tickets/XAP-3.json",
        padded_record("XAP-3", MAX + 1),
    );
    support::commit_all(&dir, "records");
    // The reader's own ceiling, 4 MiB by default, holds too when it is lower.
    let lower = ReadLimits::default().with_file_bytes(1000);
    for (limits, clean, over) in [
        (ReadLimits::default(), &[1, 2][..], &[(3, MAX + 1, MAX)][..]),
        (lower, &[1], &[(2, MAX, 1000), (3, MAX + 1, 1000)]),
    ] {
        let handle = GitReader::open_isolated_with(&dir, limits)
            .unwrap()
            .handle();
        for source in [Source::Ref("main".to_owned()), Source::Worktree] {
            let listing = list_tickets(&handle, &source).unwrap();
            let expected: Vec<String> = clean
                .iter()
                .map(|n| format!(".arch/tickets/XAP-{n}.json"))
                .collect();
            assert_eq!(listed_paths(&listing), expected);
            let refused: Vec<_> = listing
                .problems
                .iter()
                .map(|problem| match problem {
                    ListProblem::Read {
                        path,
                        error:
                            Error::TooLarge {
                                what: Oversized::File,
                                path: in_error,
                                size,
                                limit,
                            },
                    } if path == in_error => (path.clone(), *size, *limit),
                    other => panic!("{other:?}"),
                })
                .collect();
            let expected: Vec<_> = over
                .iter()
                .map(|(n, size, limit)| {
                    let path = format!(".arch/tickets/XAP-{n}.json");
                    (path, *size as u64, *limit as u64)
                })
                .collect();
            assert_eq!(refused, expected);
        }
    }
}

#[test]
fn list_refuses_a_directory_just_over_the_ceiling() {
    let dir = support::init("tickets_list_full_directory");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(&dir, ".arch/tickets/XAP-2.json", record_json("XAP-2"));
    support::commit_all(&dir, "records");
    // Not directly in the directory, and not committed: no part of either count.
    support::write(&dir, ".arch/tickets/old/XAP-3.json", record_json("XAP-3"));
    // Each name, and the 28 bytes a git tree stores with it.
    let count = 2 * ("XAP-1.json".len() as u64 + 28);
    for source in [Source::Ref("main".to_owned()), Source::Worktree] {
        let list = |limit: u64| {
            let limits = ReadLimits::default().with_directory_bytes(limit);
            let reader = GitReader::open_isolated_with(&dir, limits).unwrap();
            list_tickets(&reader.handle(), &source)
        };
        assert_eq!(list(count).unwrap().records.len(), 2);
        match list(count - 1) {
            Err(Error::TooLarge {
                what: Oversized::Directory,
                path,
                size,
                limit,
            }) => {
                assert_eq!(path, ".arch/tickets");
                assert_eq!((size, limit), (count, count - 1));
            }
            other => panic!("{other:?}"),
        }
    }
    // The directories on the way have the ceiling of a whole listing: here the root tree fits
    // in it, and `.arch`, with a longer name in it, does not.
    support::write(&dir, ".arch/a-longer-name.json", "{}");
    support::commit_all(&dir, "a fuller .arch");
    for (limit, refused) in [(20, ""), (40, ".arch")] {
        let limits = ReadLimits::default().with_listing_bytes(limit);
        let reader = GitReader::open_isolated_with(&dir, limits).unwrap();
        let listed = list_tickets(&reader.handle(), &Source::Ref("main".to_owned()));
        assert!(
            matches!(&listed, Err(Error::TooLarge { what: Oversized::Listing, path, .. }) if path == refused),
            "{listed:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn list_worktree_stops_on_an_unreadable_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = support::init("tickets_list_unreadable");
    support::write(&dir, ".arch/tickets/XAP-1.json", record_json("XAP-1"));
    support::write(&dir, ".arch/tickets/XAP-2.json", record_json("XAP-2"));
    let locked = record_path(&dir, "XAP-2");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads a mode-000 file anyway; there is nothing to prove there.
    let unreadable = std::fs::read(&locked).is_err();
    let result = list_tickets(&handle(&dir), &Source::Worktree);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
    // As documented: in WORKTREE a file that cannot be read stops the listing.
    if unreadable {
        assert!(
            matches!(result, Err(arch_core::git_reader::Error::Io { .. })),
            "{:?}",
            result.map(|l| l.records.len())
        );
    }
}

#[test]
fn list_with_arch_as_a_submodule_is_empty() {
    let dir = support::init("tickets_list_submodule");
    support::write(&dir, "README.md", "hi");
    let head = support::commit_all(&dir, "one");
    support::git(
        &dir,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},.arch"),
        ],
    );
    support::git(&dir, &["commit", "-q", "-m", "submodule"]);
    let listing = list_tickets(&handle(&dir), &Source::Ref("main".to_owned())).unwrap();
    assert!(listing.records.is_empty() && listing.problems.is_empty());
}

#[test]
fn store_hand_written_other_link_stays_editable() {
    let dir = support::init("tickets_other_link");
    let text = r#"{ "id": "XAP-3", "kind": "ticket", "title": "t", "externalUrl": "ftp://files.example/x", "result": null }"#;
    support::write(&dir, ".arch/tickets/XAP-3.json", text);
    let change = TicketUpdate {
        status: Some(Some("done".to_owned())),
        ..TicketUpdate::default()
    };
    let written = store(&dir).update("XAP-3", &change).unwrap();
    assert_eq!(
        written.external_url.as_deref(),
        Some("ftp://files.example/x")
    );
    assert_eq!(written.tracker_url(&TicketSettings::default()), None);

    // A client that sends the whole record back, link unchanged, is not refused either.
    let resend = TicketUpdate {
        status: Some(Some("in_review".to_owned())),
        external_url: Some(Some("ftp://files.example/x".to_owned())),
        ..TicketUpdate::default()
    };
    let written = store(&dir).update("XAP-3", &resend).unwrap();
    assert_eq!(written.status.as_deref(), Some("in_review"));
    // Setting a different non-web link is still refused.
    let other = TicketUpdate {
        external_url: Some(Some("ftp://files.example/y".to_owned())),
        ..TicketUpdate::default()
    };
    assert!(matches!(
        store(&dir).update("XAP-3", &other).unwrap_err(),
        TicketError::Invalid { .. }
    ));
}

#[test]
fn store_oversized_create_creates_nothing() {
    let dir = support::init("tickets_oversized");
    let mut record = ticket("XAP-1");
    record.title = "x".repeat(2 << 20);
    let error = store(&dir).create(&record).unwrap_err();
    assert!(matches!(error, TicketError::TooLarge { .. }), "{error}");
    assert!(!dir.join(".arch").exists());

    // An update that would grow a record past the limit is refused the same way.
    let store = store(&dir);
    store.create(&ticket("XAP-1")).unwrap();
    let before = read_text(&dir, "XAP-1");
    let change = TicketUpdate {
        title: Some("x".repeat(2 << 20)),
        ..TicketUpdate::default()
    };
    let error = store.update("XAP-1", &change).unwrap_err();
    assert!(matches!(error, TicketError::TooLarge { .. }), "{error}");
    assert_eq!(read_text(&dir, "XAP-1"), before);
}
