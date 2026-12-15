/* Generated from the arch-lens schema by `make types`. Do not edit. */

/**
 * Any file under .arch/ or a module's .arch.json.
 */
export type ArchLensMeaningLayer = ConfigFile | ApproversFile | SystemFile | ModuleFile | FlowFile | TicketRecord;
/**
 * Which findings block: `onboarding` blocks only schema errors, `strict` blocks most.
 */
export type Strictness = "onboarding" | "strict";
/**
 * Coverage report formats.
 */
export type CoverageFormat = "jacoco" | "lcov";
/**
 * Relations written in the meaning layer. (`contains`, `imports` and `calls` come from code.)
 */
export type Relation = "uses" | "reads" | "writes" | "publishes" | "subscribes";
/**
 * The decision an approval records.
 */
export type ApprovalStatus = "approved" | "changes_requested";
/**
 * The lifecycle of a node, shown by the governance shade.
 */
export type Lifecycle = "discovery" | "approved" | "in_progress" | "live" | "deprecated";
/**
 * The six flow types.
 */
export type FlowType = "user_journey" | "api" | "event" | "cron" | "state_machine" | "infra_crosscutting";
/**
 * Ticket or epic.
 */
export type TicketKind = "ticket" | "epic";

/**
 * `.arch/config.json`. Every field is optional; `{}` is a valid file.
 */
export interface ConfigFile {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * The branch that diffs and ticket unions are measured against.
   */
  defaultBranch?: string | null;
  /**
   * Editor for deep links: `vscode`, `intellij`, `cursor` or a URL pattern.
   */
  editor?: string | null;
  /**
   * Approval enforcement.
   */
  governance?: Governance;
  /**
   * Globs to leave out of extraction.
   */
  ignore?: string[];
  /**
   * Language packs to run, such as `java`.
   */
  languages?: string[];
  /**
   * Which findings of the plan-vs-PR check block.
   */
  strictness?: Strictness;
  /**
   * Where tests and coverage reports are.
   */
  testing?: Testing;
  /**
   * How ticket keys look and link out.
   */
  tickets?: TicketSettings;
}
/**
 * Approval enforcement settings.
 */
export interface Governance {
  /**
   * When true, only approvers listed in `approvers.json` may change approvals. Off by default.
   */
  enforceApprovers?: boolean;
}
/**
 * Test locations and coverage reports.
 */
export interface Testing {
  /**
   * Coverage reports to read when they exist.
   */
  coverage?: Coverage[];
  /**
   * Globs that hold test code.
   */
  testPaths?: string[];
}
/**
 * One coverage report.
 */
export interface Coverage {
  /**
   * Report format.
   */
  format: CoverageFormat;
  /**
   * Report path, relative to the repository root.
   */
  path: string;
}
/**
 * Ticket key format and tracker links.
 */
export interface TicketSettings {
  /**
   * Regular expression a whole ticket key matches, also used to find the key in a branch
   * name. Defaults to `[A-Z][A-Z0-9]+-\d+`. The syntax is the `regex-lite` crate's: no
   * look-around or back-references, and `\d` is `[0-9]`. Whatever the pattern, a key that
   * ArchLens writes is 1 to 128 ASCII letters, digits, `-`, `_` or `.`, starting with a
   * letter or digit, not ending in `.`, and not a Windows device name such as `CON`. A
   * pattern is at most 1024 characters and must compile small: an alternation of around 45
   * five-letter project prefixes is about the limit.
   */
  keyPattern?: string;
  /**
   * Tracker URL with `{key}` in it, such as `https://example.atlassian.net/browse/{key}`.
   */
  urlTemplate?: string | null;
}
/**
 * `.arch/approvers.json`. Used only when `governance.enforceApprovers` is on.
 */
export interface ApproversFile {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * Gate name (`arch`, `security`, `product` or any other) to the commit author emails that
   * may approve it.
   */
  roles: {
    [k: string]: string[];
  };
}
/**
 * `.arch/system.json`: actors, external systems, containers, infrastructure and the edges
 * between them. Every list is optional; `{}` is a valid file.
 */
export interface SystemFile {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * People and roles that use the system, such as `sys:reader`.
   */
  actors?: SystemEntry[];
  /**
   * Deployables and modules that claim code paths.
   */
  containers?: Container[];
  /**
   * Relations between the entries above.
   */
  edges?: SystemEdge[];
  /**
   * Third-party systems, such as `ext:stripe`.
   */
  external?: SystemEntry[];
  /**
   * Databases, caches, queues and the like, such as `infra:redis.cache`.
   */
  infra?: Infra[];
}
/**
 * An actor or an external system.
 */
export interface SystemEntry {
  /**
   * Node ID.
   */
  id: string;
  /**
   * Display name.
   */
  label: string;
}
/**
 * A Level 1 container. Generated code under its `paths` sits inside it.
 */
export interface Container {
  /**
   * Node ID, such as `sys:articles-api`.
   */
  id: string;
  /**
   * What it is, such as `service` or `worker`.
   */
  kind?: string | null;
  /**
   * Display name.
   */
  label: string;
  /**
   * Globs of the code it claims. Empty for containers that own no code.
   */
  paths?: string[];
}
/**
 * A relation the agent declares between two system-level nodes.
 */
export interface SystemEdge {
  /**
   * Source node ID.
   */
  from: string;
  /**
   * How the source relates to the target.
   */
  relation: Relation;
  /**
   * Target node ID.
   */
  to: string;
}
/**
 * A piece of infrastructure.
 */
export interface Infra {
  /**
   * Node ID, such as `infra:redis.cache`.
   */
  id: string;
  /**
   * What it is, such as `cache` or `database`.
   */
  kind?: string | null;
  /**
   * Display name.
   */
  label: string;
}
/**
 * A module's `.arch.json`. It annotates generated nodes by ID and never declares nodes itself:
 * a `nodes` or `edges` key is an error.
 */
export interface ModuleFile {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * Generated node ID (opaque, such as `java:com.acme.Foo#bar(String)`) to its meaning.
   */
  annotations?: {
    [k: string]: Annotation;
  };
  /**
   * What the module is for.
   */
  description?: string | null;
  /**
   * Flows local to the module.
   */
  flows?: Flow[];
  /**
   * Module name.
   */
  module: string;
}
/**
 * Meaning written for one generated node: what it is for, its state and who approved it.
 */
export interface Annotation {
  /**
   * Approvals by gate (`arch`, `security`, `product` or any other).
   */
  approvals?: {
    [k: string]: Approval;
  };
  /**
   * What the node does, in a sentence.
   */
  description?: string | null;
  /**
   * IDs of the infrastructure the node uses, as declared in `system.json`.
   */
  infra?: string[];
  /**
   * Where the node is in its life.
   */
  lifecycle?: Lifecycle | null;
  /**
   * Tickets, pull requests and documents about the node.
   */
  links?: Links;
  /**
   * Free-form tags, such as `cache-aside`.
   */
  tags?: string[];
}
/**
 * One gate's decision on a node, a flow or a ticket plan.
 */
export interface Approval {
  /**
   * Who decided: a git commit author email.
   */
  by: string;
  /**
   * When, as `YYYY-MM-DD`. Not checked when the file is read.
   */
  date: string;
  /**
   * Why, if anyone wrote it down.
   */
  note?: string | null;
  /**
   * The decision.
   */
  status: ApprovalStatus;
}
/**
 * Links from a node to work and documents.
 */
export interface Links {
  /**
   * Document URLs or paths.
   */
  docs?: string[];
  /**
   * Pull request URLs.
   */
  prs?: string[];
  /**
   * Ticket keys.
   */
  tickets?: string[];
}
/**
 * One flow: how execution moves between nodes, step by step.
 */
export interface Flow {
  /**
   * Approvals by gate.
   */
  approvals?: {
    [k: string]: Approval;
  };
  /**
   * Flow ID, such as `api:GET:/articles/:id`.
   */
  id: string;
  /**
   * Display name.
   */
  label?: string | null;
  /**
   * Steps in the order they run. There is no separate order field.
   */
  steps?: Step[];
  /**
   * Free-form tags.
   */
  tags?: string[];
  /**
   * Ticket keys that touched the flow.
   */
  tickets?: string[];
  /**
   * Which of the six flow types it is.
   */
  type: FlowType;
}
/**
 * One step of a flow, from one node to another.
 */
export interface Step {
  /**
   * Source node ID.
   */
  from: string;
  /**
   * What passes between them.
   */
  label?: string | null;
  /**
   * Target node ID.
   */
  to: string;
}
/**
 * `.arch/flows/*.arch.json`: flows that cross modules.
 */
export interface FlowFile {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * The flows.
   */
  flows: Flow[];
}
/**
 * A ticket or epic record.
 *
 * An epic holds no plan; the loader and the ticket store reject an epic with one. The JSON
 * Schema cannot say so and still lists `plan` for epics.
 */
export interface TicketRecord {
  /**
   * Optional pointer to `.arch/schema.json` for editor completion. Ignored when read.
   */
  $schema?: string | null;
  /**
   * Branch the work happens on.
   */
  branch?: string | null;
  /**
   * Link to the ticket in the tracker.
   */
  externalUrl?: string | null;
  /**
   * Ticket key, such as `XAP-34`.
   */
  id: string;
  /**
   * Ticket or epic.
   */
  kind: TicketKind;
  /**
   * Key of the parent epic. Children point to their parent; epics never list children.
   */
  parent?: string | null;
  /**
   * Nodes and flows the ticket will add, modify and remove. Tickets only.
   */
  plan?: Plan | null;
  /**
   * The frozen plan-vs-actual result, written once at review and never changed. Always
   * written, as `null` until then.
   */
  result?: {
    [k: string]: unknown;
  } | null;
  /**
   * The tracker's delivery status, copied as free text, such as `planned`, `in_progress`,
   * `in_review` or `done`. ArchLens shows it and never interprets it: whether work is merged
   * comes from git, and the tracker stays the source of truth for status.
   */
  status?: string | null;
  /**
   * Title, as in the tracker.
   */
  title: string;
}
/**
 * What a ticket plans to change, by the IDs the code will have.
 */
export interface Plan {
  /**
   * Approvals of the plan by gate.
   */
  approvals?: {
    [k: string]: Approval;
  };
  /**
   * Flow IDs.
   */
  flows?: ChangeSet;
  /**
   * Node IDs.
   */
  nodes?: ChangeSet;
}
/**
 * IDs to add, modify and remove.
 */
export interface ChangeSet {
  /**
   * IDs to add.
   */
  add?: string[];
  /**
   * IDs to modify.
   */
  modify?: string[];
  /**
   * IDs to remove.
   */
  remove?: string[];
}
