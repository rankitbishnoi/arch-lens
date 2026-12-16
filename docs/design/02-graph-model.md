# Graph Model

## Two layers

The graph is the union of two layers that share node IDs.

| Layer | Written by | Contains | Stored | Can go stale? |
|---|---|---|---|---|
| **Skeleton** (generated) | ArchLens, with tree-sitter | Every source module, class, method, its file and line range, signature, body hash; imports; best-effort call edges | Not committed. Parsed once per file version into an on-disk index (SQLite, user cache directory); a ref is its list of files pointing into the index | No. Recomputed from code |
| **Meaning** (agent-written) | AI agents via MCP; approvals by humans | Levels 0–1 (system, actors, containers, infrastructure, external systems), flows, descriptions, tags, lifecycle, links (tickets, PRs, docs), infra bindings, approvals, ticket records with planned nodes | Committed JSON under `.arch/` and module `.arch.json` files | Yes. Guarded by the plan-vs-PR check and `validate` |

The canvas, MCP and diff query the merged graph through the index: a view asks for a slice or a
summary (Level 0–1 summaries, one container's classes, one ticket's nodes) and nothing ever loads
the whole graph. This is what lets ArchLens handle repositories of 50k+ source files.

## Levels (C4 + arc42 semantic zoom)

| Level | Meaning | Source |
|---|---|---|
| 0 System and context | Actors, external systems and SaaS, top-level deployables | Meaning layer (`.arch/system.json`) |
| 1 Containers and modules | Apps, services, workers, databases, caches, queues, internal domain modules | Meaning layer. Containers claim code paths |
| 2 Components | Classes and their grouping (e.g. Java packages); IaC resources declared by agents | Skeleton (classes), meaning (annotations) |
| 3 Code and contracts | Methods, functions, constructors, endpoints, schemas, test suites | Skeleton, plus planned nodes from ticket records |

For Java, Level 2 is a class grouped visually by package (decided, decision log 26); Level 3 is a
method or constructor. Fields are not nodes in v0.1 (decided, decision log 17).

## Joining the layers

- A Level 1 container in `system.json` lists `paths` globs. Generated classes under those paths
  sit under that container. Code no container claims is shown in an "Unassigned" group and
  reported by the PR check.
- Meaning entries (descriptions, tags, links, lifecycle) attach to generated IDs.
- A ticket's planned node uses the ID the code **will** have once built, so plan and reality can
  be matched mechanically.

## Node IDs

**Scheme** (decided, deterministic, derived from code):

- Java class: `java:com.acme.articles.ArticleService`
- Java method: `java:com.acme.articles.ArticleService#fetchArticle(String)` (parameter types in
  the ID so overloads differ)
- Java constructor: `java:com.acme.articles.ArticleService#<init>(ArticleRepo)`
- Member class: `java:com.acme.articles.ArticleService$Cache`
- Local class: `java:com.acme.articles.ArticleService$1Local`, in javac's binary-name style
  `Outer$<k>Name`. A local class is any type declaration that is not a direct member of a type
  body or of the compilation unit: one in a method, a constructor, an initializer or a
  switch-expression block in a field initializer (decision log 17). The numbers are positional, as
  in javac: adding an earlier local class of the same name, even inside a lambda where it is not a
  node, renumbers the later ones. A local class inside an anonymous class body or an enum constant
  body is numbered under that class (`Anon$1$1L`).
- Annotation element: `java:com.acme.articles.Audited#value()`
- A class in the default package: `java:Name`, its javac binary name
- Agent-written nodes (containers, infra, external systems) use their own namespace, e.g.
  `sys:articles-api`, `infra:redis.cache`, `ext:stripe`.

**Parameter types (decision log 16, rule D).** Qualified through single-type imports, except an
import from `java.lang` or the file's own package and any static import; same-package, `java.lang`
and wildcard-imported types stay simple names; a simple name resolves to the nearest declaration
in lexical scope, type variables included, as javac does, and one that resolves to a type declared
in the file stays as written; generic arguments erased; every type variable in scope, of the
method and of each enclosing type, erased to its first bound (`Object` if none); varargs and
brackets after the name written as `[]`. For example
`java:com.acme.articles.repository.ArticleRepository#save(com.acme.articles.model.Article)` and
`java:com.acme.articles.Application#main(String[])`.

A definition whose ID would contain a name that is not valid UTF-8 (its own name, its package, an
enclosing type or a parameter type) is skipped and reported as a problem, not given a lossy ID.

**Not nodes in v0.1 (decision log 17):** fields, implicit constructors, a record's generated
accessors and canonical constructor (a declared compact constructor is a node), enum constants
(with or without a body), lambdas, anonymous classes, and anything declared inside a lambda, an
anonymous class body or an enum constant body, a local class there included.

Rust and TypeScript schemes are defined with their language packs.

## Edges

| Kind | Source | Confidence |
|---|---|---|
| contains (container → class → method) | Skeleton + `paths` | Exact |
| imports | Skeleton | Exact |
| calls | Skeleton | `resolved` or `guessed` (see 03) |
| uses / reads / writes / publishes / subscribes | Meaning layer | As written by the agent |

`guessed` edges are drawn dashed and can be hidden.

## Flows (six universal types)

`user_journey`, `api`, `event`, `cron`, `state_machine`, `infra_crosscutting`, as in the original
spec. Flows are meaning-layer data: ordered steps `from → to` with labels, ticket links and tags.
They are what records links tree-sitter cannot see (events, DI by string token, callbacks).

A flow step pointing at a node that does not exist is drawn as a red dashed placeholder on the
canvas (decided, decision log 26). **Proposed:** it is also an error in `validate`.

## Diff semantics

- Added / modified / removed for nodes, edges and flow steps between any two refs.
- **Modified (proposed):** for generated nodes, a change in body hash or signature. For meaning
  data, a change in any field except bookkeeping (approval dates and the like are shown in the
  inspector but do not turn a node amber).
- **Renames (decided, decision log 26):** removed + added with an identical body hash are paired as
  renamed/moved.
- A changed child marks its parent "contains changes" so changes are visible from higher levels.
