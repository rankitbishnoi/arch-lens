//! The JSON Schema of the web API, which the UI's TypeScript types are made from.

use arch_core::query::{
    FlowSlice, GroupScreen, Level1, MembersScreen, Page, SearchResults, TicketNodes,
};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;

use super::{ErrorAnswer, RefList, Status};

/// Only for the schema: any answer of the web API.
#[derive(JsonSchema)]
#[schemars(
    title = "ArchLens API answer",
    description = "Any answer of the web API."
)]
#[serde(untagged)]
#[allow(dead_code)]
enum ApiAnswer {
    Error(ErrorAnswer),
    Status(Status),
    Refs(RefList),
    Level1(Level1),
    Group(GroupScreen),
    Members(MembersScreen),
    Page(Page),
    Flow(FlowSlice),
    Ticket(TicketNodes),
    Search(SearchResults),
}

/// The schema of every answer, as pretty JSON that is the same every time. It describes what is
/// written, so a field that is always there, if only as `null`, is required.
pub fn api_schema() -> String {
    let settings = SchemaSettings::draft2020_12().for_serialize();
    let schema = settings
        .into_generator()
        .into_root_schema_for::<ApiAnswer>();
    let mut text = serde_json::to_string_pretty(&schema).expect("a schema serializes");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name that is numbered by the order in which types are met would change when a type is added.
    #[test]
    fn names_do_not_depend_on_order() {
        let schema: serde_json::Value = serde_json::from_str(&api_schema()).unwrap();
        let names: Vec<_> = schema["$defs"].as_object().unwrap().keys().collect();

        assert!(
            names.iter().any(|name| *name == "Capped-Problem"),
            "{names:?}"
        );
        for name in names {
            let numbered = name.ends_with(|c: char| c.is_ascii_digit());
            assert!(!numbered || name == "Level1", "{name}");
        }
    }
}
