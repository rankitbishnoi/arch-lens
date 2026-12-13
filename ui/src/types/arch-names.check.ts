// Compile-time guard for the generated types in ./arch: each schema enum is exported under its
// schema name (the imports fail if one is missing), each field's values match its named type
// (the aliases fail if they differ), and `ChangeSet` is emitted once (no `ChangeSet1`). Checked
// by `tsc --noEmit`; nothing imports this file, so it is not bundled.

import type * as Arch from "./arch";
import type {
  Approval,
  ApprovalStatus,
  ChangeSet,
  ConfigFile,
  Coverage,
  CoverageFormat,
  Flow,
  FlowType,
  Plan,
  Relation,
  Strictness,
  SystemEdge,
  TicketKind,
  TicketRecord,
} from "./arch";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Expect<T extends true> = T;

export type StrictnessFieldMatchesStrictness = Expect<
  Equal<ConfigFile["strictness"], Strictness | undefined>
>;
export type FormatFieldMatchesCoverageFormat = Expect<Equal<Coverage["format"], CoverageFormat>>;
export type RelationFieldMatchesRelation = Expect<Equal<SystemEdge["relation"], Relation>>;
export type StatusFieldMatchesApprovalStatus = Expect<Equal<Approval["status"], ApprovalStatus>>;
export type TypeFieldMatchesFlowType = Expect<Equal<Flow["type"], FlowType>>;
export type KindFieldMatchesTicketKind = Expect<Equal<TicketRecord["kind"], TicketKind>>;
export type NodesFieldMatchesChangeSet = Expect<Equal<Plan["nodes"], ChangeSet | undefined>>;
export type FlowsFieldMatchesChangeSet = Expect<Equal<Plan["flows"], ChangeSet | undefined>>;
// @ts-expect-error -- ChangeSet is emitted once; a second copy named ChangeSet1 makes this resolve.
export type NoSecondChangeSet = Arch.ChangeSet1;
