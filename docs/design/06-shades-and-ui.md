# Shades and UI

## Canvas principles

- One canvas. Structure (levels 0–3, drill-down) or a flow. Everything else is a lens on it.
- Each view loads only its own slice from the index; Levels 0–1 are summaries. Nothing loads the
  whole graph (repos of 50k+ files).
- Shades, ticket selection and filters re-colour, badge or dim nodes; they never move them.
- Diff layout is computed from base and compare combined so removed nodes have a place.
- Viewer plus approvals. No other editing in the UI.
- Tab hidden → SSE events are buffered, no CPU used.

## Shades

| Shade | Shows | Data |
|---|---|---|
| Production (default) | Runtime structure, module boundaries, data flows | Merged graph |
| Ticket / Diff | Gray existing, green added, amber modified, red removed; solid = merged, hatched = unmerged; renamed/moved pairs | Branch diff or ticket/epic union |
| Testing | Tested / untested per method; real coverage % when a report exists | Test references (skeleton) + lcov / JaCoCo |
| Infra | Dims business logic, highlights databases, caches, queues, buckets, cron triggers, env bindings | Meaning layer infra + bindings |
| Discovery and Governance | Lifecycle (`discovery`, `approved`, `in_progress`, `live`, `deprecated`), approval gates (`arch`, `security`, `product`), risk/debt tags | Meaning layer |

## Ticket diff visual

```text
[ ArticleService ]       gray            existing, untouched
[ sortResults    ]  ██   green, solid    added,   merged
[ fetchArticle   ]  ▒▒   amber, hatched  changed, not merged yet
```

Summary bar: `+4 nodes, ~2 modified, -1 removed, ↔1 renamed`. Toggle "Diff only" vs "Full
system with diff highlighted".

## Main parts (from the spec, kept)

- **Top bar:** base and compare ref pickers (including `WORKTREE`), shade switcher, ticket/epic
  picker, Cmd+K.
- **Flow sidebar:** flows by type (user journey, API, event, cron, state machine, cross-cutting).
- **Canvas:** `@xyflow/react`, ELK layout in a Web Worker, layout cache keyed by
  (base, compare, level, flow).
- **Inspector drawer:** files and lines, tests, infra, approvals, ticket and PR links (via `tickets.urlTemplate`), editor deep
  link (VS Code, IntelliJ, Cursor or custom pattern), approve / request changes buttons.
- **Command palette:** search nodes, routes, tags, tickets through the index's full-text search on
  the server.

## Approvals in the UI

- Approve or request changes on a node, flow or ticket plan.
- ArchLens writes the change into the working tree; the user commits it (their git identity is the
  approver identity).
- The UI does not check who may approve (owner decision O6): anyone can click, and the PR check
  judges the commit author against `approvers.json`.
- Proposed: the UI binds to `127.0.0.1` only.
