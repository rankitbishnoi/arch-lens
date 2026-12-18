# Delivery Plan

## Working method

- Tracked in Plane: epics, tasks and spikes. Each item is delivered on its own:
  plan → implement → verify → review → PR → merge after a green CI (`ci-ok`).
- This design is mirrored in the Plane knowledge base (project pages).
- v0.1: one release (0.1.0) ships all seven v0.1 epics; after that, one release ticket per
  version.

## v0.1: prove the core loop on one real Java ticket

In scope:

- Foundation: repo, Cargo workspace, CI, licence, dependency versions pinned.
- Core engine: meaning-layer schema, `gix` reader for any ref and `WORKTREE`, extraction trait,
  on-disk index (SQLite), query layer, diff (incl. renames), referential validation, grouping
  from paths and build manifests (decision log 30).
- Java language pack: classes, methods, constructors, IDs, the package as a group's label,
  best-effort calls, test-reference detection data, fixture project.
- Ticket records and the plan-vs-PR check (single tickets).
- Benchmarks: a ~2.4k-file private Java service, a ~10k and a 20k–40k-file public Java repo.
- MCP server: context, search, system/annotation/flow upserts, ticket plan/finalize, diff, validate.
- CLI: `init`, `validate`, `diff`, `schema`, `ui`, `mcp`.
- Web server: refs, graph, diff, ticket endpoints, SSE, embedded UI, watcher.
- Canvas: drill-down map, levels 0–3, with a margin of ports around the open group and a
  minimap; search that jumps to a screen; review slice and flow slice; a dependency matrix for any
  group (decision log 29); diff/ticket shade (colour plus glyph; merged/unmerged fill comes with
  epics), inspector with editor links, ref pickers.
- Agent kit: agent skill (`SKILL.md`), `AGENTS.md` section, onboarding and gate playbooks.
- Release: 0.1.0 binaries for macOS arm64 and Linux x86_64 on GitHub Releases.

## Later (after v0.1)

| Area | Contents |
|---|---|
| Epics and combined views | Epic records, nesting, ad-hoc ticket sets, latest-wins union (net change), unmerged branch scan, solid/hatched fill |
| More shades | Testing (+ coverage), Infra, Discovery and Governance |
| Governance | Approvals model, opt-in enforcement setting, approvers, UI approve/request-changes, PR check for unauthorised approvals |
| More languages | Rust pack, TypeScript + TSX pack, language-pack authoring guide (Swift on demand) |
| Search and polish | The full Cmd+K palette, tag filters |
| CI and integrations | `arch-lens export` static HTML diff for PRs, CI action, optional Jira/Plane/GitHub status pills |
| Open-source readiness | Homebrew, docs site |
