/* Generated from the types of the web API by `make types`. Do not edit. */

/**
 * Any answer of the web API.
 */
export type ArchLensAPIAnswer =
  | ErrorAnswer
  | Status
  | RefList
  | Level1
  | GroupScreen
  | MembersScreen
  | Page
  | FlowSlice
  | TicketNodes
  | SearchResults;
/**
 * Why a request got no answer. Programs go by this; the text beside it is for people.
 */
export type ErrorCode =
  | "bad_request"
  | "forbidden"
  | "not_found"
  | "method_not_allowed"
  | "not_indexed"
  | "stale"
  | "too_large"
  | "busy"
  | "changing"
  | "index_waiting"
  | "index_damaged"
  | "internal";
/**
 * How the index is.
 */
export type IndexState =
  | {
      kind: "ok";
    }
  | {
      kind: "checking";
    }
  | {
      kind: "waiting";
    }
  | {
      kind: "damaged";
      /**
       * What is wrong.
       */
      message: string;
    };
/**
 * Where the branches and tags stand.
 */
export type RefsState =
  | {
      kind: "starting";
    }
  | {
      kind: "ready";
    }
  | {
      kind: "failed";
      /**
       * Why.
       */
      message: string;
    };
/**
 * How far the working tree or a ref is indexed.
 */
export type ListState =
  | {
      kind: "starting";
    }
  | {
      kind: "waiting";
    }
  | {
      /**
       * Files done.
       */
      done: number;
      kind: "indexing";
      /**
       * Files in all; `None` while they are still being listed.
       */
      total: number | null;
    }
  | {
      kind: "ready";
    }
  | {
      kind: "failed";
      /**
       * Why.
       */
      message: string;
    };
/**
 * Whether changed files are noticed.
 */
export type Watching =
  | {
      kind: "all";
    }
  | {
      kind: "limited";
    }
  | {
      kind: "off";
      /**
       * Why.
       */
      message: string;
    };
/**
 * What `HEAD` is.
 */
export type HeadRef =
  | {
      /**
       * The commit it leads to.
       */
      commit: string;
      kind: "branch";
      /**
       * The branch's full name.
       */
      name: string;
    }
  | {
      /**
       * The commit.
       */
      commit: string;
      kind: "detached";
    }
  | {
      kind: "unborn";
      /**
       * The branch's full name.
       */
      name: string;
    };
/**
 * What happened to something the meaning layer declares.
 */
export type DeclaredChange = "added" | "modified" | "removed" | "bookkeeping" | "not_comparable";
/**
 * Which of the two lists a box is in, on a screen asked for with a base list. Without one,
 * every box is `compare`.
 */
export type Presence = "both" | "compare" | "base";
/**
 * Relations written in the meaning layer. (`contains`, `imports` and `calls` come from code.)
 */
export type Relation = "uses" | "reads" | "writes" | "publishes" | "subscribes";
/**
 * Something in the meaning layer that could not be used as written. The query still answers.
 */
export type Problem =
  | {
      kind: "file";
      /**
       * What was wrong.
       */
      message: string;
      /**
       * The file, repository-relative.
       */
      path: string;
    }
  | {
      /**
       * The container's id.
       */
      container: string;
      kind: "glob";
      /**
       * What was wrong, and how to write it.
       */
      message: string;
      /**
       * The pattern as written.
       */
      pattern: string;
    }
  | {
      /**
       * The first 100 characters of the id.
       */
      container: string;
      kind: "long_container_id";
      /**
       * The longest id that claims code, in bytes.
       */
      limit: number;
    }
  | {
      /**
       * The id.
       */
      container: string;
      kind: "reserved_container_id";
    }
  | {
      /**
       * The first 100 characters of the id.
       */
      container: string;
      kind: "duplicate_container";
    }
  | {
      /**
       * How many were left out.
       */
      ignored: number;
      kind: "too_many_patterns";
      /**
       * The most that count.
       */
      limit: number;
    }
  | {
      /**
       * How many files were left out.
       */
      ignored: number;
      kind: "too_many_files";
      /**
       * The most bytes read.
       */
      limitBytes: number;
      /**
       * The most files read.
       */
      limitFiles: number;
    }
  | {
      /**
       * The later container that claims it too.
       */
      also: string;
      /**
       * The container it belongs to.
       */
      container: string;
      kind: "claimed_twice";
      /**
       * The file, repository-relative.
       */
      path: string;
    }
  | {
      /**
       * The node id.
       */
      id: string;
      /**
       * The module file left out.
       */
      ignored: string;
      /**
       * The module file used.
       */
      kept: string;
      kind: "duplicate_annotation";
    }
  | {
      /**
       * The flow id.
       */
      id: string;
      /**
       * The file of the flow left out.
       */
      ignored: string;
      /**
       * The file of the flow used.
       */
      kept: string;
      kind: "duplicate_flow";
    }
  | {
      /**
       * Git changes file content on checkout (line endings, LFS and the like), so files can
       * read as modified.
       */
      filters: boolean;
      kind: "worktree_not_as_committed";
      /**
       * Some tracked files are left out of the working tree (a sparse checkout), so they
       * read as removed.
       */
      sparse: boolean;
    }
  | {
      kind: "changes_not_counted";
      /**
       * Why, as [`Query::diff`] would say it.
       */
      message: string;
    };
/**
 * The decision an approval records.
 */
export type ApprovalStatus = "approved" | "changes_requested";
/**
 * The lifecycle of a node, shown by the governance shade.
 */
export type Lifecycle = "discovery" | "approved" | "in_progress" | "live" | "deprecated";
/**
 * One box on a screen past Level 1, or a container box on a page of Level 1.
 */
export type ScreenBox =
  | (ContainerBox & {
      box: "container";
    })
  | {
      box: "group";
      /**
       * Callables in them.
       */
      callables: number;
      /**
       * Files under it.
       */
      files: number;
      /**
       * Its directory, repository-relative: the deepest of the folded chain. Ask for its
       * screen with [`Query::group`].
       */
      id: string;
      /**
       * The folded chain, relative to the screen it is on, such as `com/acme/articles`.
       */
      label: string;
      /**
       * Which list it is in.
       */
      presence: Presence;
      /**
       * What it is ordered by: types plus callables under it, the larger of the two lists'.
       */
      size: number;
      /**
       * Types in them.
       */
      types: number;
    }
  | {
      /**
       * Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also
       * held, from up to 16 of its paths (see the module's Bounds).
       */
      alsoIn: string[];
      box: "node";
      /**
       * The node id.
       */
      id: string;
      /**
       * Type or callable.
       */
      kind: NodeKind;
      /**
       * Its label.
       */
      label: string;
      /**
       * What the language pack calls it, such as `class` or `method`.
       */
      packKind: string;
      /**
       * The path it is shown at.
       */
      path: string;
      /**
       * Which list it is in.
       */
      presence: Presence;
      /**
       * What it is ordered by: itself and every definition under it, the larger of the two
       * lists'.
       */
      size: number;
    }
  | {
      box: "file";
      /**
       * How many callables it declares outside any type.
       */
      callables: number;
      /**
       * The file, repository-relative.
       */
      id: string;
      /**
       * Its name.
       */
      label: string;
      /**
       * Which list it is in.
       */
      presence: Presence;
      /**
       * What it is ordered by: those callables and every definition under them, the larger
       * of the two lists'.
       */
      size: number;
    };
/**
 * A type or something that can be called.
 */
export type NodeKind = "type" | "callable";
/**
 * Which screen [`Query::more`] pages through.
 */
export type ScreenRef =
  | {
      screen: "level1";
    }
  | {
      /**
       * The container's id, or [`UNASSIGNED`].
       */
      container: string;
      /**
       * The group's id.
       */
      dir: string | null;
      screen: "group";
    }
  | {
      /**
       * The node id.
       */
      id: string;
      screen: "members";
    };
/**
 * The six flow types.
 */
export type FlowType = "user_journey" | "api" | "event" | "cron" | "state_machine" | "infra_crosscutting";
/**
 * What a flow step's end is.
 */
export type EndStatus = "exists" | "system" | "missing";
/**
 * Which list of a ticket's plan an entry is in.
 */
export type Change = "add" | "modify" | "remove";
/**
 * Where an entry of a ticket's plan (a node or a flow) stands.
 */
export type PlanStatus = "exists" | "planned" | "missing";

/**
 * The body of every answer that is an error.
 */
export interface ErrorAnswer {
  /**
   * What went wrong.
   */
  error: ApiError;
}
/**
 * Why a request got no answer, and a sentence about it. The sentence names no path outside the
 * repository.
 */
export interface ApiError {
  /**
   * The reason.
   */
  code: ErrorCode;
  /**
   * The sentence.
   */
  message: string;
}
/**
 * What the server is doing. The page asks again for what it shows when `session` or a `revision`
 * is not what it was.
 */
export interface Status {
  /**
   * The index.
   */
  index: IndexState;
  /**
   * The branches and tags.
   */
  refs: RefsStatus;
  /**
   * Another one with every start of the server.
   */
  session: string;
  /**
   * The other refs that were asked for.
   */
  sources: SourceStatus[];
  /**
   * Whether changes have been waiting for a while because git holds its lock.
   */
  waitingForGit: boolean;
  /**
   * Whether changed files are noticed.
   */
  watching: Watching;
  /**
   * The working tree.
   */
  worktree: WorktreeStatus;
}
/**
 * How far the branches and tags are.
 */
export interface RefsStatus {
  /**
   * One more each time that a branch, a tag or `HEAD` changed.
   */
  revision: number;
  /**
   * Where they stand.
   */
  state: RefsState;
}
/**
 * A ref that was asked for.
 */
export interface SourceStatus {
  /**
   * The commit it was indexed at; `None` before that.
   */
  commit: string | null;
  /**
   * Its full name, such as `refs/heads/main`.
   */
  name: string;
  /**
   * How far it is.
   */
  state: ListState;
}
/**
 * How far the working tree is.
 */
export interface WorktreeStatus {
  /**
   * One more each time that its files changed.
   */
  revision: number;
  /**
   * Where it stands. What was indexed before still answers in every state.
   */
  state: ListState;
  /**
   * Files that could not be read; `None` when all could.
   */
  unreadable: Unreadable | null;
}
/**
 * Files that could not be read.
 */
export interface Unreadable {
  /**
   * How many.
   */
  count: number;
  /**
   * The first of them, repository-relative.
   */
  first: string;
}
/**
 * The repository's branches and tags, and what `HEAD` is.
 */
export interface RefList {
  /**
   * What is checked out.
   */
  head: HeadRef;
  /**
   * Local branches by name, at most [`MAX_REFS`].
   */
  local: CappedGitRef;
  /**
   * Remote-tracking branches by name, at most [`MAX_REFS`]. A remote's `HEAD` is one of them.
   */
  remote: CappedGitRef;
  /**
   * Refs left out because they lead to no commit, cannot be read, or have a name that is not UTF-8
   * or too long to ask for.
   */
  skipped: number;
  /**
   * Tags by name, at most [`MAX_REFS`].
   */
  tags: CappedGitRef;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedGitRef {
  /**
   * The first items, at most the bound.
   */
  items: GitRef[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * One branch or tag.
 */
export interface GitRef {
  /**
   * The commit it leads to.
   */
  commit: string;
  /**
   * The full name, such as `refs/heads/main`. Ask with this one: a branch and a tag can share a
   * short name.
   */
  name: string;
  /**
   * The name to show, such as `main` or `origin/main`.
   */
  shortName: string;
}
/**
 * Levels 0 and 1.
 */
export interface Level1 {
  /**
   * Level 0: people and roles.
   */
  actors: CappedSystemEntry;
  /**
   * How much changed in all, as [`Diff::summary`] says it; as for [`ContainerBox::changes`].
   * It can say more than the boxes do: flows are in none, and a changed file that no
   * container claims and that could not be indexed is on none when no other file is
   * unclaimed, since there is no Unassigned box then.
   */
  changes?: DiffSummary | null;
  /**
   * The container boxes in the one order (see the module docs), at most [`MAX_BOXES`]; the
   * Unassigned box is always among them when it holds files.
   */
  containers: ContainerBox[];
  /**
   * The relations `system.json` declares.
   */
  edges: CappedSystemEdge;
  /**
   * Level 0: third-party systems.
   */
  external: CappedSystemEntry;
  /**
   * Databases, caches, queues and the like.
   */
  infra: CappedInfra;
  /**
   * What folded past the cap.
   */
  more: More | null;
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshots: Snapshots;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedSystemEntry {
  /**
   * The first items, at most the bound.
   */
  items: SystemEntry[];
  /**
   * How many there were in all.
   */
  total: number;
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
 * How much changed, in all.
 */
export interface DiffSummary {
  /**
   * The annotations in [`Diff::annotations`]. One that marks a definition as changed counts
   * in `nodes` too.
   */
  annotations: DeclaredCounts;
  /**
   * The files in [`Diff::files`]. More than none, with nothing in `nodes`, means that no
   * difference was found in a definition, not that the change is harmless: it may be an import,
   * say.
   */
  files: FileCounts;
  /**
   * The steps of those flows. A new flow's steps are all added.
   */
  flowSteps: StepCounts;
  /**
   * The flows in [`Diff::flows`].
   */
  flows: DeclaredCounts;
  /**
   * Definitions.
   */
  nodes: ChangeCounts;
  /**
   * The entries of `system.json` in [`Diff::system`].
   */
  system: DeclaredCounts;
}
/**
 * How many annotations, flows or `system.json` entries changed, by [`DeclaredChange`].
 */
export interface DeclaredCounts {
  /**
   * Added.
   */
  added: number;
  /**
   * Only bookkeeping differs.
   */
  bookkeeping: number;
  /**
   * Modified.
   */
  modified: number;
  /**
   * Not comparable.
   */
  notComparable: number;
  /**
   * Removed.
   */
  removed: number;
}
/**
 * How many files changed.
 */
export interface FileCounts {
  /**
   * Added.
   */
  added: number;
  /**
   * Modified.
   */
  modified: number;
  /**
   * How many of all these could not be fully compared.
   */
  notComparable: number;
  /**
   * Removed.
   */
  removed: number;
}
/**
 * How many flow steps changed, by [`StepChange`]. Those of a flow that cannot be compared are not
 * known.
 */
export interface StepCounts {
  /**
   * Added.
   */
  added: number;
  /**
   * Modified.
   */
  modified: number;
  /**
   * Removed.
   */
  removed: number;
}
/**
 * How many definitions changed, by [`NodeChange`].
 */
export interface ChangeCounts {
  /**
   * Added.
   */
  added: number;
  /**
   * Modified.
   */
  modified: number;
  /**
   * Not comparable.
   */
  notComparable: number;
  /**
   * Removed.
   */
  removed: number;
  /**
   * Renamed or moved. Under another id, the body or signature may have changed too, which
   * `modified` does not count: see [`NodeDiff::fields`].
   */
  renamed: number;
}
/**
 * One container on Level 1, or the Unassigned box.
 */
export interface ContainerBox {
  /**
   * Callables in those files.
   */
  callables: number;
  /**
   * What changed in it, all zero when nothing did. Left out of the JSON when it was not
   * worked out: only [`Query::level1_with_changes`] does that.
   */
  changes?: BoxChanges | null;
  /**
   * Files it claims.
   */
  files: number;
  /**
   * The container's id, or [`UNASSIGNED`].
   */
  id: string;
  /**
   * What it is, as `system.json` says.
   */
  kind: string | null;
  /**
   * Its label.
   */
  label: string;
  /**
   * Which list it is in.
   */
  presence: Presence;
  /**
   * Types in those files.
   */
  types: number;
  /**
   * Whether this is the box for code no container claims.
   */
  unassigned: boolean;
}
/**
 * What changed in one container, or in all the folded ones together.
 */
export interface BoxChanges {
  /**
   * Whether anything in it is known to have changed: what cannot be compared does not count.
   */
  containsChanges: boolean;
  /**
   * What happened to the container's own entry in `system.json`. Always `None` on the
   * Unassigned box and on the folded ones together.
   */
  entry: DeclaredChange | null;
  /**
   * The changed files in it, those that show no changed definition included.
   */
  files: FileCounts;
  /**
   * The changed definitions in it. One that moved between two containers counts in both, and
   * so twice in [`More`](super::super::More) when both are folded.
   */
  nodes: ChangeCounts;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedSystemEdge {
  /**
   * The first items, at most the bound.
   */
  items: SystemEdge[];
  /**
   * How many there were in all.
   */
  total: number;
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
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedInfra {
  /**
   * The first items, at most the bound.
   */
  items: Infra[];
  /**
   * How many there were in all.
   */
  total: number;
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
 * The boxes folded past the cap, with their totals.
 */
export interface More {
  /**
   * How many boxes folded.
   */
  boxes: number;
  /**
   * Their callables.
   */
  callables: number;
  /**
   * What changed in them, added up; as for [`ContainerBox::changes`]. On Level 1 only.
   */
  changes?: BoxChanges | null;
  /**
   * Their files (on a group or type screen: the files of folded groups, and one for each
   * folded file box).
   */
  files: number;
  /**
   * Their types.
   */
  types: number;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedProblem {
  /**
   * The first items, at most the bound.
   */
  items: Problem[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * The snapshots a screen answers from: the list compared, and the base list when one was
 * given (decision log O4).
 */
export interface Snapshots {
  /**
   * The base list, if one was given.
   */
  base: Snapshot | null;
  /**
   * The list asked about.
   */
  compare: Snapshot;
}
/**
 * Which index generation and list an answer comes from, and which `system.json` its
 * containers were read from. Sent back to [`Query::more`], which answers
 * [`QueryError::Stale`] when it no longer describes the list.
 */
export interface Snapshot {
  /**
   * The commit the list was indexed from; `None` for the working tree.
   */
  commit: string | null;
  /**
   * The index generation. A version means something only within one generation.
   */
  generation: number;
  /**
   * The list's name, such as `refs/heads/main`.
   */
  list: string;
  /**
   * A digest of the `system.json` the containers were read from (xxh3-64 of what was used,
   * in hex): a working tree's file can change while its list stays the same.
   */
  systemDigest: string;
  /**
   * The list's version.
   */
  version: number;
}
/**
 * One container's screen, or one directory group's.
 */
export interface GroupScreen {
  /**
   * The annotations of the node boxes shown, by node id.
   */
  annotations: {
    [k: string]: Annotation;
  };
  /**
   * Child groups, types of the files directly in the directory, and one file box per file
   * with top-level callables, in the one order; at most [`MAX_BOXES`].
   */
  boxes: ScreenBox[];
  /**
   * The container's id, or [`UNASSIGNED`].
   */
  container: string;
  /**
   * The breadcrumbs: the container, then each screen from its top down to this one.
   */
  crumbs: Crumb[];
  /**
   * The group's directory, repository-relative (`""` for the repository root, and for a
   * container that claims no files).
   */
  id: string;
  /**
   * What folded past the cap; page through it with [`Query::more`].
   */
  more: More | null;
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshots: Snapshots;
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
 * One step of a group screen's breadcrumbs.
 */
export interface Crumb {
  /**
   * The first crumb: the container's label. Each one after it: the screen's directory
   * relative to the one before (the first of these from the repository root), so the group
   * id of crumb `n` is the non-empty labels of crumbs 1 to `n` joined with `/`.
   */
  label: string;
}
/**
 * One definition's screen: what is declared directly under it.
 */
export interface MembersScreen {
  /**
   * Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
   */
  alsoIn: string[];
  /**
   * The annotations of the definition and of the boxes shown, by node id.
   */
  annotations: {
    [k: string]: Annotation;
  };
  /**
   * Its nested types, local classes and callables, in the one order; at most
   * [`MAX_BOXES`].
   */
  boxes: ScreenBox[];
  /**
   * The container of that path; `None` when no container claims it.
   */
  container: string | null;
  /**
   * The node id.
   */
  id: string;
  /**
   * Type or callable.
   */
  kind: NodeKind;
  /**
   * Its label.
   */
  label: string;
  /**
   * What folded past the cap; page through it with [`Query::more`].
   */
  more: More | null;
  /**
   * What the language pack calls it.
   */
  packKind: string;
  /**
   * The first in path order of the paths looked up for it (as for [`StepEnd::path`]); its
   * members are read from the file there.
   */
  path: string;
  /**
   * Which list it is in.
   */
  presence: Presence;
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshots: Snapshots;
}
/**
 * Boxes that folded past a screen's cap, [`PAGE_BOXES`] at a time, in the screen's order.
 */
export interface Page {
  /**
   * The annotations of the node boxes on the page, by node id.
   */
  annotations: {
    [k: string]: Annotation;
  };
  /**
   * The boxes, at most [`PAGE_BOXES`].
   */
  boxes: ScreenBox[];
  /**
   * The position of the first box among the folded ones, from 0.
   */
  offset: number;
  /**
   * The screen.
   */
  screen: ScreenRef;
  /**
   * Where the answer comes from: the snapshots it was asked at.
   */
  snapshots: Snapshots;
  /**
   * How many boxes folded in all.
   */
  total: number;
}
/**
 * One flow.
 */
export interface FlowSlice {
  /**
   * The annotations of the step ends shown, by node id; a node with none is left out.
   */
  annotations: {
    [k: string]: Annotation;
  };
  /**
   * The file that declares it.
   */
  file: string;
  /**
   * Which of the six flow types.
   */
  flowType: FlowType;
  /**
   * The flow id.
   */
  id: string;
  /**
   * Its label.
   */
  label: string | null;
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshot: Snapshot;
  /**
   * The steps in order, at most [`MAX_ITEMS`].
   */
  steps: CappedFlowStep;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedFlowStep {
  /**
   * The first items, at most the bound.
   */
  items: FlowStep[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * One step of a flow.
 */
export interface FlowStep {
  /**
   * Where it starts.
   */
  from: StepEnd;
  /**
   * What passes between them.
   */
  label: string | null;
  /**
   * Where it goes.
   */
  to: StepEnd;
}
/**
 * One end of a flow step.
 */
export interface StepEnd {
  /**
   * Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
   */
  alsoIn: string[];
  /**
   * The container of that path; `None` when no container claims it.
   */
  container: string | null;
  /**
   * The node id.
   */
  id: string;
  /**
   * For generated code, the first in path order of the paths looked up for it (see the
   * module's Bounds): for a node in more than 16 stored files, which paths those are depends
   * on the order the files were stored in.
   */
  path: string | null;
  /**
   * Tickets that plan to add it, sorted; at most [`MAX_PLANNED_BY`].
   */
  plannedBy: CappedString;
  /**
   * What it is.
   */
  status: EndStatus;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedString {
  /**
   * The first items, at most the bound.
   */
  items: string[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * One ticket's nodes.
 */
export interface TicketNodes {
  /**
   * The plan's flows, in the same order; at most [`MAX_ITEMS`].
   */
  flows: CappedPlannedFlow;
  /**
   * The ticket key.
   */
  id: string;
  /**
   * The plan's nodes: add, then modify, then remove, each as written; at most
   * [`MAX_ITEMS`].
   */
  nodes: CappedPlannedNode;
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshot: Snapshot;
  /**
   * The tracker's status, as copied into the record.
   */
  status: string | null;
  /**
   * Its title.
   */
  title: string;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedPlannedFlow {
  /**
   * The first items, at most the bound.
   */
  items: PlannedFlow[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * One flow of a ticket's plan.
 */
export interface PlannedFlow {
  /**
   * Which list it is in.
   */
  change: Change;
  /**
   * The flow id.
   */
  id: string;
  /**
   * Exists, Planned (to add and not there) or Missing, by the node rule.
   */
  status: PlanStatus;
}
/**
 * A list cut at a bound: the first items, and how many there were.
 */
export interface CappedPlannedNode {
  /**
   * The first items, at most the bound.
   */
  items: PlannedNode[];
  /**
   * How many there were in all.
   */
  total: number;
}
/**
 * One node of a ticket's plan.
 */
export interface PlannedNode {
  /**
   * Which list it is in.
   */
  change: Change;
  /**
   * The container of that path.
   */
  container: string | null;
  /**
   * The node id.
   */
  id: string;
  /**
   * The first in path order of the paths looked up for it; as for [`StepEnd::path`], for a
   * node in more than 16 stored files it depends on the order the files were stored in.
   */
  path: string | null;
  /**
   * Exists, Planned (to add and not there) or Missing.
   */
  status: PlanStatus;
}
/**
 * What a search found: at most 50 hits, sorted by id (decision log O9g).
 */
export interface SearchResults {
  /**
   * The annotations of the hits, by node id; a node with none is left out.
   */
  annotations: {
    [k: string]: Annotation;
  };
  /**
   * The hits.
   */
  hits: Hit[];
  /**
   * What could not be used as written.
   */
  problems: CappedProblem;
  /**
   * Where the answer comes from.
   */
  snapshot: Snapshot;
}
/**
 * One search hit.
 */
export interface Hit {
  /**
   * Other containers ([`UNASSIGNED`] for unclaimed code) where the same node is also held.
   */
  alsoIn: string[];
  /**
   * The container of that path; `None` when no container claims it.
   */
  container: string | null;
  /**
   * The node id.
   */
  id: string;
  /**
   * Type or callable.
   */
  kind: NodeKind;
  /**
   * Its label.
   */
  label: string;
  /**
   * The first path, in path order, that holds the stored file the hit was found in.
   */
  path: string;
}
