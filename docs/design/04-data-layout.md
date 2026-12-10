# Data Layout in a Target Repository

Only the meaning layer is committed. The generated skeleton lives in a local on-disk index.

```text
<target-repo>/
├── .arch/
│   ├── config.json          # repo settings (governance, coverage paths, editor, languages, tickets)
│   ├── approvers.json       # who may approve what (used when enforcement is on)
│   ├── schema.json          # generated JSON Schema for editor autocomplete
│   ├── system.json          # Level 0–1: actors, external systems, containers (+ paths), infra
│   ├── flows/
│   │   └── *.arch.json      # cross-module flows and state machines
│   └── tickets/
│       ├── XAP-10.json      # epic record (kind: epic)
│       └── XAP-34.json      # ticket record: plan + frozen result
└── <source>/
    └── <module>/
        └── .arch.json       # meaning for this module: annotations on generated nodes, local flows
```

The skeleton index lives outside the repo in the user cache directory
(`~/.cache/arch-lens/<repo-id>/`): one SQLite file, keyed by blob hash (see 03 and 09).

## `config.json` (proposed shape)

```json
{
  "languages": ["java"],
  "defaultBranch": "main",
  "strictness": "onboarding",
  "governance": { "enforceApprovers": false },
  "testing": {
    "testPaths": ["src/test/**"],
    "coverage": [{ "format": "jacoco", "path": "target/site/jacoco/jacoco.xml" }]
  },
  "tickets": {
    "keyPattern": "[A-Z][A-Z0-9]+-\\d+",
    "urlTemplate": "https://yourco.atlassian.net/browse/{key}"
  },
  "editor": "vscode",
  "ignore": ["**/generated/**"]
}
```

## `approvers.json` (proposed shape)

```json
{
  "roles": {
    "arch":     ["owner@example.com"],
    "security": ["owner@example.com"],
    "product":  ["owner@example.com"]
  }
}
```

Identity is the git commit author email.

## `system.json` (proposed shape)

```json
{
  "actors": [{ "id": "sys:reader", "label": "Reader" }],
  "external": [{ "id": "ext:stripe", "label": "Stripe" }],
  "containers": [
    { "id": "sys:articles-api", "label": "Articles API", "kind": "service",
      "paths": ["services/articles/**"] }
  ],
  "infra": [
    { "id": "infra:redis.cache", "label": "Redis cache", "kind": "cache" },
    { "id": "infra:mongo.articles", "label": "Mongo articles", "kind": "database" }
  ],
  "edges": [{ "from": "sys:articles-api", "to": "infra:redis.cache", "relation": "uses" }]
}
```

## Module `.arch.json` (meaning only)

Annotates generated nodes by ID; it does not redeclare them:

```json
{
  "module": "articles",
  "description": "Article retrieval, caching and persistence",
  "annotations": {
    "java:com.acme.articles.ArticleService#fetchArticle(String)": {
      "description": "Cache-aside read",
      "tags": ["cache-aside"],
      "lifecycle": "live",
      "links": { "tickets": ["XAP-34"], "docs": [] },
      "infra": ["infra:redis.cache", "infra:mongo.articles"],
      "approvals": { "arch": { "status": "approved", "by": "owner@example.com", "date": "2026-12-10" } }
    }
  },
  "flows": [ { "id": "api:GET:/articles/:id", "type": "api", "steps": [ ] } ]
}
```

Differences from the original spec:
- Nodes are no longer declared by hand; the module file annotates generated IDs.
- `shades.prod` / `shades.test` paths are derived from extraction, not written.
- New files: `config.json`, `approvers.json`, `tickets/`.

## Ticket record (see 05 for semantics)

```json
{
  "id": "XAP-34",
  "kind": "ticket",
  "parent": "XAP-10",
  "title": "Cache article reads",
  "externalUrl": "https://…",
  "branch": "feat/XAP-34",
  "status": "in_progress",
  "plan": {
    "nodes": {
      "add":    ["java:com.acme.articles.ArticleService#sortResults(List)"],
      "modify": ["java:com.acme.articles.ArticleService#fetchArticle(String)"],
      "remove": []
    },
    "flows": { "add": ["api:GET:/articles/:id"], "modify": [], "remove": [] },
    "approvals": {}
  },
  "result": null
}
```

`result` is written at Gate 4 in the PR's last commit and then never changed: actual changes,
plan-vs-actual report, merge information.

An epic record has `"kind": "epic"`, a title, an optional parent, and no `plan`.
