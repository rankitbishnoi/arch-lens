//! `.arch/approvers.json`: who may approve what.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::unique_keys;

/// `.arch/approvers.json`. Used only when `governance.enforceApprovers` is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApproversFile {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// Gate name (`arch`, `security`, `product` or any other) to the commit author emails that
    /// may approve it.
    #[serde(deserialize_with = "unique_keys")]
    pub roles: BTreeMap<String, Vec<String>>,
}
