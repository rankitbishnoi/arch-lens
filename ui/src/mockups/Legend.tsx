import type { ReactNode } from "react";

import { DIFF_STATUSES, DIFF_CUES, OVERLAY_CUES, type DiffStatus } from "../design/shade";
import { EdgeGlyph, NodeCard, edgeStroke } from "./NodeCard";

function Section({ title, note, children }: { title: string; note?: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3">
      <div>
        <h2 className="text-lg font-semibold">{title}</h2>
        {note && <p className="text-sm text-fg-muted">{note}</p>}
      </div>
      <div className="flex flex-wrap items-start gap-8">{children}</div>
    </section>
  );
}

function Cell({ caption, children, width = 13 }: { caption: string; children: ReactNode; width?: number }) {
  return (
    <figure className="flex flex-col gap-3" style={{ width: `${width}rem` }}>
      <div className="h-15">{children}</div>
      <figcaption className="text-xs text-fg-muted">{caption}</figcaption>
    </figure>
  );
}

function EdgeSample({
  caption,
  diff = "existing",
  guessed = false,
  flow = false,
  text,
}: {
  caption: string;
  diff?: DiffStatus;
  guessed?: boolean;
  flow?: boolean;
  text?: string;
}) {
  return (
    <figure className="flex w-52 flex-col gap-2">
      <div className="relative flex h-10 items-center">
        <svg className="absolute inset-0 h-full w-full" aria-hidden>
          <line x1="4" y1="20" x2="204" y2="20" style={edgeStroke({ diff, guessed, diffOn: true, flow })} />
        </svg>
        <div className="relative mx-auto flex items-center gap-1">
          {diff !== "existing" && <EdgeGlyph diff={diff} />}
          {text && (
            <span
              className={`rounded-sm px-1 text-xs ${flow ? "bg-flow font-semibold text-surface" : "bg-canvas text-fg-muted"}`}
            >
              {text}
            </span>
          )}
        </div>
      </div>
      <figcaption className="text-xs text-fg-muted">{caption}</figcaption>
    </figure>
  );
}

/** Every state and cue on one board: the screen each colour-vision screenshot covers. */
export function Legend({ showGuessed }: { showGuessed: boolean }) {
  return (
    <div className="flex flex-col gap-10 p-8">
      <Section
        title="1 · Colour only"
        note="The five diff colours with every other cue removed, to judge colour alone. Left to right: existing, added, modified, removed, renamed."
      >
        <div data-swatch-row className="flex gap-8">
          {DIFF_STATUSES.map((s) => (
            <div key={s} data-swatch={s} className="h-15 w-36">
              <NodeCard label="Node" kind="method" diff={s} diffOn cues={false} />
            </div>
          ))}
        </div>
      </Section>

      <Section title="2 · Diff status" note="Colour plus a glyph; removed is struck through; renamed names what it was.">
        {DIFF_STATUSES.map((s) => (
          <Cell key={s} caption={`${s}: ${DIFF_CUES[s].glyph || "no glyph"}, ${DIFF_CUES[s].words}`}>
            <NodeCard
              label={s === "renamed" ? "summarize(Article)" : "fetchArticle(String)"}
              kind="method"
              diff={s}
              diffOn
              renamedFrom={s === "renamed" ? "digest(Article)" : undefined}
            />
          </Cell>
        ))}
      </Section>

      <Section title="3 · Overlays" note="Never on the diff badge. Overlays that can apply together use different channels, so they stack.">
        <Cell caption={`ticket: ${OVERLAY_CUES.ticket.cue}`}>
          <NodeCard label="fetchArticle(String)" kind="method" diff="modified" diffOn overlays={["ticket"]} ticketKey="XAP-34" />
        </Cell>
        <Cell caption={`selected: ${OVERLAY_CUES.selected.cue}`}>
          <NodeCard label="fetchArticle(String)" kind="method" diff="existing" diffOn overlays={["selected"]} />
        </Cell>
        <Cell caption={`flow step: ${OVERLAY_CUES.inFlow.cue}`}>
          <NodeCard label="fetchArticle(String)" kind="method" diff="existing" diffOn overlays={["inFlow"]} step={2} />
        </Cell>
        <Cell caption={`dimmed: outside the ticket or flow`}>
          <NodeCard label="listLatest(int)" kind="method" diff="existing" diffOn overlays={["dimmed"]} />
        </Cell>
        <Cell caption={`planned, not built: ${OVERLAY_CUES.planned.cue}`}>
          <NodeCard label="ArticleCache#get(String)" kind="method" diff="added" diffOn overlays={["planned"]} />
        </Cell>
        <Cell caption={`flow step to a missing node: ${OVERLAY_CUES.missing.cue}`}>
          <NodeCard label="ArticleCache#get(String)" kind="method" diff="existing" diffOn overlays={["missing"]} />
        </Cell>
        <Cell caption={`contains changes: ${OVERLAY_CUES.containsChanges.cue}`}>
          <NodeCard label="ArticleService" kind="class" diff="modified" diffOn childChanges={4} />
        </Cell>
        <Cell caption="stacked: modified, in ticket XAP-34, selected, flow step 2, contains changes" width={16}>
          <NodeCard
            label="fetchArticle(String)"
            kind="method"
            diff="modified"
            diffOn
            overlays={["ticket", "selected", "inFlow"]}
            ticketKey="XAP-34"
            step={2}
            childChanges={1}
          />
        </Cell>
        <Cell caption="keyboard focus: Tab to this node (outline outside the ticket ring)">
          <NodeCard label="getById(String)" kind="method" diff="added" diffOn overlays={["ticket"]} ticketKey="XAP-34" onClick={() => {}} />
        </Cell>
      </Section>

      <Section
        title="4 · Edges"
        note={`Resolved calls are solid, guessed calls dashed. Guessed edges are ${showGuessed ? "shown" : "hidden"} on the canvas (toolbar toggle).`}
      >
        <EdgeSample caption="resolved call" />
        <EdgeSample caption="guessed call (dashed, can be hidden)" guessed />
        <EdgeSample caption="added edge" diff="added" />
        <EdgeSample caption="modified edge" diff="modified" />
        <EdgeSample caption="removed edge" diff="removed" />
        <EdgeSample caption="guessed and added" diff="added" guessed />
        <EdgeSample caption="flow step 2" flow text="2 articleId" />
      </Section>

      <Section title="5 · Findings" note="Severity has an icon and a word, not only a hue.">
        <FindingChip severity="blocks" text="Planned, not built" />
        <FindingChip severity="warns" text="Built, not planned" />
      </Section>
    </div>
  );
}

export function FindingChip({ severity, text }: { severity: "blocks" | "warns"; text: string }) {
  const block = severity === "blocks";
  return (
    <span
      className={`inline-flex items-center gap-2 rounded-sm border px-2 py-1 text-sm ${block ? "border-finding-block text-finding-block" : "border-finding-warn text-finding-warn"}`}
    >
      <span
        aria-hidden
        className={`flex size-4 items-center justify-center text-xs font-bold text-surface ${block ? "rounded-sm bg-finding-block" : "rounded-full bg-finding-warn"}`}
      >
        {block ? "×" : "!"}
      </span>
      <span className="font-semibold">{severity}</span>
      <span className="text-fg">{text}</span>
    </span>
  );
}
