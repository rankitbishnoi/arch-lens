# Governance and Approvals

## Model

- Approval gates per node, flow or ticket plan: `arch`, `security`, `product` (extensible).
- Each approval: `status` (`approved`, `changes_requested`), `by`, `date`, optional note.
- Gate 2 (human approves the plan before coding) is the main use.

## Enforcement setting

`.arch/config.json` → `governance.enforceApprovers` (default **true**).

| Setting | Behaviour |
|---|---|
| On | MCP refuses to write approval fields. Approvals come from the UI (written to the working tree, committed by the user) or a direct commit. The PR check flags any approval change whose commit author is not listed for that role in `approvers.json`. Changing the setting itself is treated as an approval change. |
| Off | Approvals are plain fields. Agents can write them. Honour system. Suited to solo use. |

## Identity

The git commit author email. Proposed limitation (documented): git author identity can be faked
locally; for stronger guarantees teams can require signed commits, which a later version could
verify.

## Governance of the ArchLens project itself

Separate from the feature above: the owner makes all decisions on ArchLens; the team gives feedback
when asked.
