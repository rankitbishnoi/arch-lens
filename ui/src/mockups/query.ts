// The mockup's address: which screen, which theme, and whether the diff shade is on. Every value
// is checked against an allow-list; anything else falls back to the default.

export const VIEWS = [
  "legend",
  "tokens",
  "l0",
  "l1",
  "l2",
  "l3",
  "diff",
  "ticket",
  "flow",
  "inspector",
] as const;
export type View = (typeof VIEWS)[number];

export const THEMES = ["system", "light", "dark"] as const;
export type Theme = (typeof THEMES)[number];

export interface Address {
  view: View;
  theme: Theme;
  /** `undefined` leaves it to the screen's preset. */
  diff?: boolean;
}

function pick<T extends string>(allowed: readonly T[], value: string | null, fallback: T): T {
  return value !== null && (allowed as readonly string[]).includes(value) ? (value as T) : fallback;
}

export function readAddress(search: string): Address {
  const q = new URLSearchParams(search);
  const diff = q.get("diff");
  return {
    view: pick(VIEWS, q.get("view"), "legend"),
    theme: pick(THEMES, q.get("theme"), "system"),
    diff: diff === "on" ? true : diff === "off" ? false : undefined,
  };
}

export function href(a: Address): string {
  const q = new URLSearchParams({ view: a.view });
  if (a.theme !== "system") q.set("theme", a.theme);
  if (a.diff !== undefined) q.set("diff", a.diff ? "on" : "off");
  return `?${q.toString()}`;
}

export function applyTheme(theme: Theme): void {
  if (theme === "system") {
    delete document.documentElement.dataset.theme;
  } else {
    document.documentElement.dataset.theme = theme;
  }
}
