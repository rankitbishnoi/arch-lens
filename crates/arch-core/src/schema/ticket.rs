//! `.arch/tickets/<KEY>.json`: a ticket's plan, kept after merge; or an epic.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::{Approval, is_default, unique_keys};
use super::config::TicketSettings;
use super::load::hides_text;
use crate::tickets::TicketKey;

/// A ticket or epic record.
///
/// An epic holds no plan; the loader and the ticket store reject an epic with one. The JSON
/// Schema cannot say so and still lists `plan` for epics.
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
    /// The tracker's delivery status, copied as free text, such as `planned`, `in_progress`,
    /// `in_review` or `done`. ArchLens shows it and never interprets it: whether work is merged
    /// comes from git, and the tracker stays the source of truth for status.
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

/// A rule a ticket record breaks that its JSON shape cannot express.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordRule {
    /// The field at fault.
    pub(crate) field: &'static str,
    /// What is wrong.
    pub(crate) message: &'static str,
}

impl TicketRecord {
    /// Checks the rules the schema cannot state: an epic holds no plan. Readers and writers both
    /// run it.
    pub(crate) fn validate(&self) -> Result<(), RecordRule> {
        if self.kind == TicketKind::Epic && self.plan.is_some() {
            return Err(RecordRule {
                field: "plan",
                message: "an epic record holds no plan; its children do",
            });
        }
        Ok(())
    }

    /// The link to this ticket in the tracker: `externalUrl` when the record has one, otherwise
    /// `tickets.urlTemplate` filled in with the record's `id` (see
    /// [`TicketSettings::url_for`]). `None` when neither gives one, or when the link is not an
    /// `http` or `https` link free of whitespace and control characters: both come from files
    /// anyone can commit.
    pub fn tracker_url(&self, settings: &TicketSettings) -> Option<String> {
        let url = match &self.external_url {
            Some(url) => url.clone(),
            None => settings.url_for(&TicketKey::from_file_name_rule(&self.id).ok()?)?,
        };
        is_web_link(&url).then_some(url)
    }
}

/// Whether `url` is an `http` or `https` link with no whitespace, control characters or
/// characters that hide or reorder text: the only links ArchLens writes or hands out.
pub(crate) fn is_web_link(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !url.chars().any(|c| c.is_whitespace() || hides_text(c))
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
