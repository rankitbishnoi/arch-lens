//! Whether Lombok may add members to a type: "Generated members" in the crate docs.

use std::collections::HashSet;

use tree_sitter::Node;

use super::Walker;
use crate::scope::type_segments;

/// The annotations `java.lang` brings into every file.
const JAVA_LANG_ANNOTATIONS: [&str; 5] = [
    "Deprecated",
    "FunctionalInterface",
    "Override",
    "SafeVarargs",
    "SuppressWarnings",
];

/// What the file's imports say about Lombok.
#[derive(Default)]
pub(super) struct Lombok {
    /// Simple names a single import brings from Lombok.
    names: HashSet<String>,
    /// Whether an on-demand import, or the file's own package, can bring in any of its names.
    on_demand: bool,
    /// Names from single imports that qualify no parameter type (`java.lang`'s and the file's
    /// own package's), so the walker's imports leave them out.
    others: HashSet<String>,
}

impl Lombok {
    /// Notes the import of `target`, or, when `wildcard`, of everything under it.
    pub(super) fn import(&mut self, target: &str, wildcard: bool) {
        if !is_lombok(target) {
            return;
        }
        if wildcard {
            self.on_demand = true;
        } else if let Some((_, simple)) = target.rsplit_once('.') {
            self.names.insert(simple.to_owned());
        }
    }

    /// Notes a name that a single import from elsewhere supplies.
    pub(super) fn supplied(&mut self, simple: &str) {
        self.others.insert(simple.to_owned());
    }

    /// Notes the file's package, whose types need no import.
    pub(super) fn package(&mut self, package: &str) {
        self.on_demand |= is_lombok(package);
    }
}

fn is_lombok(name: &str) -> bool {
    name == "lombok" || name.starts_with("lombok.")
}

impl Walker<'_, '_> {
    /// Whether `node`, a declaration or a parameter, carries an annotation that is or may be
    /// Lombok's, as seen from the scopes open now.
    pub(super) fn has_lombok_annotation(&self, node: Node<'_>) -> bool {
        // Annotations are modifiers, except those after a method's type parameters, which are
        // the declaration's own children.
        let among = |parent: Node<'_>| {
            let mut cursor = parent.walk();
            parent
                .named_children(&mut cursor)
                .filter(|c| matches!(c.kind(), "annotation" | "marker_annotation"))
                .filter_map(|a| a.child_by_field_name("name"))
                .any(|name| self.is_lombok_name(name))
        };
        let mut cursor = node.walk();
        among(node)
            || node
                .named_children(&mut cursor)
                .filter(|c| c.kind() == "modifiers")
                .any(among)
    }

    fn is_lombok_name(&self, name: Node<'_>) -> bool {
        // A name that cannot be read is in a part that did not parse, so the file is flagged.
        let Ok(segments) = type_segments(self.bytes, name) else {
            return false;
        };
        let Some((first, rest)) = segments.split_first() else {
            return false;
        };
        if (*first == "lombok" && !rest.is_empty()) || self.lombok.names.contains(*first) {
            return true;
        }
        self.lombok.on_demand && !self.is_supplied(first)
    }

    /// Whether something other than Lombok supplies annotation name `first` to this file.
    fn is_supplied(&self, first: &str) -> bool {
        JAVA_LANG_ANNOTATIONS.contains(&first)
            || self.imports.contains_key(first)
            || self.lombok.others.contains(first)
            || self.scopes.iter().any(|s| s.types.contains(first))
    }

    /// Whether a member of type declaration `node` carries such an annotation: a field, a
    /// method, a constructor, an enum constant, a member type or a record component. The type's
    /// own scope is open.
    pub(super) fn has_lombok_member(&self, node: Node<'_>) -> bool {
        let annotated = |parent: Node<'_>| {
            let mut cursor = parent.walk();
            parent
                .named_children(&mut cursor)
                .any(|c| self.has_lombok_annotation(c))
        };
        if node.kind() == "record_declaration"
            && node
                .child_by_field_name("parameters")
                .is_some_and(annotated)
        {
            return true;
        }
        let Some(body) = node.child_by_field_name("body") else {
            return false;
        };
        let mut cursor = body.walk();
        annotated(body)
            || body
                .named_children(&mut cursor)
                .filter(|c| c.kind() == "enum_body_declarations")
                .any(annotated)
    }
}
