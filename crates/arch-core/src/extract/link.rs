//! Joining a file's call sites to definitions in other files: the [`CallLinker`] a pack may
//! provide, what it is given and what it returns.
//!
//! Core drives the join; the pack decides, by its language's rules, which definitions a call
//! can reach. A pack sees the rest of the list only through [`Symbols`], which answers a few
//! bounded lookups.

use std::rc::Rc;

use super::{CallSite, Definition};

/// Whether a call edge is certain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum CallLabel {
    /// The call reaches this definition, by the pack's rules, from what the files show.
    Resolved,
    /// The call may reach this definition: the pack matched it by name, or could not rule out
    /// another target.
    Guessed,
}

/// One definition a call may reach.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CallTarget {
    /// The target definition's id.
    pub id: String,
    /// Whether the pack is certain of it.
    pub label: CallLabel,
}

impl CallTarget {
    /// A target.
    pub fn new(id: impl Into<String>, label: CallLabel) -> Self {
        Self {
            id: id.into(),
            label,
        }
    }
}

/// One definition found by a [`Symbols`] lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Symbol {
    /// The definition, with its parent's id.
    pub definition: Definition,
    /// The namespace of the file that holds it.
    pub namespace: Option<String>,
    /// Whether that file is flagged, so some of its definitions may be missing.
    pub flagged: bool,
}

impl Symbol {
    /// A symbol from an unflagged file with no namespace.
    pub fn new(definition: Definition) -> Self {
        Self {
            definition,
            namespace: None,
            flagged: false,
        }
    }

    /// Sets the namespace.
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Marks its file flagged.
    pub fn flagged(mut self) -> Self {
        self.flagged = true;
        self
    }
}

/// The lookups have stopped: a limit was reached or the index could not answer. Return it
/// from [`CallLinker::link`] as it is; core reports why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Stop;

impl Stop {
    /// A stop, for a [`Symbols`] written outside core, such as a test double.
    pub fn new() -> Self {
        Self
    }
}

/// Joins the calls of one file, from [`LanguagePack::call_linker`](super::LanguagePack::call_linker).
/// It lives as long as the join of that file, so it can keep what it works out: the file's
/// imports, the class around a caller, answers to repeated questions.
///
/// It must give the same answer for the same file and the same list, in whatever order the
/// calls come. Core counts its lookups; it counts its own work with [`Symbols::spend`], so no
/// loop over stored data goes unbounded.
pub trait CallLinker {
    /// The definitions `call`, one of the file's calls, may reach. Core calls it for each call
    /// site whose caller was kept, in the file's order. Return [`Stop`] from `symbols` as it is.
    /// Every target has the label [`LanguagePack::call_labels`](super::LanguagePack::call_labels)
    /// gives for the call. Core counts the targets only once it has them all, so a linker that names more than a
    /// lookup gave it spends their ids first.
    fn link(&mut self, call: &CallSite, symbols: &mut dyn Symbols)
    -> Result<Vec<CallTarget>, Stop>;
}

/// The definitions of one file list, as a pack's [`CallLinker`] may look them up.
///
/// Each lookup returns every matching definition, sorted by id then by the namespace of the
/// file that holds it; one id can be declared in several files. A lookup with more matches
/// than its implementation allows returns [`Stop`] rather than some of them, so a pack never
/// mistakes a partial answer for the whole one. When a lookup returns [`Stop`], every later
/// one does too. Answers are shared: a repeated lookup costs little.
///
/// Core implements it. A pack implements it only for its own tests, and should expect methods
/// to be added to it.
pub trait Symbols {
    /// The definitions with id `id`.
    fn by_id(&mut self, id: &str) -> Result<Rc<[Symbol]>, Stop>;

    /// The definitions labelled `label` whose parent has id `parent`.
    fn children(&mut self, parent: &str, label: &str) -> Result<Rc<[Symbol]>, Stop>;

    /// The definitions labelled `label`, at most `limit` of them: enough to tell whether there
    /// are more than a pack's guess allows. This one returns the first `limit` when there are
    /// more. Core never returns more than 64, so with a `limit` of 64 or over, 64 answers can
    /// mean there are more.
    fn by_label(&mut self, label: &str, limit: usize) -> Result<Rc<[Symbol]>, Stop>;

    /// Counts `bytes` of the linker's own work, text it reads or copies outside a lookup,
    /// against what one join may do. Call it before the work, so a stop comes first.
    fn spend(&mut self, bytes: usize) -> Result<(), Stop>;
}
