//! Listing the ticket records at a ref or in the working tree.

use crate::git_reader::{BlobId, Error, ReaderHandle, Source};
use crate::meaning_write::MAX_FILE_BYTES;
use crate::schema::{FileKind, MeaningFile, SchemaError, TicketRecord, parse_file};

use super::TICKETS_DIR;

/// How the message of an error starts when a file is not text at all. No other
/// [`SchemaError`]'s does: those start with fixed text of their own.
pub(crate) const NOT_UTF8: &str = "not UTF-8 text";

/// One record found by [`list_tickets`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ListedTicket {
    /// The file, repository-relative (`.arch/tickets/XAP-34.json`).
    pub path: String,
    /// The blob id of the file's content.
    pub blob: BlobId,
    /// The parsed record.
    pub record: TicketRecord,
}

/// A file under `.arch/tickets/` that is not a clean record.
#[derive(Debug)]
#[non_exhaustive]
pub enum ListProblem {
    /// The file does not parse as a ticket record. Not returned as a record.
    Schema(SchemaError),
    /// The file could not be read: it is too large, or it changed in `WORKTREE` while being
    /// listed, for example.
    /// Not returned as a record.
    Read {
        /// The file, repository-relative.
        path: String,
        /// What the reader reported.
        error: Error,
    },
    /// The record parses, but its `id` is not its file name. The record is still returned;
    /// how much this matters is for the caller to decide.
    IdMismatch {
        /// The file, repository-relative.
        path: String,
        /// The `id` in the file.
        id: String,
    },
}

/// Everything [`list_tickets`] found.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct TicketListing {
    /// The records that parse, sorted by path.
    pub records: Vec<ListedTicket>,
    /// Files that are not clean records, in path order.
    pub problems: Vec<ListProblem>,
    /// Files left out because their path is not valid UTF-8 or longer than 4,096 bytes.
    pub skipped: usize,
}

/// The ticket records directly in `.arch/tickets/` at `source`: a branch, tag, commit or
/// `WORKTREE`. Only that directory is read, not the rest of the tree.
///
/// A bad record becomes a [`ListProblem`] beside the others, whether it does not parse, is not
/// UTF-8, is over 1 MiB (the most ArchLens writes to one; less if the reader's own ceiling is
/// lower), or its object cannot be read at a commit. In `WORKTREE`, though, a file that cannot be
/// read at all (no read permission, for example) stops the listing with [`Error::Io`], as it
/// does for every working-tree listing. The key pattern is not applied, so records written under
/// an earlier pattern are still listed. A directory over
/// [`ReadLimits::directory_bytes`](crate::git_reader::ReadLimits::directory_bytes) is refused
/// with [`Error::TooLarge`]. Otherwise fails only when `source` cannot be read.
pub fn list_tickets(handle: &ReaderHandle, source: &Source) -> Result<TicketListing, Error> {
    list_tickets_within(handle, source, &mut ReadBudget::unlimited())
}

/// How many more meaning files, and bytes of them, one reader may take in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadBudget {
    /// Files that may still be read.
    pub(crate) files_left: usize,
    /// Bytes that may still be read; the last file read may go past it by up to 1 MiB.
    pub(crate) bytes_left: usize,
    /// Files left unread because the budget was spent.
    pub(crate) skipped: u64,
    /// Bytes read.
    pub(crate) spent: usize,
}

impl ReadBudget {
    /// A budget of `files` files and `bytes` bytes.
    pub(crate) fn new(files: usize, bytes: usize) -> Self {
        ReadBudget {
            files_left: files,
            bytes_left: bytes,
            skipped: 0,
            spent: 0,
        }
    }

    fn unlimited() -> Self {
        Self::new(usize::MAX, usize::MAX)
    }

    /// Whether one more file may be read. A file that may not is counted as skipped.
    pub(crate) fn admit(&mut self) -> bool {
        if self.files_left == 0 || self.bytes_left == 0 {
            self.skipped += 1;
            return false;
        }
        self.files_left -= 1;
        true
    }

    /// Counts `bytes` read.
    pub(crate) fn spend(&mut self, bytes: usize) {
        self.bytes_left = self.bytes_left.saturating_sub(bytes);
        self.spent = self.spent.saturating_add(bytes);
    }
}

/// [`list_tickets`], reading only the records `budget` admits; the rest are counted in it as
/// skipped and left out of the listing.
pub(crate) fn list_tickets_within(
    handle: &ReaderHandle,
    source: &Source,
    budget: &mut ReadBudget,
) -> Result<TicketListing, Error> {
    let files = handle.files_in_dir(source, TICKETS_DIR)?;
    let mut listing = TicketListing {
        skipped: files.skipped,
        ..TicketListing::default()
    };
    for entry in files.entries {
        if FileKind::detect(entry.path()) != Some(FileKind::Ticket) {
            continue;
        }
        if !budget.admit() {
            continue;
        }
        let path = entry.path().to_owned();
        let (blob, bytes) = match handle.read_at_most(&entry, MAX_FILE_BYTES) {
            Ok(read) => {
                budget.spend(read.1.len());
                read
            }
            Err(error) => {
                listing.problems.push(ListProblem::Read { path, error });
                continue;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => {
                listing.problems.push(ListProblem::Schema(SchemaError {
                    file: path.clone().into(),
                    location: String::new(),
                    field: None,
                    position: None,
                    message: format!("{NOT_UTF8}: {}", e.utf8_error()),
                }));
                continue;
            }
        };
        let record = match parse_file(FileKind::Ticket, path.as_ref(), &text) {
            Ok(MeaningFile::Ticket(record)) => record,
            Ok(other) => unreachable!("a ticket file parsed as {:?}", other.kind()),
            Err(error) => {
                listing.problems.push(ListProblem::Schema(error));
                continue;
            }
        };
        let stem = path
            .strip_prefix(TICKETS_DIR)
            .and_then(|p| p.strip_prefix('/'))
            .and_then(|p| p.strip_suffix(".json"));
        if stem != Some(record.id.as_str()) {
            listing.problems.push(ListProblem::IdMismatch {
                path: path.clone(),
                id: record.id.clone(),
            });
        }
        listing.records.push(ListedTicket { path, blob, record });
    }
    Ok(listing)
}
