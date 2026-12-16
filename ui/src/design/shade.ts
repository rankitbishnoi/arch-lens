// How the canvas tells states apart without relying on colour. Two independent axes:
//
// - A diff status: exactly one per node, edge or flow step, between the base and compare refs.
//   Each status has its own colour (tokens.css, `diff-*`) and its own badge-and-label cue.
// - Overlays: several can apply to one node (modified, in the selected ticket and selected in the
//   inspector at once). Overlays that can apply together use different channels, and none draws on
//   the badge. `planned` and `missing` share the border style: a node is never both. Neither is in
//   the code at the compare ref, so they show a tag and no diff badge.
//
// Hatching is not used here: it is reserved for unmerged changes, which come with epics.
// `shade.check.ts` proves at compile time that no two statuses share a cue and that overlays
// keep to their own channels.

export const DIFF_STATUSES = ["existing", "added", "modified", "removed", "renamed"] as const;
export type DiffStatus = (typeof DIFF_STATUSES)[number];

/** The glyphs match the summary bar: `+4 nodes, ~2 modified, -1 removed, ↔1 renamed`. */
export type Glyph = "" | "+" | "~" | "-" | "↔";

/** How the label is drawn: as is, struck through, or with the name it had before. */
export type LabelCue = "plain" | "struck" | "partner";

export interface DiffCue {
  /** Shown in a badge at the node's top left, and at the middle of an edge. */
  readonly glyph: Glyph;
  readonly label: LabelCue;
  /** Border width in pixels. */
  readonly border: 1 | 2;
  /** Read out by screen readers and shown in the inspector. */
  readonly words: string;
}

export const DIFF_CUES = {
  existing: { glyph: "", label: "plain", border: 1, words: "unchanged" },
  added: { glyph: "+", label: "plain", border: 2, words: "added" },
  modified: { glyph: "~", label: "plain", border: 2, words: "modified" },
  removed: { glyph: "-", label: "struck", border: 2, words: "removed" },
  renamed: { glyph: "↔", label: "partner", border: 2, words: "renamed or moved" },
} as const satisfies Record<DiffStatus, DiffCue>;

export const OVERLAYS = [
  "ticket",
  "selected",
  "inFlow",
  "dimmed",
  "planned",
  "missing",
  "containsChanges",
] as const;
export type Overlay = (typeof OVERLAYS)[number];

/** Where a cue is drawn. `badge` belongs to the diff status. */
export type Channel =
  | "badge"
  | "outerRing"
  | "innerRing"
  | "cornerBadge"
  | "opacity"
  | "borderStyle"
  | "parentBadge";

export interface OverlayCue {
  readonly channel: Channel;
  /** What is drawn on that channel. */
  readonly cue: string;
  readonly words: string;
}

export const OVERLAY_CUES = {
  ticket: { channel: "outerRing", cue: "ring 3px offset 3px, key chip", words: "in the selected ticket" },
  selected: { channel: "innerRing", cue: "inset ring 2px, raised", words: "selected" },
  inFlow: { channel: "cornerBadge", cue: "numbered step", words: "step in the selected flow" },
  dimmed: { channel: "opacity", cue: "dim", words: "outside the selection" },
  planned: { channel: "borderStyle", cue: "dotted, planned tag", words: "planned, not built" },
  missing: { channel: "borderStyle", cue: "dashed, \"? missing\" tag", words: "missing node" },
  containsChanges: { channel: "parentBadge", cue: "count dot", words: "contains changes" },
} as const satisfies Record<Overlay, OverlayCue>;
