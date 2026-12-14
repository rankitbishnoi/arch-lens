//! The trait a language pack implements.

use super::{FileExtraction, PackError};

/// A language pack: turns the bytes of one source file into what the file declares.
///
/// Read the [module docs](super) for what a pack must guarantee: output that depends only on
/// the bytes and the version, the same output every time, a new version whenever the output can
/// change, no panics, and bounded work.
///
/// A pack is shared between threads and called through `&self`, so keep any per-parse state,
/// such as a parser, local to [`extract`](LanguagePack::extract) or in a thread-local.
pub trait LanguagePack: Send + Sync {
    /// A short, stable name made of `a-z`, `0-9`, `_` and `-`, such as `java`. Results are
    /// stored under it, so never reuse a name for a different pack. A language with two grammars registers two packs.
    fn name(&self) -> &'static str;

    /// The version of this pack's output. Raise it whenever the output for the same bytes can
    /// change, so stored results for this pack, and only this pack, are thrown away.
    fn version(&self) -> u32;

    /// The file extensions this pack reads, without the dot and matched case-sensitively, such
    /// as `["java"]`.
    fn extensions(&self) -> &'static [&'static str];

    /// Extracts the definitions, imports and call sites of one file.
    ///
    /// Return [`Problem`](super::Problem)s alongside what could be recovered (for example from
    /// a file with a syntax error), or a [`PackError`] when nothing could be. Either way the
    /// file is flagged and the run goes on.
    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError>;
}
