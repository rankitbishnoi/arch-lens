//! The meaning layer: the committed `.arch` files, their Rust types, and the JSON Schema
//! generated from those types.
//!
//! Six file kinds: [`ConfigFile`], [`ApproversFile`], [`SystemFile`], [`ModuleFile`],
//! [`FlowFile`] and [`TicketRecord`]. Read one with [`parse_file`]; find which kind a path holds
//! with [`FileKind::detect`]. Writers leave out empty and default values.

mod approvers;
mod common;
mod config;
mod flow;
mod load;
mod module;
mod system;
mod ticket;

pub use approvers::ApproversFile;
pub use common::{Annotation, Approval, ApprovalStatus, Lifecycle, Links};
pub use config::{
    ConfigFile, Coverage, CoverageFormat, DEFAULT_KEY_PATTERN, Governance, Strictness, Testing,
    TicketSettings,
};
pub use flow::{Flow, FlowFile, FlowType, Step};
pub(crate) use load::shown;
pub use load::{FileKind, MeaningFile, Position, SchemaError, parse_file};
pub use module::ModuleFile;
pub use system::{Container, Infra, Relation, SystemEdge, SystemEntry, SystemFile};
pub(crate) use ticket::is_web_link;
pub use ticket::{ChangeSet, Plan, TicketKind, TicketRecord};

/// Only for the generated schema: any one of the six file kinds.
#[derive(schemars::JsonSchema)]
#[schemars(
    title = "ArchLens meaning layer",
    description = "Any file under .arch/ or a module's .arch.json."
)]
#[serde(untagged)]
#[allow(dead_code)]
enum AnyMeaningFile {
    Config(ConfigFile),
    Approvers(ApproversFile),
    System(SystemFile),
    Module(ModuleFile),
    Flow(FlowFile),
    Ticket(TicketRecord),
}

/// The JSON Schema (draft 2020-12) for every meaning-layer file: an `anyOf` over the six kinds,
/// each under `$defs`.
pub fn json_schema() -> schemars::Schema {
    schemars::schema_for!(AnyMeaningFile)
}

/// [`json_schema`] as the text `arch-lens schema` writes: pretty JSON with a trailing newline,
/// the same bytes every time.
pub fn json_schema_string() -> String {
    let mut text = serde_json::to_string_pretty(&json_schema()).expect("a schema serializes");
    text.push('\n');
    text
}
