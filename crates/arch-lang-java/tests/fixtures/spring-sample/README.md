# Spring sample

A small Java project in the controller → service → repository shape of a Spring service, used to
check the Java pack's extraction and to dogfood ArchLens end to end. It has no framework
dependencies: the wiring that a container would do is written by hand in `Application`, and the
unit tests use JUnit 5's names but are only compiled (against `../junit-stub`), never run.

## Layout

- `base/` is the whole project at the base commit: `pom.xml`, `src/main/java`, `src/test/java`.
- `ticket/` holds full copies of the files the "ticket" branch changes, at the same paths.
- `build-history.sh <dest>` builds a git repository in `<dest>`: `main` with `base/`, and
  `ticket` one commit later with `ticket/` copied over it. It runs git with no global or system
  config and fixed names and dates, so the commit ids are the same on every machine.
- `golden/base.nodes` and `golden/ticket.nodes` are the expected nodes at `main` and `ticket`,
  and `golden/ticket.diff` is the expected diff between them.
- `golden/base.edges` and `golden/ticket.edges` are the expected call edges at `main` and
  `ticket`.

To get a repository to point ArchLens at:

```sh
sh crates/arch-lang-java/tests/fixtures/spring-sample/build-history.sh /tmp/spring-sample
```

## What it covers

- Constructor injection at each layer: `ArticleController` → `ArticleService` →
  `ArticleRepository`.
- An interface with two implementations: `InMemoryArticleRepository` and
  `CachingArticleRepository`, which has a non-static inner class, `Entry`.
- Overloads, including varargs, a generic parameter and a method type variable:
  `find(long)` / `find(String)`, `tagged(String...)` / `tagged(List<String>)`, and
  `<T extends Article> T newer(T, T)`.
- A record (`Article`) and an enum (`ArticleStatus`), each with one declared method.
- Local classes, numbered as javac names them: two named `Lookup` in different methods of
  `CachingArticleRepository` (`$1Lookup` in `findById`, `$2Lookup` in `findBySlug`, each with a
  different method so the order shows in the lists), and `Age` in a method of the member class
  `Entry` (`$Entry$1Age`).
- A lambda and an anonymous class, which are not nodes.
- Unit tests under `src/test/java` that call production methods.

The ticket branch changes only `ArticleService`: it adds the private method `normalise(String)`,
changes the body of the public `find(String)` to call it (same signature, so the same ID), and
removes the public `count()`, which nothing called.

## Golden node lists

One node per line, `<id>` TAB `<path>`, sorted by ID in byte order, with `#` comment lines at
the top only. The path is relative to the project root. The lists are written by hand. The
header of each file states the ID rule and which declarations are nodes.

The fixture keeps to a plain service. The harder cases of the ID rule (wildcard imports, type
variables declared on a class, a type written both qualified and by simple name, types declared
in the file used as parameter types, compact record constructors, enum constants with bodies,
local classes inside lambdas, and annotation types) are covered by the small files in
`../java-edges/` instead, whose expected IDs are written in their tests.

## Golden diff

`golden/ticket.diff` holds one changed node per line, `<change>` TAB `<id>` TAB `<path>` TAB
`<what changed>`, sorted by ID, with `#` comment lines at the top only. It is written by hand from
the ticket change above. `ArticleService` itself is not in it: a type's body leaves out its
methods, so the class only contains the changes.

## Golden edge lists

One edge per line, `<from-id>` TAB `<to-id>` TAB `resolved` or `guessed`, sorted in byte order,
with `#` comment lines at the top only, and one edge per (from, to). Every label is `guessed`: the
Java pack uses no other. The lists are written by hand from the sources, by the rules under
"Calls" in the Java pack's crate docs. The header of each file says which true edge is missing and
what has no edge by design.

## What the tests here check, and what they don't

The tests in `crates/arch-lang-java/tests/spring_sample_*.rs` check that:

- `javac` compiles both versions (set `ARCH_LENS_REQUIRE_JAVAC=1` to fail instead of skipping
  when there is no JDK);
- the script builds the expected branches and diff, with pinned commit ids, whatever the
  caller's environment and with stray files (such as `.DS_Store`) left out of the commits;
- the golden lists are well formed and follow the ID syntax;
- every golden node is declared in its own file, by name and parameter count;
- the lambdas and the anonymous class stay in the source and out of the lists;
- the two lists differ by exactly the ticket change;
- the Java pack's extracted nodes equal the lists at `main` and `ticket`, as sets of (id, path),
  with no file flagged (`spring_sample_extract.rs`);
- the diff of `ticket` against `main`, through the index, equals the golden diff, and marks
  `ArticleService` as containing changes (`spring_sample_diff.rs`);
- every type in the lists matches a class file javac writes for it;
- the edge lists are well formed, one edge per pair, between golden nodes, all `guessed`, and
  differ by exactly the ticket change;
- the call edges the index joins equal the edge lists at `main` and `ticket`
  (`spring_sample_edges.rs`);
- every edge is a call javac compiled: the caller's method, or a lambda javac moved out of it,
  invokes the target's class, name and parameter types.

When a fixture file changes on purpose, the pinned commit ids in `spring_sample_history.rs`
change with it; update them in the same commit.
