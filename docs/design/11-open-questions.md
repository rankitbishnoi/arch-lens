# Open Questions

Not decided yet. Each becomes a decision-log entry when answered.

| # | Question | Default if not answered |
|---|---|---|
| ~~O1~~ | Licence | **Decided:** MIT OR Apache-2.0 (see decision log) |
| O2 | GitHub repository name and owner (personal or organisation) | `arch-lens` under the owner's account, private until open-sourced |
| O3 | Which real Java repo is the first test bed after the fixture | Owner to name one |
| O4 | Strictness of the plan-vs-PR check: which findings fail the build by default | Everything fails except "built, not planned", which warns |
| O5 | Should "built, not planned" for private methods be a warning or an error? | Warning |
| O6 | How the UI identifies the approver before commit (git config `user.email` of the working tree) | Use `git config user.email` |
| O7 | Signed-commit verification for approvals | Not in scope; documented limitation |
| O8 | Ticket key format (Jira `ABC-123`, Plane `ABC-123`, GitHub `#88`) | Any string matching `[A-Z][A-Z0-9]+-\d+`, configurable pattern |
| O9 | Large repos: upper size to support well in v0.1 | ~10k source files |
| O10 | Swift timing | After TypeScript, on demand |
