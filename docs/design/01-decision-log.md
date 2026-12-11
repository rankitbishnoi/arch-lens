# Decision Log

Every question raised during the design discussion on 2026-12-10, with the answer agreed.
"Owner" marks a decision the owner made; "Proposed" marks a call made during design that the
owner did not object to and can still overturn.

| # | Question | Decision | By |
|---|---|---|---|
| 1 | Who is ArchLens for? | Owner first, then the owner's team, then open source for any project. Owner decides on ArchLens itself; team feedback when needed. | Owner |
| 2 | How does an existing repo get a graph? | ArchLens ships the agent kit (docs, MCP, skills, instruction files) so a developer's own agent builds the agent-written layer. Structure itself is generated (see 4). | Owner |
| 3 | How detailed is Level 3? | **Every class and method is a node.** Anything less misses the original problem (e.g. a fix to a private `sort` method). Size stays manageable because the full structure is generated, not committed. | Owner |
| 3a | How do we catch changes nobody recorded? | Plan-vs-PR check: compare the ticket's plan with what the code change actually touched, and let a reviewer agent verify it. Helps developers review code. | Owner |
| 4 | Generate structure from code, or have agents write it? | **Generate it** (skeleton layer). Agents write only the meaning layer. | Owner |
| 5 | Use compiler tooling (LSP, SCIP)? | **No.** tree-sitter only. Extraction behind an interface so a precise source can be added later. | Owner |
| 6 | Languages? | **Java, Rust, TypeScript (incl. TSX).** Swift deferred. Languages are pluggable packs so the community can add more. Owner likes the open-source direction. | Owner |
| 6a | Per-language effort | ~3–5 days per language for good quality, ~1 day for classes/methods only. | Proposed |
| 7 | Where does a ticket's plan live? | **Kept permanently as a ticket record** (`.arch/tickets/<KEY>.json`): plan plus final plan-vs-actual result, frozen at merge. | Owner |
| 8 | Group several tickets? | Yes. Schema supports an **epic ticket record** that holds other tickets instead of its own changes, with any depth of nesting. Users can also combine any tickets ad hoc. | Owner |
| 8a | Overlapping changes inside an epic | **The latest status of a node wins** (e.g. added, then modified, then removed = removed). | Owner |
| 8a-i | Node added then removed within the same epic, never on the default branch | **Net change:** shown as no net change. The union is measured against the default branch before the epic's first ticket; the inspector still lists every ticket that touched the node. | Owner |
| 8b | Unmerged child tickets | **Included.** An open epic shows existing nodes, merged changes and not-yet-merged changes with distinct shading. | Owner |
| 8c | Is a ticket view a different view? | **No.** Tickets are labels on structure and flows. The view always shows structure or flows; labels, shades and filters change what is highlighted, switchable by the user. | Owner |
| 8d | Parent link direction | Children point to their parent (`parent: "XAP-10"`); the epic file never lists children, to avoid merge conflicts between parallel PRs. | Proposed |
| 8e | Order for "latest wins" | Merged children in first-parent merge order on the default branch, then unmerged children. | Proposed |
| 8f | Finding unmerged children | Scan all local and remote-tracking refs for `.arch/tickets/*.json`. Unfetched branches are not visible (documented). | Proposed |
| 9 | Where do Levels 0–1 come from? | **Written by AI agents** through MCP, guided by the agent kit. | Owner |
| 9a | Joining agent-written containers to generated code | Containers claim code paths (`paths: ["services/articles/**"]`). The PR check reports unclaimed code. | Proposed |
| 10 | Who may approve? | **Configurable.** `enforceApprovers` on: MCP refuses to write approvals; approvals come from the UI or commits by listed approvers, and the PR check flags others. Off: approvals are plain fields (honour system). | Owner |
| 10a | Default for enforcement | **Off by default** (changed after P1: enforcement is opt-in). When a team turns it on, turning it off again counts as an approval change. | Proposed |
| 11 | Testing shade | **Test-exists detection always** (references from test code), **plus real coverage when a report exists** (lcov, JaCoCo XML). No pass/fail. | Owner |
| 11a | Renames | The diff pairs "removed + added with identical body" as renamed/moved. Orphaned agent-written meaning is reported by the PR check for an agent to re-attach. | Proposed |
| 11b | Diff layout | Laid out from base and compare combined, so nothing moves when shades change. | Proposed |
| 11c | Editor links | Configurable: VS Code, IntelliJ, Cursor or a custom URL pattern. | Proposed |
| 11d | Library versions | Verified and pinned on 2026-12-11: see 09-tech-stack-and-budget, "Pinned versions", including findings against the blueprint (`gix` features; `notify-debouncer-full` over `-mini` proposed). `@xyflow/react` v13 exists. | Proposed |
| 12 | Can you edit from the canvas? | **Viewer plus approvals.** Approve or request changes on nodes, flows and ticket plans; ArchLens writes to the working tree for the user to commit. All other authoring by agents. | Owner |
| 13 | Resource budget | **Tens of MB RAM is fine; idle CPU must stay at 0%.** RAM measured and reported, not a hard limit. | Owner |
| 14 | First version | v0.1 slice accepted (see 10-delivery-plan). Taking a few days is fine. | Owner |
| 14a | First language | **Java.** | Owner |
| 14b | Where the code lives | This repository (`github.com/rankitbishnoi/arch-lens`), spec layout (`crates/arch-core`, `crates/arch-cli`, `ui/`), binary `arch-lens`. | Proposed |
| 14c | First test bed | A sample Spring-style Java fixture (controller → service → repository, constructor injection), then a real Java repo of the owner's. | Proposed |
| O1 | Licence | **MIT OR Apache-2.0** (dual). | Owner |
| O2 | GitHub repository | **`rankitbishnoi/arch-lens`** on the owner's personal account, private until v0.1, then public. | Owner |
| O3 | First real Java repo | **The owner's work backend** (~2.4k Java files, Gradle multi-module, plain Java on AWS Lambda, no Lombok, JaCoCo, Jira keys). ArchLens files stay on a **local branch that is never pushed**; committing them to the real repo comes after v0.1 works, with the team's agreement. | Owner |
| O4 | Which plan-vs-PR findings block | **Grow into strictness.** `config.json` `strictness`: `onboarding` or `strict`. A new repo starts in `onboarding`: only schema errors block, everything else warns. The onboarding playbook switches to `strict` once Unassigned is empty. In `strict`, schema errors, broken flow steps, planned-not-built, orphaned meaning and unauthorised approvals (enforcement on) block; unassigned code and built-not-planned warn. Per-finding overrides allowed. | Owner |
| O5 | Built, not planned: warn or block | **Always warn**, in every mode. The reviewer agent lists each unplanned change and explains it; the developer decides. A repo can still make it block with a per-finding override. | Owner |
| O6 | Approver identity in the canvas | **No check in the UI.** Anyone can click Approve or Request changes; the PR check is the only judge (commit author vs `approvers.json`). Proposed: the UI still fills `by` from `git config user.email`, so the record says who clicked. | Owner |
| O7 | Signed-commit verification | **Not built.** Documented limitation; Git hosting (branch protection, required reviews) covers the risk. The spike stays in the backlog in case a team asks. | Owner |
| O8 | Ticket key format | **`ABC-123` by default, configurable.** `config.json` `tickets.keyPattern` (default `[A-Z][A-Z0-9]+-\d+`) and optional `tickets.urlTemplate` (e.g. `https://…/browse/{key}`) so ticket badges link to the tracker. | Owner |
| O9 | Repo size to design for | **50k+ source files.** Small repos don't need this tool; the architecture must not be redone later for scale. | Owner |
| O9a | Architecture for that size | **On-disk index, queried per view.** Generated structure is parsed once per file version into a single SQLite index in the user cache directory (full-text search included); a ref is its list of files pointing into it. Diffs compare only the files git reports as changed. Canvas and MCP query slices and summaries; nothing loads the whole graph. Cold indexing runs in parallel once; afterwards only changed files are parsed. Large public Java repos (20k–40k files) become v0.1 benchmarks. | Owner (approved proposal) |
| O9b | Index store | **Bundled SQLite (`rusqlite`, FTS5)**, confirmed by measurement against `redb` on 2026-12-11. See 09-tech-stack-and-budget, "Index store". | Owner (approved proposal, measured) |
| O9c | Processes sharing the index | **`mcp` and `ui` may run against one repository at the same time, and either may index.** The index file is shared between processes. | Owner |
| O9d | Index durability | **The index is a rebuildable cache.** Losing the last commits on power loss is acceptable: the files whose commits were lost are re-indexed. A full rebuild happens only when the file is damaged. | Owner |
| O9e | Search ranking in v0.1 | **Unranked token and prefix match is enough** for the command palette and `arch_search`; ranking can come later. | Owner |
| O9f | Where the index lives | **Local disk only.** An index on a network file system (for example a network home directory) is not supported: WAL mode needs shared memory between processes. | Owner |
| O10 | When to add Swift | **On demand only.** No Swift item in the backlog; added when a real Swift codebase needs it, ideally contributed through the language-pack guide. Demand shows up through a language-request issue template. | Owner |
| P1 | What ArchLens is for | **Understanding and managing the project, not enforcing development constraints.** Gating, reviews and permissions already happen in Jira, GitHub PRs and the like. ArchLens shows, explains and warns; where it can block, that is opt-in. | Owner |
| 15 | Tracking and delivery | **Plane project with epics, tasks and spikes,** delivered one item at a time (plan → implement → verify → review → PR). Plane knowledge base holds this design. | Owner |
