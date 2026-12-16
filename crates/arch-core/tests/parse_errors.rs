//! Invalid files are rejected with the file path and the field in the error.

use std::path::Path;

use arch_core::schema::{FileKind, SchemaError, parse_file};

const MODULE: &str = "services/articles/.arch.json";

fn reject(kind: FileKind, file: &str, text: &str) -> SchemaError {
    match parse_file(kind, Path::new(file), text) {
        Ok(parsed) => panic!("accepted: {parsed:?}"),
        Err(error) => error,
    }
}

#[test]
fn unknown_flow_type() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "articles", "flows": [ { "id": "x", "type": "webhook" } ] }"#,
    );
    assert_eq!(error.file, Path::new(MODULE));
    assert_eq!(error.location, "/flows/0/type");
    assert_eq!(error.field.as_deref(), Some("type"));
    assert!(error.position.is_some());
    let shown = error.to_string();
    assert!(
        shown.starts_with(&format!("{MODULE}: /flows/0/type: ")),
        "{shown}"
    );
    assert!(shown.contains("webhook"), "{shown}");
}

#[test]
fn missing_module_name() {
    let error = reject(FileKind::Module, MODULE, r#"{ "description": "no name" }"#);
    assert_eq!(error.location, "");
    assert_eq!(error.field.as_deref(), Some("module"));
    assert!(
        error
            .to_string()
            .starts_with(&format!("{MODULE}: (root): ")),
        "{error}"
    );
}

#[test]
fn step_missing_to() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "flows": [ { "id": "x", "type": "api", "steps": [ { "from": "a" } ] } ] }"#,
    );
    assert_eq!(error.location, "/flows/0/steps/0");
    assert_eq!(error.field.as_deref(), Some("to"));
}

#[test]
fn tags_not_an_array() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": {
            "java:com.acme.articles.ArticleService#fetchArticle(String)": { "tags": "cache-aside" }
        } }"#,
    );
    assert_eq!(
        error.location,
        "/annotations/java:com.acme.articles.ArticleService#fetchArticle(String)/tags"
    );
    assert_eq!(error.field.as_deref(), Some("tags"));
}

#[test]
fn top_level_not_an_object() {
    for (kind, file) in [
        (FileKind::Config, ".arch/config.json"),
        (FileKind::Approvers, ".arch/approvers.json"),
        (FileKind::System, ".arch/system.json"),
        (FileKind::Module, MODULE),
        (FileKind::Flow, ".arch/flows/a.arch.json"),
        (FileKind::Ticket, ".arch/tickets/XAP-1.json"),
    ] {
        let error = reject(kind, file, "[]");
        assert_eq!(error.location, "", "{kind:?}");
        assert_eq!(error.field, None, "{kind:?}");
        assert_eq!(
            error.message, "invalid type: an array, expected an object",
            "{kind:?}"
        );
        assert_eq!(error.file, Path::new(file));
    }
}

#[test]
fn object_in_place_of_an_enum_value() {
    let cases = [
        (
            FileKind::Module,
            MODULE,
            r#"{ "module": "a", "flows": [ { "id": "x", "type": { "api": null } } ] }"#,
            "/flows/0/type",
        ),
        (
            FileKind::Module,
            MODULE,
            r#"{ "module": "a", "annotations": { "k": { "lifecycle": { "live": null } } } }"#,
            "/annotations/k/lifecycle",
        ),
        (
            FileKind::Module,
            MODULE,
            r#"{ "module": "a", "annotations": { "k": { "approvals": { "arch": { "status": { "approved": null }, "by": "a", "date": "d" } } } } }"#,
            "/annotations/k/approvals/arch/status",
        ),
        (
            FileKind::Ticket,
            ".arch/tickets/X-1.json",
            r#"{ "id": "X-1", "kind": { "epic": null }, "title": "t" }"#,
            "/kind",
        ),
        (
            FileKind::Config,
            ".arch/config.json",
            r#"{ "strictness": { "strict": null } }"#,
            "/strictness",
        ),
        (
            FileKind::Config,
            ".arch/config.json",
            r#"{ "testing": { "coverage": [ { "format": { "lcov": null }, "path": "p" } ] } }"#,
            "/testing/coverage/0/format",
        ),
        (
            FileKind::System,
            ".arch/system.json",
            r#"{ "edges": [ { "from": "a", "to": "b", "relation": { "uses": null } } ] }"#,
            "/edges/0/relation",
        ),
    ];
    for (kind, file, text, location) in cases {
        let error = reject(kind, file, text);
        assert_eq!(error.location, location);
        assert_eq!(
            error.message, "invalid type: an object, expected a string",
            "{location}"
        );
    }
}

#[test]
fn array_in_place_of_a_map_value() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": { "12": [] } }"#,
    );
    assert_eq!(error.location, "/annotations/12");
    assert_eq!(
        error.field.as_deref(),
        Some("12"),
        "a numeric key is still a key"
    );
}

#[test]
fn trailing_content() {
    let error = reject(FileKind::System, ".arch/system.json", "{} x");
    assert!(error.message.contains("trailing characters"), "{error}");
    assert!(error.position.is_some());
}

#[test]
fn field_is_not_taken_from_file_content() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": { "k": { "lifecycle": "unknown field `zzz`" } } }"#,
    );
    assert_eq!(error.field.as_deref(), Some("lifecycle"));
    let error = reject(FileKind::Module, MODULE, r#"{ "module": "a", "no`pe": 1 }"#);
    assert_eq!(error.field.as_deref(), Some("no`pe"));
}

#[test]
fn field_from_awkward_messages() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": { "k": { "tags": "missing field `oops`" } } }"#,
    );
    assert_eq!(error.field.as_deref(), Some("tags"));
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": { "a`b": {}, "a`b": {} } }"#,
    );
    assert_eq!(error.field.as_deref(), Some("a`b"));
}

#[test]
fn second_mistake_gets_its_own_pointer() {
    // `editor` is a string written as a list (left to the typed read); `governance` is a
    // settings object written as a list (caught by the schema check). The check must point at
    // `governance` alone, not carry `editor` along.
    let error = reject(
        FileKind::Config,
        ".arch/config.json",
        r#"{ "editor": ["x"], "governance": [] }"#,
    );
    assert_eq!(error.location, "/governance");
    assert_eq!(error.field.as_deref(), Some("governance"));

    // Same again with `editor` written as an object. Its key `a` has no schema, so it must not
    // go on the path at all: the pop meant for `editor` would remove `a` instead, and the
    // pointer would read `/editor/governance`.
    let error = reject(
        FileKind::Config,
        ".arch/config.json",
        r#"{ "editor": { "a": 1 }, "governance": [] }"#,
    );
    assert_eq!(error.location, "/governance");
    assert_eq!(error.field.as_deref(), Some("governance"));

    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "description": ["line"], "flows": [ { "id": "x", "type": "api", "steps": [ ["a", "b"] ] } ] }"#,
    );
    assert_eq!(error.location, "/flows/0/steps/0");
}

#[test]
fn clean_list_item_leaves_no_index_behind() {
    // Flow 0 and step 0 of flow 1 are clean; step 1 of flow 1 is a list where a step object
    // belongs, which the schema check (not the typed read) catches.
    let flows = r#""flows": [
        { "id": "ok", "type": "api", "steps": [ { "from": "a", "to": "b" } ] },
        { "id": "x", "type": "api", "steps": [ { "from": "a", "to": "b" }, ["a", "b"] ] }
    ]"#;
    for (kind, file, text) in [
        (
            FileKind::Module,
            MODULE,
            format!(r#"{{ "module": "a", {flows} }}"#),
        ),
        (
            FileKind::Flow,
            ".arch/flows/journeys.arch.json",
            format!("{{ {flows} }}"),
        ),
    ] {
        let error = reject(kind, file, &text);
        assert_eq!(error.location, "/flows/1/steps/1", "{kind:?}");
        assert_eq!(error.field.as_deref(), Some("steps"), "{kind:?}");
        assert_eq!(error.position, None, "{kind:?}: found by the schema check");
    }
}

#[test]
fn mismatches_serde_reports_keep_their_line() {
    let error = reject(
        FileKind::Module,
        MODULE,
        "{ \"module\": \"a\",\n  \"flows\": {} }",
    );
    assert_eq!(error.location, "/flows");
    assert_eq!(error.position.map(|p| p.line), Some(2));
}

#[test]
fn display_escapes_control_characters_and_shortens() {
    let long = "x".repeat(5000);
    let error = reject(
        FileKind::Module,
        MODULE,
        &format!(r#"{{ "module": "a", "\u001b[31m{long}": 1 }}"#),
    );
    let shown = error.to_string();
    assert!(!shown.contains('\u{1b}'), "{shown}");
    assert!(shown.contains("\\u{1b}[31m"), "{shown}");
    assert!(shown.len() < 1000, "{} bytes shown", shown.len());
    assert!(
        shown.contains("unknown field"),
        "the start of the message survives: {shown}"
    );
    assert!(
        shown.contains("at line 1 column "),
        "the end of the message survives: {shown}"
    );
}

#[test]
fn display_escapes_characters_that_reorder_text() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "x\u202ey\u2028z": 1 }"#,
    );
    let shown = error.to_string();
    assert!(
        !shown.contains('\u{202e}') && !shown.contains('\u{2028}'),
        "{shown}"
    );
    assert!(
        shown.contains("\\u{202e}") && shown.contains("\\u{2028}"),
        "{shown}"
    );
}

#[test]
fn deep_nesting_is_an_error_not_a_crash() {
    let deep = format!(
        r#"{{ "id": "X-1", "kind": "ticket", "title": "t", "result": {{ "a": {}1{} }} }}"#,
        "[".repeat(10_000),
        "]".repeat(10_000)
    );
    let error = reject(FileKind::Ticket, ".arch/tickets/X-1.json", &deep);
    assert!(error.message.contains("recursion limit"), "{error}");
}

#[test]
fn array_in_place_of_a_step() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "flows": [ { "id": "x", "type": "api", "steps": [ ["a", "b"] ] } ] }"#,
    );
    assert_eq!(error.location, "/flows/0/steps/0");
    assert_eq!(error.field.as_deref(), Some("steps"));
    assert!(error.message.contains("expected an object"), "{error}");
}

#[test]
fn array_in_place_of_an_optional_plan() {
    let error = reject(
        FileKind::Ticket,
        ".arch/tickets/XAP-34.json",
        r#"{ "id": "XAP-34", "kind": "ticket", "title": "t", "plan": [] }"#,
    );
    assert_eq!(error.location, "/plan");
}

#[test]
fn malformed_json() {
    let error = reject(
        FileKind::Config,
        ".arch/config.json",
        "{ \"languages\": [\"java\" }",
    );
    assert_eq!(error.position.map(|p| p.line), Some(1));
    assert!(
        error.to_string().starts_with(".arch/config.json: "),
        "{error}"
    );
}

#[test]
fn empty_file() {
    let error = reject(FileKind::Approvers, ".arch/approvers.json", "");
    assert_eq!(error.location, "");
    assert!(error.message.contains("EOF"), "{error}");
}

#[test]
fn duplicate_annotation_id() {
    let error = reject(
        FileKind::Module,
        MODULE,
        r#"{ "module": "a", "annotations": {
            "java:com.acme.Thing": { "description": "first" },
            "java:com.acme.Thing": { "description": "second" }
        } }"#,
    );
    assert_eq!(error.location, "/annotations");
    assert_eq!(error.field.as_deref(), Some("java:com.acme.Thing"));
    assert!(error.message.contains("duplicate"), "{error}");
}

#[test]
fn duplicate_approver_role() {
    let error = reject(
        FileKind::Approvers,
        ".arch/approvers.json",
        r#"{ "roles": { "arch": ["a@example.com"], "arch": ["b@example.com"] } }"#,
    );
    assert_eq!(error.location, "/roles");
    assert_eq!(error.field.as_deref(), Some("arch"));
}

#[test]
fn duplicate_approval_gates() {
    let approval = r#"{ "status": "approved", "by": "a@example.com", "date": "2026-12-10" }"#;
    let twice = format!(r#"{{ "arch": {approval}, "arch": {approval} }}"#);
    let cases = [
        (
            FileKind::Module,
            MODULE,
            format!(r#"{{ "module": "a", "annotations": {{ "k": {{ "approvals": {twice} }} }} }}"#),
            "/annotations/k/approvals",
        ),
        (
            FileKind::Module,
            MODULE,
            format!(
                r#"{{ "module": "a", "flows": [ {{ "id": "f", "type": "api", "approvals": {twice} }} ] }}"#
            ),
            "/flows/0/approvals",
        ),
        (
            FileKind::Ticket,
            ".arch/tickets/X-1.json",
            format!(
                r#"{{ "id": "X-1", "kind": "ticket", "title": "t", "plan": {{ "approvals": {twice} }} }}"#
            ),
            "/plan/approvals",
        ),
    ];
    for (kind, file, text, location) in cases {
        let error = reject(kind, file, &text);
        assert_eq!(error.location, location);
        assert_eq!(error.field.as_deref(), Some("arch"), "{location}");
    }
}

#[test]
fn flow_file_unknown_type() {
    let file = ".arch/flows/journeys.arch.json";
    let error = reject(
        FileKind::Flow,
        file,
        r#"{ "flows": [ { "id": "a", "type": "cron" }, { "id": "b", "type": "saga" } ] }"#,
    );
    assert_eq!(error.file, Path::new(file));
    assert_eq!(error.location, "/flows/1/type");
}

#[test]
fn wrong_type_in_ticket_plan() {
    let error = reject(
        FileKind::Ticket,
        ".arch/tickets/XAP-34.json",
        r#"{ "id": "XAP-34", "kind": "ticket", "title": "t", "plan": { "nodes": { "add": [3] } } }"#,
    );
    assert_eq!(error.location, "/plan/nodes/add/0");
    assert_eq!(error.field.as_deref(), Some("add"));
}

#[test]
fn result_must_be_an_object() {
    let error = reject(
        FileKind::Ticket,
        ".arch/tickets/XAP-34.json",
        r#"{ "id": "XAP-34", "kind": "ticket", "title": "t", "result": 5 }"#,
    );
    assert_eq!(error.location, "/result");
}

/// The limit is on the text, so it holds before any of it is parsed, for every kind of file.
#[test]
fn text_over_the_ceiling_is_refused_before_parsing() {
    const MAX: usize = 1 << 20;
    // Not JSON: parsing it would report a syntax error.
    let broken = format!("{{{}", " ".repeat(MAX));
    for (kind, file) in [
        (FileKind::Config, ".arch/config.json"),
        (FileKind::Module, "src/.arch.json"),
        (FileKind::Ticket, ".arch/tickets/XAP-1.json"),
    ] {
        let error = reject(kind, file, &broken);
        assert_eq!(error.file, Path::new(file));
        assert_eq!(error.position, None);
        assert_eq!(
            error.message,
            "1048577 bytes, over the limit of 1048576 bytes for one `.arch` file"
        );
    }
    // At the limit it is parsed.
    let error = reject(FileKind::Config, ".arch/config.json", &broken[..MAX]);
    assert!(error.position.is_some(), "{error:?}");
}
