# Extraction and Accuracy

## Approach

- tree-sitter only, compiled into the binary. No language servers, no SCIP indexers, no build of
  the target project needed.
- Source files are read straight from git objects for any ref (`gix`), or from disk for
  `WORKTREE`. No checkout.
- Each parsed file's result is stored in the **on-disk index** keyed by blob content hash, so an
  unchanged file is never parsed twice, across refs and runs. The index also holds the symbol
  table used to resolve call edges, and a full-text table for search.
- The first index of a repository parses files in parallel across CPU cores (once); after that,
  only changed files are parsed. Diffs between refs compare only the files git reports as changed.
- Extraction sits behind a trait so a more precise source (e.g. SCIP) could be added later
  without rewriting the engine. Not planned.

## Language packs

A language pack is data plus a small amount of code:

- the tree-sitter grammar crate
- a definitions query (`.scm`): which syntax nodes are modules, classes, methods (often adapted
  from the grammar's `tags.scm`)
- module rules: how files map to grouping (Java packages, Rust crates and `mod`, TS folders and
  `package.json`)
- the ID scheme
- call-edge rules (call expressions resolved through imports and typed fields)
- a fixture project with the expected graph

Designed so contributors can add a language without touching the core.

| Language | When | Specific edge cases |
|---|---|---|
| Java | v0.1 | Overloads (param types in ID), inner and anonymous classes, Lombok-generated methods (invisible), records, enums, interfaces vs implementations |
| Rust | later | `impl` blocks and traits, methods split across several `impl`s, macro-generated code (invisible), `mod.rs` vs `foo.rs` |
| TypeScript + TSX | later | Arrow functions assigned to `const`, React components, decorators (NestJS), overloads, default exports, two grammars |
| Swift | on demand (no plan until a real codebase needs it) | Extensions, protocols |

Effort estimate: ~3–5 days per language for good quality; ~1 day for classes and methods only.
Binary grows ~0.5–3 MB per grammar.

## Accuracy by part

| Part | Accuracy | What is missed |
|---|---|---|
| Nodes (classes, methods, functions) | Near exact for hand-written code; tolerant of syntax errors | Generated code: Lombok, macros, codegen, runtime-built JS |
| Which symbols a change touched (diff hunk → definition line ranges) | Exact | Nothing within supported syntax |
| Call edges, same file / imported function | Very reliable | |
| Call edges via typed field or constructor injection | Good | |
| Call edges via interface | Resolves to the interface method, not the implementation | Which implementation runs |
| Chained calls, inferred types | Weak | |
| Callbacks, events, DI by string token, reflection | Mostly missed | Recorded by agents in flows instead |

**Consequences for the design**

- The plan-vs-PR check depends only on nodes and changed symbols, which are exact.
- Call edges are labelled `resolved` or `guessed`; guessed edges are dashed and hideable.
- Invisible links are the agent's job to record in flows.
- Known gaps (generated code) are documented per language.
