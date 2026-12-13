# Contributing to ArchLens

## Changelog

[CHANGELOG.md](CHANGELOG.md) lists every change a user of `arch-lens` can see.

A pull request that changes a user-visible path adds an entry under `## [Unreleased]`:

- `crates/*/src/`
- `crates/*/Cargo.toml`
- `ui/src/`

Put the entry under Added, Changed, Deprecated, Removed, Fixed or Security. Name the command or
crate and lead with what a user can now do. If the change needs no entry (a refactor, or tests
only), say why in the pull request description.

A change that only contributors notice, such as a new CI check or test fixture, may add an entry
that starts "For contributors:".

Changelog entries and the other documents name no issue-tracker keys; `make check-docs` fails on
one.
