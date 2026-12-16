// Mockup-only shapes for what the canvas will get from the server: graph nodes and edges with
// their diff status, and plan-vs-PR findings. They are stand-ins until the API payload types
// land; nothing outside src/mockups may import them.

import type { DiffStatus } from "../design/shade";

export type NodeKind =
  | "actor"
  | "external"
  | "system"
  | "container"
  | "infra"
  | "package"
  | "class"
  | "method";

export interface MockNode {
  /** Node ID in the page 02 scheme, such as `java:com.acme.articles.ArticleService`. */
  id: string;
  label: string;
  kind: NodeKind;
  /** Diff status between the base and compare refs. */
  diff: DiffStatus;
  /** For a renamed node, the ID it had at the base ref. */
  renamedFrom?: string;
  /** In a ticket's plan but not in the code at the compare ref. */
  planned?: boolean;
  /** Number of changed descendants, for the "contains changes" badge. */
  childChanges?: number;
  /** Frame this node sits in (a package, a class or a container). */
  parent?: string;
  x: number;
  y: number;
  /** Frames only. */
  width?: number;
  height?: number;
  file?: string;
  lines?: [number, number];
  tests?: string[];
}

export type EdgeKind = "calls" | "imports" | "uses" | "reads" | "writes" | "contains";

export interface MockEdge {
  id: string;
  from: string;
  to: string;
  kind: EdgeKind;
  /** `guessed` call edges are drawn dashed and can be hidden. */
  confidence: "resolved" | "guessed";
  diff: DiffStatus;
  label?: string;
}

export type FindingKind =
  | "planned-not-built"
  | "built-not-planned"
  | "broken-flow-step"
  | "orphaned-meaning"
  | "unassigned-code";

export interface MockFinding {
  kind: FindingKind;
  /** In `strict` mode every finding blocks except unassigned code and built-not-planned. */
  severity: "blocks" | "warns";
  node: string;
  text: string;
}

export interface MockView {
  /** Breadcrumb trail, outermost first. */
  path: { label: string; level: number }[];
  level: 0 | 1 | 2 | 3;
  nodes: MockNode[];
  edges: MockEdge[];
}
