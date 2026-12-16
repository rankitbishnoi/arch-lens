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
| Ticket / Diff | Gray existing, green added, amber modified, red removed, blue renamed; every change also has a glyph; solid = merged, hatched = unmerged; renamed/moved pairs | Branch diff or ticket/epic union |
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

### Cues besides colour

Decided 2026-12-15 (decision log 26).

- Diff status has a glyph as well as a colour: added `+`, modified `~`, removed `-` with the label
  struck through, renamed `↔` with the old name shown, existing none. Edges carry the same glyph.
- Ticket, selection, flow and dimming are overlays drawn elsewhere on the node: outer ring and key
  chip, inner ring, numbered badge, opacity (35%).
- Hatching stays reserved for unmerged.

| | existing | added | modified | removed | renamed |
|---|---|---|---|---|---|
| Light | `#6b7280` | `#38964d` | `#7d5402` | `#871f41` | `#194f81` |
| Dark | `#9aa3b0` | `#93deaf` | `#c8800d` | `#ec5b59` | `#4697e4` |

## Levels on the canvas

- Level 0 shows actors, systems and external systems.
- Level 1 shows containers and infrastructure.
- Level 2 shows classes inside package frames.
- Level 3 shows methods inside a class frame.
- A parent with changes inside carries a count badge.

## Edges and flows

- Guessed edges are dashed and can be hidden from the toolbar, in v0.1.
- A selected flow is drawn thicker with numbered steps, and its surroundings are dimmed.
- A planned node that isn't built has a dotted outline and a "planned" tag.
- A flow step to a missing node is a red dashed placeholder with a "? missing" tag.

## Design tokens and mockups

- `ui/src/styles/tokens.css` is the token source. The theme follows the system; `data-theme` forces
  it on any element.
- Type scale 12/13/14/16/20px in rem with system fonts; 4px spacing base.
- Contrast: 4.5:1 for text, 3:1 for control and node borders, badges, rings and edges. Dividers and
  dimmed content are exempt.
- The mockups are a dev-only page (`npm run dev`, `/mockups.html`), not built into the binary, and
  are removed once the canvas renders the same states.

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
