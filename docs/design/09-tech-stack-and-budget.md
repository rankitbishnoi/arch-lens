# Tech Stack and Resource Budget

## Rust (`crates/`)

| Concern | Choice (from spec, kept unless noted) |
|---|---|
| Runtime | `tokio`, current-thread flavour |
| Git | `gix` (gitoxide), no `git` subprocesses, reads blobs for any ref |
| Parsing | `tree-sitter` + `tree-sitter-java` (v0.1), later `-rust`, `-typescript` |
| MCP | `rmcp` (server, macros, stdio transport) |
| HTTP, SSE, embedded UI | `axum` + `rust-embed` |
| Watching | `notify` + debouncer (150 ms). **Changed:** watches `.arch/`, `**/.arch.json` **and** source files of enabled languages, ignoring `.gitignore`d and build directories, because the skeleton regenerates for `WORKTREE` |
| Schema | `serde` + `schemars` → `.arch/schema.json` → TS types for the UI |
| Strings | `Arc<str>` interning across graphs |
| Cache | **New:** per-blob extraction cache on disk, keyed by content hash |

Crate layout from the spec, with additions (proposed):

```text
crates/
  arch-core/      schema, git_reader, extract (trait + cache), merger, diff, tickets, check
  arch-lang-java/ Java language pack (later: arch-lang-rust, arch-lang-ts)
  arch-cli/       clap CLI: init, ui, mcp, validate, diff, schema; mcp_server, web_server, watcher
ui/               React app embedded into arch-cli
```

## React (`ui/`)

React + TypeScript + Vite + Tailwind + Zustand + `cmdk`, `@xyflow/react` with memoised nodes and
`onlyRenderVisibleElements`, `elkjs` in a Web Worker with a layout cache, `visibilitychange` guard.
Versions to be verified and pinned (the spec's `@xyflow/react` v13 needs checking).

## Resource budget (revised)

| | Target |
|---|---|
| Idle CPU | **0%**: hard requirement. Work happens only on file events or requests |
| RAM (`ui`, `mcp`) | Tens of MB, depending on repo size. Measured and reported, not a hard limit |
| First open of a repo | Parse every file (rough guess 1–3 s for ~2k files), then cached |
| Re-open / switch ref | Only changed blobs parsed |
| Binary | Spec size + ~0.5–3 MB per grammar |
| Browser tab | ~45–75 MB while open, 0% CPU when hidden (spec) |

Compared with the original spec: the < 15 MB RAM target and "tree-sitter only on validate" are
dropped because the full skeleton is generated.

## Platforms and distribution (proposed)

macOS and Linux first; Windows later. `cargo install` and GitHub release binaries first; Homebrew
later.
