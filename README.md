# ArchLens

A git-native map of your codebase for people and coding agents. One binary (`arch-lens`) works as
a CLI, an MCP server and a local web canvas.

ArchLens generates every module, class and method from the code with tree-sitter, for any branch,
straight from git. Agents add what code can't show (systems, infrastructure, runtime flows, ticket
plans) through MCP. You then see what a ticket, an epic or a branch changed, from the whole system
down to a single method, and a plan-vs-PR check catches changes nobody planned.

**Status:** v0.1 in progress. The workspace, CI, the `.arch` schema, the git reader, the UI shell,
the language-pack registry and the ticket-record store are built; Java extraction is next. The first release targets Java
on macOS arm64 and Linux x86_64. Windows is not supported in v0.1.

## Build

You need the Rust toolchain pinned in `rust-toolchain.toml` and Node 24 (`ui/.nvmrc`). From the
repository root:

```sh
make
```

This exports the schema, generates the UI's TypeScript types from it, builds the UI and builds
`target/release/arch-lens` with the UI inside it. The first run downloads the UI's npm packages.
In a git repository, `arch-lens ui` then serves the UI at <http://127.0.0.1:7317/> and opens it in the
browser (`--port` for another port, `--no-open` for no browser). `arch-lens cache clean` removes the current
repository's index from your cache folder (`--all`: every repository's).

CI runs these make targets on Linux and macOS: `make fmt-check clippy build test ui-lint
ui-typecheck check-types`, then `make` and `make smoke`. `make msrv` and `make check-docs` run
once, on Linux.

## Design

- [Overview and vision](docs/design/00-overview.md)
- [Decision log](docs/design/01-decision-log.md)
- [Graph model](docs/design/02-graph-model.md)
- [Extraction and accuracy](docs/design/03-extraction-and-accuracy.md)
- [Data layout in a target repository](docs/design/04-data-layout.md)
- [Tickets, epics and the plan-vs-PR check](docs/design/05-tickets-epics-and-checks.md)
- [Shades and UI](docs/design/06-shades-and-ui.md)
- [Governance and approvals](docs/design/07-governance.md)
- [MCP tools and the agent kit](docs/design/08-mcp-and-agent-kit.md)
- [Tech stack and resource budget](docs/design/09-tech-stack-and-budget.md)
- [Delivery plan](docs/design/10-delivery-plan.md)
- [Open questions](docs/design/11-open-questions.md)

The original blueprint is kept in
[archlens_initial_project_specification.md](archlens_initial_project_specification.md); the
design documents above win where they differ.

## Security

To report a vulnerability, follow [SECURITY.md](SECURITY.md). Please don't open a public issue.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT licence ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this work, as defined in the Apache-2.0 licence, shall be dual licensed as above, without any
additional terms or conditions.
