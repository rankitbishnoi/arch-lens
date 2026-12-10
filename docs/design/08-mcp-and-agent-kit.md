# MCP Tools and the Agent Kit

## Why the agent kit matters

Everything that cannot be generated (Levels 0–1, flows, meaning, ticket plans) is written by AI
agents. The quality of the graph depends on how well agents are instructed, so the agent kit is a
core deliverable, as important as the binary.

## MCP tools (`arch-lens mcp`, stdio)

From the spec, adjusted for the two-layer model. Proposed surface:

| Tool | Purpose |
|---|---|
| `arch_get_context(module?, flow_id?, ticket?, ref?, level?)` | Focused slice of the merged graph to save tokens |
| `arch_search(query, ref?)` | Find nodes by name, path, tag or ticket |
| `arch_upsert_system(...)` | Write Level 0–1 entries in `system.json` |
| `arch_upsert_annotation(node_id, ...)` | Description, tags, lifecycle, links, infra on a generated node |
| `arch_upsert_flow(module, flow)` | Add or update a flow; validates referenced IDs |
| `arch_ticket_plan(ticket, plan)` | Create or update a ticket record's plan (Gate 1, Gate 3) |
| `arch_ticket_finalize(ticket)` | Write the frozen `result` (Gate 4) |
| `arch_diff(base_ref, head_ref)` | Structured diff for review |
| `arch_validate(ticket?, strict?)` | Schema, references, plan-vs-PR report |

Approval fields are rejected when enforcement is on. Writes go to the working tree and trigger a
live UI refresh.

## Four-gate lifecycle (kept from the spec)

1. **Planning:** read the ticket (Jira or Plane MCP) and linked specs; `arch_get_context`;
   `arch_ticket_plan` with planned nodes and flows (and the parent epic).
2. **Human plan approval:** developer reviews the ticket shade on `feat/<ticket>` vs main and
   approves in the UI.
3. **Implementation and drift sync:** agent codes, updates the plan and meaning when it diverges,
   runs `arch_validate`.
4. **Review and write-back:** reviewer agent runs `arch_diff` and `arch_validate`, explains
   findings, calls `arch_ticket_finalize`, and posts the touched-flows summary to the ticket.

## Agent kit contents

- `arch-lens init`: creates `.arch/` (config, approvers, schema, empty system), registers the
  MCP server, and installs instruction files.
- Agent skill (`SKILL.md` format) and a generic `AGENTS.md` section for other coding agents.
- **Onboarding playbook:** how an agent builds the meaning layer for an existing repo
  (containers and paths first, then infra, then main flows), in small verified batches.
- **Per-gate playbooks:** what to call at each gate.
- Docs for humans: concepts, setup, CLI and MCP reference, language pack authoring.
