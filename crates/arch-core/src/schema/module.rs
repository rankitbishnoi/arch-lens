//! Module `.arch.json`: meaning for one module's generated nodes, and its local flows.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::{Annotation, unique_keys};
use super::flow::Flow;

/// A module's `.arch.json`. It annotates generated nodes by ID and never declares nodes itself:
/// a `nodes` or `edges` key is an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModuleFile {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// Module name.
    pub module: String,
    /// What the module is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Generated node ID (opaque, such as `java:com.acme.Foo#bar(String)`) to its meaning.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_keys"
    )]
    pub annotations: BTreeMap<String, Annotation>,
    /// Flows local to the module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<Flow>,
}
