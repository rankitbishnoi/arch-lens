//! Flows: ordered steps between nodes, in module files and in `.arch/flows/*.arch.json`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::{Approval, unique_keys};

/// One flow: how execution moves between nodes, step by step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Flow {
    /// Flow ID, such as `api:GET:/articles/:id`.
    pub id: String,
    /// Which of the six flow types it is.
    #[serde(rename = "type")]
    pub flow_type: FlowType,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Ticket keys that touched the flow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tickets: Vec<String>,
    /// Free-form tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Approvals by gate.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_keys"
    )]
    pub approvals: BTreeMap<String, Approval>,
    /// Steps in the order they run. There is no separate order field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
}

/// The six flow types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlowType {
    /// Actor, screen, API call, feedback.
    UserJourney,
    /// Client, controller, service, storage.
    Api,
    /// Producer, topic, consumers.
    Event,
    /// Scheduler, job, storage.
    Cron,
    /// States, triggers and transitions.
    StateMachine,
    /// Pipelines, auth chains, telemetry.
    InfraCrosscutting,
}

/// One step of a flow, from one node to another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Step {
    /// Source node ID.
    pub from: String,
    /// Target node ID.
    pub to: String,
    /// What passes between them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `.arch/flows/*.arch.json`: flows that cross modules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FlowFile {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// The flows.
    pub flows: Vec<Flow>,
}
