import type { CSSProperties } from "react";

import { DIFF_CUES, OVERLAY_CUES, type DiffStatus, type Overlay } from "../design/shade";
import type { NodeKind } from "./types";

// Literal class names, so Tailwind sees each one.
const DIFF_CLASSES: Record<DiffStatus, string> = {
  existing: "border-diff-existing bg-diff-existing-fill",
  added: "border-diff-added bg-diff-added-fill",
  modified: "border-diff-modified bg-diff-modified-fill",
  removed: "border-diff-removed bg-diff-removed-fill",
  renamed: "border-diff-renamed bg-diff-renamed-fill",
};

const BADGE_BORDER: Record<DiffStatus, string> = {
  existing: "border-diff-existing",
  added: "border-diff-added",
  modified: "border-diff-modified",
  removed: "border-diff-removed",
  renamed: "border-diff-renamed",
};

const KIND_WORDS: Record<NodeKind, string> = {
  actor: "actor",
  external: "external system",
  system: "system",
  container: "container",
  infra: "infrastructure",
  package: "package",
  class: "class",
  method: "method",
};

export interface NodeCardProps {
  label: string;
  kind: NodeKind;
  diff: DiffStatus;
  overlays?: readonly Overlay[];
  /** Diff shade on: colour, glyph and label cue are drawn. Off: every node looks unchanged. */
  diffOn: boolean;
  /** Draw the glyph and label cues. Off only on the legend's colour-only row. */
  cues?: boolean;
  renamedFrom?: string;
  ticketKey?: string;
  step?: number;
  childChanges?: number;
  frame?: boolean;
  style?: CSSProperties;
  onClick?: () => void;
  onDoubleClick?: () => void;
}

/** One node on the canvas or the legend: the shape every canvas state is drawn with. */
export function NodeCard({
  label,
  kind,
  diff,
  overlays = [],
  diffOn,
  cues = true,
  renamedFrom,
  ticketKey,
  step,
  childChanges,
  frame = false,
  style,
  onClick,
  onDoubleClick,
}: NodeCardProps) {
  const has = (o: Overlay) => overlays.includes(o);
  const status: DiffStatus = diffOn ? diff : "existing";
  const cue = DIFF_CUES[status];
  const planned = has("planned");
  const missing = has("missing");

  const border = missing
    ? "border-2 border-dashed border-diff-removed bg-surface-raised"
    : planned
      ? "border-2 border-dotted border-fg-muted bg-surface-raised"
      : `${cue.border === 2 || !cues ? "border-2" : "border"} ${frame ? "border-solid" : ""} ${DIFF_CLASSES[status]}`;

  const words = [
    label,
    KIND_WORDS[kind],
    diffOn ? cue.words : undefined,
    renamedFrom && status === "renamed" ? `was ${renamedFrom}` : undefined,
    ...overlays.map((o) => {
      if (o === "ticket" && ticketKey) return `in ticket ${ticketKey}`;
      if (o === "inFlow" && step !== undefined) return `step ${step} in the selected flow`;
      if (o === "containsChanges") return undefined;
      return OVERLAY_CUES[o].words;
    }),
    childChanges && diffOn ? `contains ${childChanges} changes` : undefined,
  ]
    .filter(Boolean)
    .join(", ");

  return (
    <div
      role={onClick ? "button" : "img"}
      tabIndex={onClick ? 0 : undefined}
      aria-label={words}
      title={words}
      data-diff={status}
      data-overlays={overlays.join(" ")}
      className={`relative h-full w-full rounded-md focus-visible:outline-2 focus-visible:outline-offset-8 focus-visible:outline-focus`}
      style={style}
      onClick={onClick}
      onDoubleClick={onDoubleClick}
      onKeyDown={(e) => {
        if (e.key === "Enter") onDoubleClick?.();
        if (e.key === " ") {
          // Space would also scroll the page and arm the canvas pan key.
          e.preventDefault();
          e.stopPropagation();
          onClick?.();
        }
      }}
    >
      <div
        className={[
          "relative flex h-full w-full flex-col justify-center rounded-md px-3 py-2 text-fg",
          frame ? "justify-start bg-surface-sunken/60" : "",
          border,
          has("dimmed") ? "opacity-dim" : "",
          has("ticket") ? "outline-3 outline-offset-3 outline-ticket-ring" : "",
          has("selected") ? "inset-ring-2 inset-ring-selected-ring shadow-lg" : "",
        ].join(" ")}
      >
        {cues && cue.glyph && !planned && !missing && (
          <span
            aria-hidden
            className={`absolute -top-3 -left-3 flex size-6 items-center justify-center rounded-full border-2 bg-surface-raised font-mono text-sm font-bold text-fg ${BADGE_BORDER[status]}`}
          >
            {cue.glyph}
          </span>
        )}
        {ticketKey && has("ticket") && (
          <span className="absolute -top-3 left-5 rounded-sm bg-ticket-ring px-1.5 font-mono text-xs font-semibold text-surface">
            {ticketKey}
          </span>
        )}
        {step !== undefined && (
          <span
            aria-hidden
            className="absolute -top-3 -right-3 flex size-6 items-center justify-center rounded-full bg-flow text-xs font-bold text-surface"
          >
            {step}
          </span>
        )}
        {childChanges !== undefined && childChanges > 0 && diffOn && (
          <span className="absolute -right-2 -bottom-2 flex items-center gap-1 rounded-full bg-fg px-1.5 text-xs font-semibold text-surface">
            <span aria-hidden className="size-1.5 rounded-full bg-surface" />
            {childChanges}
          </span>
        )}
        <div className="flex items-center gap-2">
          <span
            className={`truncate font-mono text-sm ${cues && cue.label === "struck" && !planned ? "line-through" : ""} ${frame ? "font-semibold" : ""}`}
          >
            {label}
          </span>
          {(planned || missing) && (
            <span className="shrink-0 rounded-sm border border-fg-muted px-1 text-xs whitespace-nowrap text-fg-muted">
              {missing ? "? missing" : "planned"}
            </span>
          )}
        </div>
        <span className="truncate text-xs text-fg-muted">
          {cues && cue.label === "partner" && renamedFrom ? `was ${renamedFrom}` : KIND_WORDS[kind]}
        </span>
      </div>
    </div>
  );
}

/** Stroke for an edge: guessed calls are dashed, flow steps thick, diff edges take their hue. */
export function edgeStroke(opts: {
  diff: DiffStatus;
  guessed: boolean;
  diffOn: boolean;
  flow?: boolean;
  dimmed?: boolean;
}): CSSProperties {
  const status = opts.diffOn ? opts.diff : "existing";
  const colour = opts.flow
    ? "var(--al-flow)"
    : status === "existing"
      ? opts.guessed
        ? "var(--al-edge-guessed)"
        : "var(--al-edge)"
      : `var(--al-diff-${status})`;
  return {
    stroke: colour,
    strokeWidth: opts.flow ? 3 : status === "existing" ? 1.5 : 2.5,
    strokeDasharray: opts.guessed ? "6 4" : undefined,
    opacity: opts.dimmed ? "var(--al-dim)" : undefined,
  };
}

/** The glyph shown at the middle of a changed edge or flow step. */
export function EdgeGlyph({ diff }: { diff: DiffStatus }) {
  const glyph = DIFF_CUES[diff].glyph;
  if (!glyph) return null;
  return (
    <span
      role="img"
      aria-label={DIFF_CUES[diff].words}
      className={`flex size-5 items-center justify-center rounded-full border-2 bg-surface-raised font-mono text-xs font-bold text-fg ${BADGE_BORDER[diff]}`}
    >
      {glyph}
    </span>
  );
}
