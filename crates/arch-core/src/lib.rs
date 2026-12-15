//! Core of ArchLens: the graph schema, git reading, the on-disk index, queries and diffs.

// The index is built on SQLite. Keep the dependency linked, without an unused-dependency
// warning, until the index module uses it.
use rusqlite as _;

pub mod extract;
pub mod git_reader;
mod meaning_write;
pub mod schema;
pub mod tickets;
