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
- `arch-core` turns the files of any branch, commit or `WORKTREE` into definitions, imports and
  call sites through language packs, chosen by file extension. Files no pack claims are counted.
  A file a pack cannot handle, or whose content cannot be read, is flagged and the run goes on;
  in `WORKTREE`, a file that cannot be read while listing still stops the run. Each result records
  the pack and the pack version that produced it.
- `arch-lens ui` serves the web UI built into the binary on 127.0.0.1, on a free port, and prints
  its URL. The UI is a placeholder page for now.
- For contributors: CI checks every pull request on Linux and macOS (format, lint, build, tests,
  the UI checks and a smoke test of the release binary), and once on Linux for the oldest
  supported Rust and the docs. Each check is a `make` target, so a local run matches CI.
- For contributors: a small Java project with a two-branch history and hand-written lists of the
  nodes expected from it, for testing the Java language pack.
- For contributors: installing the UI's npm packages no longer runs their install scripts
  (`ui/.npmrc`). Dependabot proposes Cargo, npm and GitHub Actions updates every week, and a
  weekly job checks the locked Rust and npm dependencies against published security advisories.

[Unreleased]: https://github.com/rankitbishnoi/arch-lens/commits/main
