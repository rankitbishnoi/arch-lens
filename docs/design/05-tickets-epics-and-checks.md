# Tickets, Epics and the Plan-vs-PR Check

## Ticket records

- One file per ticket: `.arch/tickets/<KEY>.json`. One file each means parallel PRs never
  conflict on them.
- Created at Gate 1 by the planning agent: the plan (nodes and flows to add, modify, remove)
  using the IDs the code will have.
- Updated by the coding agent when implementation diverges from the plan.
- **Frozen at merge:** at Gate 4 the reviewer agent writes `result` (actual changes and the
  plan-vs-actual report) into the PR. After merge the record is history and never edited.
- Kept permanently, so "what did XAP-34 introduce?" is answerable months later.

## Epics

- An epic is a ticket record with `kind: "epic"`. It holds no changes itself.
- Children point to the parent (`parent: "XAP-10"`). The epic does not list children
  (avoids merge conflicts). Nesting to any depth is allowed.
- The parent is read from Jira or Plane via their MCP when the agent creates the record.
- Users can also combine any set of tickets by hand in the UI (e.g. a release crossing epics).

## Combined (union) view

- An epic or a hand-picked set shows the **union** of all its tickets' changes on the normal
  canvas.
- **Latest status wins** per node and flow. Order: merged children in first-parent merge order on
  the default branch, then unmerged children.
- **Net change:** the union is measured against the default branch before the first ticket. A node
  added and later removed within the epic, never on the default branch, shows as no net change; the
  inspector still lists every ticket that touched it.
- **Unmerged children are included.** ArchLens scans local and remote-tracking refs for ticket
  records; unfetched branches are not visible.
- Two visual dimensions: **colour** = what changed (gray existing, green added, amber modified,
  red removed, blue renamed; every change also has a glyph, see 06 · Shades and UI); **fill** =
  delivery state (solid merged, hatched not yet merged).
- Tickets are labels, not a separate view. Selecting tickets changes highlights and filters only.

## Plan-vs-PR check

Runs via `arch-lens validate`, the MCP `arch_validate` tool, and in CI.

Inputs:
- base = merge-base of the branch with the default branch
- the ticket record's plan
- the actual change: generated diff (base → HEAD) of nodes whose line ranges intersect the git
  diff, plus meaning-layer changes

The git diff's line ranges come from the same Myers diff, with the same slider heuristic, that
`git diff` uses. Each hunk has a base-side and a head-side range, 0-based and half-open; a pure
insertion has an empty base range and a pure deletion an empty head range. Head-side ranges are
intersected with nodes at HEAD, base-side ranges with nodes at the base. A binary file counts as
wholly changed. Decided 2026-12-11.

Report sections:

| Finding | Meaning |
|---|---|
| Planned, not built | In the plan, absent from the actual change |
| Built, not planned | Changed in code, not in the plan (e.g. the private `sortResults` fix). Always a warning (owner decision O5) |
| Broken flow step | A flow step references a node that no longer exists |
| Orphaned meaning | Annotations on IDs that no longer exist (often a rename) |
| Unassigned code | New code under paths no container claims |
| Unauthorised approval | Approval changed by a commit author not in `approvers.json` (when enforcement is on) |
| Schema errors | Invalid `.arch` files |

### What validation reports

`Query::validate` in `arch-core` gives the three findings that need no plan: broken flow steps,
orphaned meaning and schema errors. The other findings, the command and the MCP tool come later.

- **Base.** The caller works out the merge-base with the default branch and indexes it. For
  uncommitted work on the default branch that is `HEAD`. The base is only used to name the new ID of
  a renamed node, and only when something is missing.
- **Without a base** the report is complete except for new IDs, and says so. When the comparison is
  refused because it is too large, the report says why and still lists the rest.
- **In doubt (decision log 35).** A missing ID that may be in a file that could not be read is marked
  as in doubt, with the file and the reason. The finding stays in the report. When anything is
  missing, every source file that was not fully read is listed too (the first 100, with the total),
  because a broken package line can hide which IDs a file holds. A missing ID with no doubt is
  known to be gone only when there is no such file.
- **Schema errors.** One error per file, from every file of the six kinds, with its JSON Pointer.
  Fixing it can show the next one.
- **Length.** The first 5,000 findings of each kind, within 16 MiB, with exact totals. Files with
  errors take at most half of the 16 MiB, so they never hide every broken step. A check decides on
  the totals.
- The report does not say what blocks. That is for `strictness`, below, and whether a finding in
  doubt blocks is not decided yet.

The reviewer agent reads the report through MCP and explains it to the developer, who reviews the
architecture change rather than the raw diff. A "test suite" view of the same data: the plan is
the expectation, the PR is the actual, every finding is a failed assertion.

**Strictness (owner decision):** `config.json` `strictness` is `onboarding` (only schema errors
block) for a new repo, and `strict` once the onboarding playbook has emptied Unassigned. In
`strict`, every finding blocks except unassigned code and built-not-planned, which warn.
Per-finding overrides are allowed. A blocking finding gives a non-zero exit code.
