# Changelog

All notable changes to ArchLens are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `arch-lens`, one binary built from a Cargo workspace of three crates (`arch-core`,
  `arch-lang-java`, `arch-cli`). It needs Rust 1.95 or later; `make` builds the release binary
  with the UI inside it. `arch-lens --version` prints the version.
- `arch-lens schema` writes the JSON Schema of the `.arch` files to `.arch/schema.json`, or to
  `--out <path>`, for editor completion. It replaces a symbolic link at the target rather than
  following it, and on the default path refuses a symlinked `.arch/`.
- `arch-core` reads the six kinds of `.arch` file (config, approvers, system, module, flow and
  ticket record) strictly: unknown fields, wrong shapes, and duplicate keys in the annotation,
  approval and role maps are errors that name the file and the JSON Pointer, with the field and
  the line where known.
- `arch-core` reads any branch, tag or commit straight from git without checking it out, as well
  as the files on disk (`WORKTREE`), and reports the files and line ranges changed between two of
  them. It never starts a `git` process.
- `arch-core` refuses to read a file over 4 MiB, an `.arch` file over 1 MiB, or a listing over
  64 MiB (4 MiB for one directory), with an error that names the path and the size, so one huge
  file or a tree built to repeat itself cannot use up memory. `ReadLimits` changes the file and
  listing ceilings when a repository is opened. Listing `WORKTREE` still includes a larger file,
  and refuses a tracked `.gitignore` over 1 MiB; looking up one file refuses only for those in the
  folders above it, and reads no others, whatever characters its name has.
- `arch-core` leaves out a file whose path is longer than 4,096 bytes and counts it, together with
  those whose path is not UTF-8, so that a few crafted kilobytes cannot fill memory with copies of
  one path. `IndexReport::skipped` gives the count to whoever indexes, and a plan check or a
  validation that left out such a file does not say it is complete. Files in a folder on disk that
  cannot be opened are still left out without a count.
- `arch-core` also stops comparing past a set amount of work, so comparing two commits, or two
  versions of one file, cannot run for minutes on crafted input. Two commits whose changed
  directories come to more than the listing ceiling are refused with an error, never with part of
  the list; two commits that can each be listed are never refused for that. Two versions of a file that would take too long to compare line
  by line come back as `LineChanges::WholeFile`, which covers every line and says the ranges are not
  the real ones. That can also happen to a long file that changed in very many separate places, such
  as every other line of 150,000. The line limits are for one file, so comparing thousands of
  crafted files line by line can still take long, and so can files and directories stored as deltas
  on one huge object or with padded compressed data.
- `arch-core` turns the files of any branch, commit or `WORKTREE` into definitions, imports and
  call sites through language packs, chosen by file extension. Files no pack claims are counted.
  A file a pack cannot handle, or whose content cannot be read or is too large, is flagged and the
  run goes on; in `WORKTREE`, a file that cannot be read while listing still stops the run. A file
  that declares the same definition id twice is flagged and keeps the first; members of a later
  copy that lie outside the kept one are left out. Each result records the pack and the pack
  version that produced it.
- `arch-core` creates and updates ticket records in `.arch/tickets/`. Each write is atomic,
  stays inside the repository without following symbolic links, and comes out with sorted keys
  and sorted plan lists, so diffs stay small. An update changes only what it names, such as the
  plan's nodes or one approval, and a lock keeps two ArchLens processes from losing each other's
  changes. Keys are checked against `tickets.keyPattern` and can be found in branch names. A
  finalized record (one with a `result`) refuses every further write. A record's tracker link
  falls back to `tickets.urlTemplate`. ArchLens never sets or hands out a link that is not
  `http` or `https`, and keeps one already in a hand-written record. The ticket records at any branch, commit or `WORKTREE` can
  be listed, with each broken record reported beside the others; in `WORKTREE` a file that
  cannot be read still stops the listing. A ticket's `status` is
  documented as free text copied from the tracker.
- `arch-lang-java` reads Java source. Every class, interface, enum, record and annotation type,
  member and local types included, every method and constructor, and every annotation element
  becomes a definition with an id that tells overloads apart, follows javac's names for member
  and local classes, and does not change when the file is reformatted. Each also has its lines,
  signature, visibility and a body hash that ignores comments and the
  whitespace between tokens. Lambdas, anonymous
  classes and what is declared inside them are not definitions, and code generated by tools
  such as Lombok is not seen. A file with a syntax error keeps the definitions that can be read
  and is flagged. No command runs the Java pack yet.
- `arch-lang-java` limits what one file may cost. It refuses a file over 4 MiB, one that takes
  over 4,000,000 parser steps, or one whose ids come to over 16 MiB of text, with an error that
  names the limit. It leaves out definitions nested deeper than 256 scopes, or with an id over
  16 KiB, and flags the file. The limits never depend on time, so a file gives the same result on
  every machine. They don't fully bound the parser yet: a small crafted file can still make
  ArchLens hang, run out of memory or crash.
- `arch-core` can keep what the language packs extract in an on-disk index in the user's cache
  directory, one folder per repository, so a file is parsed once per version of its content and
  of its pack: indexing again parses nothing, a branch that changed 3 files parses those 3, and a
  new pack version parses only that pack's files. It keeps each branch's, commit's and working
  tree's list of files, finds definitions by id, by name or by parent, up to a limit the caller
  sets, and searches their names by word or prefix. It indexes files on several threads with at
  most 4 MiB of source being parsed at once, reports its progress, keeps its write-ahead log
  under 256 MB while other processes read the index, and deletes stored files no list uses any
  more in small commits. One thing can still take the log past 256 MB for a moment: a crafted file
  with very many definitions, stored in a commit of its own. A stored file whose checksum does not
  match is reported as damaged when
  a process first reads it. Several ArchLens processes can share one index, and only one of
  them indexes at a time; the others wait, and say that they are waiting. No command uses the
  index yet. Until the Java parser is
  bounded, a crafted Java file can make indexing crash or hang every time it starts on that
  repository, and a hung run keeps every other process from indexing it until it is stopped.
- `arch-core` can update the index for only the files that changed: `Index::update_worktree` takes
  the paths that were edited, added, renamed or deleted, and the working tree's list comes out as
  indexing it again would make it. One changed file takes milliseconds in a repository of 50,000,
  where indexing again reads every file. Many changes at once, or a changed ignore rule, take one
  listing of the names. The work of one call is bounded, and it returns what it left for the next.
  It asks its caller, at least every 200 files, whether git is writing them, and waits while it
  is. One file that cannot be read does not stop an update of the others.
  `ReaderHandle::watch_plan` says which folders a file watcher should watch.
- `arch-cli` has a file watcher, `arch_cli::watcher::Watcher`, that keeps the index of the working
  tree up to date while files change. It takes no processor time while nothing does. A burst of
  changes, such as a switch to another branch, leads to one update and one event, and it waits
  while git is writing. It also tells when a branch, a tag or the current commit changes. Ignored
  folders are left out. Where Linux allows too few watched folders, it says so and goes by what is
  staged, committed or checked out. No command starts it yet.
- `arch-core` no longer takes seconds to list or look up files on macOS in a repository made to
  have thousands of paths that differ only in upper and lower case.
- `arch-core` can confine what a caller such as an agent or a browser page sends to the one
  repository a server was started for. It refuses a repository owned by another user unless
  `safe.directory` allows it, and accepts only plain paths inside the working tree. It checks a
  request's `Host`, `Origin` and `Sec-Fetch-Site` headers so pages on other sites can't use the
  local server. Revisions are limited to `HEAD`, branch, tag and remote-branch names and commit
  ids. Expressions such as `HEAD~1`, `:/text` or `@{1}` are refused everywhere the reader takes a
  revision. `arch-lens ui` checks its repository and its requests this way.
- `arch-core` rebuilds a damaged index instead of failing: SQLite's CORRUPT or NOTADB, a
  checksum that does not match, or a failed check replaces it with an empty one, at most once an
  hour per repository in a process, and callers are told to index their sources again.
  `Index::check` runs SQLite's integrity check and the full-text check without holding up
  another process's indexing checkpoint. Every other error is still reported as it is.
- `arch-lens cache clean` removes the current repository's index from the user's cache
  (`--all`: every repository's), skipping files another ArchLens process has open, and lists what
  it removed and what was in use.
- `arch-core`'s index keeps each file's type and callable counts and its namespace, and a
  version for each file list that rises whenever the list changes, so a summary of a whole
  branch reads one row per file. Its files are now named `index-v2-*`: the first run after
  upgrading indexes every file again, and `cache clean` leaves the old `index-v1-*` files, which
  can be deleted by hand.
- `arch-core` answers the first questions the canvas and MCP will ask, from the index and the
  committed `.arch` files together: a Level 0-1 summary from `system.json` with each container's
  files, types and callables and an Unassigned box for code no container claims; one flow's
  steps, each marked as code, a system entry or missing (and the tickets that plan it); one
  ticket's planned nodes, each marked as there, planned or missing, and whether each of its
  flows exists; and text search with each hit's container. Flow and search answers carry each
  annotation once, by node id, and a flow end names at most 16 of the tickets that plan it, with
  their total. Every answer is capped, comes from one snapshot of one branch, and reports the
  `.arch` files or container patterns it could not use instead of failing.
- `arch-core` answers the screens below Level 1: a container's screen and each directory group
  under it, with every chain of single-child folders folded into one box (`src/main/java/com/acme`
  becomes one step); the types and top-level functions of a group's files; and what is declared
  under any type or method. Each screen shows at most 30 boxes in one order (largest first, then
  by label) and folds the rest into "N more", which pages 100 at a time and says when the branch
  has moved on since the screen was answered. Every screen, Level 1 included, can be asked
  against a base branch: sizes and folding then come from both, and each box says which of the
  two it is in. A screen whose boxes would take more than 64 MiB to work out, such as a folder
  of a very great many files, or whose container's folder tree would take more than 256 MiB, is
  refused with an error that says so.
- `arch-core` compares any two indexed refs, or a ref and `WORKTREE`, definition by definition:
  what was added, modified (signature or body), removed, or moved to another file, with how many
  changes each enclosing type, folder and container holds, up to the whole system. Reformatting
  and moved lines are not changes. A definition in a file with a syntax error, one that could not
  be read, or one stored by another version of its language pack is reported as not comparable,
  with the reason, where calling it removed or added would be a guess. Every changed file in the
  index is listed even when no definition in it differs. Between two commits, changed symbolic
  links and submodules, which are never read, are counted. A diff that would take more than 64
  MiB, or read more than 2 GiB of stored files, is refused with an error that says so, never cut
  short. No command shows a diff yet.
- `arch-core`'s diffs pair a renamed class or method with what it was, instead of showing it as
  removed and added: two with the same body, a link between them (the same file, the same parent,
  or the same name in two classes that stay) and no other candidate. Each pair says what linked it.
  The members of a renamed class go with it. A class is never paired on its body alone, since all
  classes with no fields share one.
- Each folder, container and type in a diff counts its changed files, and those that could not be
  fully compared. A changed import, or between two commits a new file too large to index, now marks
  its folder and container as changed.
- `arch-core`'s diffs cover the `.arch` files: flows with each step added, removed or relabelled,
  annotations, and the actors, containers, infrastructure and relations of `system.json`. A changed
  annotation marks its type or method as changed, also after a rename. Approvals and links to
  tickets and pull requests are listed but mark nothing. What a file that cannot be read on one side
  declares is reported as not comparable, never as removed.
- `arch-core` can answer Level 1 with what changed against a base branch
  (`Query::level1_with_changes`): the changed definitions and files of each container, of the
  folded ones together and in all. The counts are kept until a branch or an `.arch` file is read
  again with other content. When the diff is refused for its size, Level 1 still answers and says why
  it has no counts.
- `arch-core` checks the `.arch` files against the code with `Query::validate`: every flow step and
  annotation whose class or method is not there, and the first error of every `.arch` file that cannot
  be used, `config.json` and `approvers.json` included, with its place in the file. Given a base
  branch, it names the new id of what was renamed. Something that may be in a source file that could
  not be fully read is marked as in doubt, with the file. Not every such case can be told, so the
  report also lists every source file that was not fully read. It lists the first 5,000 findings of
  each kind, with exact totals. No command runs it yet.
- `arch-core` compares a ticket's plan with what its branch changed since the merge-base
  (`Query::check`, with `check_inputs` to find the default branch, the base and the ticket key). Each
  planned node and flow is reported as built, built another way (with both ids after a rename), not
  built or unsure, and each change the plan does not name is listed. It also lists new code that no
  container claims and ticket records whose key is not their file name, and carries the validation
  report. It works on a branch, a commit or `WORKTREE`. When there is no base, no usable plan, or the
  diff is refused, it says so. A definition whose lines were edited without changing it, such as by a
  comment, is listed as `touched`, after everything else. Comparing lines has one limit for the whole
  check, and the report names every file it left out and why; no change to the code is lost that way.
  No command runs it yet.
- `arch-core` stores each file's imports and call sites, and can join them to the definitions of a
  branch, commit or `WORKTREE` with `Index::call_edges`, each edge labelled `resolved` or
  `guessed` with the lines of each, through a hook each language pack can implement. The
  index's files are now named `index-v5-*`: the first run after upgrading indexes every file again,
  and `cache clean` leaves the files of older versions (`index-v4-*`, `index-v3-*`, `index-v2-*` and their
  `.indexing.lock`), which can be deleted by hand.
- `arch-core` lists the callers of a method or constructor in a branch, commit or `WORKTREE` with
  `Index::callers`, without going through every file: the index now stores which names each file
  calls. An answer comes in pages of at most 1,000 files and says how many files are left to look
  through. `Index::files_calling` gives the files that call one name, and the docs of
  `arch-lang-java` say which names to ask for to find the files whose call edges a change can alter,
  and the two rare cases this misses. Language packs can say what a call's target is named with
  `LanguagePack::call_labels`.
- `arch-core` stores what each file imports, by the type or the namespace each import names, as the
  first step to lines between boxes; no screen shows it yet. Language packs say what an import names
  with `LanguagePack::import_target`, and `arch-lang-java` does: the class for `import a.B`, the
  member class for `import a.B.C`, the class a static import takes its member from, and the package
  for `import a.*`. The first Level 1 on a branch no longer reads past each file's stored calls.
- `arch-lang-java` links Java calls to the methods and constructors they probably reach, from the
  types a file shows for variables, fields and arguments, and through supertypes. Every edge is
  `guessed`, and a call has at most one: where several methods could be meant, or the type is not
  in the project, there is none. A call through an interface links to the interface's method. The
  pack also marks the types Lombok may add members to. Its version is 5, so Java files are parsed
  again once. `Foo.Bar` never means a top-level class named `Foo$Bar`, nor the other way round.
- `arch-lens ui` serves the web UI for the repository it is started in, on 127.0.0.1 at port 7317,
  prints the URL and opens it in the browser. `--port` chooses another port (0 takes a free one)
  and `--no-open` leaves the browser alone. A port that is in use is an error that names it. The
  first Ctrl-C lets answers finish for up to 3 seconds, and a second one stops at once. Outside a
  git repository, without a working tree, or in a repository of another user that `safe.directory`
  does not allow, it does not start. The UI is a placeholder page for now.
- `arch-lens ui` answers `GET /api/refs` with the repository's branches, remote branches and tags,
  up to 10,000 of each with the total, and what `HEAD` is. What leads to no commit, or only through
  an annotated tag of over 1 MiB, is left out and counted. Pages of other websites are refused, and
  no other site can show the UI in a frame. The TypeScript types of this and of the coming answers
  are generated into `ui/src/types/api.ts`.
- The web UI follows the system's light or dark setting. Its colours, type scale and spacing come
  from one token sheet, `ui/src/styles/tokens.css`, which the canvas will build on.
- For contributors: CI checks every pull request on Linux and macOS (format, lint, build, tests,
  the UI checks and a smoke test of the release binary), and once on Linux for the oldest
  supported Rust and the docs. Each check is a `make` target, so a local run matches CI.
- For contributors: a small Java project with a two-branch history and hand-written lists of the
  nodes expected from it, for testing the Java language pack.
- For contributors: installing the UI's npm packages no longer runs their install scripts
  (`ui/.npmrc`). Dependabot proposes Cargo, npm and GitHub Actions updates every week, and a
  weekly job checks the locked Rust and npm dependencies against published security advisories.

### Changed

- `arch-core` query answers name their fields in camelCase (`alsoIn`, `plannedBy`, `flowType`,
  `limitFiles`) and keep their values in snake_case, as the `.arch` files do. Level 1 answers
  carry `snapshots` (the branch asked about and the base branch) where they carried `snapshot`,
  `level1` takes an optional base branch, and each container box says which branch it is in
  (`presence`). Snapshots carry a `systemDigest`, and the errors gain `NoSuchGroup`, `NoSuchNode`,
  `Stale` and `ScreenTooLarge`. A flow step's ends
  are `exists`, `system` or `missing` (`EndStatus`), and a ticket's planned nodes and flows are
  `exists`, `planned` or `missing` (`PlanStatus`, which replaces a planned flow's `exists` flag).
  The Unassigned box never folds into "N more" on Level 1. A container whose id is `unassigned`,
  or repeats an earlier container's id, is reported and claims nothing.
- The file watcher of `arch-cli` rests at most 5 seconds after an update, so a save shows soon also
  after a slow one. It rested four times as long as the update took, without a limit. When many slow
  updates follow each other, it now uses more processor time.

[Unreleased]: https://github.com/rankitbishnoi/arch-lens/commits/main
