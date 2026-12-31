//! The refs of the repository, as an answer.

use arch_core::git_reader::{Error, Head, MAX_REVISION_BYTES, ReaderHandle, RefInfo};
use arch_core::query::Capped;
use schemars::JsonSchema;
use serde::Serialize;

/// The most branches, remote branches or tags in one answer, each.
pub const MAX_REFS: usize = 10_000;

/// The repository's branches and tags, and what `HEAD` is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RefList {
    /// What is checked out.
    pub head: HeadRef,
    /// Local branches by name, at most [`MAX_REFS`].
    pub local: Capped<GitRef>,
    /// Remote-tracking branches by name, at most [`MAX_REFS`]. A remote's `HEAD` is one of them.
    pub remote: Capped<GitRef>,
    /// Tags by name, at most [`MAX_REFS`].
    pub tags: Capped<GitRef>,
    /// Refs left out because they lead to no commit, cannot be read, or have a name that is not UTF-8
    /// or too long to ask for.
    pub skipped: u64,
}

/// One branch or tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitRef {
    /// The full name, such as `refs/heads/main`. Ask with this one: a branch and a tag can share a
    /// short name.
    pub name: String,
    /// The name to show, such as `main` or `origin/main`.
    pub short_name: String,
    /// The commit it leads to.
    pub commit: String,
}

/// What `HEAD` is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum HeadRef {
    /// On a branch.
    Branch {
        /// The branch's full name.
        name: String,
        /// The commit it leads to.
        commit: String,
    },
    /// At a commit, on no branch.
    Detached {
        /// The commit.
        commit: String,
    },
    /// On a branch without a commit, as in a new repository.
    Unborn {
        /// The branch's full name.
        name: String,
    },
}

/// Reads the refs as they are now.
pub fn refs(reader: &ReaderHandle) -> Result<RefList, Error> {
    let found = reader.refs()?;
    let mut skipped = found.skipped as u64;
    let mut list = |refs: Vec<RefInfo>| {
        let all = refs.len();
        let named = refs
            .into_iter()
            // No request can name a longer one.
            .filter(|r| r.name.len() <= MAX_REVISION_BYTES)
            .map(|r| GitRef {
                name: r.name,
                short_name: r.short_name,
                commit: r.target.to_string(),
            });
        let kept = Capped::of(named, MAX_REFS);
        skipped += all as u64 - kept.total;
        kept
    };
    let (local, remote, tags) = (list(found.local), list(found.remote), list(found.tags));
    Ok(RefList {
        head: match found.head {
            Head::Branch { name, target } => HeadRef::Branch {
                name,
                commit: target.to_string(),
            },
            Head::Detached(commit) => HeadRef::Detached {
                commit: commit.to_string(),
            },
            Head::Unborn { name } => HeadRef::Unborn { name },
        },
        local,
        remote,
        tags,
        skipped,
    })
}
