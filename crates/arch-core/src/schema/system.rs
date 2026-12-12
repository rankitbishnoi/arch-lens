//! `.arch/system.json`: Levels 0 and 1 of the graph.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `.arch/system.json`: actors, external systems, containers, infrastructure and the edges
/// between them. Every list is optional; `{}` is a valid file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemFile {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// People and roles that use the system, such as `sys:reader`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actors: Vec<SystemEntry>,
    /// Third-party systems, such as `ext:stripe`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<SystemEntry>,
    /// Deployables and modules that claim code paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<Container>,
    /// Databases, caches, queues and the like, such as `infra:redis.cache`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub infra: Vec<Infra>,
    /// Relations between the entries above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<SystemEdge>,
}

/// An actor or an external system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemEntry {
    /// Node ID.
    pub id: String,
    /// Display name.
    pub label: String,
}

/// A Level 1 container. Generated code under its `paths` sits inside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Container {
    /// Node ID, such as `sys:articles-api`.
    pub id: String,
    /// Display name.
    pub label: String,
    /// What it is, such as `service` or `worker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Globs of the code it claims. Empty for containers that own no code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// A piece of infrastructure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Infra {
    /// Node ID, such as `infra:redis.cache`.
    pub id: String,
    /// Display name.
    pub label: String,
    /// What it is, such as `cache` or `database`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// A relation the agent declares between two system-level nodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemEdge {
    /// Source node ID.
    pub from: String,
    /// Target node ID.
    pub to: String,
    /// How the source relates to the target.
    pub relation: Relation,
}

/// Relations written in the meaning layer. (`contains`, `imports` and `calls` come from code.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// Uses.
    Uses,
    /// Reads from.
    Reads,
    /// Writes to.
    Writes,
    /// Publishes to.
    Publishes,
    /// Subscribes to.
    Subscribes,
}
