# Shades and UI

## Canvas principles

- One canvas. Structure (levels 0–3, drill-down with a margin), a review slice or a flow slice;
  every box in a slice opens on the structure. Everything else is a lens on it.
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

Summary bar: `+4 nodes, ~2 modified, -1 removed, ↔1 renamed`. Toggle "Diff only": unchanged
boxes are dimmed (35%) and nothing moves. The review slice shows the changes with their 8 most
connected unchanged neighbours.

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

## Levels and navigation

Decided 2026-12-18 (decision log 29 to 31).

- Level 0 shows actors, systems and external systems, when `system.json` has them.
- Level 1 shows containers and infrastructure, or build units marked "inferred" until agents write
  containers.
- Level 2 is one screen per group, any depth, single-child chains folded. Level 3 is one screen per
  type, showing its members and their calls.
- **A screen holds at most 30 boxes and the 40 strongest lines.** Past that, the least connected
  boxes fold into "N more", in an order that never depends on a shade (most connected, then
  largest, then name), with a change count; "N more" opens a filterable list. Weaker lines show
  for the selected box, and the note for the hidden ones counts the changed lines among them.
- Which boxes fold, and where boxes sit, come from every edge of base and compare combined, never
  from what is drawn. "Hide guessed", "Diff only" and the Ticket / Diff shade change only what is
  drawn and counted.
- **The margin.** The open group's outside connections are ports around it, each on the side where
  that neighbour sat one level up: at most 8 a side and 16 in total. The busiest 16 are shown.
  When more than 8 of those sit on one side, the extra ones fold into that side's "N more" and the
  next busiest on another side takes the free place. Every connection not shown folds into
  "N more" on its side. A followed flow's entry and exit are ports in the flow colour, with step
  numbers. A click on a port moves inside that
  module.
- **Moving around:** double-click opens a box; breadcrumbs show where you are; browser back and
  forward; a URL per screen (screen, refs, shade, selection); a minimap; search jumps to a screen.
  Only the zoom step into a box is animated, and labels never shrink below 85%.
- **Starting point:** with a PR or ticket selected, the change list and the review slice; otherwise
  the top map.
- **Review slice:** the changed types and their 8 most connected unchanged neighbours (dimmed),
  within the 30-box cap, each framed by its full group path. Clicking a box opens it on the map.
- **Flow slice:** a flow's steps in order, framed the same way. "Follow on the map" opens the first
  step's screen.
- **Dependency matrix (v0.1):** for any group, its children as rows and columns and the merged
  counts in the cells, with reordering and layering rules (as NDepend and Lattix do); opened from a
  group's screen.
- A parent with changes inside carries a count badge.
- Positions are deterministic per (screen, base, compare). A change on one screen never moves
  another, and only a screen whose own boxes changed is laid out again. Target: a screen at the cap
  is laid out in 150 ms p95, limit 300 ms (decision log 31).

## Edges and flows

- Guessed edges are dashed and can be hidden from the toolbar, in v0.1.
- At Levels 1 and 2, the lines between two boxes are merged into one, thicker with more, with a
  count; hover gives the split (resolved and guessed calls, imports, agent-written uses). "Hide
  guessed" also takes guessed calls out of the counts. Individual calls are drawn at Level 3.
- A selected flow is drawn thicker with numbered steps, and its surroundings are dimmed.
- A planned node that isn't built has a dotted outline and a "planned" tag.
- A flow step to a missing node is a red dashed placeholder with a "? missing" tag.
- A node that is planned and is also a missing flow step is drawn as missing (red dashed), tagged
  "planned · flow step missing".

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
- **Canvas:** `@xyflow/react`, ELK layout in a Web Worker (decision log 31), layout cache keyed by
  (screen or slice, base, compare, cap, pack versions, elkjs version), hashed with the layout
  input. Shades, selection and filters never enter it.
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
