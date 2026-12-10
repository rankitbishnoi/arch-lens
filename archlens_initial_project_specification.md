# ArchLens — Git-Backed Visual Architecture & Execution Layer

> **Status:** Initial Project Blueprint & Architecture Spec  
> **Core Stack:** Rust (`gix`, `axum`, `rmcp`, `tree-sitter`) + React 19 (`@xyflow/react` v13, `elkjs`, Tailwind CSS)  
> **Design Philosophy:** Ultra-lightweight (< 15 MB RAM, 0% idle CPU), Git-native, MCP-first, Zero-Drift.

---

## 1. Executive Summary & Problem Statement

### The Problem
In high-velocity AI-agent workflows (2–3+ agent-driven PRs per day across Jira/Plane tickets), developers lose both **micro visibility** (what exact methods, flows, and side effects ticket `XAP-34` introduces) and **macro visibility** (what the entire system looks like after dozens of merged PRs). Reading raw Git diffs or repeatedly prompting an agent does not scale.

### The Solution
**ArchLens** is a standalone, single-binary CLI, MCP server, and local web canvas that turns distributed `.arch.json` manifests inside any repository into an interactive, multi-level visual workspace. AI agents construct and update this graph from ticket planning through PR review, allowing developers to visually inspect structure, execution flows, shades (Prod/Test/Infra/Ticket Diff), governance approvals, and branch-vs-branch diffs (`discovery` vs. `sprint-5`).

### Explicit Non-Goals
*   **Not a Jira/Plane replacement:** Ticket status, sprints, and assignees remain in Jira/Plane.
*   **Not a Confluence replacement:** Long-form PRDs and specs remain in Confluence.
*   **Integration Model:** External tools connect via **MCP (Model Context Protocol)** and lightweight ID links (`XAP-34`, PR `#88`). ArchLens projects execution context onto the codebase graph without duplicating external databases.

---

## 2. Core Capabilities & Conceptual Model

### 2.1 Dual-Layer Graph Model (Structure + Flows)
Every repository graph separates **what exists** from **how execution moves**, using shared semantic node IDs:

1.  **Structure Layer (4-Level Semantic Zoom — C4 + arc42):**
    *   **Level 0 — System & Context:** External actors, third-party APIs/SaaS, and top-level deployable applications.
    *   **Level 1 — Containers & Modules:** Frontend apps, backend services, workers, databases, caches, queues, and internal domain modules (`auth`, `articles`, `billing`).
    *   **Level 2 — Components & Layers:** Controllers, services, repositories, UI screens/stores, middleware, background jobs, and IaC resources.
    *   **Level 3 — Code & Contracts:** Specific classes, functions/methods, API endpoints, DB schemas, and test suites.

2.  **Flow Layer (6 Universal Runtime Flow Types):**
    *   `user_journey`: Actor → UI Screen → State/Validation → API Call → UI Feedback (e.g., Login, Checkout).
    *   `api`: Client → Middleware → Controller → Service → Cache/Repo → DB (e.g., `GET /articles/:id`).
    *   `event`: Producer → Queue/Topic/Bus → Consumer(s) → Side Effects / DLQ.
    *   `cron`: Scheduler → Job Runner → Batch Processor → Storage.
    *   `state_machine`: Initial State → Trigger/Guard → Next State → Side Effect.
    *   `infra_crosscutting`: CI/CD pipelines, RBAC/Auth chains, telemetry/logging hooks.

### 2.2 The "Shade" System (Overlay Lenses)
Shades re-color, badge, or dim nodes on the active canvas without changing layout coordinates:
*   **Production Shade (Default):** Runtime logic, module boundaries, and data flows.
*   **Ticket / Diff Shade:** Highlights changes for a ticket or branch comparison—**Gray** (unchanged/existing), **Green** (added), **Amber** (modified), **Red** (removed).
*   **Testing Shade:** Overlays test health per node (unit/integration/e2e coverage status) and switches inspector links to test files.
*   **Infra Shade:** Dims business logic and highlights databases, caches, queues, buckets, cron triggers, and environment bindings.
*   **Discovery & Governance Shade:** Highlights lifecycle state (`discovery`, `approved`, `in_progress`, `live`, `deprecated`), sign-off gates (`arch`, `security`, `product`), and risk/debt tags.

### 2.3 Git-Native Branching & Visual Diffing
*   Reads `.arch.json` manifests directly from `.git/objects` for any ref (`main`, `discovery`, `sprint-5`, `feat/XAP-34`, or `WORKTREE`) without touching the working directory.
*   **Branch-vs-Branch Visual Diff:** Select `Base Ref` and `Compare Ref` to inspect added/modified/removed nodes, edges, and flow steps, with a summary bar (`+4 nodes, ~2 modified, -1 removed`) and a toggle between **"Diff Only"** and **"Full System with Diff Highlighted."**

---

## 3. Target Repository Data Layout (Distributed Manifests)

To avoid merge conflicts across parallel agent PRs and keep LLM context minimal, target repositories store distributed manifests alongside their modules:

```text
<target-repo>/
├── .arch/
│   ├── schema.json                  # Auto-generated JSON Schema for IDE autocomplete
│   ├── system.json                  # Level 0: Actors, external systems, containers, shared infra
│   └── flows/
│       └── user-journeys.arch.json  # Cross-module user flows & state machines
└── src/
    └── modules/
        ├── articles/
        │   └── .arch.json           # Module nodes (L1–L3), local API/event flows, shades, links
        └── auth/
            └── .arch.json
```

### Example Module Manifest (`src/modules/articles/.arch.json`)

```json
{
  "$schema": "../../../.arch/schema.json",
  "module": "articles",
  "description": "Article retrieval, caching, and persistence",
  "nodes": [
    {
      "id": "articles.controller.getById",
      "label": "ArticleController.getById()",
      "level": 3,
      "kind": "method",
      "parent": "articles.controller",
      "lifecycle": "in_progress",
      "tags": ["public-api", "cached"],
      "approvals": {
        "arch": { "status": "approved", "by": "lead-dev", "date": "2026-12-10" }
      },
      "links": {
        "tickets": ["XAP-34"],
        "prs": [],
        "docs": []
      },
      "shades": {
        "prod": ["src/modules/articles/article.controller.ts#getById"],
        "test": ["src/modules/articles/__tests__/article.controller.spec.ts"],
        "infra": []
      }
    },
    {
      "id": "articles.service.fetchArticle",
      "label": "ArticleService.fetchArticle()",
      "level": 3,
      "kind": "method",
      "parent": "articles.service",
      "lifecycle": "in_progress",
      "tags": ["cache-aside"],
      "approvals": {
        "arch": { "status": "approved", "by": "lead-dev", "date": "2026-12-10" }
      },
      "links": {
        "tickets": ["XAP-34"],
        "prs": [],
        "docs": []
      },
      "shades": {
        "prod": ["src/modules/articles/article.service.ts#fetchArticle"],
        "test": ["src/modules/articles/__tests__/article.service.spec.ts"],
        "infra": ["infra.redis.cache", "infra.mongo.articles"]
      }
    }
  ],
  "edges": [
    {
      "from": "articles.controller.getById",
      "to": "articles.service.fetchArticle",
      "relation": "calls"
    }
  ],
  "flows": [
    {
      "id": "api:GET:/articles/:id",
      "label": "GET /articles/:id",
      "type": "api",
      "tickets": ["XAP-34"],
      "tags": ["read-path"],
      "steps": [
        { "order": 1, "from": "auth.middleware.verify", "to": "articles.controller.getById", "label": "authenticated req" },
        { "order": 2, "from": "articles.controller.getById", "to": "articles.service.fetchArticle", "label": "articleId" },
        { "order": 3, "from": "articles.service.fetchArticle", "to": "infra.redis.get", "label": "key: article:{id}" },
        { "order": 4, "from": "articles.service.fetchArticle", "to": "articles.repo.findById", "label": "cache miss" },
        { "order": 5, "from": "articles.repo.findById", "to": "infra.mongo.articles", "label": "findOne" },
        { "order": 6, "from": "articles.service.fetchArticle", "to": "infra.redis.set", "label": "TTL 300s" }
      ]
    }
  ]
}
```

---

## 4. Tech Stack & Resource Budget

### 4.1 Hard Resource Targets
*   **`arch-lens mcp` (Rust stdio):** ~6–10 MB RSS, 0% idle CPU, < 2 ms per tool call.
*   **`arch-lens ui` (Rust Axum + Watcher):** ~10–15 MB RSS, 0% idle CPU.
*   **React Canvas (Browser Tab):** ~45–75 MB while open (0 MB when closed), 0% CPU when tab is hidden.
*   **`arch-lens validate` (AST Check):** ~15–25 MB transient, exits immediately (~20–60 ms).

### 4.2 Rust Backend Stack (`crates/`)
*   **Async Runtime:** `tokio` with `#[tokio::main(flavor = "current_thread")]` (single OS thread, minimal stack overhead).
*   **Git Plumbing:** `gix` (`gitoxide`) with `default-features = false` (memory-mapped `.git/objects`, 512 KB bounded object cache, zero `git` child-process spawning).
*   **MCP Server:** `rmcp` with `default-features = false, features = ["server", "macros", "transport-io"]`.
*   **HTTP/SSE Server & Embedded UI:** `axum` (HTTP/1 + JSON + SSE) + `rust-embed` (bakes `ui/dist` into the single release binary).
*   **File Watcher:** `notify` + `notify-debouncer-mini` (150 ms debounce, watching *only* `.arch/` and `**/.arch.json`).
*   **Schema & Codegen:** `serde` + `schemars` (emits `.arch/schema.json` → `json-schema-to-typescript` generates `ui/src/types/arch.ts`).
*   **On-Demand AST Truth Check:** `tree-sitter` (grammars for TypeScript, Rust, Java, Swift) invoked strictly on `validate` / pre-PR check, never in background.
*   **String Interning:** `Arc<str>` across graph structures so branch diffs and shade projections share string allocations.

### 4.3 React Frontend Stack (`ui/`)
*   **Core:** React 19 + TypeScript + Vite + Tailwind CSS + Zustand 5 + `cmdk`.
*   **Graph Renderer:** `@xyflow/react` (v13+) with `React.memo` nodes/edges and `onlyRenderVisibleElements`.
*   **Auto-Layout:** `elkjs` running inside a dedicated Web Worker (`elk-worker.min.js`) with an in-memory layout cache keyed by `(baseRef + compareRef + zoomLevel + activeFlowId)`.
*   **Background Tab Suspension:** `document.visibilitychange` listener buffers SSE events while the tab is hidden so background tabs never consume CPU during builds.

---

## 5. ArchLens Tool Repository Structure

```text
arch-lens/
├── Cargo.toml                       # Rust workspace + size/memory release profile
├── Makefile                         # Single-command schema sync, UI build, and binary install
├── crates/
│   ├── arch-core/                   # Pure domain logic (zero HTTP/CLI dependencies)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── schema.rs            # Serde + Schemars structs (Node, Edge, Flow, Shade, Approval)
│   │       ├── git_reader.rs        # gix-based multi-ref + worktree .arch.json loader
│   │       ├── merger.rs            # Merges distributed manifests + validates referential integrity
│   │       ├── diff.rs              # Branch-vs-branch structural & flow diff engine
│   │       └── ast_verify.rs        # On-demand tree-sitter file/symbol existence checker
│   └── arch-cli/                    # Single binary entrypoint
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs              # clap CLI: `ui`, `mcp`, `validate`, `diff`, `init`, `schema`
│           ├── mcp_server.rs        # rmcp stdio server (arch_get_context, arch_upsert_*, arch_diff)
│           ├── web_server.rs        # Axum API (/api/refs, /api/graph, /api/diff, /api/events SSE)
│           └── watcher.rs           # Scoped .arch.json watcher with 150ms debounce
└── ui/                              # React + Vite frontend (embedded into arch-cli at build)
    ├── package.json
    ├── vite.config.ts
    └── src/
        ├── types/arch.ts            # Auto-generated from .arch/schema.json
        ├── store/useArchStore.ts    # Zustand store (refs, shade, breadcrumbs, selected flow)
        ├── layout/elkWorker.ts      # Web Worker running ELKjs compound + flow layouts
        └── components/
            ├── TopBar.tsx           # Base/Compare branch selector, Shade switcher, Cmd+K trigger
            ├── FlowSidebar.tsx      # Categorized Flow Directory (User, API, Event, Cron, State)
            ├── ArchCanvas.tsx       # @xyflow/react v13 canvas + visibilitychange pause guard
            ├── InspectorDrawer.tsx  # File links (vscode://), tests, infra, approvals, Jira/PR links
            └── CommandPalette.tsx   # Cmd+K search across nodes, routes, tags, and tickets
```

---

## 6. MCP Tool Surface & AI Agent Workflow

### 6.1 Built-In MCP Tools (`arch-lens mcp`)
*   `arch_get_context(module?: string, flow_id?: string, ref?: string)` — Fetches a focused slice of the architecture graph to preserve agent token budget.
*   `arch_upsert_node(module: string, node: ArchNode)` — Validates against schema, updates the module's `.arch.json`, and triggers live UI refresh.
*   `arch_upsert_flow(module: string, flow: ArchFlow)` — Adds or updates an execution flow (`api`, `user_journey`, `event`, etc.) and validates referenced node IDs.
*   `arch_diff(base_ref: string, head_ref: string)` — Returns a structured diff of added/modified/removed nodes, edges, and flows for automated PR review.
*   `arch_validate(check_ast?: boolean)` — Verifies schema validity, broken edge/flow references, and optional `tree-sitter` file/symbol existence.

### 6.2 Four-Gate Agent Lifecycle (Jira / Plane / Confluence Integration)
1.  **Gate 1 — Planning (`Ticket Start`):** Agent reads the ticket via Jira/Plane MCP and linked specs via Confluence MCP, calls `arch_get_context`, and calls `arch_upsert_node` / `arch_upsert_flow` to sketch the planned methods and flows *before* coding.
2.  **Gate 2 — Human Visual Plan Approval:** Developer inspects the live graph on `feat/<ticket>` against `main` (green = new, amber = modified, gray = existing) and approves or requests changes.
3.  **Gate 3 — Implementation & Drift Sync:** Coding agent writes production code and tests, updating `.arch.json` via MCP whenever implementation diverges from the initial plan, then runs `arch_validate(check_ast: true)`.
4.  **Gate 4 — Review & Ticket Write-Back:** Reviewer agent calls `arch_diff("main", "HEAD")`, audits the git diff against the architectural diff for undocumented side effects, and posts the touched flows summary back to the Jira/Plane ticket via MCP.

---

## 7. Phased Implementation Plan

### Phase 1: Core Engine & MVP Viewer (Days 1–4)
*   Initialize Rust workspace (`arch-core`, `arch-cli`) with lean `Cargo.toml` release profile.
*   Implement `schema.rs`, `git_reader.rs` (`gix`), `merger.rs`, and `diff.rs`.
*   Build `arch-lens mcp` (`rmcp`) and `arch-lens ui` (`axum` + `notify` SSE + `rust-embed`).
*   Scaffold React 19 + `@xyflow/react` v13 + `elkjs` Web Worker UI with 3-level drill-down, Flow viewer, Ticket/Branch Diff shade, and Component Inspector.
*   Write the AI Agent Skill (`SKILL.md`) for Claude Code / Cursor / Antigravity.

### Phase 2: Full Shades, Governance & AST Truth Check (Days 5–7)
*   Add **Testing**, **Infra**, and **Discovery/Governance** Shades plus approval gate badges and tag filters.
*   Add `Cmd+K` global search (`cmdk`) and `vscode://file/...` deep links in the Inspector Drawer.
*   Implement `ast_verify.rs` using `tree-sitter` for `arch-lens validate --ast`.

### Phase 3: CI Snapshots & External Status Badges (Week 2)
*   Add `arch-lens export --base main --head HEAD --out diff.html` for static interactive PR diff artifacts in CI.
*   Optional local proxy (`.arch/integrations.local.json`, gitignored) to fetch live Jira/Plane/GitHub status pills directly onto canvas nodes.

---

## 8. Quick-Start Bootstrap Commands

Run these commands to initialize the local `arch-lens` repository structure:

```bash
mkdir -p arch-lens/crates/arch-core/src arch-lens/crates/arch-cli/src arch-lens/ui
cd arch-lens
git init

# 1. Create workspace Cargo.toml
cat << 'EOF' > Cargo.toml
[workspace]
members = ["crates/arch-core", "crates/arch-cli"]
resolver = "2"

[profile.release]
opt-level = "z"
lto = "thin"
codegen-units = 1
strip = "symbols"
panic = "abort"
EOF

# 2. Initialize Rust crates
cargo init --lib crates/arch-core
cargo init --bin crates/arch-cli

# 3. Scaffold React + Vite + TypeScript frontend
npm create vite@latest ui -- --template react-ts
cd ui && npm install @xyflow/react elkjs zustand cmdk lucide-react && cd ..
```