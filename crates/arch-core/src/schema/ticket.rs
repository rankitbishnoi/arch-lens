//! `.arch/tickets/<KEY>.json`: a ticket's plan, kept after merge; or an epic.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::{Approval, is_default, unique_keys};

/// A ticket or epic record.
///
/// An epic holds no plan; the loader rejects an epic with one. The JSON Schema cannot say so and
/// still lists `plan` for epics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TicketRecord {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// Ticket key, such as `XAP-34`.
    pub id: String,
    /// Ticket or epic.
    pub kind: TicketKind,
    /// Key of the parent epic. Children point to their parent; epics never list children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Title, as in the tracker.
    pub title: String,
    /// Link to the ticket in the tracker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    /// Branch the work happens on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Delivery status, such as `in_progress`. The set of values is not fixed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Nodes and flows the ticket will add, modify and remove. Tickets only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    /// The frozen plan-vs-actual result, written once at review and never changed. Always
    /// written, as `null` until then.
    #[serde(default)]
    pub result: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Ticket or epic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketKind {
    /// A ticket with its own plan.
    Ticket,
    /// A group of tickets with no changes of its own.
    Epic,
}

/// What a ticket plans to change, by the IDs the code will have.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    /// Node IDs.
    #[serde(default, skip_serializing_if = "is_default")]
    pub nodes: ChangeSet,
    /// Flow IDs.
    #[serde(default, skip_serializing_if = "is_default")]
    pub flows: ChangeSet,
    /// Approvals of the plan by gate.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_keys"
    )]
    pub approvals: BTreeMap<String, Approval>,
}

/// IDs to add, modify and remove.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeSet {
    /// IDs to add.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<String>,
    /// IDs to modify.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modify: Vec<String>,
    /// IDs to remove.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
}
