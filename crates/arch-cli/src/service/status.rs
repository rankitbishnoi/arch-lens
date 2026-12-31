//! What the server is doing, as the page is told. Only the types so far: nothing fills them yet.

use schemars::JsonSchema;
use serde::Serialize;

/// What the server is doing. The page asks again for what it shows when `session` or a `revision`
/// is not what it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Another one with every start of the server.
    pub session: String,
    /// The working tree.
    pub worktree: WorktreeStatus,
    /// The branches and tags.
    pub refs: RefsStatus,
    /// The other refs that were asked for.
    pub sources: Vec<SourceStatus>,
    /// Whether changed files are noticed.
    pub watching: Watching,
    /// Whether changes have been waiting for a while because git holds its lock.
    pub waiting_for_git: bool,
    /// The index.
    pub index: IndexState,
}

/// How far the working tree is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeStatus {
    /// Where it stands. What was indexed before still answers in every state.
    pub state: ListState,
    /// One more each time that its files changed.
    pub revision: u64,
    /// Files that could not be read; `None` when all could.
    pub unreadable: Option<Unreadable>,
}

/// Files that could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Unreadable {
    /// How many.
    pub count: u64,
    /// The first of them, repository-relative.
    pub first: String,
}

/// How far the working tree or a ref is indexed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ListState {
    /// Nothing was done yet.
    Starting,
    /// Something else is being indexed, here or by another ArchLens.
    Waiting,
    /// Files are being read.
    Indexing {
        /// Files done.
        done: u64,
        /// Files in all; `None` while they are still being listed.
        total: Option<u64>,
    },
    /// Up to date.
    Ready,
    /// It could not be read or stored.
    Failed {
        /// Why.
        message: String,
    },
}

/// How far the branches and tags are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RefsStatus {
    /// Where they stand.
    pub state: RefsState,
    /// One more each time that a branch, a tag or `HEAD` changed.
    pub revision: u64,
}

/// Where the branches and tags stand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RefsState {
    /// Not read yet.
    Starting,
    /// Up to date.
    Ready,
    /// They could not be read.
    Failed {
        /// Why.
        message: String,
    },
}

/// A ref that was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    /// Its full name, such as `refs/heads/main`.
    pub name: String,
    /// The commit it was indexed at; `None` before that.
    pub commit: Option<String>,
    /// How far it is.
    pub state: ListState,
}

/// Whether changed files are noticed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Watching {
    /// Every change is.
    All,
    /// Only what is staged or committed is: the system allows too few watched folders.
    Limited,
    /// None is.
    Off {
        /// Why.
        message: String,
    },
}

/// How the index is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum IndexState {
    /// Nothing wrong is known.
    Ok,
    /// It is being checked.
    Checking,
    /// It is damaged and is replaced as soon as nothing uses it.
    Waiting,
    /// It is damaged, and was already replaced within the hour.
    Damaged {
        /// What is wrong.
        message: String,
    },
}
