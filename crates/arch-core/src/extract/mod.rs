//! Turning source files into definitions, imports and call sites through language packs.
//!
//! A language pack ([`LanguagePack`]) reads the bytes of one file and returns what it declares:
//! definitions (classes, methods and the like), imports and call sites. Packs are registered in
//! a [`PackRegistry`] by file extension. A run lists the files of a ref or of the working tree
//! through the [git reader](crate::git_reader), sends each file to the pack its extension names,
//! and attaches the file's path and blob id to the result.
//!
//! # What a pack must guarantee
//!
//! - **Its output depends only on the bytes and its version.** A pack never sees the path, so it
//!   cannot depend on it. That is what lets a result be stored once per (blob, pack, pack
//!   version, [format version](FORMAT_VERSION)) and reused for every path and ref that holds the
//!   same blob. Anything that needs the path or other files, such as a module path built from
//!   the directory layout, is worked out later, when a ref's files are joined.
//! - **The same bytes always give the same output**, in the same order. Core sorts definitions
//!   into a canonical order, but imports and call sites keep the pack's order.
//! - **Its version changes whenever its output for the same bytes can change**, including when
//!   the grammar it uses is upgraded. [`conformance::output_digest`] lets a pack's tests pin its
//!   output next to its version, so a change that forgot the bump fails there.
//! - **It never panics, on any input.** Release builds abort on panic, so a panic ends the
//!   whole process, not just the run. Input that cannot be handled is returned as a
//!   [`PackError`], or as [`Problem`]s next to whatever could be recovered.
//! - **It bounds its own work.** Walk syntax trees iteratively or with a depth limit, since a
//!   stack overflow aborts in every build profile, and limit the work a parse may take and the
//!   size of what comes out. Count that work in something other than time: a time limit would
//!   give the same bytes different results on different machines. **The Java pack does not fully
//!   meet this or the rule above yet:** it limits its own work, but not its parser's, so a small
//!   crafted file can still hang or crash the process. Its crate docs say more, under "Limits".
//!
//! # Checks core applies
//!
//! After a pack returns, core puts the definitions in canonical order: by first line, then
//! widest range first, then shallowest nesting through `parent` links, then id, then the order
//! the pack gave them in. As it goes it drops, with a [`Problem`] for each, a definition whose
//! id is empty, whose line range is reversed, whose id repeats an earlier one, or whose parent
//! is not an earlier definition enclosing it. Nesting is counted only through definitions that
//! are kept, so a dropped one never affects the order of the rest. Call sites keep pointing at
//! the same definitions. A file with any problem is flagged, and its remaining definitions still
//! count.
//!
//! # Lines
//!
//! Every line number is 0-based. A definition's [`lines`](Definition::lines) range is
//! half-open, as a [`Hunk`](crate::git_reader::Hunk)'s ranges are. A hunk's `after` range
//! touches a definition when the two ranges overlap. When `after` is empty (a pure deletion),
//! it touches a definition whose range contains `after.start`.
//!
//! # Running
//!
//! - [`run_in_memory`] extracts every claimed file of a source and keeps the results in memory.
//! - [`plan_source`] and [`extract_entry`] are the same run in two steps. A caller can drop
//!   files it already has results for, and share the rest across threads, each with its own
//!   [`ReaderHandle`](crate::git_reader::ReaderHandle).
//! - [`PackRegistry::pack_for`] and [`PackRegistry::extract`] work on one path and its bytes,
//!   for a caller that reads files itself.
//!
//! # Joining calls
//!
//! A pack resolves what it can from one file. Joining a call site to definitions in other
//! files happens when a ref's files are joined, through the index's symbol table: core asks
//! the pack that extracted the file for a [`CallLinker`] ([`LanguagePack::call_linker`]), which
//! looks definitions up through [`Symbols`] and labels each target [`CallLabel::Resolved`] or
//! [`CallLabel::Guessed`]. The index's call edges are built this way. No pack joins calls yet.

pub mod conformance;

mod checks;
mod error;
mod link;
mod model;
mod pack;
mod registry;
mod run;

pub use error::{PackError, RegistryError};
pub use link::{CallLabel, CallLinker, CallTarget, Stop, Symbol, Symbols};
pub use model::{
    BodyHash, CallSite, Definition, DefinitionKind, FileExtraction, Import, ImportKind,
    InvalidBodyHash, Problem, TypeRef, Visibility,
};
pub use pack::LanguagePack;
pub(crate) use registry::extension;
pub use registry::{PackRegistry, PackStamp};
pub use run::{
    FileOutcome, FileResult, InMemoryRun, OutcomeCounts, ReadFailure, SourcePlan, extract_entry,
    plan_source, run_in_memory,
};

/// The version of the extraction format: the model in this module, the [`BodyHash`] function,
/// and core's canonical order and drop rules. It changes when stored results from an earlier version can no longer be read the
/// same way. Store it next to each pack's version, and treat a change as invalidating every
/// pack's results. Version 2 added [`CallSite::arguments`] and [`Definition::generated_members`].
pub const FORMAT_VERSION: u32 = 2;
