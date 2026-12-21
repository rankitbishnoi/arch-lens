//! Ticket records in `.arch/tickets/<KEY>.json`: creating and updating them, checking keys,
//! and listing them at any ref.
//!
//! [`TicketStore`] writes into a repository's working tree. Every write:
//!
//! - stays inside the working tree: the directories on the way are opened one at a time from the
//!   working tree's descriptor, refusing a symbolic link at every step (Unix);
//! - replaces the file atomically: a temporary file, flushed to disk, renamed over the record,
//!   then the directory flushed, so a reader sees the old record or the new one;
//! - holds an exclusive lock on `.arch/tickets` from reading the record to replacing it, so two
//!   ArchLens processes (`mcp` and `ui`) never lose each other's changes, and nothing is written
//!   after a record is finalized. The lock is advisory: an editor does not take it. A write
//!   waits up to ten seconds for it and blocks the calling thread meanwhile, so call the store
//!   off an async runtime's thread. Without `flock` (non-Unix), writes are refused;
//! - writes canonical bytes: keys in alphabetical order at every level, two-space indents, a
//!   trailing newline, and each plan list (`add`, `modify`, `remove`) sorted with duplicates
//!   removed, so diffs stay small. Content equal to the file's is not rewritten;
//! - refuses a record larger than 1 MiB ([`TicketError::TooLarge`]), and never sets an
//!   `externalUrl` that is not an `http` or `https` link. A link already in a hand-written record
//!   is kept as it is, and [`TicketRecord::tracker_url`] never hands one out;
//! - checks keys: on create, `id` and `parent` match `tickets.keyPattern`; every key also passes
//!   a file-name rule (see [`TicketKey`]) whatever the pattern, so no pattern can turn a key into
//!   a path.
//!
//! A record whose `result` is not `null` was finalized and is history: updates are refused with
//! [`TicketError::Frozen`].
//!
//! A write that is interrupted can leave a temporary file named `.<KEY>.json.tmp-<pid>-<n>` in
//! `.arch/tickets/`. It is never read as a record and can be deleted.
//!
//! [`list_tickets`] reads the records at any branch, commit or `WORKTREE`, without applying the
//! key pattern, so a pattern changed later never hides history. A record written into an `.arch`
//! that git ignores, or that is a nested repository, is written but not listed at `WORKTREE`.
//!
//! Record text, keys and links come from files anyone can commit: print them through a
//! function that escapes control characters, and link only to `http` or `https`.

mod key;
pub(crate) mod list;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub use key::{KeyPattern, MAX_BRANCH_LEN, MAX_KEY_LEN, TicketKey};
pub use list::{ListProblem, ListedTicket, TicketListing, list_tickets};

use crate::git_reader::ReaderHandle;
use crate::meaning_write::{Dir, LOCK_WAIT, MAX_FILE_BYTES, Missing, canonical_json};
use crate::schema::{
    Approval, ChangeSet, FileKind, MeaningFile, Plan, SchemaError, TicketRecord, TicketSettings,
    is_web_link, parse_file, shown,
};

/// Where ticket records live, relative to the repository root.
pub const TICKETS_DIR: &str = ".arch/tickets";

/// A change to a ticket record. A field left at its default leaves the record's value as it is.
///
/// `id`, `kind`, `$schema` and `result` cannot be changed: `result` is written only when the
/// ticket is finalized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketUpdate {
    /// A new title.
    pub title: Option<String>,
    /// `Some(Some(key))` sets the parent epic, `Some(None)` removes it.
    pub parent: Option<Option<String>>,
    /// `Some(Some(url))` sets the tracker link, `Some(None)` removes it.
    pub external_url: Option<Option<String>>,
    /// `Some(Some(name))` sets the branch, `Some(None)` removes it.
    pub branch: Option<Option<String>>,
    /// `Some(Some(text))` sets the status, `Some(None)` removes it.
    pub status: Option<Option<String>>,
    /// Replaces the plan's node IDs, keeping its flows and approvals.
    pub plan_nodes: Option<ChangeSet>,
    /// Replaces the plan's flow IDs, keeping its nodes and approvals.
    pub plan_flows: Option<ChangeSet>,
    /// Sets (`Some`) or removes (`None`) approval gates, keeping the others. Removing a gate
    /// never creates a plan.
    pub approvals: BTreeMap<String, Option<Approval>>,
    /// Removes the whole plan. Applied before the plan changes above.
    pub clear_plan: bool,
}

impl TicketUpdate {
    /// Whether the change puts something into the plan, so a record without one gets one.
    fn sets_plan(&self) -> bool {
        self.plan_nodes.is_some()
            || self.plan_flows.is_some()
            || self.approvals.values().any(Option::is_some)
    }
}

/// Why a ticket record could not be written.
#[derive(Debug)]
#[non_exhaustive]
pub enum TicketError {
    /// `tickets.keyPattern` is not a usable pattern.
    InvalidKeyPattern {
        /// The pattern as configured.
        pattern: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A key fails the file-name rule or the key pattern.
    InvalidKey {
        /// The key as given.
        key: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The repository has no working tree to write into (it is bare, or its working tree does
    /// not lead back to it).
    NoWorktree,
    /// `create` found a record already there.
    AlreadyExists {
        /// The record's key.
        key: TicketKey,
    },
    /// `update` found no record.
    NotFound {
        /// The key asked for.
        key: TicketKey,
    },
    /// The record was finalized (its `result` is set) and is history: it is never written again.
    Frozen {
        /// The record's key.
        key: TicketKey,
    },
    /// The record under this key names a different `id` (for example a different case on a
    /// case-insensitive file system).
    IdMismatch {
        /// The key asked for.
        key: TicketKey,
        /// The `id` in the file.
        id: String,
    },
    /// The record would break a rule of the schema, such as a plan on an epic.
    Invalid {
        /// The record's key.
        key: String,
        /// The field at fault.
        field: String,
        /// What is wrong.
        message: String,
    },
    /// Another process held the lock on `.arch/tickets` for longer than a write waits (ten
    /// seconds). Nothing was written; trying again later may succeed.
    Busy,
    /// The record would be larger than the 1 MiB a ticket record may take. Nothing was written.
    TooLarge {
        /// The record's key.
        key: String,
        /// The size it would have, in bytes.
        bytes: usize,
    },
    /// The record on disk does not parse, so it is left alone rather than overwritten.
    Schema(SchemaError),
    /// Reading or writing failed. When the message says the file was replaced, the new content is
    /// in place and only flushing it to disk failed.
    Io {
        /// The file or directory, relative to the working tree.
        path: PathBuf,
        /// What the system reported.
        source: std::io::Error,
    },
}

impl fmt::Display for TicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TicketError::InvalidKeyPattern { pattern, reason } => write!(
                f,
                "tickets.keyPattern {} is not a usable pattern: {}",
                shown(pattern),
                shown(reason)
            ),
            TicketError::InvalidKey { key, reason } => {
                write!(f, "ticket key {} {}", shown(key), shown(reason))
            }
            TicketError::NoWorktree => {
                f.write_str("the repository has no working tree to write ticket records into")
            }
            TicketError::AlreadyExists { key } => {
                write!(f, "ticket record {key} already exists; update it instead")
            }
            TicketError::NotFound { key } => write!(f, "no ticket record {key}"),
            TicketError::Frozen { key } => write!(
                f,
                "ticket record {key} is finalized: its result is recorded and it is never \
                 changed again"
            ),
            TicketError::IdMismatch { key, id } => write!(
                f,
                "the record found for {key} has id {}; refusing to change it",
                shown(id)
            ),
            TicketError::Invalid {
                key,
                field,
                message,
            } => write!(f, "ticket record {}: {field}: {message}", shown(key)),
            TicketError::Busy => f.write_str(
                "another ArchLens process is writing ticket records; nothing was written, try again",
            ),
            TicketError::TooLarge { key, bytes } => write!(
                f,
                "ticket record {} would be {bytes} bytes, over the {MAX_FILE_BYTES}-byte limit; \
                 nothing was written",
                shown(key)
            ),
            TicketError::Schema(error) => {
                write!(
                    f,
                    "the record on disk does not parse, left as it is: {error}"
                )
            }
            TicketError::Io { path, source } => write!(
                f,
                "{}: {}",
                shown(&path.display().to_string()),
                shown(&source.to_string())
            ),
        }
    }
}

impl std::error::Error for TicketError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TicketError::Schema(error) => Some(error),
            TicketError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Creates and updates the ticket records in one repository's working tree.
#[derive(Debug, Clone)]
pub struct TicketStore {
    workdir: PathBuf,
    keys: KeyPattern,
    lock_wait: std::time::Duration,
}

impl TicketStore {
    /// A store for the working tree `handle` reads, with keys checked against
    /// `settings.key_pattern`. Fails with [`TicketError::NoWorktree`] for a bare repository, and
    /// with [`TicketError::InvalidKeyPattern`] for a pattern that does not compile.
    pub fn new(handle: &ReaderHandle, settings: &TicketSettings) -> Result<Self, TicketError> {
        let keys = KeyPattern::new(&settings.key_pattern)?;
        let workdir = handle
            .workdir()
            .map_err(|_| TicketError::NoWorktree)?
            .to_path_buf();
        Ok(TicketStore {
            workdir,
            keys,
            lock_wait: LOCK_WAIT,
        })
    }

    /// The compiled key pattern.
    pub fn keys(&self) -> &KeyPattern {
        &self.keys
    }

    /// Writes a new record. Refused when one exists under the key, when `id` or `parent` fail
    /// the key pattern, when `result` is set (only finalizing writes it), or when the record
    /// breaks a schema rule. Returns the record as written.
    pub fn create(&self, record: &TicketRecord) -> Result<TicketRecord, TicketError> {
        let key = self.keys.validate(&record.id)?;
        if let Some(parent) = &record.parent {
            self.keys.validate(parent)?;
        }
        if record.result.is_some() {
            return Err(TicketError::Invalid {
                key: record.id.clone(),
                field: "result".to_owned(),
                message: "a new record has no result; finalizing the ticket writes it".to_owned(),
            });
        }
        // Before anything is created on disk.
        check_record(record)?;
        check_link(record)?;
        let text = canonical_json(record).map_err(|e| self.io(Path::new(TICKETS_DIR), e.into()))?;
        check_size(&record.id, &text)?;
        self.write_locked(&key, Missing::Create, |existing| match existing {
            Some(_) => Err(TicketError::AlreadyExists { key: key.clone() }),
            None => Ok(record.clone()),
        })
    }

    /// Changes the fields `change` names and keeps every other one. Refused when there is no
    /// record, when it was finalized, when it does not parse, when its `id` differs from `key`,
    /// when a changed `parent` fails the key pattern, or when the result breaks a schema rule.
    /// `key` itself only has to pass the file-name rule, so records made under an earlier
    /// pattern stay editable. Creates no directory. Returns the record as written.
    pub fn update(&self, key: &str, change: &TicketUpdate) -> Result<TicketRecord, TicketError> {
        let key = TicketKey::from_file_name_rule(key)?;
        self.write_locked(&key, Missing::Fail, |existing| {
            let Some(mut record) = existing else {
                return Err(TicketError::NotFound { key: key.clone() });
            };
            if record.id != key.as_str() {
                return Err(TicketError::IdMismatch {
                    key: key.clone(),
                    id: record.id,
                });
            }
            if record.result.is_some() {
                return Err(TicketError::Frozen { key: key.clone() });
            }
            if let Some(Some(parent)) = &change.parent
                && record.parent.as_deref() != Some(parent.as_str())
            {
                self.keys.validate(parent)?;
            }
            // Only a link the update sets, not one the record already has, even if re-sent.
            let link_changes = matches!(&change.external_url,
                Some(Some(url)) if record.external_url.as_deref() != Some(url.as_str()));
            apply(&mut record, change);
            if link_changes {
                check_link(&record)?;
            }
            Ok(record)
        })
    }

    /// Reads the record under `key`, passes it to `change`, and writes what `change` returns,
    /// all under the directory lock. Checks that the record keeps its key and the record's
    /// schema rules, but **not** the freeze: finalizing writes `result` through this, and must
    /// refuse a second finalize itself. With [`Missing::Fail`], a missing `.arch/tickets` is
    /// [`TicketError::NotFound`] and nothing is created.
    #[cfg_attr(not(unix), allow(unreachable_code, unused_variables))]
    pub(crate) fn write_locked(
        &self,
        key: &TicketKey,
        missing: Missing,
        change: impl FnOnce(Option<TicketRecord>) -> Result<TicketRecord, TicketError>,
    ) -> Result<TicketRecord, TicketError> {
        // Without `flock` there is no lock: refuse before creating anything.
        #[cfg(not(unix))]
        return Err(self.io(
            Path::new(TICKETS_DIR),
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "writing ticket records is supported only on Unix",
            ),
        ));
        let parts: Vec<&str> = TICKETS_DIR.split('/').collect();
        let dir = match Dir::open(&self.workdir, &parts, missing) {
            Ok(dir) => dir,
            Err(e) if missing == Missing::Fail && e.kind() == std::io::ErrorKind::NotFound => {
                return Err(TicketError::NotFound { key: key.clone() });
            }
            Err(source) => return Err(self.io(&self.workdir.join(TICKETS_DIR), source)),
        };
        dir.lock(self.lock_wait)
            .map_err(|source| match source.kind() {
                std::io::ErrorKind::WouldBlock => TicketError::Busy,
                _ => self.io(dir.path(), source),
            })?;
        let name = key.file_name();
        let path = dir.path().join(&name);
        let old = dir.read(&name).map_err(|source| self.io(&path, source))?;
        let existing = match &old {
            None => None,
            Some(bytes) => Some(parse_record(key, bytes)?),
        };
        let mut record = change(existing)?;
        if record.id != key.as_str() {
            return Err(TicketError::Invalid {
                key: key.to_string(),
                field: "id".to_owned(),
                message: "a record keeps the key it is stored under".to_owned(),
            });
        }
        normalise(&mut record);
        check_record(&record)?;
        let text = canonical_json(&record).map_err(|e| self.io(&path, e.into()))?;
        check_size(&record.id, &text)?;
        if old.as_deref() != Some(text.as_bytes()) {
            dir.replace(&name, text.as_bytes())
                .map_err(|source| self.io(&path, source))?;
        }
        Ok(record)
    }

    fn io(&self, path: &Path, source: std::io::Error) -> TicketError {
        let path = path
            .strip_prefix(&self.workdir)
            .unwrap_or(path)
            .to_path_buf();
        TicketError::Io { path, source }
    }
}

/// A record's canonical text fits the size limit.
fn check_size(key: &str, text: &str) -> Result<(), TicketError> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(TicketError::TooLarge {
            key: key.to_owned(),
            bytes: text.len(),
        });
    }
    Ok(())
}

/// The schema's rules beyond the JSON shape, such as an epic holding no plan.
fn check_record(record: &TicketRecord) -> Result<(), TicketError> {
    if let Err(rule) = record.validate() {
        return Err(TicketError::Invalid {
            key: record.id.clone(),
            field: rule.field.to_owned(),
            message: rule.message.to_owned(),
        });
    }
    Ok(())
}

/// `externalUrl`, when present, is an `http` or `https` link. Checked when a link is written,
/// not on every update, so a hand-written record with another kind of link stays editable;
/// [`TicketRecord::tracker_url`] never hands one out.
fn check_link(record: &TicketRecord) -> Result<(), TicketError> {
    if let Some(url) = &record.external_url
        && !is_web_link(url)
    {
        return Err(TicketError::Invalid {
            key: record.id.clone(),
            field: "externalUrl".to_owned(),
            message: "must be an http or https link with no spaces or control characters"
                .to_owned(),
        });
    }
    Ok(())
}

/// Parses the bytes of the record under `key`.
fn parse_record(key: &TicketKey, bytes: &[u8]) -> Result<TicketRecord, TicketError> {
    let file = PathBuf::from(format!("{TICKETS_DIR}/{}", key.file_name()));
    let text = std::str::from_utf8(bytes).map_err(|e| {
        TicketError::Schema(SchemaError {
            file: file.clone(),
            location: String::new(),
            field: None,
            position: None,
            message: format!("not UTF-8 text: {e}"),
        })
    })?;
    match parse_file(FileKind::Ticket, &file, text).map_err(TicketError::Schema)? {
        MeaningFile::Ticket(record) => Ok(record),
        other => unreachable!("a ticket file parsed as {:?}", other.kind()),
    }
}

/// Applies `change` to `record`.
fn apply(record: &mut TicketRecord, change: &TicketUpdate) {
    if let Some(title) = &change.title {
        record.title = title.clone();
    }
    for (field, value) in [
        (&mut record.parent, &change.parent),
        (&mut record.external_url, &change.external_url),
        (&mut record.branch, &change.branch),
        (&mut record.status, &change.status),
    ] {
        if let Some(value) = value {
            *field = value.clone();
        }
    }
    if change.clear_plan {
        record.plan = None;
    }
    if change.sets_plan() {
        record.plan.get_or_insert_with(Plan::default);
    }
    let Some(plan) = &mut record.plan else {
        return;
    };
    if let Some(nodes) = &change.plan_nodes {
        plan.nodes = nodes.clone();
    }
    if let Some(flows) = &change.plan_flows {
        plan.flows = flows.clone();
    }
    for (gate, approval) in &change.approvals {
        match approval {
            Some(approval) => {
                plan.approvals.insert(gate.clone(), approval.clone());
            }
            None => {
                plan.approvals.remove(gate);
            }
        }
    }
}

/// Sorts each plan list and removes duplicates: they are sets.
fn normalise(record: &mut TicketRecord) {
    if let Some(plan) = &mut record.plan {
        for set in [&mut plan.nodes, &mut plan.flows] {
            for ids in [&mut set.add, &mut set.modify, &mut set.remove] {
                ids.sort();
                ids.dedup();
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::schema::{DEFAULT_KEY_PATTERN, TicketKind};

    fn store_in(name: &str) -> TicketStore {
        let workdir = std::env::temp_dir()
            .join("arch-core-ticket-store")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&workdir);
        std::fs::create_dir_all(&workdir).unwrap();
        TicketStore {
            workdir,
            keys: KeyPattern::new(DEFAULT_KEY_PATTERN).unwrap(),
            lock_wait: std::time::Duration::from_millis(50),
        }
    }

    fn record(id: &str) -> TicketRecord {
        TicketRecord {
            schema_url: None,
            id: id.to_owned(),
            kind: TicketKind::Ticket,
            parent: None,
            title: "t".to_owned(),
            external_url: None,
            branch: None,
            status: None,
            plan: None,
            result: None,
        }
    }

    #[test]
    fn write_locked_keeps_the_record_under_its_key() {
        let store = store_in("id-guard");
        store.create(&record("XAP-1")).unwrap();
        let path = store.workdir.join(".arch/tickets/XAP-1.json");
        let before = std::fs::read(&path).unwrap();
        let key = TicketKey::from_file_name_rule("XAP-1").unwrap();
        let error = store
            .write_locked(&key, Missing::Fail, |_| Ok(record("XAP-2")))
            .unwrap_err();
        assert!(
            matches!(&error, TicketError::Invalid { field, .. } if field == "id"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!store.workdir.join(".arch/tickets/XAP-2.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_held_lock_makes_writes_busy() {
        let store = store_in("busy");
        store.create(&record("XAP-1")).unwrap();
        let holder = Dir::open(&store.workdir, &[".arch", "tickets"], Missing::Fail).unwrap();
        holder.lock(LOCK_WAIT).unwrap();
        let change = TicketUpdate {
            status: Some(Some("done".to_owned())),
            ..TicketUpdate::default()
        };
        let error = store.update("XAP-1", &change).unwrap_err();
        assert!(matches!(error, TicketError::Busy), "{error}");
        drop(holder);
        assert!(store.update("XAP-1", &change).is_ok());
    }
}
