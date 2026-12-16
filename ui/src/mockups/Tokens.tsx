import { useLayoutEffect, useRef, useState } from "react";

// The token sheet as a page: swatches, live contrast ratios against the bar, type and spacing.

const COLOURS = [
  "surface",
  "surface-raised",
  "surface-sunken",
  "canvas",
  "fg",
  "fg-muted",
  "border",
  "control-border",
  "accent",
  "focus",
  "edge",
  "edge-guessed",
  "flow",
  "ticket-ring",
  "selected-ring",
  "diff-existing",
  "diff-added",
  "diff-modified",
  "diff-removed",
  "diff-renamed",
  "finding-block",
  "finding-warn",
] as const;

const v = (name: string) => `var(--al-${name})`;
const fill = (status: string) => v(`diff-${status}-fill`);
const STATUSES = ["existing", "added", "modified", "removed", "renamed"];

/** [what, foreground, background, minimum ratio] */
const PAIRS: [string, string, string, number][] = [
  ["text on surface", v("fg"), v("surface"), 4.5],
  ["text on canvas", v("fg"), v("canvas"), 4.5],
  ["muted text on surface", v("fg-muted"), v("surface"), 4.5],
  ["muted text on canvas", v("fg-muted"), v("canvas"), 4.5],
  ...STATUSES.map((s): [string, string, string, number] => [`node label on ${s} fill`, v("fg"), fill(s), 4.5]),
  ...STATUSES.map((s): [string, string, string, number] => [`muted label on ${s} fill`, v("fg-muted"), fill(s), 4.5]),
  ["glyph on badge", v("fg"), v("surface-raised"), 4.5],
  ["ticket chip text", v("surface"), v("ticket-ring"), 4.5],
  ["flow step number", v("surface"), v("flow"), 4.5],
  ["change count", v("surface"), v("fg"), 4.5],
  ["finding: blocks", v("finding-block"), v("surface"), 4.5],
  ["finding: warns", v("finding-warn"), v("surface"), 4.5],
  ...STATUSES.map((s): [string, string, string, number] => [`${s} border on canvas`, v(`diff-${s}`), v("canvas"), 3]),
  ...STATUSES.map((s): [string, string, string, number] => [`${s} badge ring on surface`, v(`diff-${s}`), v("surface-raised"), 3]),
  ["control border on surface", v("control-border"), v("surface"), 3],
  ["control border on canvas", v("control-border"), v("canvas"), 3],
  ["edge on canvas", v("edge"), v("canvas"), 3],
  ["guessed edge on canvas", v("edge-guessed"), v("canvas"), 3],
  ["flow edge on canvas", v("flow"), v("canvas"), 3],
  ["ticket ring on canvas", v("ticket-ring"), v("canvas"), 3],
  ["selected ring on fill", v("selected-ring"), fill("existing"), 3],
  ["focus outline on canvas", v("focus"), v("canvas"), 3],
  ["planned outline on canvas", v("fg-muted"), v("canvas"), 3],
];

function rgbOf(el: HTMLElement, colour: string): [number, number, number] {
  el.style.color = colour;
  const resolved = getComputedStyle(el).color;
  const c = document.createElement("canvas").getContext("2d");
  if (!c) return [0, 0, 0];
  c.fillStyle = resolved;
  c.fillRect(0, 0, 1, 1);
  const [r, g, b] = c.getImageData(0, 0, 1, 1).data;
  return [r, g, b];
}

function luminance([r, g, b]: [number, number, number]): number {
  const lin = (x: number) => {
    const c = x / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

export function contrast(a: [number, number, number], b: [number, number, number]): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const hex = (c: [number, number, number]) => `#${c.map((x) => x.toString(16).padStart(2, "0")).join("")}`;

function ThemePanel({ theme }: { theme: "light" | "dark" }) {
  const probe = useRef<HTMLSpanElement>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [ratios, setRatios] = useState<number[]>([]);

  useLayoutEffect(() => {
    const el = probe.current;
    if (!el) return;
    setValues(Object.fromEntries(COLOURS.map((name) => [name, hex(rgbOf(el, v(name)))])));
    setRatios(PAIRS.map(([, fg, bg]) => contrast(rgbOf(el, fg), rgbOf(el, bg))));
  }, []);

  return (
    <div data-theme={theme} className="flex flex-1 flex-col gap-6 rounded-md border border-border bg-surface p-6 text-fg">
      <span ref={probe} className="hidden" />
      <h2 className="text-lg font-semibold">{theme === "light" ? "Light" : "Dark"}</h2>
      <div className="grid grid-cols-3 gap-3">
        {COLOURS.map((name) => (
          <div key={name} className="flex items-center gap-2">
            <span className="size-8 shrink-0 rounded-sm border border-border" style={{ background: v(name) }} />
            <span className="flex flex-col">
              <span className="font-mono text-xs">{name}</span>
              <span className="font-mono text-xs text-fg-muted">{values[name]}</span>
            </span>
          </div>
        ))}
      </div>
      <table className="text-sm">
        <thead>
          <tr className="text-left text-fg-muted">
            <th className="py-1 font-normal">Pair</th>
            <th className="py-1 font-normal">Ratio</th>
            <th className="py-1 font-normal">Bar</th>
            <th className="py-1 font-normal">Result</th>
          </tr>
        </thead>
        <tbody>
          {PAIRS.map(([what, , , bar], i) => {
            const ratio = ratios[i];
            const pass = ratio !== undefined && ratio >= bar;
            return (
              <tr
                key={what}
                data-pair={what}
                data-theme-of-pair={theme}
                data-ratio={ratio?.toFixed(2)}
                data-bar={bar}
                data-pass={ratio === undefined ? undefined : String(pass)}
                className="border-t border-border"
              >
                <td className="py-1">{what}</td>
                <td className="py-1 font-mono">{ratio?.toFixed(2)}</td>
                <td className="py-1 font-mono">{bar}:1</td>
                <td className={`py-1 font-semibold ${pass ? "" : "text-finding-block"}`}>{pass ? "pass" : "FAIL"}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export function Tokens() {
  return (
    <div className="flex flex-col gap-8 p-8">
      <p className="max-w-3xl text-sm text-fg-muted">
        Source: <code className="font-mono">ui/src/styles/tokens.css</code>. Ratios are computed in this browser
        from the resolved colours. Bar: 4.5:1 for text, 3:1 for borders, badges, rings and edges.
      </p>
      <div className="flex gap-6">
        <ThemePanel theme="light" />
        <ThemePanel theme="dark" />
      </div>
      <section className="flex gap-12">
        <div className="flex flex-col gap-2">
          <h2 className="text-lg font-semibold">Type scale</h2>
          <span className="text-xs">xs 0.75rem: edge labels, chips, badges</span>
          <span className="text-sm">sm 0.8125rem: node labels, panels</span>
          <span className="text-base">base 0.875rem: body text</span>
          <span className="text-lg">lg 1rem: panel headings</span>
          <span className="text-xl">xl 1.25rem: page title</span>
          <span className="font-mono text-sm">mono: java:com.acme.articles.ArticleService</span>
        </div>
        <div className="flex flex-col gap-2">
          <h2 className="text-lg font-semibold">Spacing (4px base)</h2>
          {[1, 2, 3, 4, 6, 8, 12].map((n) => (
            <div key={n} className="flex items-center gap-3">
              <span className="w-16 font-mono text-xs">{n} · {n * 4}px</span>
              <span className="h-3 bg-accent" style={{ width: `calc(var(--spacing) * ${n})` }} />
            </div>
          ))}
          <div className="mt-2 flex gap-3">
            <span className="size-10 rounded-sm border border-border bg-surface-sunken" title="radius sm" />
            <span className="size-10 rounded-md border border-border bg-surface-sunken" title="radius md" />
          </div>
        </div>
      </section>
    </div>
  );
}
