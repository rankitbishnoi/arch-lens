//! Listing the ticket records at a ref or in the working tree.

use crate::git_reader::{BlobId, Error, ReaderHandle, Source};
use crate::meaning_write::MAX_FILE_BYTES;
use crate::schema::{FileKind, MeaningFile, SchemaError, TicketRecord, parse_file};

use super::TICKETS_DIR;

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
    /// Files left out because their name is not valid UTF-8.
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
    let files = handle.files_in_dir(source, TICKETS_DIR)?;
    let mut listing = TicketListing {
        skipped: files.skipped,
        ..TicketListing::default()
    };
    for entry in files.entries {
        if FileKind::detect(entry.path()) != Some(FileKind::Ticket) {
            continue;
        }
        let path = entry.path().to_owned();
        let (blob, bytes) = match handle.read_at_most(&entry, MAX_FILE_BYTES) {
            Ok(read) => read,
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
                    message: format!("not UTF-8 text: {}", e.utf8_error()),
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
