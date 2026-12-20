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

The skeleton index lives outside the repo, in the user's cache folder, one folder per
repository:

- macOS: `~/Library/Caches/arch-lens/<repo-id>/`;
- Linux: `$XDG_CACHE_HOME/arch-lens/<repo-id>/` when `XDG_CACHE_HOME` is an absolute path,
  otherwise `~/.cache/arch-lens/<repo-id>/`.

`<repo-id>` is the xxh3-64, in 16 hex digits, of the repository's common git directory, so
linked worktrees share one index. The folder holds numbered SQLite files (generations, keyed by
blob hash) and a pointer to the live one (see 03 and 09). `arch-lens cache clean` removes the
current repository's index, and `--all` every repository's, leaving files another ArchLens
process has open.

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

## Flow file `.arch/flows/*.arch.json` (proposed shape)

Cross-module flows and state machines. Same `flows` array as a module file, with no `module` and
no `annotations`:

```json
{
  "flows": [
    {
      "id": "journey:checkout",
      "type": "user_journey",
      "label": "Checkout",
      "tags": ["revenue"],
      "steps": [
        { "from": "sys:reader", "to": "sys:articles-api", "label": "place order" },
        { "from": "sys:articles-api", "to": "ext:stripe", "label": "charge card" }
      ]
    }
  ]
}
```

Steps run in array order; there is no `order` field.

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
      "add":    ["java:com.acme.articles.ArticleService#sortResults(java.util.List)"],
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

`status` is the tracker's delivery status copied as free text (`planned`, `in_progress`,
`in_review`, `done` or anything else). ArchLens shows it and never interprets it: whether work is
merged comes from git, and the tracker stays the source of truth for status. It will never become
a fixed set, since that would narrow the field.

The tracker link is `externalUrl` when the record has one, otherwise `tickets.urlTemplate` with
`{key}` replaced by the record's `id`, worked out when the record is read and never written into
it. Both come from committed files, so ArchLens never sets or hands out a link that is not
`http` or `https`, or that holds spaces or control characters. A link already in a
hand-written record is kept as it is.

**Keys.** A key matches the whole of `tickets.keyPattern` when a record is created or its parent
changes. The pattern uses the `regex-lite` syntax: no look-around or back-references, and `\d` is
`[0-9]`. Whatever the pattern, a key that ArchLens writes is 1 to 128 ASCII letters, digits, `-`,
`_` or `.`, starting with a letter or digit, not ending in `.` and not a Windows device name
(`CON`, `NUL` and the like), so no pattern can turn a key into a path. In a branch name of at
most 255 bytes, the key is the leftmost match with no letter or digit right before or after it;
under the default pattern `feat/UTF-8-support` gives `UTF-8`. Reading and listing records never apply the pattern, so changing it later hides no
history.

**Writing records.** ArchLens writes a record:
- with keys in alphabetical order at every level, two-space indents and a trailing newline, and
  each plan list (`add`, `modify`, `remove`) sorted with duplicates removed, so diffs stay small;
- atomically: a temporary file, flushed, renamed over the record, so a reader never sees half a
  record. An interrupted write can leave `.arch/tickets/.<KEY>.json.tmp-<pid>-<n>` behind; it is
  never read as a record and can be deleted;
- inside the working tree only, refusing a symbolic link at `.arch`, `.arch/tickets` or the
  record;
- under a lock on `.arch/tickets` held from reading the record to replacing it, so the `ui` and
  `mcp` processes never lose each other's changes. A writer waits up to 10 s for the lock. An
  update changes only the parts it names: the plan's nodes, its flows, or single approval gates;
- only when it is at most 1 MiB, and only on Unix: without a lock, a write elsewhere could
  overwrite a record finalized meanwhile.

A record written into an `.arch` that git ignores, or that is a nested repository, is written
but not listed at `WORKTREE`, since the git reader does not see those files.

Once `result` is not `null` the record is frozen and every further write is refused.

## Rules for every file

- **Schema:** `arch-lens schema` writes `.arch/schema.json` from the same Rust types that read
  these files. Any file may name it in an optional `"$schema"` key for editor completion.
- **Required fields (proposed):** `approvers.json` `roles`; module `module`; flow file `flows`;
  flow `id` and `type`; step `from` and `to`; approval `status`, `by` and `date`; ticket `id`,
  `kind` and `title`; system entries `id` and `label`; edge `from`, `to` and `relation`; coverage
  `format` and `path`. Everything else is optional.
- **Unknown fields are errors,** so a typo fails instead of being dropped, and a module file can
  never redeclare `nodes` or `edges`. Duplicate keys in `annotations`, `approvals` and `roles`
  are errors too.
- **Absent, not null:** writers leave out empty and default values. Readers treat `null` as
  absent for optional values that have no default (a string such as `parent` or `editor`, an
  optional enum such as `lifecycle`, `plan`, `result`). A list, a map, a nested object (a
  settings object such as `governance`, or `links`, `plan.nodes`, `plan.flows`), or a setting
  with a default (`strictness`, `governance.enforceApprovers`, `tickets.keyPattern`) must be
  absent or of its type, never `null`. A ticket's `result` is the exception for
  writers and is written as `null` until the record is finalized.
- **Compatibility (proposed rule):** once the first `.arch` file is committed, schema changes are
  additive only and new fields are optional. No field or value is renamed, removed or narrowed,
  no default changes (writers leave defaults out, so a file's meaning rests on them), and frozen
  ticket records always parse. Files are read at any ref, so an older `arch-lens` can
  still reject a file written for a newer schema; the fix is to upgrade.
