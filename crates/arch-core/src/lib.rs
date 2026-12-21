//! Core of ArchLens: the graph schema, git reading, the on-disk index, queries and diffs.

pub mod extract;
pub mod git_reader;
pub mod index;
mod meaning_write;
pub mod query;
pub mod schema;
pub mod scope;
pub mod tickets;
