# Tech Stack and Resource Budget

## Rust (`crates/`)

| Concern | Choice (from spec, kept unless noted) |
|---|---|
| Runtime | `tokio`, current-thread flavour |
| Git | `gix` (gitoxide), no `git` subprocesses, reads blobs for any ref |
| Parsing | `tree-sitter` + `tree-sitter-java` (v0.1), later `-rust`, `-typescript` |
| MCP | `rmcp` (server, macros, stdio transport) |
| HTTP, SSE, embedded UI | `axum` + `rust-embed` |
| Watching | `notify` + debouncer (150 ms). Where OS watch limits are too low for a large tree (Linux inotify), fall back to watching git's index file and `.arch/`. **Changed:** watches `.arch/`, `**/.arch.json` **and** source files of enabled languages, ignoring `.gitignore`d and build directories, because the skeleton regenerates for `WORKTREE` |
| Schema | `serde` + `schemars` → `.arch/schema.json` → TS types for the UI |
| Strings | `Arc<str>` interning across graphs |
| Index | **New:** on-disk SQLite index (bundled) in the user cache directory: definitions per blob, ref → file lists, symbol table, full-text search. Replaces the in-memory merged graph. Store confirmed by the index-store spike |
| Parallel parsing | **New:** a thread pool for the first index of a repo only; the server itself stays on a single-thread runtime |

Crate layout from the spec, with additions (proposed):

```text
crates/
  arch-core/      schema, git_reader, extract (trait), index (SQLite), query, diff, tickets, check
  arch-lang-java/ Java language pack (later: arch-lang-rust, arch-lang-ts)
  arch-cli/       clap CLI: init, ui, mcp, validate, diff, schema; mcp_server, web_server, watcher
ui/               React app embedded into arch-cli
```

## React (`ui/`)

React + TypeScript + Vite + Tailwind + Zustand + `cmdk`, `@xyflow/react` with memoised nodes and
`onlyRenderVisibleElements`, `elkjs` in a Web Worker with a layout cache, `visibilitychange` guard.
Versions to be verified and pinned (the spec's `@xyflow/react` v13 needs checking).

## Resource budget (revised)

| Item | Target |
|---|---|
| Idle CPU | **0%**: hard requirement. Work happens only on file events or requests |
| Target repo size | **50k+ source files** (owner decision). Benchmarked on ~2.4k, ~10k and 20k–40k-file Java repos |
| RAM (`ui`, `mcp`) | Tens of MB at any repo size: the graph lives in the index, memory holds only the current view. Measured and reported |
| First open of a repo | Parse every file in parallel, once (rough guess: seconds for ~2k files, 1–3 minutes for 50k), with progress shown |
| Disk | Index size grows with the repo (rough guess: hundreds of MB at 50k files); reported, and cleanable with a command |
| Re-open / switch ref | Only changed blobs parsed |
| Binary | Spec size + ~0.5–3 MB per grammar + ~1.5 MB for SQLite |
| Browser tab | ~45–75 MB while open, 0% CPU when hidden (spec) |

Compared with the original spec: the < 15 MB RAM target and "tree-sitter only on validate" are
dropped because the full skeleton is generated.

## Platforms and distribution (proposed)

macOS and Linux first; Windows later. `cargo install` and GitHub release binaries first; Homebrew
later.
