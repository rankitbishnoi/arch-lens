# Governance and Approvals

> Principle P1 (owner): ArchLens helps people understand and manage a project. It is not a
> gatekeeper; gating, reviews and permissions stay in Jira, GitHub PRs and similar tools.
> Everything on this page is opt-in.

## Model

- Approval gates per node, flow or ticket plan: `arch`, `security`, `product` (extensible).
- Each approval: `status` (`approved`, `changes_requested`), `by`, `date`, optional note.
- Gate 2 (human approves the plan before coding) is the main use.

## Enforcement setting

`.arch/config.json` → `governance.enforceApprovers` (default **false**: ArchLens is not a gatekeeper, so enforcement is opt-in).

| Setting | Behaviour |
|---|---|
| On | MCP refuses to write approval fields. Approvals come from the UI (written to the working tree, committed by the user) or a direct commit. The PR check flags any approval change whose commit author is not listed for that role in `approvers.json`. Once on, turning it off again is treated as an approval change. |
| Off | Approvals are plain fields. Agents can write them. Honour system. Suited to solo use. |

## Identity

The git commit author email. Git author identity can be faked locally; this is a documented
limitation (owner decision O7). Signed-commit verification is not built: branch protection and
required reviews on the Git host cover the risk, in line with P1 (ArchLens is not a gatekeeper). The canvas does not check who may approve (O6);
the PR check is the only judge.

## Governance of the ArchLens project itself

Separate from the feature above: the owner makes all decisions on ArchLens; the team gives feedback
when asked.
