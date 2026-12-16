import { useEffect, useMemo, useState } from "react";

import { DIFF_CUES, type Overlay } from "../design/shade";
import type { FlowType } from "../types/arch";
import { Canvas, type CanvasEdge, type CanvasNode } from "./Canvas";
import {
  ID,
  drillTargets,
  findings,
  flowContext,
  flowView,
  flows,
  levels,
  missingNodes,
  ticketActual,
  tickets,
} from "./fixture";
import { FindingChip, Legend } from "./Legend";
import { Tokens } from "./Tokens";
import { VIEWS, applyTheme, href, readAddress, type Address, type Theme, type View } from "./query";
import type { MockNode, MockView } from "./types";

interface State {
  level: 0 | 1 | 2 | 3;
  diffOn: boolean;
  diffOnly: boolean;
  ticket?: string;
  flow?: string;
  selected?: string;
  showGuessed: boolean;
}

const PRESETS: Record<View, State> = {
  legend: { level: 3, diffOn: true, diffOnly: false, showGuessed: true },
  tokens: { level: 3, diffOn: true, diffOnly: false, showGuessed: true },
  l0: { level: 0, diffOn: false, diffOnly: false, showGuessed: true },
  l1: { level: 1, diffOn: false, diffOnly: false, showGuessed: true },
  l2: { level: 2, diffOn: false, diffOnly: false, showGuessed: true },
  l3: { level: 3, diffOn: false, diffOnly: false, showGuessed: true },
  diff: { level: 3, diffOn: true, diffOnly: false, showGuessed: true },
  ticket: { level: 3, diffOn: true, diffOnly: false, ticket: "XAP-34", showGuessed: true },
  flow: { level: 3, diffOn: true, diffOnly: false, flow: "api:GET:/articles/:id", showGuessed: true },
  inspector: { level: 3, diffOn: true, diffOnly: false, selected: ID.fetchArticle, showGuessed: true },
};

const FLOW_GROUPS: [FlowType, string][] = [
  ["user_journey", "User journeys"],
  ["api", "API"],
  ["event", "Events"],
  ["cron", "Cron"],
  ["state_machine", "State machines"],
  ["infra_crosscutting", "Cross-cutting"],
];

function ticketSet(key: string | undefined): Set<string> {
  if (!key) return new Set();
  const t = tickets.find((x) => x.id === key);
  const plan = t?.plan?.nodes;
  return new Set([
    ...(plan?.add ?? []),
    ...(plan?.modify ?? []),
    ...(plan?.remove ?? []),
    ...(ticketActual[key] ?? []),
  ]);
}

function summary(view: MockView) {
  const count = (d: string) => view.nodes.filter((n) => n.diff === d && !n.planned && n.width === undefined).length;
  return `+${count("added")} nodes, ~${count("modified")} modified, -${count("removed")} removed, ↔${count("renamed")} renamed`;
}

/** Lays out the selected flow: only its nodes, numbered by the first step they appear in. */
function flowCanvas(state: State): { nodes: CanvasNode[]; edges: CanvasEdge[] } {
  const flow = flows.flows.find((f) => f.id === state.flow);
  const steps = flow?.steps ?? [];
  const firstStep = new Map<string, number>();
  steps.forEach((s, i) => {
    if (!firstStep.has(s.to)) firstStep.set(s.to, i + 1);
  });
  const nodes = flowView.nodes.map((mock): CanvasNode => {
    const overlays: Overlay[] = ["inFlow"];
    if (missingNodes.has(mock.id)) overlays.push("missing");
    if (state.selected === mock.id) overlays.push("selected");
    return { mock, hidden: false, overlays, step: firstStep.get(mock.id) };
  });
  for (const mock of flowContext) nodes.push({ mock, hidden: false, overlays: ["dimmed"] });
  const edges = steps.map(
    (s, i): CanvasEdge => ({
      id: `flow-${i}`,
      from: s.from,
      to: s.to,
      hidden: false,
      data: {
        diff: "existing",
        guessed: false,
        diffOn: state.diffOn,
        flow: true,
        text: `${i + 1} ${s.label ?? ""}`,
      },
    }),
  );
  return { nodes, edges };
}

function structureCanvas(state: State): { nodes: CanvasNode[]; edges: CanvasEdge[] } {
  const view = levels[state.level];
  const inTicket = ticketSet(state.ticket);
  const ticketOn = inTicket.size > 0;
  const nodeVisible = (n: MockNode) => {
    if (n.planned) return ticketOn && inTicket.has(n.id);
    if (!state.diffOn && n.diff === "removed") return false;
    if (state.diffOn && state.diffOnly && n.diff === "existing" && n.width === undefined) return false;
    return true;
  };
  const visible = new Set(view.nodes.filter(nodeVisible).map((n) => n.id));
  const nodes = view.nodes.map((mock): CanvasNode => {
    const overlays: Overlay[] = [];
    if (ticketOn && inTicket.has(mock.id)) overlays.push("ticket");
    if (ticketOn && !inTicket.has(mock.id) && mock.width === undefined) overlays.push("dimmed");
    if (mock.planned) overlays.push("planned");
    if (state.diffOn && mock.childChanges) overlays.push("containsChanges");
    if (state.selected === mock.id) overlays.push("selected");
    return {
      mock,
      hidden: !visible.has(mock.id),
      overlays,
      ticketKey: ticketOn && inTicket.has(mock.id) ? state.ticket : undefined,
    };
  });
  const edges = view.edges.map(
    (e): CanvasEdge => ({
      id: e.id,
      from: e.from,
      to: e.to,
      hidden:
        !visible.has(e.from) ||
        !visible.has(e.to) ||
        (e.confidence === "guessed" && !state.showGuessed) ||
        (!state.diffOn && e.diff === "removed"),
      data: {
        diff: e.diff,
        guessed: e.confidence === "guessed",
        diffOn: state.diffOn,
        dimmed: ticketOn && !(inTicket.has(e.from) && inTicket.has(e.to)),
        text: e.label,
      },
    }),
  );
  return { nodes, edges };
}

function findNode(id: string): MockNode | undefined {
  for (const view of [levels[3], levels[2], levels[1], levels[0], flowView]) {
    const n = view.nodes.find((x) => x.id === id);
    if (n) return n;
  }
  return undefined;
}

function Inspector({ id, diffOn, onClose }: { id: string; diffOn: boolean; onClose: () => void }) {
  const n = findNode(id);
  if (!n) return null;
  const relatedTickets = tickets.filter((t) => ticketSet(t.id).has(id));
  const nodeFindings = Object.values(findings)
    .flat()
    .filter((f) => f.node === id);
  const path = `src/main/java/com/acme/articles/${n.file ?? ""}`;
  return (
    <aside
      aria-label="Inspector"
      data-inspector={id}
      className="flex w-88 shrink-0 flex-col gap-4 overflow-x-hidden overflow-y-auto border-l border-border bg-surface p-4 text-sm"
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex flex-col gap-1">
          <h2 className="font-mono text-lg font-semibold break-all">{n.label}</h2>
          <span className="font-mono text-xs break-all text-fg-muted">{n.id}</span>
        </div>
        <button type="button" onClick={onClose} className="rounded-sm border border-control-border px-2 text-fg-muted">
          Close
        </button>
      </div>
      <dl className="grid grid-cols-[6rem_1fr] gap-x-3 gap-y-2">
        <dt className="text-fg-muted">Kind</dt>
        <dd>{n.kind}</dd>
        <dt className="text-fg-muted">Change</dt>
        <dd>
          {diffOn ? DIFF_CUES[n.diff].words : "diff shade off"}
          {n.renamedFrom && diffOn ? ` (was ${n.renamedFrom})` : ""}
          {n.planned ? ", planned, not built" : ""}
        </dd>
        {n.file && (
          <>
            <dt className="text-fg-muted">Source</dt>
            <dd className="flex flex-col gap-1">
              <span className="font-mono text-xs">
                {n.file}:{n.lines?.[0]}–{n.lines?.[1]}
              </span>
              <a className="text-accent underline" href={`vscode://file/workspace/articles/${path}:${n.lines?.[0] ?? 1}`}>
                Open in VS Code
              </a>
            </dd>
          </>
        )}
        <dt className="text-fg-muted">Tests</dt>
        <dd className="flex flex-col gap-1">
          {n.tests?.length ? (
            n.tests.map((t) => (
              <span key={t} className="font-mono text-xs break-all">
                {t}
              </span>
            ))
          ) : (
            <span className="text-fg-muted">none found</span>
          )}
        </dd>
        <dt className="text-fg-muted">Tickets</dt>
        <dd className="flex flex-col gap-1">
          {relatedTickets.length ? (
            relatedTickets.map((t) => (
              <span key={t.id}>
                <a className="font-mono text-accent underline" href={t.externalUrl ?? "#"}>
                  {t.id}
                </a>{" "}
                {t.title} · <a className="text-accent underline" href="https://git.example.com/acme/articles/pull/88">PR #88</a>
              </span>
            ))
          ) : (
            <span className="text-fg-muted">none</span>
          )}
        </dd>
      </dl>
      {nodeFindings.length > 0 && (
        <div className="flex flex-col gap-2">
          <h3 className="font-semibold">Findings</h3>
          {nodeFindings.map((f) => (
            <FindingChip key={f.kind + f.text} severity={f.severity} text={f.text} />
          ))}
        </div>
      )}
    </aside>
  );
}

function FindingsPanel({ ticket, onPick }: { ticket: string; onPick: (id: string) => void }) {
  const list = findings[ticket] ?? [];
  const t = tickets.find((x) => x.id === ticket);
  return (
    <section aria-label="Plan-vs-PR findings" className="flex flex-col gap-2 border-t border-border bg-surface p-4">
      <h2 className="text-sm font-semibold">
        <span className="font-mono">{ticket}</span> {t?.title} · plan-vs-PR findings (strict)
      </h2>
      <ul className="flex flex-col gap-2">
        {list.map((f) => (
          <li key={f.kind + f.text}>
            <button type="button" data-finding={f.kind} onClick={() => onPick(f.node)} className="text-left">
              <FindingChip severity={f.severity} text={f.text} />
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function Mockups() {
  const [address, setAddress] = useState<Address>(() => readAddress(window.location.search));
  const [state, setState] = useState<State>(() => {
    const preset = PRESETS[address.view];
    return address.diff === undefined ? preset : { ...preset, diffOn: address.diff };
  });
  const [ready, setReady] = useState(false);

  useEffect(() => applyTheme(address.theme), [address.theme]);
  useEffect(() => {
    if (address.view === "legend" || address.view === "tokens") {
      requestAnimationFrame(() => setReady(true));
    }
  }, [address.view]);

  const setTheme = (theme: Theme) => {
    const next = { ...address, theme };
    window.history.replaceState(null, "", href(next));
    setAddress(next);
  };

  const isFlow = address.view !== "legend" && address.view !== "tokens" && state.flow !== undefined;
  const canvas = useMemo(() => (isFlow ? flowCanvas(state) : structureCanvas(state)), [isFlow, state]);
  const view = isFlow ? flowView : levels[state.level];

  const drill = (id: string) => {
    const target = drillTargets[id];
    // A node with nothing inside opens in the inspector, so Enter always does something.
    setState((s) =>
      target === undefined || isFlow ? { ...s, selected: id } : { ...s, level: target, selected: undefined },
    );
  };

  return (
    <div
      data-mockup="arch-lens-mockup"
      data-view={address.view}
      data-ready={ready ? "true" : undefined}
      // The arbitrary property below puts the marker in this folder's CSS too, so the smoke test
      // also fails if index.css stops excluding src/mockups.
      className={`[--arch-lens-mockup:1] flex flex-col bg-canvas font-sans text-base text-fg ${address.view === "legend" || address.view === "tokens" ? "min-h-screen" : "h-screen"}`}
    >
      <nav aria-label="Mockup screens" className="flex flex-wrap items-center gap-1 border-b border-border bg-surface-sunken px-3 py-1 text-xs">
        <span className="mr-2 font-semibold text-fg-muted">Mockup (dev only)</span>
        {VIEWS.map((v) => (
          <a
            key={v}
            href={href({ view: v, theme: address.theme })}
            aria-current={v === address.view ? "page" : undefined}
            className={`rounded-sm px-2 py-0.5 ${v === address.view ? "bg-accent text-surface" : "text-fg-muted"}`}
          >
            {v}
          </a>
        ))}
        <label className="ml-auto flex items-center gap-1 text-fg-muted">
          Theme
          <select
            value={address.theme}
            onChange={(e) => setTheme(e.target.value as Theme)}
            className="rounded-sm border border-control-border bg-surface px-1 text-fg"
          >
            <option value="system">system</option>
            <option value="light">light</option>
            <option value="dark">dark</option>
          </select>
        </label>
      </nav>

      {address.view === "legend" ? (
        <main>
          <Legend showGuessed={state.showGuessed} />
        </main>
      ) : address.view === "tokens" ? (
        <main>
          <Tokens />
        </main>
      ) : (
        <>
          <header className="flex flex-wrap items-center gap-4 border-b border-border bg-surface px-4 py-2 text-sm">
            <span className="text-lg font-semibold">ArchLens</span>
            <label className="flex items-center gap-1">
              Base
              <select className="rounded-sm border border-control-border bg-surface px-1 font-mono text-xs" defaultValue="main">
                <option>main</option>
                <option>v0.1.0</option>
              </select>
            </label>
            <label className="flex items-center gap-1">
              Compare
              <select className="rounded-sm border border-control-border bg-surface px-1 font-mono text-xs" defaultValue="release/2026-12-20">
                <option>release/2026-12-20</option>
                <option>feat/XAP-34-article-cache</option>
                <option>WORKTREE</option>
              </select>
            </label>
            <div role="group" aria-label="Shade" className="flex overflow-hidden rounded-sm border border-control-border">
              {[
                ["Production", false],
                ["Diff", true],
              ].map(([label, on]) => (
                <button
                  key={String(label)}
                  type="button"
                  aria-pressed={state.diffOn === on}
                  onClick={() => setState((s) => ({ ...s, diffOn: Boolean(on) }))}
                  className={`px-2 py-0.5 ${state.diffOn === on ? "bg-accent text-surface" : ""}`}
                >
                  {label}
                </button>
              ))}
            </div>
            <label className="flex items-center gap-1">
              Ticket
              <select
                value={state.ticket ?? ""}
                onChange={(e) =>
                  setState((s) => ({ ...s, ticket: e.target.value || undefined, diffOn: e.target.value ? true : s.diffOn }))
                }
                className="rounded-sm border border-control-border bg-surface px-1 font-mono text-xs"
              >
                <option value="">none</option>
                {tickets.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.id} {t.title}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex items-center gap-1">
              <input
                type="checkbox"
                data-toggle="guessed"
                checked={state.showGuessed}
                onChange={(e) => setState((s) => ({ ...s, showGuessed: e.target.checked }))}
              />
              Show guessed edges
            </label>
            {state.diffOn && !isFlow && (
              <label className="flex items-center gap-1">
                <input
                  type="checkbox"
                  checked={state.diffOnly}
                  onChange={(e) => setState((s) => ({ ...s, diffOnly: e.target.checked }))}
                />
                Diff only
              </label>
            )}
          </header>
          <div className="flex items-center gap-4 border-b border-border bg-surface px-4 py-1 text-xs">
            <nav aria-label="Breadcrumbs" className="flex items-center gap-1">
              {view.path.map((p, i) => (
                <span key={p.label} className="flex items-center gap-1">
                  {i > 0 && <span className="text-fg-muted">›</span>}
                  <button
                    type="button"
                    className={i === view.path.length - 1 ? "font-semibold" : "text-accent underline"}
                    onClick={() =>
                      isFlow
                        ? setState((s) => ({ ...s, flow: undefined }))
                        : setState((s) => ({ ...s, level: p.level as State["level"], selected: undefined }))
                    }
                  >
                    {p.label}
                  </button>
                </span>
              ))}
            </nav>
            {state.diffOn && !isFlow && (
              <span data-summary className="ml-auto font-mono">
                {summary(view)}
              </span>
            )}
          </div>
          <div className="flex min-h-0 flex-1">
            <aside aria-label="Flows" className="flex w-56 shrink-0 flex-col gap-3 overflow-y-auto border-r border-border bg-surface p-3 text-sm">
              {FLOW_GROUPS.map(([type, title]) => {
                const list = flows.flows.filter((f) => f.type === type);
                return (
                  <div key={type} className="flex flex-col gap-1">
                    <h2 className="text-xs font-semibold text-fg-muted uppercase">{title}</h2>
                    {list.length === 0 && <span className="text-xs text-fg-muted">none</span>}
                    {list.map((f) => (
                      <button
                        key={f.id}
                        type="button"
                        aria-pressed={state.flow === f.id}
                        onClick={() => setState((s) => ({ ...s, flow: f.steps?.length ? f.id : undefined, selected: undefined }))}
                        className={`rounded-sm px-2 py-1 text-left ${state.flow === f.id ? "bg-flow font-semibold text-surface" : "hover:bg-surface-sunken"}`}
                      >
                        {f.label}
                      </button>
                    ))}
                  </div>
                );
              })}
            </aside>
            <div className="flex min-w-0 flex-1 flex-col">
              <main className="min-h-0 flex-1">
                <Canvas
                  key={`${isFlow ? state.flow : state.level}`}
                  nodes={canvas.nodes}
                  edges={canvas.edges}
                  diffOn={state.diffOn}
                  onSelect={(id) => setState((s) => ({ ...s, selected: id }))}
                  onDrill={drill}
                  onReady={() => setReady(true)}
                />
              </main>
              {state.ticket && !isFlow && (
                <FindingsPanel ticket={state.ticket} onPick={(id) => setState((s) => ({ ...s, selected: id }))} />
              )}
            </div>
            {state.selected && (
              <Inspector id={state.selected} diffOn={state.diffOn} onClose={() => setState((s) => ({ ...s, selected: undefined }))} />
            )}
          </div>
        </>
      )}
    </div>
  );
}
