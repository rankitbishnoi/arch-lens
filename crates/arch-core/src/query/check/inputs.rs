//! What a check is measured against: the default branch, the merge-base with it, and the ticket's
//! key. It only reads git and `config.json`, so a caller can index the base before the check.

use schemars::JsonSchema;
use serde::Serialize;

use crate::git_reader::{CommitId, Error, ReaderHandle, Source};
use crate::schema::{ConfigFile, DEFAULT_KEY_PATTERN};
use crate::tickets::KeyPattern;

use super::super::meaning::{config, shortened};
use super::super::{QueryError, cut};

/// The branches tried when none is named.
const USUAL_BRANCHES: [&str; 3] = ["refs/remotes/origin/HEAD", "main", "master"];

/// What a check is measured against: see [`check_inputs`]. The [`Check`](super::Check) repeats it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CheckInputs {
    /// The commit to compare with, to be indexed before the check.
    pub base: BaseCommit,
    /// The commit the source led to: for the working tree, `HEAD`'s. `None` when `HEAD` has none.
    pub head: Option<String>,
    /// The default branch; `None` when none was named and none of the usual ones is there.
    pub default_branch: Option<DefaultBranch>,
    /// The ticket's key; `None` when none was given and the branch name holds none.
    pub key: Option<TicketKeyInput>,
    /// The pattern that keys are found with in branch names, also when none was found or one was given.
    pub key_pattern: KeyPatternUsed,
    /// Whether the repository is a shallow clone. A merge-base found in one may be older than the
    /// real one, because the history that leads to that was not fetched.
    pub shallow: bool,
    /// Why `config.json`, or its key pattern, was not used, so that the built-in rules were.
    pub config_problem: Option<String>,
}

/// The commit a check compares with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum BaseCommit {
    /// The merge-base with the default branch.
    Found {
        /// The commit id.
        commit: String,
    },
    /// There is none.
    Missing {
        /// Why.
        message: String,
    },
}

/// The branch a check is measured against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DefaultBranch {
    /// Its full ref name, such as `refs/remotes/origin/main`, or the name as given (its first 100
    /// characters) when no branch has it.
    pub name: String,
    /// Who named it.
    pub from: BranchFrom,
}

/// Who named the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BranchFrom {
    /// The caller.
    Caller,
    /// `defaultBranch` in `config.json` at the source, which the checked branch itself can change.
    Config,
    /// Nobody: `origin`'s `HEAD`, or else `main` or `master`.
    BuiltIn,
}

/// The key of the ticket a check is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TicketKeyInput {
    /// The key.
    pub key: String,
    /// Where it comes from.
    pub from: KeyFrom,
}

/// The pattern of ticket keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct KeyPatternUsed {
    /// The pattern: its first 100 characters.
    pub pattern: String,
    /// Whether it is `tickets.keyPattern` in `config.json` at the source, and not the built-in one. The
    /// checked branch can change that, and so have no key.
    pub from_config: bool,
}

/// Where a ticket's key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum KeyFrom {
    /// The caller.
    Caller,
    /// The branch name.
    Branch,
}

/// Works out what `source` is checked against.
///
/// - The default branch is `branch`, else `defaultBranch` in `config.json` at `source`, else the one
///   `origin`'s `HEAD` leads to, else `main` or `master`. A plain name is looked up at `origin` first,
///   then as a local branch, then as a remote-tracking one (`origin/main`): a local `main` that is
///   behind would make other people's merged work look like the branch's own. A tag of that name is
///   never used. A branch that was named and is not there is not replaced by another one.
/// - The base is the merge-base of `source` with it.
/// - The key is `key`, else the one in the branch name, found with `tickets.keyPattern`. A commit id
///   and a detached `HEAD`, as in CI, have no branch name, so pass the key there.
///
/// For the working tree, both come from `HEAD`. A base that cannot be found is
/// [`BaseCommit::Missing`]; this fails only when `source` itself cannot be read.
pub fn check_inputs(
    handle: &ReaderHandle,
    source: &Source,
    branch: Option<&str>,
    key: Option<&str>,
) -> Result<CheckInputs, QueryError> {
    let head_ref = Source::Ref("HEAD".to_owned());
    let named = match source {
        Source::Worktree => &head_ref,
        other => other,
    };
    let head = match (handle.commit_of(named), source) {
        (Ok(commit), _) => Ok(commit),
        (Err(e), Source::Worktree) => Err(e.to_string()),
        (Err(e), _) => return Err(e.into()),
    };
    // From one commit, so that a branch that moves meanwhile gives no mix of two.
    let settings_at = match (&head, source) {
        (Ok(commit), Source::Ref(_) | Source::Commit(_)) => Source::Commit(*commit),
        _ => source.clone(),
    };
    let mut config_problem = None;
    let settings = match config(handle, &settings_at)? {
        None => ConfigFile::default(),
        Some(Ok(settings)) => settings,
        Some(Err(error)) => {
            config_problem = Some(error.message);
            ConfigFile::default()
        }
    };

    let (default_branch, found) = default_branch(handle, branch, &settings);
    let base = match (&head, &found) {
        (Err(message), _) | (_, Err(message)) => Err(message.clone()),
        (Ok(head), Ok(tip)) => handle
            .merge_base(&Source::Commit(*head), &Source::Commit(*tip))
            .map_err(|e| e.to_string()),
    };

    let pattern = KeyPattern::new(&settings.tickets.key_pattern).or_else(|e| {
        config_problem = Some(shortened(e.to_string()));
        KeyPattern::new(DEFAULT_KEY_PATTERN)
    });
    let pattern = pattern.expect("the built-in pattern is valid");
    let key = match key {
        Some(key) => Some(TicketKeyInput {
            key: key.to_owned(),
            from: KeyFrom::Caller,
        }),
        None => {
            let name = match named {
                Source::Ref(spec) => handle.full_ref_name(spec),
                _ => None,
            };
            let name = name.as_deref().and_then(branch_name);
            let found = name.and_then(|name| pattern.find_in_branch(name));
            found.map(|key| TicketKeyInput {
                key: key.to_owned(),
                from: KeyFrom::Branch,
            })
        }
    };
    Ok(CheckInputs {
        base: match base {
            Ok(commit) => BaseCommit::Found {
                commit: commit.to_string(),
            },
            Err(message) => BaseCommit::Missing {
                message: shortened(message),
            },
        },
        head: head.ok().map(|c| c.to_string()),
        default_branch,
        key,
        key_pattern: KeyPatternUsed {
            pattern: cut(pattern.as_str()),
            from_config: pattern.as_str() != DEFAULT_KEY_PATTERN,
        },
        shallow: handle.is_shallow(),
        config_problem,
    })
}

/// The branch's own name in the full ref name `full`; `None` for a tag.
fn branch_name(full: &str) -> Option<&str> {
    full.strip_prefix("refs/heads/").or_else(|| {
        let (_remote, name) = full.strip_prefix("refs/remotes/")?.split_once('/')?;
        Some(name)
    })
}

/// The default branch, and its commit or why there is none.
fn default_branch(
    handle: &ReaderHandle,
    given: Option<&str>,
    settings: &ConfigFile,
) -> (Option<DefaultBranch>, Result<CommitId, String>) {
    let named = given.map(|name| (name, BranchFrom::Caller)).or(settings
        .default_branch
        .as_deref()
        .map(|name| (name, BranchFrom::Config)));
    if let Some((name, from)) = named {
        let of = |name| Some(DefaultBranch { name, from });
        return match find_branch(handle, name) {
            Some((full, commit)) => (of(full), commit.map_err(|e| e.to_string())),
            None => (
                of(cut(name)),
                Err(format!("no branch is named {:?}", cut(name))),
            ),
        };
    }
    for name in USUAL_BRANCHES {
        if let Some((name, commit)) = find_branch(handle, name) {
            let branch = DefaultBranch {
                name,
                from: BranchFrom::BuiltIn,
            };
            return (Some(branch), commit.map_err(|e| e.to_string()));
        }
    }
    let message = "origin has no HEAD, and there is no branch main or master";
    (None, Err(message.to_owned()))
}

/// The full name of the branch `name` stands for, with its commit; `None` when there is none. One
/// that is there and cannot be read is not passed over.
fn find_branch(handle: &ReaderHandle, name: &str) -> Option<(String, Result<CommitId, Error>)> {
    let candidates = match name.starts_with("refs/") {
        true => vec![name.to_owned()],
        false => vec![
            format!("refs/remotes/origin/{name}"),
            format!("refs/heads/{name}"),
            format!("refs/remotes/{name}"),
        ],
    };
    let full = candidates
        .iter()
        .filter(|c| !c.starts_with("refs/tags/"))
        .find_map(|c| handle.full_ref_name(c))?;
    let commit = handle.resolve(&full);
    Some((full, commit))
}
