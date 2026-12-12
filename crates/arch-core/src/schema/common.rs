//! Pieces shared by several file kinds: annotations, approvals, links and lifecycle.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use schemars::JsonSchema;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

/// Meaning written for one generated node: what it is for, its state and who approved it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Annotation {
    /// What the node does, in a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Free-form tags, such as `cache-aside`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Where the node is in its life.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<Lifecycle>,
    /// Tickets, pull requests and documents about the node.
    #[serde(default, skip_serializing_if = "is_default")]
    pub links: Links,
    /// IDs of the infrastructure the node uses, as declared in `system.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub infra: Vec<String>,
    /// Approvals by gate (`arch`, `security`, `product` or any other).
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_keys"
    )]
    pub approvals: BTreeMap<String, Approval>,
}

/// The lifecycle of a node, shown by the governance shade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    /// Being explored; not agreed yet.
    Discovery,
    /// Agreed, not built.
    Approved,
    /// Being built.
    InProgress,
    /// In production.
    Live,
    /// On its way out.
    Deprecated,
}

/// Links from a node to work and documents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Links {
    /// Ticket keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tickets: Vec<String>,
    /// Pull request URLs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<String>,
    /// Document URLs or paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<String>,
}

/// One gate's decision on a node, a flow or a ticket plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Approval {
    /// The decision.
    pub status: ApprovalStatus,
    /// Who decided: a git commit author email.
    pub by: String,
    /// When, as `YYYY-MM-DD`. Not checked when the file is read.
    pub date: String,
    /// Why, if anyone wrote it down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The decision an approval records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// Approved.
    Approved,
    /// Changes requested.
    ChangesRequested,
}

/// True when `value` is its type's default, so writers can leave it out.
pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Start of the message a repeated map key produces; the key follows, closed by a backtick.
pub(crate) const DUPLICATE_KEY: &str = "duplicate key `";

/// Reads a JSON object into a map and rejects a key that appears twice, which a plain map would
/// silently resolve by keeping the last value.
pub(crate) fn unique_keys<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct UniqueKeys<V>(PhantomData<V>);

    impl<'de, V: Deserialize<'de>> Visitor<'de> for UniqueKeys<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                if out.contains_key(&key) {
                    return Err(de::Error::custom(format_args!("{DUPLICATE_KEY}{key}`")));
                }
                let value = map.next_value()?;
                out.insert(key, value);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_map(UniqueKeys(PhantomData))
}
