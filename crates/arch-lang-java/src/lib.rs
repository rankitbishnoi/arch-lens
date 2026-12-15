//! Java language pack for ArchLens: turns the bytes of a `.java` file into its definitions.
//!
//! [`JavaPack`] implements [`LanguagePack`]. It reads one file at a time and sees only its bytes,
//! so everything below is worked out from that file alone.
//!
//! # What is a definition
//!
//! Every class, interface, enum, record and annotation type, member and local types included;
//! every declared method and constructor, a declared compact record constructor included; and
//! every element of an annotation type. Not definitions: fields, implicit constructors, a
//! record's generated accessors and canonical constructor, enum constants, lambdas, anonymous
//! classes, and anything declared inside a lambda, an anonymous class body or an enum constant
//! body.
//!
//! # IDs
//!
//! - Type: `java:com.acme.Foo`; member type `java:com.acme.Foo$Inner`; in the default package
//!   `java:Foo`.
//! - Local type: `java:com.acme.Foo$1Local`, as javac names it. The number counts the local
//!   types of that name in the innermost enclosing class, from 1, in source order, whatever
//!   their kind. A local type inside a lambda is not a definition but still takes its number, so
//!   numbers can skip one. The numbers are positional: adding an earlier local type of the same
//!   name renumbers the later ones.
//! - Method `java:com.acme.Foo#find(String)`, constructor `java:com.acme.Foo#<init>(long)`,
//!   annotation element `java:com.acme.Audited#value()`. A compact record constructor takes the
//!   record header's types.
//!
//! Parameter types:
//!
//! - A simple name resolves to the nearest declaration in lexical scope, as javac resolves it.
//!   A type declared in the file stays as written. A type variable is erased to its first bound,
//!   recursively, or `Object` if it has none. Otherwise a name brought in by a single-type
//!   import is written in full. Anything else (same package, `java.lang`, a wildcard import,
//!   unknown) stays as written.
//! - Inside a class body its member types come before its type variables; a method's own type
//!   variables come before both. A local type is in scope from its declaration on.
//! - A class's type-parameter bounds see the enclosing scope, not the class's own member types.
//!   A record header resolves as if written in the record body.
//! - A qualified name resolves its first segment the same way. The first segment is expanded
//!   only when it resolves to a single-type import.
//! - Imports from `java.lang` or the file's own package, and static imports, never qualify a
//!   name. These exceptions keep IDs stable; they are not how javac resolves names.
//! - Generic arguments are dropped. Array brackets, brackets after the parameter name and
//!   varargs are all written `[]`. Receiver parameters, modifiers, annotations and comments are
//!   left out.
//!
//! # Signature, body hash, visibility
//!
//! - **Signature:** the declaration without its body, annotations included and comments left
//!   out, written with one fixed spacing. Reformatting never changes it.
//! - **Body hash:** over the body's tokens, comments left out. Each token counts towards its
//!   innermost definition only: a type's hash leaves out its members, and a method's hash leaves
//!   out its local types but keeps its lambdas and anonymous classes. A method with no body has
//!   none.
//! - **Visibility:** as written. When nothing is written, interface and annotation-type members
//!   are public, enum constructors and local types are private, and anything else is
//!   package-private (restricted).
//!
//! # Known limits
//!
//! - Generated code is invisible: Lombok's methods, for example, are not definitions.
//! - A member type inherited from a supertype is not seen by the lexical rule. Its name is
//!   looked up as if it were not inherited: usually it stays as written, but when a single-type
//!   import has the same simple name, it is written as that import.
//! - An erased bound is written by its name where it was declared, so it can read the same as a
//!   different type declared in the file: with `class C<T extends Foo> { class Foo { } }`,
//!   `m(T)` and `m(Foo)` both give `#m(Foo)`.
//! - In these two cases legal overloads can share an ID. The first is kept, the second is
//!   dropped, and the file is flagged.
//! - A type written qualified in one version and simple in another gets a different ID, as do
//!   the static and non-static imports of one member type.
//! - Text-block indentation and line endings inside a text block change the body hash.
//! - `String @A ... a` (an annotation before the varargs dots) does not parse.
//! - A syntax error flags the file, and whatever could get a wrong ID is left out: definitions
//!   inside the part that did not parse, every local type of a top-level type with an error
//!   anywhere in it, a method or constructor whose parameter type comes from an import that did
//!   not parse, and everything when the package declaration did not parse. The rest is kept.
//! - The grammar reports an error for some valid Java, such as a statement before `super()`
//!   (Java 25) and the varargs form above. Those files are flagged and lose local types too.
//! - The pack does not yet bound its work: not the file size, the time a parse may take, the
//!   nesting depth or the length of an ID. It has no recursion of its own, so deep input cannot
//!   overflow the stack, but an ID holds every enclosing name, so output grows with the square
//!   of the nesting depth and a small hostile file can exhaust memory. Do not register the pack
//!   until these limits exist.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

mod scope;
mod tokens;
mod walk;

use arch_core::extract::{FileExtraction, LanguagePack, PackError};

/// The Java language pack: `.java` files, by tree-sitter-java.
#[derive(Debug, Clone, Copy, Default)]
pub struct JavaPack;

impl JavaPack {
    /// The pack's version. It changes whenever its output for the same bytes can change.
    pub const VERSION: u32 = 1;

    /// The Java pack.
    pub fn new() -> Self {
        Self
    }
}

impl LanguagePack for JavaPack {
    fn name(&self) -> &'static str {
        "java"
    }

    fn version(&self) -> u32 {
        Self::VERSION
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["java"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        walk::extract(bytes)
    }
}
