//! Every JSON example in the data-layout design page parses as the file kind its heading names,
//! and writes back in canonical form.

use std::path::Path;

use arch_core::schema::{FileKind, MeaningFile, parse_file};
use serde_json::Value;

const PAGE: &str = include_str!("../../../docs/design/04-data-layout.md");

/// The ```json blocks of the page, each with the file kind its section heading names.
fn examples() -> Vec<(FileKind, String)> {
    let mut out = Vec::new();
    let mut heading = "";
    let mut block: Option<String> = None;
    for line in PAGE.lines() {
        if let Some(text) = block.as_mut() {
            if line.trim_start().starts_with("```") {
                out.push((kind_for(heading), block.take().unwrap()));
            } else {
                text.push_str(line);
                text.push('\n');
            }
        } else if line.starts_with("## ") {
            heading = line;
        } else if line.trim_start() == "```json" {
            block = Some(String::new());
        }
    }
    out
}

fn kind_for(heading: &str) -> FileKind {
    if heading.contains("`config.json`") {
        FileKind::Config
    } else if heading.contains("`approvers.json`") {
        FileKind::Approvers
    } else if heading.contains("`system.json`") {
        FileKind::System
    } else if heading.contains("Module `.arch.json`") {
        FileKind::Module
    } else if heading.contains("Flow file") {
        FileKind::Flow
    } else if heading.contains("Ticket record") {
        FileKind::Ticket
    } else {
        panic!("a JSON example under an unexpected heading: {heading}")
    }
}

fn parse(kind: FileKind, text: &str) -> MeaningFile {
    parse_file(kind, Path::new("docs/design/04-data-layout.md"), text)
        .unwrap_or_else(|e| panic!("{kind:?} example does not parse: {e}"))
}

#[test]
fn every_page04_example_parses_as_its_kind() {
    let examples = examples();
    let mut kinds: Vec<FileKind> = examples.iter().map(|(k, _)| *k).collect();
    kinds.sort();
    assert_eq!(
        kinds,
        vec![
            FileKind::Config,
            FileKind::Approvers,
            FileKind::System,
            FileKind::Module,
            FileKind::Flow,
            FileKind::Ticket,
        ],
        "one example per file kind"
    );
    for (kind, text) in &examples {
        parse(*kind, text);
    }
}

/// Walks a written file and returns every place that is not canonical: a null (other than a
/// ticket's `result`), an empty array or object, or `false`.
fn non_canonical(value: &Value, at: &str, found: &mut Vec<String>) {
    match value {
        Value::Null if at != "/result" => found.push(format!("{at}: null")),
        Value::Bool(false) => found.push(format!("{at}: false")),
        Value::Array(items) => {
            if items.is_empty() {
                found.push(format!("{at}: []"));
            }
            for (i, item) in items.iter().enumerate() {
                non_canonical(item, &format!("{at}/{i}"), found);
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                found.push(format!("{at}: {{}}"));
            }
            for (key, item) in map {
                non_canonical(item, &format!("{at}/{key}"), found);
            }
        }
        _ => {}
    }
}

#[test]
fn examples_round_trip_canonically() {
    for (kind, text) in examples() {
        let parsed = parse(kind, &text);
        let written = serde_json::to_value(&parsed).expect("serializes");
        let mut found = Vec::new();
        non_canonical(&written, "", &mut found);
        assert!(
            found.is_empty(),
            "{kind:?} written non-canonically: {found:?}"
        );

        let again = parse(kind, &serde_json::to_string(&written).unwrap());
        assert_eq!(again, parsed, "{kind:?} changed on the round trip");

        match kind {
            FileKind::Config => {
                let config = written.as_object().unwrap();
                assert!(
                    !config.contains_key("strictness"),
                    "default strictness written"
                );
                assert!(
                    !config.contains_key("governance"),
                    "default governance written"
                );
                assert!(
                    !config["tickets"]
                        .as_object()
                        .unwrap()
                        .contains_key("keyPattern"),
                    "default key pattern written"
                );
            }
            FileKind::Ticket => {
                assert_eq!(
                    written.get("result"),
                    Some(&Value::Null),
                    "result is always written"
                );
            }
            _ => {}
        }
    }
}
