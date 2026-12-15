//! What the meaning layer allows: annotations on generated IDs only, ticket and epic records,
//! documented defaults, and which path holds which file kind.

use std::path::Path;

use arch_core::schema::{
    ConfigFile, DEFAULT_KEY_PATTERN, FileKind, MeaningFile, ModuleFile, Strictness, SystemFile,
    TicketKind, TicketRecord, parse_file,
};

fn module(text: &str) -> Result<ModuleFile, arch_core::schema::SchemaError> {
    parse_file(FileKind::Module, Path::new("a/.arch.json"), text).map(|f| match f {
        MeaningFile::Module(m) => m,
        other => panic!("not a module file: {other:?}"),
    })
}

fn ticket(text: &str) -> Result<TicketRecord, arch_core::schema::SchemaError> {
    parse_file(
        FileKind::Ticket,
        Path::new(".arch/tickets/XAP-10.json"),
        text,
    )
    .map(|f| match f {
        MeaningFile::Ticket(t) => t,
        other => panic!("not a ticket record: {other:?}"),
    })
}

#[test]
fn module_file_rejects_nodes_key() {
    let error = module(r#"{ "module": "a", "nodes": [ { "id": "a.b" } ] }"#).unwrap_err();
    assert_eq!(error.location, "/nodes");
    assert_eq!(error.field.as_deref(), Some("nodes"));
}

#[test]
fn module_file_rejects_edges_key() {
    let error = module(r#"{ "module": "a", "edges": [] }"#).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("edges"));
}

#[test]
fn annotation_keys_are_opaque_ids() {
    let ctor = "java:com.acme.articles.ArticleService#<init>(ArticleRepo)";
    let inner = "java:com.acme.articles.ArticleService$Cache";
    let parsed = module(&format!(
        r#"{{ "module": "a", "annotations": {{ "{ctor}": {{ "tags": ["di"] }}, "{inner}": {{}} }} }}"#
    ))
    .unwrap();
    let keys: Vec<&str> = parsed.annotations.keys().map(String::as_str).collect();
    assert_eq!(keys, vec![ctor, inner]);
}

#[test]
fn pointer_escapes_slash_and_tilde_in_keys() {
    let error = module(
        r#"{ "module": "a", "annotations": { "ts:src/a~b.ts#f()": { "lifecycle": "gone" } } }"#,
    )
    .unwrap_err();
    assert_eq!(error.location, "/annotations/ts:src~1a~0b.ts#f()/lifecycle");
}

#[test]
fn epic_with_parent_parses() {
    let epic = ticket(r#"{ "id": "XAP-10", "kind": "epic", "title": "Reads", "parent": "XAP-1" }"#)
        .unwrap();
    assert_eq!(epic.kind, TicketKind::Epic);
    assert_eq!(epic.parent.as_deref(), Some("XAP-1"));
    assert_eq!(epic.plan, None);
}

#[test]
fn ticket_with_parent_parses() {
    let t = ticket(
        r#"{ "id": "XAP-34", "kind": "ticket", "title": "t", "parent": "XAP-10", "plan": {} }"#,
    )
    .unwrap();
    assert_eq!(t.kind, TicketKind::Ticket);
    assert_eq!(t.parent.as_deref(), Some("XAP-10"));
    assert!(t.plan.is_some());
}

#[test]
fn epic_with_null_plan_parses() {
    let epic = ticket(r#"{ "id": "XAP-10", "kind": "epic", "title": "t", "plan": null }"#).unwrap();
    assert_eq!(epic.plan, None);
}

#[test]
fn epic_with_plan_rejected_at_plan() {
    let error =
        ticket(r#"{ "id": "XAP-10", "kind": "epic", "title": "t", "plan": {} }"#).unwrap_err();
    assert_eq!(error.location, "/plan");
    assert_eq!(error.field.as_deref(), Some("plan"));
    assert_eq!(error.position, None);
    assert_eq!(error.file, Path::new(".arch/tickets/XAP-10.json"));
}

#[test]
fn unknown_kind_rejected_at_kind() {
    let error = ticket(r#"{ "id": "XAP-10", "kind": "story", "title": "t" }"#).unwrap_err();
    assert_eq!(error.location, "/kind");
}

#[test]
fn empty_config_gets_documented_defaults() {
    let MeaningFile::Config(config) =
        parse_file(FileKind::Config, Path::new(".arch/config.json"), "{}").unwrap()
    else {
        panic!("not a config file")
    };
    assert_eq!(config, ConfigFile::default());
    assert_eq!(config.strictness, Strictness::Onboarding);
    assert!(!config.governance.enforce_approvers);
    assert_eq!(config.tickets.key_pattern, DEFAULT_KEY_PATTERN);
    assert_eq!(DEFAULT_KEY_PATTERN, r"[A-Z][A-Z0-9]+-\d+");
}

#[test]
fn empty_system_parses() {
    let parsed = parse_file(FileKind::System, Path::new(".arch/system.json"), "{}").unwrap();
    assert_eq!(parsed, MeaningFile::System(SystemFile::default()));
}

#[test]
fn schema_key_is_accepted_and_ignored_on_load() {
    let parsed = module(r#"{ "$schema": "../../.arch/schema.json", "module": "a" }"#).unwrap();
    assert_eq!(parsed.module, "a");
}

#[test]
fn file_kind_detect_table() {
    let cases = [
        (".arch/config.json", Some(FileKind::Config)),
        (".arch/approvers.json", Some(FileKind::Approvers)),
        (".arch/system.json", Some(FileKind::System)),
        (".arch/flows/journeys.arch.json", Some(FileKind::Flow)),
        (".arch/tickets/XAP-34.json", Some(FileKind::Ticket)),
        ("services/articles/.arch.json", Some(FileKind::Module)),
        (".arch.json", Some(FileKind::Module)),
        (".arch/schema.json", None),
        (".arch/flows/journeys.json", None),
        (".arch/flows/nested/a.arch.json", None),
        (".arch/tickets/nested/XAP-1.json", None),
        (".arch/.arch.json", None),
        ("services/.arch/config.json", None),
        ("services/articles/foo.arch.json", None),
        ("services/articles/arch.json", None),
        (".arch/flows/.arch.json", None),
        (".arch/tickets/.json", None),
        // A temporary file a ticket write leaves behind if it is interrupted.
        (".arch/tickets/.XAP-34.json.tmp-123-0", None),
        ("README.md", None),
    ];
    for (path, expected) in cases {
        assert_eq!(FileKind::detect(path), expected, "{path}");
    }
}

#[test]
fn null_means_absent_for_optional_single_values() {
    let parsed = module(r#"{ "module": "a", "description": null }"#).unwrap();
    assert_eq!(parsed.description, None);
    let t = ticket(
        r#"{ "id": "XAP-34", "kind": "ticket", "title": "t", "parent": null, "result": null }"#,
    )
    .unwrap();
    assert_eq!(t.parent, None);
}

#[test]
fn null_is_not_an_empty_list() {
    let error =
        module(r#"{ "module": "a", "annotations": { "k": { "tags": null } } }"#).unwrap_err();
    assert_eq!(error.location, "/annotations/k/tags");
}

#[test]
fn null_is_not_an_empty_nested_object() {
    let error =
        module(r#"{ "module": "a", "annotations": { "k": { "links": null } } }"#).unwrap_err();
    assert_eq!(error.location, "/annotations/k/links");
    for field in ["nodes", "flows"] {
        let error = ticket(&format!(
            r#"{{ "id": "X-1", "kind": "ticket", "title": "t", "plan": {{ "{field}": null }} }}"#
        ))
        .unwrap_err();
        assert_eq!(error.location, format!("/plan/{field}"));
    }
}

#[test]
fn null_is_not_an_empty_map() {
    let cases = [
        (
            FileKind::Module,
            "a/.arch.json",
            r#"{ "module": "a", "annotations": null }"#,
            "/annotations",
        ),
        (
            FileKind::Module,
            "a/.arch.json",
            r#"{ "module": "a", "annotations": { "k": { "approvals": null } } }"#,
            "/annotations/k/approvals",
        ),
        (
            FileKind::Module,
            "a/.arch.json",
            r#"{ "module": "a", "flows": [ { "id": "f", "type": "api", "approvals": null } ] }"#,
            "/flows/0/approvals",
        ),
        (
            FileKind::Ticket,
            ".arch/tickets/X-1.json",
            r#"{ "id": "X-1", "kind": "ticket", "title": "t", "plan": { "approvals": null } }"#,
            "/plan/approvals",
        ),
        (
            FileKind::Approvers,
            ".arch/approvers.json",
            r#"{ "roles": null }"#,
            "/roles",
        ),
    ];
    // Every case is checked before failing, so one broken map reader shows every place it is used.
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(kind, file, text, location)| {
            let field = location.rsplit('/').next();
            match parse_file(*kind, Path::new(file), text) {
                Ok(_) => Some(format!("{location}: accepted")),
                Err(e) if e.location != *location || e.field.as_deref() != field => Some(format!(
                    "{location}: reported at {:?}, field {:?}",
                    e.location, e.field
                )),
                Err(_) => None,
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn non_default_config_values_are_written() {
    let text = r#"{ "strictness": "strict", "governance": { "enforceApprovers": true },
                    "tickets": { "keyPattern": "[A-Z]+-[0-9]+" } }"#;
    let parsed = parse_file(FileKind::Config, Path::new(".arch/config.json"), text).unwrap();
    let written = serde_json::to_value(&parsed).unwrap();
    assert_eq!(written["strictness"], "strict");
    assert_eq!(written["governance"]["enforceApprovers"], true);
    assert_eq!(written["tickets"]["keyPattern"], "[A-Z]+-[0-9]+");
}

#[test]
fn null_is_not_a_default() {
    for (text, location) in [
        (
            r#"{ "tickets": { "keyPattern": null } }"#,
            "/tickets/keyPattern",
        ),
        (r#"{ "strictness": null }"#, "/strictness"),
        (
            r#"{ "governance": { "enforceApprovers": null } }"#,
            "/governance/enforceApprovers",
        ),
        (r#"{ "governance": null }"#, "/governance"),
    ] {
        let error =
            parse_file(FileKind::Config, Path::new(".arch/config.json"), text).expect_err(text);
        assert_eq!(error.location, location, "{text}");
        assert_eq!(
            error.field.as_deref(),
            location.rsplit('/').next(),
            "{text}"
        );
    }
    let parsed = parse_file(
        FileKind::Config,
        Path::new(".arch/config.json"),
        r#"{ "editor": null }"#,
    );
    assert!(
        parsed.is_ok(),
        "an optional value with no default takes null"
    );
}

#[test]
fn ticket_status_is_free_text() {
    for status in ["wip", "in_progress", "Waiting on QA"] {
        let t = ticket(&format!(
            r#"{{ "id": "XAP-34", "kind": "ticket", "title": "t", "status": "{status}" }}"#
        ))
        .unwrap();
        assert_eq!(t.status.as_deref(), Some(status));
    }
}
