// Colour-vision screenshots and behaviour checks for the canvas mockups (ui/mockups.html).
//
// This file is one Playwright function, `async (page) => { ... }`, for a Playwright browser tool
// that runs a function from a file (for example the Playwright MCP server's
// `browser_run_code_unsafe` with `filename`). It writes PNGs and
// report.json, and returns the report.
//
// 1. Start the dev server: `cd ui && npm run dev -- --port 5174 --strictPort`.
// 2. Point the tool's page at the output folder, as a hash on the mockup URL:
//    `http://localhost:5174/mockups.html#shots=/absolute/output/folder`.
//    The origin of that URL is the server the script uses.
// 3. Run this file. `allChecksPass` in report.json says whether every behaviour check held.
//
// For each theme (light, dark) and each mode (none, deuteranopia, protanopia, tritanopia,
// achromatopsia) it saves `legend-<theme>-<mode>.png` (the whole legend board) and
// `swatches-<theme>-<mode>.png` (the colour-only row), using Chrome DevTools' vision-deficiency
// emulation (CDP `Emulation.setEmulatedVisionDeficiency`). It also saves each canvas screen in
// both themes. The legend shots show one node with keyboard focus.
//
// By hand, the same emulation is in Chrome DevTools: More tools > Rendering > "Emulate vision
// deficiencies", on the same URLs (`?view=legend&theme=light`, and so on).

// The tool evaluates this file as one function expression, so the expression is the point.
// oxlint-disable-next-line no-unused-expressions
async (page) => {
  const start = new URL(page.url());
  const out = decodeURIComponent((start.hash.match(/shots=([^&]+)/) ?? [])[1] ?? "");
  if (!out.startsWith("/") || out.split("/").includes("..")) {
    throw new Error("open <server>/mockups.html#shots=/absolute/output/folder first");
  }
  if (!["localhost", "127.0.0.1"].includes(start.hostname)) {
    throw new Error(`the mockups run on this machine only, not on ${start.hostname}`);
  }
  const base = `${start.origin}/mockups.html`;
  const themes = ["light", "dark"];
  const modes = ["none", "deuteranopia", "protanopia", "tritanopia", "achromatopsia"];
  const screens = ["legend", "l0", "l1", "l2", "l3", "diff", "ticket", "flow", "inspector", "tokens"];
  const report = {
    browser: page.context().browser()?.version() ?? "unknown",
    viewport: { width: 1440, height: 900, deviceScaleFactor: 1 },
    files: [],
    checks: {},
  };
  const errors = [];
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(m.text());
  });
  page.on("pageerror", (e) => errors.push(String(e)));
  await page.setViewportSize({ width: 1440, height: 900 });

  const open = async (query) => {
    errors.length = 0;
    await page.goto(`${base}?${query}`);
    await page.waitForSelector('[data-mockup][data-ready="true"]', { timeout: 15000 });
    await page.evaluate(() => document.fonts.ready.then(() => true));
    await page.waitForTimeout(200);
  };
  const check = (name, pass, detail) => {
    report.checks[name] = { pass: Boolean(pass), detail };
  };

  // Behaviour on every screen: it renders, with no console error.
  for (const theme of themes) {
    for (const view of screens) {
      await open(`view=${view}&theme=${theme}`);
      const rendered = await page.locator(`[data-mockup][data-view="${view}"]`).count();
      check(`renders:${view}:${theme}`, rendered === 1 && errors.length === 0, { errors: [...errors] });
      if (view === "legend") continue;
      const file = `${out}/screen-${view}-${theme}.png`;
      await page.screenshot({ path: file, fullPage: view === "tokens" });
      report.files.push(file);
    }
  }

  // Guessed edges are dashed, resolved edges solid, and the toolbar toggle hides the guessed ones.
  await open("view=l3&theme=light");
  const dashes = await page.evaluate(() => {
    const dash = (sel) =>
      [...document.querySelectorAll(`${sel} path.react-flow__edge-path`)].map(
        (p) => getComputedStyle(p).strokeDasharray,
      );
    return { guessed: dash(".react-flow__edge.al-guessed"), resolved: dash(".react-flow__edge.al-resolved") };
  });
  check(
    "guessed-edges-dashed",
    dashes.guessed.length > 0 && dashes.guessed.every((d) => d && d !== "none"),
    dashes.guessed,
  );
  check(
    "resolved-edges-solid",
    dashes.resolved.length > 0 && dashes.resolved.every((d) => !d || d === "none"),
    dashes.resolved,
  );
  await page.locator('[data-toggle="guessed"]').uncheck();
  await page.waitForTimeout(200);
  const afterToggle = {
    guessed: await page.locator(".react-flow__edge.al-guessed").count(),
    resolved: await page.locator(".react-flow__edge.al-resolved").count(),
  };
  check("guessed-edges-hide", afterToggle.guessed === 0 && afterToggle.resolved > 0, afterToggle);

  // Double-click drills down: from Level 1, articles-api opens Level 2.
  await open("view=l1&theme=light");
  await page.locator('[aria-label^="articles-api, container"]').dblclick();
  await page.waitForTimeout(300);
  const crumb = await page.locator('nav[aria-label="Breadcrumbs"] button').last().textContent();
  check("drill-down", crumb === "articles-api", { breadcrumb: crumb });

  // Ticket: its nodes ringed, the rest dimmed, findings listed and clickable.
  await open("view=ticket&theme=light");
  const ticket = await page.evaluate(() => {
    const dimmed = [...document.querySelectorAll('[data-overlays~="dimmed"]')];
    return {
      ringed: document.querySelectorAll('[data-overlays~="ticket"]').length,
      dimmed: dimmed.length,
      dimOpacity: dimmed.map((d) => getComputedStyle(d.firstElementChild).opacity),
      planned: document.querySelectorAll('[data-overlays~="planned"]').length,
      findings: document.querySelectorAll("[data-finding]").length,
    };
  });
  check(
    "ticket-highlight",
    ticket.ringed > 0 && ticket.dimmed > 0 && ticket.dimOpacity.every((o) => Number(o) < 0.5) && ticket.planned > 0,
    ticket,
  );
  await page.locator('[data-finding="built-not-planned"]').click();
  const picked = await page.locator("[data-inspector]").getAttribute("data-inspector");
  check("finding-selects-node", picked?.includes("sortResults") ?? false, { inspector: picked });

  // Flow: numbered steps, and the missing node drawn as a placeholder.
  await open("view=flow&theme=light");
  const flow = await page.evaluate(() => ({
    inFlow: document.querySelectorAll('[data-overlays~="inFlow"]').length,
    dimmed: document.querySelectorAll('[data-overlays~="dimmed"]').length,
    missing: document.querySelectorAll('[data-overlays~="missing"]').length,
  }));
  check("flow-highlight", flow.inFlow > 0 && flow.dimmed > 0 && flow.missing === 1, flow);

  // Inspector open on a node.
  await open("view=inspector&theme=light");
  check("inspector-open", (await page.locator("[data-inspector]").count()) === 1, {});

  // Token contrast, as the tokens screen computes it.
  await open("view=tokens&theme=light");
  const contrast = await page.evaluate(() =>
    [...document.querySelectorAll("tr[data-pass]")].map((r) => ({
      theme: r.getAttribute("data-theme-of-pair"),
      pair: r.getAttribute("data-pair"),
      ratio: Number(r.getAttribute("data-ratio")),
      bar: Number(r.getAttribute("data-bar")),
      pass: r.getAttribute("data-pass") === "true",
    })),
  );
  check("token-contrast", contrast.length > 0 && contrast.every((c) => c.pass), {
    rows: contrast.length,
    failing: contrast.filter((c) => !c.pass),
  });
  report.contrast = contrast;

  // Colour-vision screenshots of the legend and its colour-only row.
  const cdp = await page.context().newCDPSession(page);
  for (const theme of themes) {
    await open(`view=legend&theme=${theme}`);
    const focused = page.locator('[aria-label^="getById(String)"]');
    await focused.focus();
    const outline = await focused.evaluate((el) => getComputedStyle(el).outlineStyle);
    check(`focus-visible:${theme}`, outline === "solid", { outline });
    for (const mode of modes) {
      await cdp.send("Emulation.setEmulatedVisionDeficiency", { type: mode });
      await page.waitForTimeout(150);
      const legend = `${out}/legend-${theme}-${mode}.png`;
      await page.screenshot({ path: legend, fullPage: true });
      const swatches = `${out}/swatches-${theme}-${mode}.png`;
      await page.locator("[data-swatch-row]").screenshot({ path: swatches });
      report.files.push(legend, swatches);
    }
    await cdp.send("Emulation.setEmulatedVisionDeficiency", { type: "none" });
  }
  report.allChecksPass = Object.values(report.checks).every((c) => c.pass);

  // The browser tool gives this function no file access, so the report is saved as a download.
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.evaluate((text) => {
      const a = document.createElement("a");
      a.href = URL.createObjectURL(new Blob([text], { type: "application/json" }));
      a.download = "report.json";
      a.click();
    }, JSON.stringify(report, null, 1)),
  ]);
  await download.saveAs(`${out}/report.json`);
  return report;
}
