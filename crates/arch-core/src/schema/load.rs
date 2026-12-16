//! Reading meaning-layer files: which kind a path holds, and parsing with errors that name the
//! file and the field.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_path_to_error::Segment;

use super::approvers::ApproversFile;
use super::common::DUPLICATE_KEY;
use super::config::ConfigFile;
use super::flow::FlowFile;
use super::module::ModuleFile;
use super::system::SystemFile;
use super::ticket::TicketRecord;
use crate::meaning_write::MAX_FILE_BYTES;

/// The six kinds of committed meaning-layer file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileKind {
    /// `.arch/config.json`
    Config,
    /// `.arch/approvers.json`
    Approvers,
    /// `.arch/system.json`
    System,
    /// A module's `.arch.json`
    Module,
    /// `.arch/flows/<name>.arch.json`
    Flow,
    /// `.arch/tickets/<KEY>.json`
    Ticket,
}

impl FileKind {
    /// The kind of meaning file at `path`, a repository-relative path with `/` separators, or
    /// `None` if the path holds no meaning file (`.arch/schema.json` is generated, not meaning).
    pub fn detect(path: &str) -> Option<FileKind> {
        match path {
            ".arch/config.json" => return Some(FileKind::Config),
            ".arch/approvers.json" => return Some(FileKind::Approvers),
            ".arch/system.json" => return Some(FileKind::System),
            _ => {}
        }
        if let Some(name) = path.strip_prefix(".arch/flows/") {
            return (!name.contains('/')
                && name.len() > ".arch.json".len()
                && name.ends_with(".arch.json"))
            .then_some(FileKind::Flow);
        }
        if let Some(name) = path.strip_prefix(".arch/tickets/") {
            return (!name.contains('/') && name.len() > ".json".len() && name.ends_with(".json"))
                .then_some(FileKind::Ticket);
        }
        let in_arch_dir = path.starts_with(".arch/") || path.contains("/.arch/");
        let is_module = path == ".arch.json" || path.ends_with("/.arch.json");
        (is_module && !in_arch_dir).then_some(FileKind::Module)
    }
}

/// A parsed meaning-layer file of any kind. Serializes as the file itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MeaningFile {
    /// `.arch/config.json`
    Config(ConfigFile),
    /// `.arch/approvers.json`
    Approvers(ApproversFile),
    /// `.arch/system.json`
    System(SystemFile),
    /// A module's `.arch.json`
    Module(ModuleFile),
    /// `.arch/flows/<name>.arch.json`
    Flow(FlowFile),
    /// `.arch/tickets/<KEY>.json`
    Ticket(TicketRecord),
}

impl MeaningFile {
    /// Which kind of file this is.
    pub fn kind(&self) -> FileKind {
        match self {
            MeaningFile::Config(_) => FileKind::Config,
            MeaningFile::Approvers(_) => FileKind::Approvers,
            MeaningFile::System(_) => FileKind::System,
            MeaningFile::Module(_) => FileKind::Module,
            MeaningFile::Flow(_) => FileKind::Flow,
            MeaningFile::Ticket(_) => FileKind::Ticket,
        }
    }
}

/// Parses `text` as a file of `kind`. `file` is only used in the error.
///
/// Text over 1 MiB, the most ArchLens writes to such a file, is refused before any of it is
/// parsed: reading JSON takes up to 24 times its size in memory.
pub fn parse_file(kind: FileKind, file: &Path, text: &str) -> Result<MeaningFile, SchemaError> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(SchemaError {
            file: file.to_path_buf(),
            location: String::new(),
            field: None,
            position: None,
            message: format!(
                "{} bytes, over the limit of {MAX_FILE_BYTES} bytes for one `.arch` file",
                text.len()
            ),
        });
    }
    let value = serde_json::from_str::<Value>(text);
    if let Ok(value) = &value {
        json_types_match_schema(kind, file, value)?;
    }
    let parsed = parse_kind(kind, file, text)?;
    // Both reads use serde_json's grammar and depth limit, so text the typed read accepted was
    // also read as a value and checked above. Never accept a file that was not checked.
    if let Err(error) = value {
        return Err(SchemaError::from_serde_json(
            file,
            String::new(),
            None,
            error,
        ));
    }
    Ok(parsed)
}

fn parse_kind(kind: FileKind, file: &Path, text: &str) -> Result<MeaningFile, SchemaError> {
    Ok(match kind {
        FileKind::Config => MeaningFile::Config(parse(file, text)?),
        FileKind::Approvers => MeaningFile::Approvers(parse(file, text)?),
        FileKind::System => MeaningFile::System(parse(file, text)?),
        FileKind::Module => MeaningFile::Module(parse(file, text)?),
        FileKind::Flow => MeaningFile::Flow(parse(file, text)?),
        FileKind::Ticket => {
            let record: TicketRecord = parse(file, text)?;
            if let Err(rule) = record.validate() {
                return Err(SchemaError {
                    file: file.to_path_buf(),
                    location: format!("/{}", rule.field),
                    field: Some(rule.field.to_owned()),
                    position: None,
                    message: rule.message.to_owned(),
                });
            }
            MeaningFile::Ticket(record)
        }
    })
}

fn parse<T: DeserializeOwned>(file: &Path, text: &str) -> Result<T, SchemaError> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = serde_path_to_error::deserialize(&mut deserializer)
        .map_err(|error| SchemaError::from_serde(file, error))?;
    deserializer
        .end()
        .map_err(|error| SchemaError::from_serde_json(file, String::new(), None, error))?;
    Ok(value)
}

/// One step of a location: an object key or an array index.
enum Token {
    Key(String),
    Index(usize),
}

/// serde reads two shapes the schema forbids: an array standing in for a struct (fields filled
/// by position) and `{"api": null}` standing in for the enum value `api`. Before the typed read,
/// this walks the file alongside the generated schema and rejects exactly those two. Every other
/// mismatch is left to the typed read, which reports its line.
fn json_types_match_schema(kind: FileKind, file: &Path, value: &Value) -> Result<(), SchemaError> {
    let defs = &schema_value()["$defs"];
    let name = match kind {
        FileKind::Config => ConfigFile::schema_name(),
        FileKind::Approvers => ApproversFile::schema_name(),
        FileKind::System => SystemFile::schema_name(),
        FileKind::Module => ModuleFile::schema_name(),
        FileKind::Flow => FlowFile::schema_name(),
        FileKind::Ticket => TicketRecord::schema_name(),
    };
    let root = defs
        .get(name.as_ref())
        .unwrap_or_else(|| panic!("the generated schema has no $defs entry {name}"));
    let mut path = Vec::new();
    let Some((found, expected)) = mismatch(defs, root, value, &mut path) else {
        return Ok(());
    };
    Err(SchemaError {
        file: file.to_path_buf(),
        location: path
            .iter()
            .map(|token| match token {
                Token::Key(key) => format!("/{}", escape(key)),
                Token::Index(index) => format!("/{index}"),
            })
            .collect(),
        field: path.iter().rev().find_map(|token| match token {
            Token::Key(key) => Some(key.clone()),
            Token::Index(_) => None,
        }),
        position: None,
        message: format!("invalid type: {found}, expected {expected}"),
    })
}

/// The generated schema as JSON, built and checked once per process. The check covers every
/// `$defs` entry, so a schema the walk cannot follow fails on the first file parsed, whatever
/// its content, never on the first file that happens to reach the odd field.
fn schema_value() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let schema = serde_json::to_value(super::json_schema()).expect("a schema serializes");
        let defs = &schema["$defs"];
        for (name, def) in defs.as_object().expect("the schema has $defs") {
            if let Err(problem) = walkable(defs, def) {
                panic!("the schema walk cannot follow $defs/{name}: {problem}");
            }
        }
        schema
    })
}

/// Schema keywords the walk understands.
const KNOWN_KEYWORDS: &[&str] = &[
    "$ref",
    "anyOf",
    "oneOf",
    "type",
    "properties",
    "additionalProperties",
    "items",
    "required",
    "const",
    "enum",
    "default",
    "description",
    "title",
];

/// Checks that `schema` and everything below it uses only shapes [`mismatch`] understands.
fn walkable(defs: &Value, schema: &Value) -> Result<(), String> {
    let Value::Object(keywords) = schema else {
        return Ok(());
    };
    if let Some(unknown) = keywords
        .keys()
        .find(|k| !KNOWN_KEYWORDS.contains(&k.as_str()))
    {
        return Err(format!("unhandled keyword {unknown}"));
    }
    if let Some(reference) = keywords.get("$ref") {
        let name = reference
            .as_str()
            .and_then(|r| r.strip_prefix("#/$defs/"))
            .ok_or_else(|| format!("non-local $ref {reference}"))?;
        defs.get(name)
            .ok_or_else(|| format!("$ref to a missing entry {name}"))?;
    }
    if let Some(branches) = keywords.get("anyOf") {
        let branches = branches.as_array().ok_or("anyOf is not a list")?;
        if branches.iter().filter(|b| b["type"] != "null").count() != 1 {
            return Err("anyOf other than one schema or null".to_owned());
        }
        for branch in branches {
            walkable(defs, branch)?;
        }
    }
    if let Some(branches) = keywords.get("oneOf") {
        let branches = branches.as_array().ok_or("oneOf is not a list")?;
        if !branches.iter().all(|b| b["const"].is_string()) {
            return Err("oneOf other than string constants".to_owned());
        }
    }
    if let Some(properties) = keywords.get("properties") {
        for property in properties
            .as_object()
            .ok_or("properties is not an object")?
            .values()
        {
            walkable(defs, property)?;
        }
    }
    for key in ["additionalProperties", "items"] {
        if let Some(sub) = keywords.get(key) {
            walkable(defs, sub)?;
        }
    }
    Ok(())
}

/// The first array standing in for a struct, or object standing in for a string enum, in
/// `value`, as (found, expected), leaving its location in `path`. Assumes the schema passed
/// [`walkable`].
fn mismatch(
    defs: &Value,
    schema: &Value,
    value: &Value,
    path: &mut Vec<Token>,
) -> Option<(&'static str, &'static str)> {
    let Value::Object(keywords) = schema else {
        return None;
    };
    if let Some(name) = keywords
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        return mismatch(defs, &defs[name], value, path);
    }
    if let Some(branches) = keywords.get("anyOf").and_then(Value::as_array) {
        if value.is_null() {
            return None;
        }
        let only = branches.iter().find(|b| b["type"] != "null")?;
        return mismatch(defs, only, value, path);
    }
    let string_enum = ["oneOf", "enum", "const"]
        .iter()
        .any(|k| keywords.contains_key(*k));
    match value {
        Value::Object(_) if string_enum => Some(("an object", "a string")),
        Value::Array(_) if keywords.contains_key("properties") => Some(("an array", "an object")),
        Value::Array(items) => {
            // Look the item schema up before touching `path`, so a position with no `items`
            // leaves nothing behind for the next mistake's pointer.
            let item_schema = keywords.get("items")?;
            items.iter().enumerate().find_map(|(i, item)| {
                path.push(Token::Index(i));
                let found = mismatch(defs, item_schema, item, path);
                if found.is_none() {
                    path.pop();
                }
                found
            })
        }
        Value::Object(fields) => fields.iter().find_map(|(key, item)| {
            let sub = keywords
                .get("properties")
                .and_then(|p| p.get(key))
                .or_else(|| keywords.get("additionalProperties"))?;
            path.push(Token::Key(key.clone()));
            let found = mismatch(defs, sub, item, path);
            if found.is_none() {
                path.pop();
            }
            found
        }),
        _ => None,
    }
}

/// A meaning-layer file that does not match its schema.
///
/// Parts of it come from the file (keys, values, the path), so print it through `Display`, which
/// escapes control characters and shortens long parts.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SchemaError {
    /// The file, as given to [`parse_file`].
    pub file: PathBuf,
    /// Where in the file, as a JSON Pointer (RFC 6901); empty for the top level. For a missing
    /// field it points at the object that lacks it.
    pub location: String,
    /// The field at fault: the missing, unknown or duplicate key, or the last key on the path.
    pub field: Option<String>,
    /// Line and column, when the error came from reading the text; `None` for checks made
    /// against the schema.
    pub position: Option<Position>,
    /// What is wrong.
    pub message: String,
}

/// A place in a file's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Position {
    /// 1-based line.
    pub line: usize,
    /// Column on that line, as serde_json counts it.
    pub column: usize,
}

impl SchemaError {
    fn from_serde(file: &Path, error: serde_path_to_error::Error<serde_json::Error>) -> Self {
        let path = error.path();
        let location: String = path
            .iter()
            .filter_map(|segment| match segment {
                Segment::Seq { index } => Some(index.to_string()),
                Segment::Map { key } | Segment::Enum { variant: key } => Some(escape(key)),
                Segment::Unknown => None,
            })
            .map(|token| format!("/{token}"))
            .collect();
        let last_key = path.iter().rev().find_map(|segment| match segment {
            Segment::Map { key } => Some(key.clone()),
            _ => None,
        });
        Self::from_serde_json(file, location, last_key, error.into_inner())
    }

    fn from_serde_json(
        file: &Path,
        location: String,
        last_key: Option<String>,
        error: serde_json::Error,
    ) -> Self {
        let message = error.to_string();
        let field = named_key(&message, last_key);
        let position = match error.line() {
            0 => None,
            line => Some(Position {
                line,
                column: error.column(),
            }),
        };
        SchemaError {
            file: file.to_path_buf(),
            location,
            field,
            position,
            message,
        }
    }
}

/// The field an error is about. serde names a missing or duplicate struct field at the start of
/// its message (``missing field `name` ``); struct field names never contain a backtick. For an
/// unknown field the path already ends at the key. A duplicate map key, which comes from the
/// file, is cut at the last backtick before the position serde appends.
fn named_key(message: &str, last_key: Option<String>) -> Option<String> {
    if let Some(rest) = message
        .strip_prefix("missing field `")
        .or_else(|| message.strip_prefix("duplicate field `"))
    {
        return rest.split('`').next().map(str::to_owned);
    }
    if let Some(rest) = message.strip_prefix(DUPLICATE_KEY) {
        let end = rest.rfind("` at line ").or_else(|| rest.rfind('`'))?;
        return Some(rest[..end].to_owned());
    }
    last_key
}

/// Escapes one JSON Pointer reference token.
fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Most characters of one part of an error that `Display` shows: half from the start, half
/// from the end, so the end of serde's message (what was expected, and where) survives.
const SHOWN_CHARS: usize = 300;

/// Characters that can hide or reorder text on screen: control characters, bidirectional
/// overrides and isolates, zero-width characters, and line and paragraph separators.
pub(crate) fn hides_text(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// `text` made safe for a terminal or a log: characters that hide text escaped, at most
/// [`SHOWN_CHARS`] characters kept.
pub(crate) fn shown(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let half = SHOWN_CHARS / 2;
    let kept: Vec<&[char]> = if chars.len() > SHOWN_CHARS {
        vec![&chars[..half], &chars[chars.len() - half..]]
    } else {
        vec![&chars[..]]
    };
    let mut out = String::new();
    for (i, part) in kept.iter().enumerate() {
        if i > 0 {
            out.push('…');
        }
        for &c in *part {
            if hides_text(c) {
                out.extend(c.escape_unicode());
            } else {
                out.push(c);
            }
        }
    }
    out
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.location.is_empty() {
            "(root)".to_owned()
        } else {
            shown(&self.location)
        };
        write!(
            f,
            "{}: {at}: {}",
            shown(&self.file.display().to_string()),
            shown(&self.message)
        )
    }
}

impl std::error::Error for SchemaError {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::walkable;

    fn audit(def: serde_json::Value) -> Result<(), String> {
        let defs = json!({ "Known": { "type": "string" } });
        walkable(&defs, &def)
    }

    #[test]
    fn the_generated_schema_is_walkable() {
        let schema = serde_json::to_value(super::super::json_schema()).unwrap();
        for (name, def) in schema["$defs"].as_object().unwrap() {
            assert_eq!(walkable(&schema["$defs"], def), Ok(()), "{name}");
        }
    }

    #[test]
    fn walkable_rejects_shapes_the_walk_cannot_follow() {
        let cases = [
            (
                json!({ "type": "object", "properties": { "note": { "type": "string", "maxLength": 5 } } }),
                "unhandled keyword maxLength",
            ),
            (
                json!({ "type": "array", "items": { "allOf": [] } }),
                "unhandled keyword allOf",
            ),
            (
                json!({ "type": "object", "additionalProperties": { "format": "date" } }),
                "unhandled keyword format",
            ),
            (
                json!({ "anyOf": [ { "type": "string" }, { "type": "integer" } ] }),
                "anyOf other than one schema or null",
            ),
            (
                json!({ "anyOf": [ { "$ref": "#/$defs/Known" }, { "type": "null", "minimum": 0 } ] }),
                "unhandled keyword minimum",
            ),
            (
                json!({ "oneOf": [ { "const": "a" }, { "type": "object" } ] }),
                "oneOf other than string constants",
            ),
            (
                json!({ "$ref": "#/$defs/Missing" }),
                "$ref to a missing entry Missing",
            ),
            (
                json!({ "$ref": "https://example.com/other.json" }),
                "non-local $ref \"https://example.com/other.json\"",
            ),
        ];
        for (def, problem) in cases {
            assert_eq!(audit(def.clone()), Err(problem.to_owned()), "{def}");
        }
    }

    #[test]
    fn walkable_accepts_the_shapes_the_walk_follows() {
        let def = json!({
            "type": "object",
            "description": "d",
            "required": ["a"],
            "properties": {
                "a": { "$ref": "#/$defs/Known" },
                "b": { "anyOf": [ { "$ref": "#/$defs/Known" }, { "type": "null" } ], "default": null },
                "c": { "type": "array", "items": { "type": "string" } },
                "d": { "oneOf": [ { "const": "x", "type": "string", "description": "x" } ] },
                "e": { "type": "object", "additionalProperties": true }
            },
            "additionalProperties": false
        });
        assert_eq!(audit(def), Ok(()));
    }
}
