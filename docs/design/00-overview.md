# ArchLens: Overview and Vision

> Status: design agreed 2026-12-10; v0.1 in progress since. This set of documents supersedes the
> original blueprint (`archlens_initial_project_specification.md`) wherever they differ. The
> original is kept unchanged for reference. Repository: https://github.com/rankitbishnoi/arch-lens
> (public since 2026-12-12).

## What ArchLens is

ArchLens is a single Rust binary (`arch-lens`) that gives developers and AI agents a visual,
git-native map of a codebase. It works as a CLI, an MCP server and a local web canvas.

It answers two questions that reading raw git diffs or repeatedly prompting an agent does not:

- **Micro:** what exactly did ticket `XAP-34` (or an epic of ten tickets) add, change or remove,
  down to individual methods and runtime flows?
- **Macro:** what does the whole system look like now, after dozens of agent-driven PRs?

## Why

In high-velocity AI-agent workflows (2–3+ agent PRs a day across Jira or Plane tickets) the
developer loses both views. ArchLens projects ticket and branch context onto a graph of the code,
so review becomes "look at what changed in the architecture" instead of "read every diff line".

## Who it is for, in order

1. The project owner, on their own agent-driven workflow.
2. The owner's team.
3. Open source: anyone, for any project.

The owner makes every decision on ArchLens itself; the team gives feedback when asked.
Because it ends up open source, setup, documentation and extensibility (language packs) are
first-class, not afterthoughts.

## Goals

- **Complete:** every module, class and method in the codebase is a node. A partial graph
  reproduces the original blind spot ("what did that ticket really change?").
- **Never stale where it can be generated:** structure comes from the code itself, per git ref.
- **Checked where it is written by agents:** a plan-vs-PR check catches drift between what a
  ticket planned and what the PR built.
- **Ticket-aware:** any ticket, any set of tickets, or an epic can be shown as labels and
  highlights on the same canvas, merged or not.
- **Agent-first:** agents create and maintain everything that cannot be generated, through MCP
  and a shipped agent kit (skills, docs, instructions).
- **Built for large repos:** 50k+ source files, through an on-disk index queried per view.
- **Lightweight:** 0% idle CPU, tens of MB of RAM at any repo size, one binary.

## Non-goals

- **Not a gatekeeper.** ArchLens helps people understand and manage a project. Gating, reviews
  and permissions stay in Jira, GitHub PRs and similar tools; ArchLens shows, explains and warns,
  and any blocking it can do is opt-in.
- Not a Jira or Plane replacement: status, sprints and assignees stay there.
- Not a Confluence replacement: long-form specs stay there.
- No compiler tooling (language servers, SCIP indexers). tree-sitter only; the extraction sits
  behind an interface so a precise source could be added later.
- The canvas is not an authoring tool beyond approvals.

## Anti-goals (failure even if it "works")

- The graph drifts from the code and people stop trusting it.
- Adopting it on an existing repo needs days of hand-written JSON.
- It becomes heavy enough that people close it.

## Document map

| Doc | Covers |
|---|---|
| 01-decision-log | Every question raised in design and the answer agreed |
| 02-graph-model | Two layers (generated skeleton + agent-written meaning), levels, flows, IDs |
| 03-extraction-and-accuracy | tree-sitter extraction, the on-disk index, language packs, accuracy by part |
| 04-data-layout | Files in a target repo: `.arch/`, module manifests, tickets, config, approvers |
| 05-tickets-epics-and-checks | Ticket records, epics, combined views, plan-vs-PR check |
| 06-shades-and-ui | Shades, diff visuals, canvas behaviour, approvals in the UI |
| 07-governance | Approvals, enforcement setting, approvers |
| 08-mcp-and-agent-kit | MCP tools, four-gate lifecycle, the agent kit |
| 09-tech-stack-and-budget | Rust and React stack, index, resource budget |
| 10-delivery-plan | v0.1 scope, later phases, how work is tracked |
| 11-open-questions | What is still undecided |
