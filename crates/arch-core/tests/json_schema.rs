//! The emitted JSON Schema: what an editor reads for completion and validation.

use arch_core::schema::{json_schema, json_schema_string};
use serde_json::Value;

fn schema() -> Value {
    serde_json::to_value(json_schema()).unwrap()
}

fn def<'a>(schema: &'a Value, name: &str) -> &'a Value {
    schema["$defs"]
        .get(name)
        .unwrap_or_else(|| panic!("no $defs entry {name}"))
}

/// The values a string enum allows, whether schemars wrote it as `enum` or as `oneOf` of `const`s
/// (it uses `oneOf` when the values carry descriptions, which editors show beside completions).
fn values(def: &Value) -> Vec<&str> {
    match def.get("enum") {
        Some(values) => values
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect(),
        None => def["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["const"].as_str().unwrap())
            .collect(),
    }
}

#[test]
fn root_lists_all_six_kinds() {
    let schema = schema();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    let refs: Vec<&str> = schema["anyOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["$ref"].as_str().unwrap())
        .collect();
    assert_eq!(
        refs,
        vec![
            "#/$defs/ConfigFile",
            "#/$defs/ApproversFile",
            "#/$defs/SystemFile",
            "#/$defs/ModuleFile",
            "#/$defs/FlowFile",
            "#/$defs/TicketRecord",
        ]
    );
    for name in [
        "ConfigFile",
        "ApproversFile",
        "SystemFile",
        "ModuleFile",
        "FlowFile",
        "TicketRecord",
    ] {
        let kind = def(&schema, name);
        assert_eq!(kind["additionalProperties"], false, "{name} is closed");
        assert!(
            kind["properties"].get("$schema").is_some(),
            "{name} accepts $schema"
        );
    }
}

#[test]
fn flow_type_enum_is_exactly_six() {
    let schema = schema();
    assert_eq!(
        values(def(&schema, "FlowType")),
        vec![
            "user_journey",
            "api",
            "event",
            "cron",
            "state_machine",
            "infra_crosscutting"
        ]
    );
}

#[test]
fn lifecycle_enum_present() {
    let schema = schema();
    assert_eq!(
        values(def(&schema, "Lifecycle")),
        vec!["discovery", "approved", "in_progress", "live", "deprecated"]
    );
}

#[test]
fn module_file_closed_without_nodes_or_edges() {
    let schema = schema();
    let module = def(&schema, "ModuleFile");
    assert_eq!(module["additionalProperties"], false);
    let properties = module["properties"].as_object().unwrap();
    assert!(!properties.contains_key("nodes"));
    assert!(!properties.contains_key("edges"));
    assert_eq!(module["required"], serde_json::json!(["module"]));
}

#[test]
fn generation_is_deterministic() {
    let first = json_schema_string();
    assert_eq!(first, json_schema_string());
    assert!(first.ends_with("}\n"));
    let parsed: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(parsed, schema());
}

#[test]
fn every_object_type_is_closed() {
    let schema = schema();
    let defs = schema["$defs"].as_object().unwrap();
    let mut closed = 0;
    for (name, def) in defs {
        if def.get("properties").is_some() {
            assert_eq!(
                def["additionalProperties"], false,
                "{name} accepts unknown fields"
            );
            closed += 1;
        }
    }
    assert!(closed >= 20, "only {closed} object types found");
}

/// The generated UI types take their names from these `$defs` keys. (`FlowType` is pinned by
/// `flow_type_enum_is_exactly_six`.)
#[test]
fn named_types_are_defs() {
    let schema = schema();
    for (name, expected) in [
        ("ApprovalStatus", vec!["approved", "changes_requested"]),
        ("CoverageFormat", vec!["jacoco", "lcov"]),
        (
            "Relation",
            vec!["uses", "reads", "writes", "publishes", "subscribes"],
        ),
        ("Strictness", vec!["onboarding", "strict"]),
        ("TicketKind", vec!["ticket", "epic"]),
    ] {
        assert_eq!(values(def(&schema, name)), expected, "{name} values");
    }
    let change_set: Vec<&str> = def(&schema, "ChangeSet")["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(change_set, vec!["add", "modify", "remove"]);
}

#[test]
fn ticket_status_is_a_plain_string() {
    // `status` is free text copied from the tracker: no fixed set of values.
    let schema = schema();
    let status = &def(&schema, "TicketRecord")["properties"]["status"];
    assert_eq!(
        status["type"],
        serde_json::json!(["string", "null"]),
        "{status}"
    );
    for keyword in ["enum", "oneOf", "anyOf", "const", "$ref"] {
        assert!(status.get(keyword).is_none(), "{keyword} in {status}");
    }
}
