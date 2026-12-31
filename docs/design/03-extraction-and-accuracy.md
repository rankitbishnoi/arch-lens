# Extraction and Accuracy

## Approach

- tree-sitter only, compiled into the binary. No language servers, no SCIP indexers, no build of
  the target project needed.
- Source files are read straight from git objects for any ref (`gix`), or from disk for
  `WORKTREE`. No checkout.
- `WORKTREE` is what git would show: tracked files plus untracked files that are not ignored
  (`.gitignore`, `.git/info/exclude`, `core.excludesFile`); nested repositories, symbolic links
  and submodules are left out. Content is the raw bytes on disk with no git filters, and a file's
  blob hash is computed from them, so an unchanged file keeps the hash it has at the ref and is
  not parsed again. A file deleted from disk counts as deleted. Decided 2026-12-11.
- A file over **4 MiB** is not loaded (decision log 27): it is flagged with its size, and the run
  goes on. Listing `WORKTREE` still hashes it, in pieces. Of 275,093 `.java` files in 13 public repositories,
  one is larger: a generated 12.6 MB file in Apache Hive. Parsing sets this number, not reading.
  The parser holds 18 times the file size for a typical file over 50 kB and 36 times at the 99th
  percentile, but a valid 131 KB file in the JDK's tests reached 172 times. So one 4 MiB file
  usually takes 70 to 150 MiB while it is parsed, sometimes far more, and each one parsed at the
  same time adds its own. An `.arch` file may be up to 1 MiB.
- The Java pack limits what one file may cost (decision log 28). See "Limits of the Java pack".
- Each parsed file's result is stored in the **on-disk index** keyed by blob content hash, so an
  unchanged file is never parsed twice, across refs and runs. The index also holds the symbol
  table that call edges are joined with, the names each file calls, which finds the callers of a
  definition, and a full-text table for search.
- A pack's output depends only on the file's bytes, the pack and its version: a pack never sees
  the path, so a result is stored once per (blob, pack, pack version, extraction format version)
  and reused for every path and ref that holds the blob (decision log 24). Core puts each file's
  definitions into one canonical order.
- The first index of a repository parses files in parallel across CPU cores (once); after that,
  only changed files are parsed. Diffs between refs compare only the files git reports as changed.
- Extraction sits behind a trait so a more precise source (e.g. SCIP) could be added later
  without rewriting the engine. Not planned.

### Limits of the Java pack

Constants in the pack, checked against the same 275,093 files (2026-12-16):

| What | Limit | Largest in a real file up to 4 MiB | Over it |
|---|---|---|---|
| Size of the file | 4 MiB | one file is larger | Refused: a pack error |
| Parser steps | 4,000,000 | 1,963,000 (`Hbase.java`, generated, 2.75 MB) | Refused: a pack error |
| Scopes open at once | 256 | 170 (a parser test); the next is 40 | Definitions in deeper scopes are left out: one problem |
| Length of one ID | 16 KiB | 5,402 bytes | That definition is left out, with everything inside it if it is a type: one problem |
| ID text of the whole file | 16 MiB | 1.26 MB of IDs and parent IDs | Refused: a pack error |
| Imports in the file | 4,096 | 145 in spring-framework | The imports past it are left out: one problem |
| Calls in the file | 200,000 | 20,357 (`Hbase.java`); 8,355 in spring-framework | The calls past it are left out: one problem |
| Call text of the whole file | 32 times the file's size, at most 32 MiB | 1.7 MB (`Hbase.java`); 578 KB in spring-framework; at most 3.3 times the file's size | The imports, calls and supertypes past it are left out: one problem |

- The size limit repeats the reader's, for a caller that passes bytes directly. A file the reader
  refuses is reported as unreadable and never stored. A pack error is stored, and the file is not
  tried again until the pack's version changes. Raising the reader's limit does not raise the
  pack's.
- Every message names its limit, and the run goes on to the next file.
- The import and call limits were measured on spring-framework (9,525 files) on 2026-12-23, and the
  calls of `Hbase.java` on 2026-12-22, not on the 275,093 files above. Call text is every kept
  import's name, every kept call's name and receiver as written, the types stored for calls and
  supertypes, the types of variables, and 32 bytes for each argument of a call where any type is known
  (decision log 28a). It never
  counts towards the ID text, so a file is never refused for its calls, and its definitions keep
  their IDs. It was measured again with the types on 2026-12-24, on spring-framework, Spring Boot
  3.5.0, Spring's petclinic sample and `Hbase.java`: the densest of 17,400 files has 3.3 bytes of
  it for each of its own. Scaled to 4 MiB, the densest file of 20 KB or more comes to 10 MB.
- The pack's own memory, with core's checks, stayed under 50 MiB on 14 files of about 1 MB with long
  names, packages, imports and type bounds. The most it was seen to take is on a file packed with
  the shortest possible definitions: about 240 MiB for 1 MiB, and about 257 MiB for 1.27 MiB, just
  before the step limit refuses it.
- **The parser is not bounded yet.** tree-sitter counts its steps, but that count does not cover
  everything it does. A small crafted file, within every limit above, can still make ArchLens
  hang, run out of memory or crash. That has to be fixed before the 0.1.0 release. Until
  then, treat reading a repository you do not trust as something that can take the process down.
  The index stores nothing for a file whose parse takes the process down, so the next start
  parses it again: until the parser is bounded, such a file can make indexing crash or hang
  every time ArchLens starts on that repository. A hung run holds the repository's indexing lock,
  so every other ArchLens process waits to index it until the hung one is stopped. Nothing sets
  the file aside meanwhile (decision log O9m).

## Language packs

A language pack is data plus a small amount of code:

- the tree-sitter grammar crate
- a definitions query (`.scm`): which syntax nodes are modules, classes, methods (often adapted
  from the grammar's `tags.scm`)
- grouping facts, from the file's bytes only. Core builds the groups from paths and manifests
  (decision log 30). A pack supplies:
  - the namespace or namespaces the file declares, if the language has them (Java package, C#
    namespace, Go package name), used as a group's label;
  - for each definition, its enclosing definition and span (already in the extraction);
  - for definitions written apart from their type, the type's name as written (Rust `impl` self
    type and trait, Go receiver), so core can join them;
  - inline module scopes (`mod x { }`), `#[path]` and `#[cfg(test)]`;
  - re-exports, and a flag when a file only re-exports (`pub use`, `export … from`, an
    `__init__.py` import list), so core can route edges through it;
  - test hints (`@Test`, `#[test]`, `describe`/`it`).

  Core works out build units, group paths, folding, test classification by path, and the joins
  across files.
- the ID scheme
- call-edge rules (which definition a call reaches, from the types a file shows, and whether that
  is certain)
- a fixture project with the expected graph

Designed so contributors can add a language without touching the core, unless the language
brings a build manifest core does not read yet (decision log 30).

| Language | When | Specific edge cases |
|---|---|---|
| Java | v0.1 | Overloads (param types in ID), member classes (`Outer$Inner`) and local classes (`Outer$1Local`) are nodes, anonymous classes and lambdas are not, Lombok-generated methods (invisible), records, enums, interfaces vs implementations |
| Rust | later | `impl` blocks and traits, methods split across several `impl`s, macro-generated code (invisible), `mod.rs` vs `foo.rs` |
| TypeScript + TSX | later | Arrow functions assigned to `const`, React components, decorators (NestJS), overloads, default exports, two grammars |
| Swift | on demand (no plan until a real codebase needs it) | Extensions, protocols |

Effort estimate: ~3–5 days per language for good quality; ~1 day for classes and methods only.
Binary grows ~0.5–3 MB per grammar.

## Java: grammar coverage (measured 2026-12-11)

**Outcome:**
- **What tree-sitter-java's own `tags.scm` finds:** classes, interfaces and methods only.
- **What it misses:** enums, records, annotation types, constructors, anonymous classes and
  lambdas need patterns of their own.
- **The draft query below** captures every construct on the list.
- **Not possible:** nothing on the list is out of reach as a capture. Anonymous classes and
  lambdas have no name in source, so any name for them would have to be computed in code.
  Members the compiler generates have nothing to capture: a record's accessors and canonical
  constructor are like Lombok's methods in this.
- **IDs:** of the parameter-type rules tried, one is both overload-safe and stable under
  rewrites that keep the signature on this sample (rule D below). Decided: D (decision log 16).

### Method

- **Versions:** tree-sitter 0.27.2 and tree-sitter-java 0.23.5, the pinned versions in
  09 · Tech Stack, run on rustc 1.100.1, macOS arm64.
- **Sample:** a hand-written Java sample of 12 files, with 65 marker comments. Each marker names
  the kind and name expected on the next line.
- **Coverage probe:**
  - it parsed every file and required no `ERROR` or `MISSING` nodes;
  - it ran a query and checked that each marked line had a definition capture with the
    expected name;
  - for the draft query only, it also checked the capture had the expected kind, and that every
    pattern matched at least once.
- **Oracle:** `javac` 25 (Temurin) compiled the whole sample, so the sample is valid Java. Its
  54 class files are the reference for binary names. `javap` on those class files confirmed which
  class got which number for every numbering case quoted below.
- **Not proven:**
  - real repositories, since this is one hand-written sample;
  - error recovery on files that do not parse. One valid case the grammar gets wrong:
    `String @A ... a`, an annotation before the varargs dots, parses with an `ERROR` node;
  - anonymous classes inside lambdas, static initialisers or instance initialisers;
  - which class each computed binary name belongs to, beyond the cases checked with `javap`
    (the probe compares names as a set);
  - type variables declared on the class rather than the method;
  - wildcard imports;
  - a type written both qualified and unqualified in the same package.

### Constructs

- **tags.scm** is the grammar's own query, unmodified.
- **Verdict:**
  - *found* means `tags.scm` already captures every marked node;
  - *custom* means only the draft query does;
  - *not possible* would mean neither can.
- "Found" means the node is captured. It does not mean the kind is told apart: an inner class
  and a top-level class are both just `class` to `tags.scm`.
- The last column says what the capture does not give, so code has to read it from elsewhere in
  the tree. Only the names of anonymous classes and lambdas are absent from the tree altogether.
  Where javac's name is given, it is for reference only; which of these are nodes is decided
  (see the end of this section).

| Construct | Kind in draft | tags.scm | Draft | Verdict | Not given by the capture (javac's name for reference) |
|---|---|---|---|---|---|
| Classes | `class` | captured | captured | found | Package and enclosing chain |
| Interfaces | `interface` | captured | captured | found | Package and enclosing chain |
| Enums | `enum` | missed | captured | custom | Package and enclosing chain |
| Enum constants with a body | `enum_constant_body` | missed | captured | custom | A name; javac: `Enum$<n>`, sharing the anonymous-class counter |
| Records | `record` | missed | captured | custom | Package and enclosing chain; accessors and canonical constructor are generated when not declared |
| Compact record constructors | `compact_constructor` | missed | captured | custom | Parameter list, which comes from the record header |
| Annotation types | `annotation_type` | missed | captured | custom | Package and enclosing chain |
| Annotation type elements | `annotation_element` | missed | captured | custom | Nothing; elements take no parameters |
| Inner and nested classes | `member_class` | captured | captured | found | Whether it is static: from `modifiers`, the parent (classes in interfaces and annotation types are implicitly static) and the declaration kind; javac: `Outer$Inner` |
| Local classes | `local_class` | captured | captured | found | javac: `Enclosing$<k>Name`, k counting repeats of the name in one enclosing class |
| Anonymous classes | `anonymous_class` | missed | captured | custom | A name; javac: `Enclosing$<n>` (rule below); `@name` captures the supertype |
| Lambdas | `lambda` | missed | captured | custom | A name; javac emits synthetic methods such as `lambda$area$0` (stability not checked) |
| Methods | `method` | captured | captured | found | Parameter types, see below |
| Constructors | `constructor` | missed | captured | custom | Parameter types; javac: `<init>` |
| Default interface methods | `default_method` | captured | captured | found | Nothing; the draft tells them apart from other methods |
| Static interface methods | `static_interface_method` | captured | captured | found | Nothing; the draft tells them apart from other methods |
| Generic methods | `generic_method` | captured | captured | found | Type variables and their bounds, for rule D |

Only classes get the `member_class` and `local_class` kinds. Nested or local interfaces, enums and
records are captured by their own kind only.

**javac's numbering of anonymous classes, as observed:**
- The counter belongs to the immediately enclosing class, anonymous classes included. An
  anonymous class inside the anonymous class `A$1` is `A$1$1`.
- An anonymous class passed as a constructor argument is numbered before the anonymous class
  being created. In `new Thread(new Runnable() {...}) {}`, Runnable is `A$2` and Thread is `A$3`.
- Enum constant bodies share the counter: in `Ops`, the bodies of `ADD` and `SUB` are `Ops$1` and
  `Ops$2`, and an anonymous class in a later field is `Ops$3`.
- A local class name used twice in one class gets `$1L` in the first method and `$2L` in the
  second.
- Otherwise, numbering followed source order in the sample.

Computed this way, the binary names of every member, local and anonymous class and enum
constant body matched the 54 class files javac produced, compared as a set.

### Draft definitions query

Several patterns can capture one node, and their kinds combine. A default generic method is
captured as `method`, `generic_method` and `default_method`. Which constructs are nodes is
decided in decision log 17.

```scheme
; Java definitions for ArchLens (draft). Every @definition.* capture is a node candidate;
; @name is its simple name. Several patterns can capture one node, and their kinds combine
; (a default generic method is method, generic_method and default_method); which constructs
; are nodes is decided in decision log 17. The enclosing chain, the package and any
; name for an anonymous class or lambda are computed in code, not by this query.

; Types, wherever they are declared.
(class_declaration name: (identifier) @name) @definition.class
(interface_declaration name: (identifier) @name) @definition.interface
(enum_declaration name: (identifier) @name) @definition.enum
(record_declaration name: (identifier) @name) @definition.record
(annotation_type_declaration name: (identifier) @name) @definition.annotation_type

; Where a class sits: a member of another type, or local to a block.
; Only classes get these kinds; nested or local interfaces, enums and records do not.
[
  (class_body (class_declaration name: (identifier) @name) @definition.member_class)
  (interface_body (class_declaration name: (identifier) @name) @definition.member_class)
  (enum_body_declarations (class_declaration name: (identifier) @name) @definition.member_class)
  (annotation_type_body (class_declaration name: (identifier) @name) @definition.member_class)
]
[
  (block (class_declaration name: (identifier) @name) @definition.local_class)
  (constructor_body (class_declaration name: (identifier) @name) @definition.local_class)
  (switch_block_statement_group (class_declaration name: (identifier) @name) @definition.local_class)
]

; Classes without a name: anonymous class bodies and enum constants with a body.
(object_creation_expression
  type: (_) @name
  (class_body)) @definition.anonymous_class
(enum_constant
  name: (identifier) @name
  body: (class_body)) @definition.enum_constant_body

; Methods and constructors.
(method_declaration name: (identifier) @name) @definition.method
(method_declaration (type_parameters) name: (identifier) @name) @definition.generic_method
(interface_body
  (method_declaration (modifiers "default") name: (identifier) @name) @definition.default_method)
(interface_body
  (method_declaration (modifiers "static") name: (identifier) @name) @definition.static_interface_method)
(constructor_declaration name: (identifier) @name) @definition.constructor
(compact_constructor_declaration name: (identifier) @name) @definition.compact_constructor
(annotation_type_element_declaration name: (identifier) @name) @definition.annotation_element

; Lambdas have no name in source.
(lambda_expression) @definition.lambda
```

### Parameter types for overload-safe IDs

The parameter list comes from `formal_parameters`. What the tree holds, as observed:

- **`formal_parameter`:** has `type` and `name` fields. Brackets written after the name
  (`String a[]`) sit in a separate `dimensions` field on the parameter, not in the type.
- **`spread_parameter` (varargs):** has no `type` field. The type is its first named child that
  is not `modifiers`.
- **`receiver_parameter` (`Foo this`):** appears as a named child of `formal_parameters`. It is
  not a real parameter.
- **Annotations and `final`:** before the type, they sit in `modifiers` on the parameter. A type
  annotation on array brackets (`String @A [] a`) sits inside the type, under `dimensions`.
- **Comments:** they can appear as children inside a parameter.

Without type resolution, a rule can only rewrite the text that is there. Five rules were tried:

- **A:** type text as written, whitespace removed, `...` kept.
- **B:** simple names, generics erased. Array dimensions come from the type, the name and the
  varargs `...` (each one becomes `[]`). Receiver parameters, modifiers and comments are dropped.
- **C:** B, but names are qualified through single-type imports. Names written qualified are
  kept as written, with an imported first segment expanded.
- **D:** C, plus method type variables erased to their first bound (`Object` if none), applied
  again when that bound is itself a type variable. This is closest to javac's erasure.
- **E:** B, plus the type-variable erasure of D. These are simple-name IDs like the examples in
  02 · Graph Model.

**Constraint 1, overload-safe.** 16 legal overloads of `m` must get 16 different IDs. Among
them: `int` and `Integer`, `int[]` and `int[][]`, `List<String>` and `Set<String>`,
`com.acme.other.Foo` and `com.acme.probe.Foo`, `<T extends Number> m(T)` and `m(Object)`, and
`(int, String)` and `(String, int)`.

**Constraint 2, stable.** The same signature written differently must keep its ID. Eight groups
were tried:

- `String[] a`, `String a[]`, `String... a` and `String [ ] a`;
- an imported `List` and `java.util.List`;
- with and without `final` and an annotation;
- `<T> m(T)` and `<U> m(U)`;
- `<T, U extends T> m(U)` and `<A, B extends A> m(B)`;
- `Map.Entry` and an imported `Entry`;
- with and without a receiver parameter;
- extra whitespace and a comment.

| Rule | Overload collisions (of 16) | Stable groups (of 8) | Example ID |
|---|---|---|---|
| A | 0 | 2 | `m(Map.Entry<String,String>)` |
| B | 1 | 6 | `m(Entry)` |
| C | 0 | 6 | `m(java.util.Map.Entry)` |
| D | 0 | 8 | `m(java.util.Map.Entry)` |
| E | 1 | 8 | `m(Entry)` |

- **A:** text as written fails stability almost everywhere: imports, varargs, name-side
  brackets, the receiver and type-variable renames.
- **B and E:** simple names collide when two types share a simple name (`a.Foo` and `b.Foo` in
  one overload set).
- **C:** it is not stable when method type variables are renamed.
- **D:** it passes both constraints on this sample. Its known limits, not covered by the sample:
  - a type from the same package, from `java.lang` or from a wildcard import stays a simple
    name, so writing it fully qualified in one version and simply in another changes the ID;
  - type variables declared on the class were not tried (decision log 16 now erases them, as
    javac does).
- **Changing only type arguments** (`List<String>` to `List<Integer>`) keeps the ID under B to
  E, as erasure does. Java cannot overload on that difference anyway, and the signature and body
  hash still record the change.

Decided: D (decision log 16). The two candidates were:
- **D:** on this sample, it gives overload-safe, stable IDs at the cost of longer, qualified
  names.
- **E:** it keeps the short form of the current examples and accepts a collision when an
  overload set mixes two types with the same simple name. It would need a fallback, such as
  qualifying only the clashing types.

Decision log 16 extends D beyond what this sample ran: type variables of enclosing types (and of
an enclosing method or constructor, for a local class) are erased too; a single-type import from
`java.lang` or the file's own package, and any static import, does not qualify a name; and a
simple name resolves to the nearest declaration in lexical scope, type variables included. These
follow javac and were not part of this sample.

Lambdas and anonymous classes are not nodes in v0.1; member and local classes are (decision log 17).

## Accuracy by part

| Part | Accuracy | What is missed |
|---|---|---|
| Nodes (classes, methods, functions) | Near exact for hand-written code; tolerant of syntax errors | Generated code: Lombok, macros, codegen, runtime-built JS |
| Which symbols a change touched (diff hunk → definition line ranges) | Exact¹ | Nothing within supported syntax |
| Java call edges (all `guessed`) | 98.7% to 98.9% of the edges javac could check name its target; 92.9% to 96.3% if every edge it could not check is wrong (spring-framework and Spring Boot, 2026-12-24) | About 1 in 6 calls to the project's own methods does not get the right edge; most of those get none |
| Calls through an interface | The interface's method, not the implementation | Which implementation runs |
| Calls on another call's result, on `a.b.m()`, on a lambda parameter without a type | By name, only for a class the file imports or in its package | The rest: no edge |
| Overloads that the argument types do not settle | No edge | The call |
| Members added by Lombok or another processor, default constructors, record accessors | No edge, or one to the method of a supertype that declares it | They are not in the source |
| Callbacks, events, DI by string token, reflection | Mostly missed | Recorded by agents in flows instead |

¹ For `WORKTREE`, exact for the bytes on disk. With `core.autocrlf`, or attributes that change
content on checkout (`text`, `eol`, `filter` such as LFS, `ident`, `working-tree-encoding`), the
affected files differ from the ref (the reader reports this so it can be shown), and under
sparse checkout the files left out of the checkout read as deleted.

### What a Java import names

The pack tells it from the import's text alone, by the naming convention: the package ends where the
first part with a capital letter starts, and without one only the last part is the class. The first
part is always a package, since no class without a package can be imported.

| Import | Names |
|---|---|
| `import a.B;` | The class `a.B` |
| `import a.B.C;` | The member class `a.B$C` |
| `import a.B.*;` | The class `a.B` |
| `import static a.B.m;`, `import static a.B.*;` | The class `a.B`: `m` may be a field, several methods or a class, or be inherited |
| `import a.*;` | The package `a`, which is not a class |

An import whose class is not in the project, such as one of the JDK or a library, counts as outside it.
A class and a nested class with the same ID (`Foo$Bar` and `Bar` in `Foo`) are told apart by their
names. Imports of code that breaks the convention can name a class that is not there, and then count as
outside too: a nested class of `a.small`, or any class in a package such as `a.Pkg.b`.

Compared with the class javac finds (2026-12-30), in spring-framework, Spring Boot, Guava and Apache
Commons Lang: all 128,690 imports that javac could resolve name the same class, 72,154 of them a class
of the project. Javac could not resolve 83,553 more, because their library or source folder was missing, and
1,375 in `package-info.java` files were not compared. The comparison is made by hand; a test
checks that every import of the sample project names a class that is there.

### Java call edges, measured

Every call of three projects was compared with the target javac picks (2026-12-24, on the pack's
version 4). An edge here is one call; the index merges the calls between the same two definitions.

| | spring-framework | Spring Boot 3.5.0 | petclinic |
|---|---|---|---|
| Calls | 523,617 | 260,271 | 1,778 |
| Calls whose target is a method or constructor of the project | 235,881 | 87,018 | 325 |
| ... that get an edge to that target | 83.6% | 82.6% | 96.6% |
| Edges | 212,200 | 74,664 | 316 |
| Edges javac could check | 199,402 | 72,835 | 314 |
| **... that name javac's target** | **98.9%** | **98.7%** | **100%** |
| Wrong: another method of the project was right | 2,046 | 893 | 0 |
| Wrong: javac's target is outside the project | 245 | 62 | 0 |
| Edges javac could not check | 12,798 | 1,829 | 2 |

In `Hbase.java` alone all 5,732 edges javac could check are right. Storing the types makes the index
of spring-framework 128 MB instead of 96 MB, and that of Spring Boot 80 MB instead of 61 MB; indexing
takes the same time. Joining every file takes 27 s and 11 s, at most 50 ms for one file, and none
reaches a limit.

- **Why guesses:** a method can be inherited from a class outside the project; the parser reads some
  valid Java wrongly and reports no error, such as a generic type taken for comparisons; and
  annotation processors such as Lombok add members the source does not show (decision log 28b).
- An edge can only be checked where javac could compile the call. The rest use a library that was
  missing. If all of those were wrong, the shares would be 92.9% and 96.3%.
- **What two of the rules add**, as the share of calls to the project's own methods that get the right
  edge (measured on a prototype whose totals were within 0.2 points): without supertypes it falls to 70.8% in
  spring-framework and 73.7% in Spring Boot, and without argument types to 75.0% and 78.8%.
- The comparison is made by hand, not in CI: it needs the projects' sources and libraries.
- A missing edge does not mean that nothing calls a method.

**Consequences for the design**

- The plan-vs-PR check depends only on nodes and changed symbols, which are exact.
- Call edges are labelled `resolved` or `guessed`; guessed edges are dashed and hideable. Java uses
  only `guessed` (decision log 28b).
- Invisible links are the agent's job to record in flows.
- Known gaps (generated code) are documented per language.
