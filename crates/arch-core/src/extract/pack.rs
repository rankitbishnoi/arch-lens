//! The trait a language pack implements.

use super::{CallLinker, FileExtraction, PackError};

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

    /// What joins the calls of `file` to definitions in the rest of its list, or `None` when
    /// this pack does not join calls (the default). `file` is a stored extraction from this pack
    /// at this version. Core asks for one linker per file, when a ref's files are joined, so the
    /// linker is the place to keep what is worked out once for all of a file's calls.
    ///
    /// Making it must cost nothing that grows with the file: nothing can be charged to the join
    /// yet (see [`Symbols::spend`](super::Symbols::spend)). Do that work at the first call.
    fn call_linker<'a>(&'a self, file: &'a FileExtraction) -> Option<Box<dyn CallLinker + 'a>> {
        let _ = file;
        None
    }
}
