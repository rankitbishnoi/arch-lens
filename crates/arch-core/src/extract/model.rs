//! What a pack returns for one file.
//!
//! Every struct and enum a pack builds here is `#[non_exhaustive]`: build values with `new` and
//! the `with_` setters, so a field added later breaks no pack.

use std::fmt;
use std::ops::Range;
use std::str::FromStr;

/// Everything one file declares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct FileExtraction {
    /// The namespace the file's top-level definitions live in, such as a Java package. Grouping
    /// builds namespace nodes from it; packs emit no definition for it.
    pub namespace: Option<String>,
    /// The definitions, in canonical order once core has checked them (see the module docs).
    pub definitions: Vec<Definition>,
    /// The imports, in the pack's order.
    pub imports: Vec<Import>,
    /// The call sites, in the pack's order.
    pub calls: Vec<CallSite>,
    /// What the pack, or core's checks, could not handle. Any problem flags the file; its
    /// definitions still count.
    pub problems: Vec<Problem>,
}

impl FileExtraction {
    /// An empty extraction.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the namespace.
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Whether the file is flagged: it has at least one problem.
    pub fn is_flagged(&self) -> bool {
        !self.problems.is_empty()
    }
}

/// Whether a definition is a type or something that can be called. Levels 2 and 3 of the
/// canvas are built from this; the pack's own name for the kind is in
/// [`Definition::pack_kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum DefinitionKind {
    /// A class, interface, enum, record, struct, trait and the like.
    Type,
    /// A method, constructor or function.
    Callable,
}

/// How widely a definition can be seen. The text as written is in
/// [`Definition::visibility_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Visibility {
    /// Visible everywhere, or the language has no visibility.
    Public,
    /// Visible to part of the code, such as Java's `protected` and package-private, or Rust's
    /// `pub(crate)`.
    Restricted,
    /// Visible only where it is declared.
    Private,
}

/// The hash of a definition's body, after the pack has normalised it (for example, removed
/// whitespace and comments). Two bodies with the same hash are taken to be the same body.
///
/// It is a fast, unkeyed 64-bit hash, not a cryptographic one: someone who writes both bodies
/// can make two different bodies hash alike. Use it to spot changes, not to prove that nothing
/// changed; a changed blob id or a diff hunk over the definition is still a change.
///
/// It is a hash of the bytes the pack passes to [`BodyHash::of`]. The function is part of
/// [`FORMAT_VERSION`](super::FORMAT_VERSION); its width is not part of the API. Store it as its
/// text form ([`Display`](fmt::Display)) and read it back with [`FromStr`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BodyHash(u64);

impl BodyHash {
    /// The hash of `normalised`, the body as the pack normalised it.
    pub fn of(normalised: &[u8]) -> Self {
        Self(xxhash_rust::xxh3::xxh3_64(normalised))
    }
}

impl fmt::Display for BodyHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl fmt::Debug for BodyHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BodyHash({self})")
    }
}

/// The text of a [`BodyHash`] could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBodyHash(String);

impl fmt::Display for InvalidBodyHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a body hash", self.0)
    }
}

impl std::error::Error for InvalidBodyHash {}

impl FromStr for BodyHash {
    type Err = InvalidBodyHash;

    /// Reads the text [`Display`](fmt::Display) writes.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InvalidBodyHash(text.to_owned()));
        }
        u64::from_str_radix(text, 16)
            .map(Self)
            .map_err(|_| InvalidBodyHash(text.to_owned()))
    }
}

/// A type named in a file, as far as the pack could resolve it from that file alone.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct TypeRef {
    /// The name: the type's node id when `resolved`; otherwise as far as the pack could write
    /// it from the file, for the pack's [`CallLinker`](super::CallLinker) to look up when the
    /// files are joined. An unresolved name is the pack's own encoding and may hold more than
    /// the name, so it is not text to show.
    pub name: String,
    /// Whether the pack resolved the name to a node id from the file alone.
    pub resolved: bool,
}

impl TypeRef {
    /// A name the pack resolved.
    pub fn resolved(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            resolved: true,
        }
    }

    /// A name as written, which the pack could not resolve.
    pub fn unresolved(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            resolved: false,
        }
    }
}

/// One definition: a node of the generated graph.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Definition {
    /// The node id, built by the pack's id scheme, such as `java:com.acme.Foo#bar(int)`. Unique
    /// within the file.
    pub id: String,
    /// Type or callable.
    pub kind: DefinitionKind,
    /// The pack's own name for the kind, exactly one per definition, such as `record` or
    /// `constructor`.
    pub pack_kind: String,
    /// The short name to show, such as `bar`.
    pub label: String,
    /// The id of the definition in the same file that encloses this one, or `None` at the top
    /// level. Its lines must contain this definition's lines, or core drops this definition. A
    /// member declared away from its type (such as a method in a separate `impl` block) has no
    /// parent here; joining it to its type is left to the step that joins a ref's files.
    pub parent: Option<String>,
    /// The lines it spans: 0-based, half-open.
    pub lines: Range<u32>,
    /// The signature as the pack writes it.
    pub signature: String,
    /// How widely it can be seen.
    pub visibility: Visibility,
    /// The visibility as written, such as `protected`; empty when nothing is written.
    pub visibility_text: String,
    /// The hash of the normalised body, or `None` when there is no body (an abstract or
    /// interface method).
    pub body_hash: Option<BodyHash>,
    /// For a type, the types it extends or implements, in source order. Empty when the pack
    /// records none.
    pub supertypes: Vec<TypeRef>,
    /// For a type, whether other code may add members to it that this file does not show, such
    /// as an annotation processor or a macro. The pack decides from the file alone; `false`
    /// means it saw no sign of any.
    pub generated_members: bool,
}

impl Definition {
    /// A definition at the top level, with no visibility text, no body hash, no
    /// supertypes and no generated members.
    pub fn new(
        id: impl Into<String>,
        kind: DefinitionKind,
        pack_kind: impl Into<String>,
        label: impl Into<String>,
        lines: Range<u32>,
        signature: impl Into<String>,
        visibility: Visibility,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            pack_kind: pack_kind.into(),
            label: label.into(),
            parent: None,
            lines,
            signature: signature.into(),
            visibility,
            visibility_text: String::new(),
            body_hash: None,
            supertypes: Vec::new(),
            generated_members: false,
        }
    }

    /// Sets the enclosing definition's id.
    pub fn with_parent(mut self, parent: impl Into<String>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    /// Sets the visibility as written.
    pub fn with_visibility_text(mut self, text: impl Into<String>) -> Self {
        self.visibility_text = text.into();
        self
    }

    /// Sets the body hash.
    pub fn with_body_hash(mut self, hash: BodyHash) -> Self {
        self.body_hash = Some(hash);
        self
    }

    /// Sets the supertypes.
    pub fn with_supertypes(mut self, supertypes: Vec<TypeRef>) -> Self {
        self.supertypes = supertypes;
        self
    }

    /// Marks it as a type other code may add members to.
    pub fn with_generated_members(mut self) -> Self {
        self.generated_members = true;
        self
    }
}

/// What an import brings in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImportKind {
    /// A type, module or package.
    Type,
    /// A member of a type, such as a Java `import static`.
    StaticMember,
}

/// One import.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Import {
    /// What is imported, as written, such as `java.util.List` or, for a wildcard, `java.util`.
    pub target: String,
    /// The local name it binds when that differs from the last part of `target` (an alias).
    pub binds: Option<String>,
    /// A type or a member.
    pub kind: ImportKind,
    /// Whether it imports everything under `target`.
    pub wildcard: bool,
    /// The 0-based line.
    pub line: u32,
}

impl Import {
    /// A non-wildcard import with no alias.
    pub fn new(target: impl Into<String>, kind: ImportKind, line: u32) -> Self {
        Self {
            target: target.into(),
            binds: None,
            kind,
            wildcard: false,
            line,
        }
    }

    /// Sets the alias.
    pub fn with_binds(mut self, binds: impl Into<String>) -> Self {
        self.binds = Some(binds.into());
        self
    }

    /// Marks it a wildcard import.
    pub fn wildcard(mut self) -> Self {
        self.wildcard = true;
        self
    }
}

/// What an import names, from [`LanguagePack::import_target`](super::LanguagePack::import_target).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImportTarget {
    /// One type of the project, if it is there: for a member, the type it is imported from.
    Node {
        /// The type's node id.
        id: String,
        /// Its label. Where an id scheme lets two types share an id, the label tells them apart.
        label: String,
    },
    /// Everything in a namespace, by the name files declare it with
    /// ([`FileExtraction::namespace`]).
    Namespace(String),
}

/// One call, as far as the pack could tell from the file alone. Resolving it against other
/// files is left to whoever joins a ref's files.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CallSite {
    /// The index, in [`FileExtraction::definitions`], of the definition the call is in. Core
    /// keeps it pointing at the same definition when it reorders them, and clears it if that
    /// definition is dropped.
    pub caller: Option<u32>,
    /// The name called, such as `save`.
    pub name: String,
    /// The receiver as written, such as `repo` or `this`, when there is one and the pack records it.
    pub receiver: Option<String>,
    /// The receiver's type, when the pack could tell it (a typed field, a parameter, an
    /// imported type).
    pub receiver_type: Option<TypeRef>,
    /// The number of arguments.
    pub arity: u32,
    /// Each argument's type, in order, when the pack could tell it from the file alone; `None`
    /// for an argument it could not. Empty when the pack records no argument types. How a pack
    /// writes a type here (primitive types, `null`, arrays) is the pack's own contract with its
    /// [`CallLinker`](super::CallLinker).
    /// The index stores at most 4,194,304 in one file, and one with more as a pack failure.
    pub arguments: Vec<Option<TypeRef>>,
    /// The 0-based line.
    pub line: u32,
}

impl CallSite {
    /// A call with no caller, receiver or receiver type.
    pub fn new(name: impl Into<String>, arity: u32, line: u32) -> Self {
        Self {
            caller: None,
            name: name.into(),
            receiver: None,
            receiver_type: None,
            arity,
            arguments: Vec::new(),
            line,
        }
    }

    /// Sets the index of the enclosing definition.
    pub fn with_caller(mut self, index: u32) -> Self {
        self.caller = Some(index);
        self
    }

    /// Sets the receiver as written.
    pub fn with_receiver(mut self, receiver: impl Into<String>) -> Self {
        self.receiver = Some(receiver.into());
        self
    }

    /// Sets the receiver's type.
    pub fn with_receiver_type(mut self, receiver_type: TypeRef) -> Self {
        self.receiver_type = Some(receiver_type);
        self
    }

    /// Sets the argument types.
    pub fn with_arguments(mut self, arguments: Vec<Option<TypeRef>>) -> Self {
        self.arguments = arguments;
        self
    }
}

/// Something in a file a pack, or core, could not handle. It flags the file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Problem {
    /// The 0-based line, when there is one.
    pub line: Option<u32>,
    /// What went wrong, for a person to read.
    pub message: String,
}

impl Problem {
    /// A problem with no line.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            line: None,
            message: message.into(),
        }
    }

    /// The same problem, at a 0-based line.
    pub fn at_line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_hash_pins_xxh3_of_input() {
        // xxh3-64 with seed 0; the empty-input value is the reference implementation's.
        // One input per length class of the algorithm (0, 1-3, 4-8, 9-16, 17-128, 129-240,
        // over 240), so a dependency upgrade or swap that changes any path shows up here. The
        // values come from xxhash-rust 0.8.21, which checks itself against the C reference in
        // its own test suite; the empty-input value is the reference's published one.
        let byte = |n: usize| -> Vec<u8> { (0..n).map(|i| (i * 7 % 251) as u8).collect() };
        let pinned = [
            (0, "2d06800538d394c2"),
            (3, "c3489259e968ad9e"),
            (7, "0ffc4827844c63a6"),
            (15, "2e52bc81c6a30fa3"),
            (100, "1023ae92e631eac5"),
            (200, "d12016b53c9565ba"),
            (1000, "d1eb8367bf3294e7"),
        ];
        let got: Vec<(usize, String)> = pinned
            .iter()
            .map(|&(n, _)| (n, BodyHash::of(&byte(n)).to_string()))
            .collect();
        let want: Vec<(usize, String)> = pinned.iter().map(|&(n, h)| (n, h.to_owned())).collect();
        assert_eq!(got, want);
        assert_ne!(BodyHash::of(b"a"), BodyHash::of(b"b"));
    }

    #[test]
    fn body_hash_text_round_trips() {
        let hash = BodyHash::of(b"void m() {}");
        assert_eq!(hash.to_string().parse::<BodyHash>(), Ok(hash));
        assert!("xyz".parse::<BodyHash>().is_err());
        assert!("2d06800538d394c".parse::<BodyHash>().is_err());
        assert!("+d06800538d394c2".parse::<BodyHash>().is_err());
    }
}
