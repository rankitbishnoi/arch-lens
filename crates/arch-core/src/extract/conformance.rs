//! Checks for a pack's own tests.
//!
//! These panic on failure, like assertions, and are meant to be called from tests only.

use std::fmt::Write as _;

use super::registry::extract_with;
use super::{
    BodyHash, Definition, DefinitionKind, FileExtraction, ImportTarget, LanguagePack, TypeRef,
    Visibility,
};

/// Extracts `bytes` twice and panics if the two results differ, after core's checks.
pub fn assert_deterministic(pack: &dyn LanguagePack, bytes: &[u8]) {
    let first = extract_with(pack, bytes);
    let second = extract_with(pack, bytes);
    assert!(
        first == second,
        "pack {} gave different output for the same bytes:\nfirst:  {first:?}\nsecond: {second:?}",
        pack.name()
    );
}

/// A short, stable digest of what `pack` returns for each input, after core's checks, with what
/// it says each import names.
///
/// Pin it in the pack's tests next to the pack's version, over a fixture that exercises the
/// pack. When the output changes, the digest changes: raise the version, then update the pinned
/// digest. The digest depends only on the output, not on how it was produced.
pub fn output_digest(pack: &dyn LanguagePack, inputs: &[&[u8]]) -> String {
    let mut text = String::new();
    for (i, bytes) in inputs.iter().enumerate() {
        let _ = writeln!(text, "input {i}");
        match extract_with(pack, bytes) {
            Ok(x) => write_extraction(&mut text, pack, &x),
            Err(e) => {
                let _ = writeln!(text, "error\t{}\t{}", opt(e.line), esc(&e.message));
            }
        }
    }
    BodyHash::of(text.as_bytes()).to_string()
}

fn write_extraction(text: &mut String, pack: &dyn LanguagePack, x: &FileExtraction) {
    let _ = writeln!(text, "namespace\t{}", some(x.namespace.as_deref()));
    for d in &x.definitions {
        write_definition(text, d);
    }
    for i in &x.imports {
        let target = match pack.import_target(x, i) {
            None => "-".to_owned(),
            Some(ImportTarget::Node { id, label }) => format!("node={},{}", esc(&id), esc(&label)),
            Some(ImportTarget::Namespace(name)) => format!("namespace={}", esc(&name)),
        };
        let _ = writeln!(
            text,
            "import\t{}\t{}\t{:?}\t{}\t{}\t{target}",
            esc(&i.target),
            some(i.binds.as_deref()),
            i.kind,
            i.wildcard,
            i.line
        );
    }
    for c in &x.calls {
        let receiver_type = match &c.receiver_type {
            Some(t) => type_ref(t),
            None => "-".to_owned(),
        };
        let arguments: Vec<String> = c
            .arguments
            .iter()
            .map(|a| a.as_ref().map_or_else(|| "-".to_owned(), type_ref))
            .collect();
        let _ = writeln!(
            text,
            "call\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            opt(c.caller),
            esc(&c.name),
            some(c.receiver.as_deref()),
            receiver_type,
            c.arity,
            arguments.join(","),
            c.line
        );
    }
    for p in &x.problems {
        let _ = writeln!(text, "problem\t{}\t{}", opt(p.line), esc(&p.message));
    }
}

fn write_definition(text: &mut String, d: &Definition) {
    let kind = match d.kind {
        DefinitionKind::Type => "type",
        DefinitionKind::Callable => "callable",
    };
    let visibility = match d.visibility {
        Visibility::Public => "public",
        Visibility::Restricted => "restricted",
        Visibility::Private => "private",
    };
    let supertypes: Vec<String> = d.supertypes.iter().map(type_ref).collect();
    let _ = writeln!(
        text,
        "def\t{}\t{kind}\t{}\t{}\t{}\t{}..{}\t{}\t{visibility}\t{}\t{}\t{}\t{}",
        esc(&d.id),
        esc(&d.pack_kind),
        esc(&d.label),
        some(d.parent.as_deref()),
        d.lines.start,
        d.lines.end,
        esc(&d.signature),
        esc(&d.visibility_text),
        d.body_hash
            .map_or_else(|| "-".to_owned(), |h| h.to_string()),
        supertypes.join(","),
        d.generated_members
    );
}

fn opt(value: Option<u32>) -> String {
    value.map_or_else(|| "-".to_owned(), |v| v.to_string())
}

/// `-` for none, `=` and the escaped text for a value, so `None` and `Some("")` differ.
fn some(value: Option<&str>) -> String {
    value.map_or_else(|| "-".to_owned(), |v| format!("={}", esc(v)))
}

fn type_ref(t: &TypeRef) -> String {
    format!("={}{}", esc(&t.name), if t.resolved { "" } else { "?" })
}

/// Escapes the separators the digest text uses, so different values cannot run together.
fn esc(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace('?', "\\?")
}

#[cfg(test)]
mod tests {
    use super::esc;

    #[test]
    fn esc_escapes_every_separator() {
        assert_eq!(esc("a\\b\tc\nd,e?f"), r"a\\b\tc\nd\,e\?f");
    }
}
