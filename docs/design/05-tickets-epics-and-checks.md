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
- the actual change: what the diff engine says was added, modified, removed or renamed since the base,
  in code and in the meaning layer (decision log 37)

The git diff's line ranges come from the same Myers diff, with the same slider heuristic, that
`git diff` uses. Each hunk has a base-side and a head-side range, 0-based and half-open; a pure
insertion has an empty base range and a pure deletion an empty head range. Head-side ranges are
intersected with nodes at HEAD, base-side ranges with nodes at the base. Decided 2026-12-11. Changed
lines only add a weaker "touched" for a node the diff engine finds the same, such as one with an edited
comment. A binary file is listed as not compared, and marks no node (decided 2026-12-24; until then it
counted as wholly changed).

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
orphaned meaning and schema errors. `Query::check`, below, adds the others. The command and the MCP
tool come later.

- **Base.** The caller works out the merge-base with the default branch and indexes it. For
  uncommitted work on the default branch that is `HEAD`, once its commits are pushed: `origin`'s
  branch comes before the local one. The base is only used to name the new ID of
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
- The report does not say what blocks. That is for `strictness`, below.

### What the check reports

`Query::check` returns the plan with what became of each entry, what changed that the plan does not
name, unassigned code, misnamed ticket records and the validation report, in one answer.

- **Default branch.** The caller's, else `defaultBranch` in `config.json`, else `origin`'s `HEAD`,
  `main` or `master`. Each name is looked up at `origin` before the local branches, so a stale local
  `main` does not make other people's merged work look unplanned. The report names the branch and who
  chose it, because a branch can set `defaultBranch` to itself; CI should pass the branch. A merge-base
  found in a shallow clone is used, and the report says that the clone is shallow.
- **Ticket.** The caller's key, else the one in the branch name. CI checks out a commit and not a
  branch, so it has to pass the key. The report also gives the key pattern and whether `config.json` set
  it, because a branch can change it and so have no key.
- **Each plan entry** is *built*, *built another way*, *not built* or *unsure*. A node to modify that got
  a new ID is built another way, with both IDs. A rename is planned as `remove` of the old ID with `add`
  of the new one. A node to add that is something else renamed is built another way when the plan does not
  remove the old ID: that one is gone, and nobody planned it. Removing an ID that never was, or one of two copies, is not built.
- **Planning a class does not cover its members.** Each changed member that is not planned by name is
  listed, marked as under the class when the class is new, removed or renamed. The class itself counts
  as built when only its methods changed.
- **Touched nodes.** An edited comment, another layout or a move within the file is "touched": less
  than a change, and listed after all of them. Of two nodes that changed places, only the one moved past
  may be marked. A line belongs to the innermost node over it, so an edit
  between two methods is their class's. A touched node meets a plan to modify it, and the report counts
  those apart, so a comment does not pass for the work unseen. It never meets a plan to add or remove.
- **Comparing lines has one limit** for the whole check, 8,000,000,000 units, about 20 to 25 s. The report
  names each file whose lines were not compared, and why: the limit, a file too costly by itself, binary,
  edited since it was indexed, unreadable or not indexed. No change to the code is lost that way; only
  what was touched there is not known.
- **Several files with one ID.** An entry says where the ID changed. A new copy beside the one to add, or
  of an ID the base has, is listed as not planned, and so is a copy that went and was not to be removed.
- **Entries of `system.json`** are planned by an ID that starts with `sys:`, `infra:` or `ext:`. A planned ID
  with another start is taken for a definition's, so a container called `orders` meets no plan.
- **Annotations.** An edit to nothing but a node's annotation counts as modifying it, and the entry says
  that it was only that.
- **A file that could not be fully read** is listed in doubt even when its planned nodes were built,
  because it may hold more than the check can see.
- **A relation in `system.json`** has no ID, so no plan can name it. A changed one is listed, marked when
  the plan names one of its ends.
- **Unsure** covers what the diff cannot compare, an ID that may be in a file that could not be read, a
  file that a sparse checkout left out, and a node to modify that is the same when the lines of its file
  were not compared, when the edit on its lines is also on those of a node that changed, or when the
  edit changed how the lines end. An edit over lines that end in different ways counts as such a change
  too, though it may be more: the last two of a file with no final newline, say.
- **No base, or a refused diff:** every entry is unsure, and the validation report is still there.
- **No usable plan:** the report says why (no key, no record, no plan or an empty one, an epic, a broken
  record, a record that was not read), and every change counts as not planned.
- **Misnamed ticket record:** one whose key is not its file name is listed as a warning and never used.
  A ticket's status is never read.
- **Complete** is false whenever something was not compared, not read or not listed. It stays true for
  what no check can see:
  - a source file that could not be fully read and did not change, which may hold a copy of an ID that
    seems to be removed or new;
  - an edit outside every node, such as an import, in a file that also shows a changed node;
  - an edit to a class's own lines right beside a changed or edited member, which counts for the member;
  - which of two nodes that changed places was moved;
  - an edited comment in one copy of a planned node when another copy was removed, or, for a class, when
    all that changed is a member of another copy;
  - an ID that was at the base only in a file that could not be read there and has gone since;
  - in the working tree, a file too large to index that was deleted or became a link, and any new link;
  - whether the base is the right one: the default branch may be guessed, and a shallow clone may lack a
    newer merge-base;
  - edits the branch made to its own plan, to `config.json`, to `approvers.json` or to other tickets'
    records.

The reviewer agent reads the report through MCP and explains it to the developer, who reviews the
architecture change rather than the raw diff. A "test suite" view of the same data: the plan is
the expectation, the PR is the actual, every finding is a failed assertion.

**Strictness (owner decision):** `config.json` `strictness` is `onboarding` (only schema errors
block) for a new repo, and `strict` once the onboarding playbook has emptied Unassigned.
Per-finding overrides are allowed. A blocking finding gives a non-zero exit code.

| Finding | `onboarding` | `strict` |
|---|---|---|
| Schema error | blocks | blocks |
| Planned, not built | warns | blocks |
| Broken flow step, orphaned meaning | warns | blocks |
| Unauthorised approval (enforcement on) | warns | blocks |
| What the check cannot tell: a finding in doubt or unsure, a refused diff, no base, a known key without a usable plan | warns | blocks |
| Built another way than planned | warns | warns |
| Built, not planned | warns | warns |
| Unassigned code | warns | warns |
| Misnamed ticket record | warns | warns |
| No ticket key at all | warns | warns |
