# Graph Model

## Two layers

The graph is the union of two layers that share node IDs.

| Layer | Written by | Contains | Stored | Can go stale? |
|---|---|---|---|---|
| **Skeleton** (generated) | ArchLens, with tree-sitter | Every source module, class, method, its file and line range, signature, body hash; imports; best-effort call edges | Not committed. Parsed once per file version into an on-disk index (SQLite, user cache directory); a ref is its list of files pointing into the index | No. Recomputed from code |
| **Meaning** (agent-written) | AI agents via MCP; approvals by humans | Levels 0–1 (system, actors, containers, infrastructure, external systems), flows, descriptions, tags, lifecycle, links (tickets, PRs, docs), infra bindings, approvals, ticket records with planned nodes | Committed JSON under `.arch/` and module `.arch.json` files | Yes. Guarded by the plan-vs-PR check and `validate` |

The canvas, MCP and diff query the merged graph through the index: a view asks for a slice or a
summary (Level 0–1 summaries, one group's children, one ticket's nodes) and nothing ever loads
the whole graph. This is what lets ArchLens handle repositories of 50k+ source files.

## Levels (C4 + arc42)

| Level | Meaning | Source |
|---|---|---|
| 0 System and context | Actors, external systems and SaaS, top-level deployables | Meaning layer (`.arch/system.json`) |
| 1 Containers and modules | Apps, services, workers, databases, caches, queues, internal domain modules. Until agents write them, the repository's build units, marked "inferred" | Meaning layer. Containers claim code paths. Inferred units come from build manifests |
| 2 Groups and types | Groups (directories under a build unit's source root, any depth, single-child chains folded), and inside them types, components and the free functions of each file; IaC resources declared by agents | Skeleton (core, from paths), meaning (annotations) |
| 3 Code and contracts | Methods, functions, constructors, endpoints, schemas, test suites | Skeleton, plus planned nodes from ticket records |

For Java, a group's label is its package, and Level 2 ends at classes. Level 3 is a method or
constructor. Fields are not nodes in v0.1 (decision log 17).

## Joining the layers

- A Level 1 container in `system.json` lists `paths` globs. Generated classes under those paths
  sit under that container. Code no container claims is shown in an "Unassigned" group and
  reported by the PR check.
- Meaning entries (descriptions, tags, links, lifecycle) attach to generated IDs.
- A ticket's planned node uses the ID the code **will** have once built, so plan and reality can
  be matched mechanically.

## Grouping

Groups are worked out by core from paths, never by a pack (decision log 30), because only some
languages name a group inside the file, and Rust can declare modules inside macros that tree-sitter
cannot see into.

- **Build unit:** a Maven or Gradle module, a Cargo crate (a package's library or one of its
  binaries, including one set by `[[bin]] path`), an npm or pnpm workspace package, a Go module
  or a `.csproj`, read from manifests.
- **Group:** the directory of a file under its unit's source root (`src/main/java`, the directory
  of the Rust crate's root file, `src` or the package root). Rust `foo.rs` and `foo/` are one
  group. A namespace declared in the file is its label. A Java file whose package differs from its
  directory is reported, and the package wins.
- **Folding:** a group whose only child is a group is shown as one step
  (`org.springframework.samples.petclinic`). A build unit keeps its own name.
- **Members of a group:** types, TypeScript components, and one "file" member per file that has
  free functions.
- **Split definitions:** methods written apart from their type join it, and each keeps its own file
  and span. The join is by name: same module, then the file's imports, then the only type of that
  name in the unit. An impl that cannot be joined stays where it is written, marked "unattached".
- **Tests** share their code's group and are marked as tests.

Grouping is visual only and never changes node IDs.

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
| contains (container → group → type → method) | Skeleton + `paths` | Exact |
| imports | Skeleton | Exact |
| calls | Skeleton | `resolved` or `guessed` (see 03) |
| uses / reads / writes / publishes / subscribes | Meaning layer | As written by the agent |

`guessed` edges are drawn dashed and can be hidden.

On the canvas, contains is never drawn as a line: it is the nesting itself. At Levels 1 and 2, the
other kinds between two boxes are merged into one line with a count (decision log 29). Individual
calls are drawn at Level 3.

## Flows (six universal types)

`user_journey`, `api`, `event`, `cron`, `state_machine`, `infra_crosscutting`, as in the original
spec. Flows are meaning-layer data: ordered steps `from → to` with labels, ticket links and tags.
They are what records links tree-sitter cannot see (events, DI by string token, callbacks).

A flow step pointing at a node that does not exist is drawn as a red dashed placeholder on the
canvas (decided, decision log 26). Validation lists it as a broken step, with the ID that is
missing. If the node was renamed since the base, it names the new ID. If the node may be in a file
that could not be read, it says that the step is in doubt (decision log 35). See 05 · Tickets, Epics
and the Plan-vs-PR Check, "What validation reports". What a plan-vs-PR check makes of a diff is in the
same page, "What the check reports".

## Diff semantics

- Added / modified / removed for nodes, edges and flow steps between any two refs.
- **Modified (decided, decision log 34):** for generated nodes, a change in body hash or signature.
  For meaning data, a change in any field except bookkeeping: everything under `approvals`, the
  ticket and pull request links, and a flow's `tickets`. A change in those is listed but does not
  turn a node amber. A changed annotation marks its node modified, and so everything around it,
  though no code changed. It follows a renamed node: an annotation left under the old ID is lost to
  the node.
- **Flows (decided, decision log 34):** matched by ID across files, and their steps by both ends and
  the label, then by both ends alone, which is a modified step. A flow whose steps only run in
  another order is modified. A flow is in no box, so it marks no parent.
- **`system.json`:** actors, external systems, containers and infrastructure are matched by ID, and
  relations by their ends and what they say. A change marks the system.
- **An `.arch` file that cannot be read on one side** makes what it declares on the other side not
  comparable, never removed or added. The same goes for a file past the limit on what is read, and
  for what may have moved into such a file.
- **Renames (decided, decision log 26 and 33):** removed + added with an identical body hash are
  paired as renamed/moved when something links the two and neither has another candidate. The link
  is the same parent (or one that moved or was renamed itself), the same file, or the same name when
  what is around each is still in both lists. Each pair says which. Two types also need members in
  common, because every type with no fields has the same hash; under two names, each has the same
  signature but for the name, and the same members as the other, more than half of them unchanged.
  Two types with no members pair only under one name with one signature. Types that moved and are
  otherwise the same are paired first, by name. Of those left, more than 16 with one body and one
  name, or 256 with one body and one set of members, are not paired. A constructor and a method
  never pair. What is under a renamed type goes with it by its place there, also when its body
  changed. A pair also says whether the signature or the body changed; a signature that names the
  renamed type besides declaring it is listed as changed, because hiding a changed annotation would
  be worse. A node that is not comparable is never paired.
- **The same ID in another file:** the same path matches first. When exactly one copy is then left
  on each side, the node moved. With more copies, each place is reported on its own, with a note
  when the other side still holds the ID elsewhere.
- **Not comparable:** a node is not called added or removed when its file cannot be trusted on it.
  That is so when its file on the side it is missing from has a problem (such as a syntax error), was
  refused by its pack, exists but was not indexed, or was stored by another pack version; and when
  its file is gone while a new file with the same name or namespace cannot be fully read. A node on
  both sides is not comparable when two pack versions give it different hashes, or when its body
  hash differs while a file with a problem lost something under it. A node only a file with a
  problem has, or one there that differs, is not comparable when the file's other version has a node
  of the same name and kind that this one lacks: an unclosed brace gives the methods after it other IDs. These nodes are
  counted apart and do not themselves mark a parent as changed, though their file does. What is still missed is listed in the query
  module's docs.
- **Every changed file in either index list is shown**, also when no node in it differs. Between
  two commits, so is one that should have been indexed and was not, and files no pack claims are
  counted. With `WORKTREE`, a changed file in neither list is not seen.
- With `WORKTREE` on one side, the diff compares the two stored lists by path and git blob ID, so
  it describes the working tree as it was last indexed.
- Symbolic links and submodules are never read. Between two commits, changed ones are counted, so a
  link that now leads elsewhere does not look like no change.
- A diff that would take more than 64 MiB, or read more than 2 GiB of stored files, is refused with
  an error. Its lists are never cut short, because a check that reads half a list would pass what it
  should fail.
- A changed child marks its parent "contains changes" so changes are visible from higher levels:
  every enclosing definition, every directory up to the root, the container and the system. A move
  marks both the old parents and the new ones. A changed file marks its directories, its container
  and the system too, and each parent counts its changed files and those that could not be fully
  compared: so a changed import, or a new file too large to index, is not lost. With `WORKTREE`, a
  new file that was not indexed is not seen, so it marks nothing.
