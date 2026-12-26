//! The shape of every query answer as JSON: field names in camelCase and enum values in
//! snake_case, the rule the committed file formats already follow, pinned on real answers and on
//! each answer's JSON Schema.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use arch_core::query::{
    Check, Diff, FlowSlice, GroupScreen, Level1, MembersScreen, Page, ScreenRef, SearchResults,
    Snapshots, TicketNodes, Validation,
};
use serde_json::Value;
use support::index::branch;
use support::meaning::{indexed, with_query};

/// Every object key under `value` that is not camelCase, with where it was found. The keys of
/// maps keyed by node id (`annotations`, `missing`) are ids, not field names, so they are not looked at;
/// their values are.
fn snake_keys(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let ids = ["/annotations", "/missing", "/properties"]
                    .iter()
                    .any(|map| at.ends_with(map));
                if !ids && (k.contains('_') || k.starts_with(|c: char| c.is_ascii_uppercase())) {
                    out.push(format!("{at}/{k}"));
                }
                snake_keys(v, &format!("{at}/{k}"), out);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                snake_keys(v, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

/// The string values of `key` anywhere under `value`.
fn values_of<'v>(value: &'v Value, key: &str, out: &mut Vec<&'v str>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if k == key
                    && let Some(s) = v.as_str()
                {
                    out.push(s);
                }
                values_of(v, key, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| values_of(v, key, out)),
        _ => {}
    }
}

fn is_snake_case(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[test]
fn answers_are_camel_case_with_snake_case_values() {
    let (dir, _, mut idx) = indexed("query-shape-answers");
    let main = branch("main");
    let answers: Vec<(&str, Value)> = with_query(&dir, &mut idx, |q| {
        let level1 = q.level1(&main, None).unwrap();
        let at = level1.snapshots.clone();
        let group = q
            .group(&main, "sys:orders", None, None)
            .expect("the orders screen");
        let members = q
            .members(&main, "t:Order", None)
            .expect("t:Order's members");
        let page = q
            .more(&main, None, &at, &ScreenRef::Level1, 0)
            .expect("an empty page");
        vec![
            ("level1", serde_json::to_value(&level1).unwrap()),
            (
                "flow",
                serde_json::to_value(q.flow(&main, "api:place").unwrap()).unwrap(),
            ),
            (
                "ticket",
                serde_json::to_value(q.ticket(&main, "ABC-1").unwrap()).unwrap(),
            ),
            (
                "search",
                serde_json::to_value(q.search(&main, "order").unwrap()).unwrap(),
            ),
            ("group", serde_json::to_value(&group).unwrap()),
            ("members", serde_json::to_value(&members).unwrap()),
            ("page", serde_json::to_value(&page).unwrap()),
            (
                "validate",
                serde_json::to_value(q.validate(&main, None).unwrap()).unwrap(),
            ),
        ]
    });
    for (name, value) in &answers {
        let mut bad = Vec::new();
        snake_keys(value, "", &mut bad);
        assert!(bad.is_empty(), "{name}: {bad:?}");
        for key in [
            "status", "kind", "flowType", "change", "box", "presence", "state", "reason",
        ] {
            let mut values = Vec::new();
            values_of(value, key, &mut values);
            for v in values {
                assert!(is_snake_case(v), "{name}: {key} = {v:?}");
            }
        }
    }
    let flow = &answers[1].1;
    let end = &flow["steps"]["items"][0]["to"];
    assert!(
        end.get("alsoIn").is_some() && end.get("plannedBy").is_some(),
        "{end}"
    );
    assert_eq!(flow["flowType"], "api");
    assert_eq!(end["status"], "exists");
    let level1 = &answers[0].1;
    let problem = &level1["problems"]["items"][0];
    assert_eq!(problem["kind"], "claimed_twice", "{problem}");
    assert!(level1["snapshots"]["compare"].get("systemDigest").is_some());
}

/// The schema of each answer names every property in camelCase, including the fields of each
/// `Problem` variant (`limitFiles`), which no fixture produces all of.
#[test]
fn schemas_have_no_snake_case_properties() {
    let schemas = [
        (
            "Level1",
            serde_json::to_value(schemars::schema_for!(Level1)).unwrap(),
        ),
        (
            "FlowSlice",
            serde_json::to_value(schemars::schema_for!(FlowSlice)).unwrap(),
        ),
        (
            "TicketNodes",
            serde_json::to_value(schemars::schema_for!(TicketNodes)).unwrap(),
        ),
        (
            "SearchResults",
            serde_json::to_value(schemars::schema_for!(SearchResults)).unwrap(),
        ),
        (
            "GroupScreen",
            serde_json::to_value(schemars::schema_for!(GroupScreen)).unwrap(),
        ),
        (
            "MembersScreen",
            serde_json::to_value(schemars::schema_for!(MembersScreen)).unwrap(),
        ),
        (
            "Page",
            serde_json::to_value(schemars::schema_for!(Page)).unwrap(),
        ),
        (
            "Diff",
            serde_json::to_value(schemars::schema_for!(Diff)).unwrap(),
        ),
        (
            "Validation",
            serde_json::to_value(schemars::schema_for!(Validation)).unwrap(),
        ),
        (
            "Check",
            serde_json::to_value(schemars::schema_for!(Check)).unwrap(),
        ),
        (
            "ScreenRef",
            serde_json::to_value(schemars::schema_for!(ScreenRef)).unwrap(),
        ),
        (
            "Snapshots",
            serde_json::to_value(schemars::schema_for!(Snapshots)).unwrap(),
        ),
    ];
    for (name, schema) in &schemas {
        let mut names = Vec::new();
        property_names(schema, &mut names);
        assert!(!names.is_empty(), "{name}");
        let bad: Vec<&String> = names
            .iter()
            .filter(|n| n.contains('_') || n.starts_with(|c: char| c.is_ascii_uppercase()))
            .collect();
        assert!(bad.is_empty(), "{name}: {bad:?}");
    }
    let level1 = serde_json::to_string(&schemas[0].1).unwrap();
    for name in ["limitFiles", "limitBytes", "alsoIn"] {
        let quoted = format!("\"{name}\"");
        let found = schemas
            .iter()
            .any(|(_, s)| serde_json::to_string(s).unwrap().contains(&quoted));
        assert!(found, "{name} is in no schema");
    }
    assert!(
        level1.contains("\"limitFiles\""),
        "Problem's fields are camelCase"
    );
}

/// The names of every `properties` object in a schema.
fn property_names(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "properties"
                    && let Some(props) = v.as_object()
                {
                    out.extend(props.keys().cloned());
                }
                property_names(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| property_names(v, out)),
        _ => {}
    }
}

/// What callers send back to `Query::more` (the screen's snapshots and which screen) reads back
/// as it was written, in a pinned form.
#[test]
fn what_callers_send_back_round_trips() {
    let (dir, _, mut idx) = indexed("query-shape-round-trip");
    let main = branch("main");
    let group = with_query(&dir, &mut idx, |q| q.group(&main, "sys:orders", None, None)).unwrap();
    let snapshots = serde_json::to_value(&group.snapshots).unwrap();
    assert_eq!(
        serde_json::from_value::<Snapshots>(snapshots.clone()).unwrap(),
        group.snapshots
    );
    let compare = &snapshots["compare"];
    assert!(
        compare["commit"].is_string() && compare["systemDigest"].is_string(),
        "{compare}"
    );
    assert!(snapshots["base"].is_null());
    // Unknown fields are refused rather than ignored.
    let mut extra = snapshots.clone();
    extra["compare"]["extra"] = Value::from(1);
    assert!(serde_json::from_value::<Snapshots>(extra).is_err());

    let screens = [
        (ScreenRef::Level1, r#"{"screen":"level1"}"#),
        (
            ScreenRef::Group {
                container: "sys:orders".to_owned(),
                dir: Some("services/orders".to_owned()),
            },
            r#"{"screen":"group","container":"sys:orders","dir":"services/orders"}"#,
        ),
        (
            ScreenRef::Group {
                container: "sys:orders".to_owned(),
                dir: None,
            },
            r#"{"screen":"group","container":"sys:orders","dir":null}"#,
        ),
        (
            ScreenRef::Members {
                id: "t:Order".to_owned(),
            },
            r#"{"screen":"members","id":"t:Order"}"#,
        ),
    ];
    for (screen, json) in screens {
        assert_eq!(serde_json::to_string(&screen).unwrap(), json);
        assert_eq!(serde_json::from_str::<ScreenRef>(json).unwrap(), screen);
    }
    // A misspelt field is refused, not read as the container's top.
    assert!(
        serde_json::from_str::<ScreenRef>(r#"{"screen":"group","container":"c","dirr":"x"}"#)
            .is_err()
    );
    // `dir` may be left out.
    assert_eq!(
        serde_json::from_str::<ScreenRef>(r#"{"screen":"group","container":"c"}"#).unwrap(),
        ScreenRef::Group {
            container: "c".to_owned(),
            dir: None
        }
    );
}
