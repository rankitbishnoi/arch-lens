//! `.arch/config.json`: repository settings.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::common::is_default;

/// The default `tickets.keyPattern`: keys like `ABC-123`.
pub const DEFAULT_KEY_PATTERN: &str = r"[A-Z][A-Z0-9]+-\d+";

/// `.arch/config.json`. Every field is optional; `{}` is a valid file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigFile {
    /// Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    /// Language packs to run, such as `java`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// The branch that diffs and ticket unions are measured against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Which findings of the plan-vs-PR check block.
    #[serde(default, skip_serializing_if = "is_default")]
    pub strictness: Strictness,
    /// Approval enforcement.
    #[serde(default, skip_serializing_if = "is_default")]
    pub governance: Governance,
    /// Where tests and coverage reports are.
    #[serde(default, skip_serializing_if = "is_default")]
    pub testing: Testing,
    /// How ticket keys look and link out.
    #[serde(default, skip_serializing_if = "is_default")]
    pub tickets: TicketSettings,
    /// Editor for deep links: `vscode`, `intellij`, `cursor` or a URL pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    /// Globs to leave out of extraction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
}

/// Which findings block: `onboarding` blocks only schema errors, `strict` blocks most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Strictness {
    /// Only schema errors block. The default for a new repository.
    #[default]
    Onboarding,
    /// Every finding blocks except unassigned code and built-not-planned.
    Strict,
}

/// Approval enforcement settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Governance {
    /// When true, only approvers listed in `approvers.json` may change approvals. Off by default.
    #[serde(default, skip_serializing_if = "is_default")]
    pub enforce_approvers: bool,
}

/// Test locations and coverage reports.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Testing {
    /// Globs that hold test code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_paths: Vec<String>,
    /// Coverage reports to read when they exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage: Vec<Coverage>,
}

/// One coverage report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Coverage {
    /// Report format.
    pub format: CoverageFormat,
    /// Report path, relative to the repository root.
    pub path: String,
}

/// Coverage report formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoverageFormat {
    /// JaCoCo XML.
    Jacoco,
    /// lcov.
    Lcov,
}

/// Ticket key format and tracker links.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TicketSettings {
    /// Regular expression a ticket key matches. Defaults to `[A-Z][A-Z0-9]+-\d+`.
    #[serde(
        default = "default_key_pattern",
        skip_serializing_if = "is_default_key_pattern"
    )]
    pub key_pattern: String,
    /// Tracker URL with `{key}` in it, such as `https://example.atlassian.net/browse/{key}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_template: Option<String>,
}

impl Default for TicketSettings {
    fn default() -> Self {
        Self {
            key_pattern: default_key_pattern(),
            url_template: None,
        }
    }
}

fn default_key_pattern() -> String {
    DEFAULT_KEY_PATTERN.to_owned()
}

fn is_default_key_pattern(pattern: &String) -> bool {
    pattern == DEFAULT_KEY_PATTERN
}
