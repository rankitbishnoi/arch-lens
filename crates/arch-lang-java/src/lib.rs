//! Java language pack for ArchLens: turns the bytes of a `.java` file into its definitions,
//! imports and call sites.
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
//! # Imports
//!
//! Every import that parsed, as written (`java.util.List`, `java.util` for `java.util.*`),
//! `import static` as a member import, with its 0-based line.
//!
//! What an import names is told by its text alone, by the naming convention: the package ends
//! where the first part with a capital letter starts, and without one only the last part is the
//! type. The first part is always a package, since no class without a package can be imported.
//!
//! | Import | Names |
//! |---|---|
//! | `import a.B;` | The type `a.B` |
//! | `import a.B.C;` | The member type `a.B$C` |
//! | `import a.B.*;` | The type `a.B` |
//! | `import static a.B.m;`, `import static a.B.*;` | The type `a.B`, also when it inherits `m` or `m` is a type |
//! | `import a.*;` | The package `a` |
//!
//! `Foo.Bar` never names a top-level class called `Foo$Bar`, nor the other way round. Code that breaks the
//! convention can be read wrongly: a member type of a class whose name starts with a small letter,
//! and anything in a package with a capital letter in front of a part of its name after the first. Such an import
//! names a type that is not there, so it counts as outside the project. A name over the limit for one
//! ID names nothing, and neither does one without a package.
//!
//! # Calls
//!
//! A call site is a method invocation, `new T(..)` (with or without a class body), `this(..)` or
//! `super(..)`; a constructor call is named `<init>`. Method references (`T::m`) are not calls.
//! Each has its number of arguments and the 0-based line it starts on. A call belongs to the
//! innermost definition around it: a call in a lambda, an anonymous class or an enum constant
//! body belongs to the method around it, a call in a field initializer or an initializer block
//! to the type, and a call in a definition the pack leaves out to the nearest one it keeps. A
//! call in a definition dropped because its ID is already taken belongs to none.
//!
//! The receiver is kept as written: an identifier, `this`, `super`, `Outer.this`,
//! `Outer.super`, a dotted name such as `this.repo` or `Outer.Inner`, or `new T`. Any other
//! receiver, such as another call's result, is not recorded. `this(..)` and `super(..)` have
//! the receiver `this` and `super`; `new T(..)` has none.
//!
//! ## Edges are guesses
//!
//! When the files of a list are joined, a call gets an edge to the one definition it probably
//! reaches, always labelled [`Guessed`](arch_core::extract::CallLabel::Guessed), or no edge. The
//! pack never says [`Resolved`](arch_core::extract::CallLabel::Resolved), because three things
//! can make any edge wrong:
//!
//! - a method can be inherited from a class outside the list, whose members nobody sees;
//! - the parser reads some valid Java wrongly and reports no error;
//! - annotation processors such as Lombok add members that the source does not show.
//!
//! **1. The likely type of the receiver** comes from the file alone, written by the rule for
//! parameter types above:
//!
//! | Receiver | Type |
//! |---|---|
//! | None, `this`, `super`, `this(..)`, `super(..)` | The class around the call, or its supertypes |
//! | A variable: a local, a parameter, a field, one of a `for`, a `catch`, a `try` or a pattern | As declared; for `var`, that of the `new T(..)` or cast it is given |
//! | `this.x` | The field's |
//! | `new T(..)`, a cast, a string literal | That type |
//! | A name that is no variable and starts with a capital: `Type`, `Outer.Inner`, `Outer.this` | That type |
//! | Anything else, such as a lambda parameter without a type, `a.b` or another call's result | Not known |
//!
//! In an anonymous class, an enum constant's body or a class inside a lambda, `this` and `super`
//! are not known either, since such a call belongs to the method around the class. A call there
//! without a receiver is taken for one on the class around that method. A variable of
//! a loop, a `try`, a `catch` or a pattern counts until the end of the block around it.
//! Arguments get types the same way, and `int`, `long`, `boolean` and `Class` literals have
//! theirs.
//!
//! **2. From the name to a type of the list:** a type declared around the call in the same file,
//! innermost first; else the one in the package that the name gives; else the one in the file's
//! own package. `import x.*` is not looked at.
//!
//! **3. From the type to the method.** Of its methods with the name called, those that take as
//! many arguments, and as varargs only if none does. An array as the last parameter may be
//! varargs, so such a method is no better than a shorter one that takes the call as varargs. Of
//! several, the one with the most parameters of the argument's type. If the type has none, its supertypes are asked: the
//! superclass and its own supertypes first, then the interfaces. A call without a receiver goes
//! on to the classes around, then to a single static import of that name. A constructor is only
//! looked for in the type itself. So a call through an interface type links to the interface's
//! method, not to an implementation.
//!
//! **4. Where the type is not known,** the one method in the list with this name that rule 3's
//! counts and argument types leave, if the file imports its top-level class, a static import
//! names that class, or it is in the file's package.
//!
//! There is no edge when the type is not in the list, when no method fits, or when several are
//! left. Default constructors, record accessors and Lombok's methods are not definitions, so a call
//! to one has no edge, or, where a supertype declares the method, one to that. A missing edge does
//! not mean that nothing is called.
//!
//! When several files of the list declare the same type with different supertypes, those are not
//! followed. At most 64 types are looked at for one call, and at most 64 supertypes of one type;
//! a name that 64 or more definitions have is not matched by rule 4; and of the static imports
//! of one name the first 8 count. Core limits the whole join of a file and says when it stopped.
//!
//! ## A class with `$` in its name
//!
//! `class Foo$Bar` at the top level and `class Bar` inside `Foo` have the same ID. A type name
//! reaches only the class declared with its last part as its name, with that class's constructors
//! and supertypes: `Foo.Bar` the inner one and `Foo$Bar` the outer one. Methods are looked up by the
//! ID, so where a list has both classes a call can reach a method of the other one.
//!
//! ## What a change affects
//!
//! A file that did not change can get other edges when other files of its list do. Going from one
//! list to another, the files to join again are those that call one of these labels
//! ([`Index::files_calling`](arch_core::index::Index::files_calling)). Files with the same content are
//! stored once and named by one path: a path that comes with `more_paths` stands for them all, and
//! it can be the path of a file that changed.
//!
//! 1. **The label of every definition that differs.** Take the file contents that only one of the
//!    two lists holds, at whatever path, and the definitions in them, types and methods, each with
//!    its file's package. Leave out those that are the same on both sides but for their lines and
//!    body. A method that only has another body changes no edge.
//! 2. **For every type among those, the labels of the methods it has or inherits.** Take all
//!    declarations of its ID in both lists, then every type of both lists that has the last part
//!    of one of their supertypes' names as its label, then the supertypes of those, to the end.
//!    Add the labels of all their methods.
//!
//! An edge ends at a definition with the label called, and the way there goes through the
//! receiver's type and its supertypes, which is why this is enough. The last part of the name is
//! used because one name can mean two types: in the file that declares the type, one declared
//! around it, and elsewhere the one in its package. It names more files than have other edges. A
//! new or moved class can name thousands, so whoever asks needs a limit.
//!
//! Two cases are not covered. In a call that looks at 64 types, a longer way through one of them
//! can leave out a type past it. And a join that core cuts short can stop at another call.
//!
//! # Generated members
//!
//! Lombok adds fields, methods, constructors and types that the source does not show. A type is
//! marked [`generated_members`](arch_core::extract::Definition::generated_members) when it, one
//! of its members, or a type around it carries an annotation that is or may be Lombok's.
//!
//! - Members are its fields, methods, constructors, enum constants and record components, and
//!   the types declared directly in it. Annotations on a parameter or a local variable do not
//!   count.
//! - An annotation is Lombok's when it is written `lombok.…`, or when a single import from
//!   `lombok` or a package under it brings its first name.
//! - With an on-demand import from there (`import lombok.*;`), or in a file of such a package,
//!   every annotation counts unless a type declared in the file, a single import or `java.lang`
//!   supplies its name. A static import does not settle a name, since it can bring in a method.
//!
//! So a type can be marked that Lombok leaves alone, but not the other way round, except in a
//! file with a syntax error, or where a name is written with unicode escapes. Other annotation
//! processors are not recognised. The mark is stored for later; no rule for calls uses it yet.
//!
//! # Known limits
//!
//! - Generated code is invisible: Lombok's methods, for example, are not definitions. A type
//!   Lombok may add to is only marked.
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
//!
//! # Limits
//!
//! **The parser is not bounded yet.** The limits below cover the pack's own work. tree-sitter
//! counts its steps, but that count does not cover everything it does, so a small crafted file,
//! well within every limit, can still make ArchLens hang, run out of memory or crash. Until the
//! parser is bounded too, treat reading a repository you do not trust as something that can take
//! the process down. Its memory on valid files is not limited either: usually 18 to 36 times the
//! size of the file, and 172 times for one real file.
//!
//! The pack's own limits for one file:
//!
//! | What | Limit | Over it |
//! |---|---|---|
//! | Size of the file | 4 MiB | The file is refused |
//! | Parser steps | 4,000,000 | The file is refused |
//! | Scopes open at once | 256 | Definitions in deeper scopes are left out |
//! | Length of one ID | 16 KiB | That definition is left out, with everything inside it if it is a type |
//! | ID text of the whole file | 16 MiB | The file is refused |
//! | Imports per file | 4,096 | The imports past it are left out |
//! | Calls per file | 200,000 | The calls past it are left out |
//! | Call text of the whole file | 32 bytes for each byte of the file, at most 32 MiB | The imports, calls and supertypes past it are left out |
//!
//! - A refused file is a [`PackError`]. Anything left out is one [`Problem`] per limit, with the
//!   number of places and the first line. Both name the limit.
//! - A scope is a type, a method or constructor, a block, a group of `switch` labels, a lambda,
//!   an anonymous class body, or a part that did not parse. The file itself does not count.
//!   Tokens below the limit still count towards the body hash of the definition around them, and
//!   a local type there still takes its number.
//! - A local type in a method left out for its ID keeps its own, with the nearest definition that
//!   was kept as its parent.
//! - ID text is every ID, parent ID, parameter type and erased bound the pack writes, whether or
//!   not it ends up in the output.
//! - Call text is the name of every kept import; the name and the receiver of every kept call,
//!   with the types of its receiver and arguments, and 32 bytes for each argument of a call
//!   where the type of any is known; every
//!   supertype; and the type of every variable. A type counts when it is worked out and again
//!   when it is stored with a call. It grows with the file because a stored type can repeat a
//!   long import, which would let small files fill the disk.
//! - Call text never counts towards the ID text, so a file is never refused for its calls: past
//!   any of the three limits the rest are left out, and the definitions are kept with the same
//!   IDs. An import left out still qualifies parameter types. The name of one type has the limit
//!   of an ID; one over it is left out, with a problem.
//! - The limits are fixed, and none of them is a time, so a file gives the same result on every
//!   machine.
//!
//! [`Problem`]: arch_core::extract::Problem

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

mod limits;
mod link;
mod scope;
mod tokens;
mod variables;
mod walk;

use std::borrow::Cow;

use arch_core::extract::{
    CallLinker, FileExtraction, Import, ImportTarget, LanguagePack, PackError,
};

/// The Java language pack: `.java` files, by tree-sitter-java.
#[derive(Debug, Clone, Copy, Default)]
pub struct JavaPack;

impl JavaPack {
    /// The pack's version. It changes whenever its output for the same bytes can change: with a
    /// limit, and with any upgrade of `tree-sitter` or `tree-sitter-java`, since the parse limit
    /// counts their steps.
    pub const VERSION: u32 = 5;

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
        walk::extract(bytes, &limits::LIMITS)
    }

    fn call_linker<'a>(&'a self, file: &'a FileExtraction) -> Option<Box<dyn CallLinker + 'a>> {
        Some(Box::new(link::Linker::new(file)))
    }

    fn call_labels<'a>(&self, file: &'a FileExtraction) -> Vec<Option<Cow<'a, str>>> {
        link::call_labels(file)
    }

    fn import_target(&self, _: &FileExtraction, import: &Import) -> Option<ImportTarget> {
        link::import_target(import)
    }
}
