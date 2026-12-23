//! Imports as written, and call sites: who calls, the name, the receiver as written, how many
//! arguments, and the line. Types are not worked out (see "Calls" in the crate docs).

use arch_core::extract::{CallSite, Import, ImportKind};
use tree_sitter::Node;

use super::{PendingCall, Walker, line_of};
use crate::scope::text;
use crate::tokens::COMMENTS;

impl<'t> Walker<'_, 't> {
    /// Keeps an import for the output: `target` as written, from an import that parsed.
    pub(super) fn keep_import(
        &mut self,
        node: Node<'_>,
        target: &str,
        is_static: bool,
        wildcard: bool,
    ) {
        let Some(line) = line_of(node) else { return };
        if self.import_list.len() >= self.limits.imports {
            self.imports_over.at(node);
            return;
        }
        if !self.call_text.charge(target.len()) {
            self.call_text_over.at(node);
            return;
        }
        let kind = if is_static {
            ImportKind::StaticMember
        } else {
            ImportKind::Type
        };
        let mut import = Import::new(target, kind, line);
        if wildcard {
            import = import.wildcard();
        }
        self.import_list.push(import);
    }

    /// Records `node` if it is a call.
    pub(super) fn observe(&mut self, node: Node<'t>) {
        if !matches!(
            node.kind(),
            "method_invocation" | "object_creation_expression" | "explicit_constructor_invocation"
        ) {
            return;
        }
        // Checked before anything is read: receivers can nest, so reading each one of a crafted
        // file could take far longer than the file is long.
        if self.call_text.is_over() {
            self.call_text_over.at(node);
            return;
        }
        if self.calls.len() >= self.limits.calls {
            self.calls_over.at(node);
            return;
        }
        let receiver = match node.kind() {
            "method_invocation" => self.method_receiver(node),
            "explicit_constructor_invocation" => node
                .child_by_field_name("constructor")
                .map(|c| Receiver::Dotted(vec![c.kind()])),
            _ => None,
        };
        let name = match node.kind() {
            "method_invocation" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| text(self.bytes, n).ok());
                let Some(name) = name else { return };
                name
            }
            _ => "<init>",
        };
        let Some(line) = line_of(node) else { return };
        // Counted before it is copied.
        let size = name
            .len()
            .saturating_add(receiver.as_ref().map_or(0, Receiver::uncounted));
        if !self.call_text.charge(size) {
            self.call_text_over.at(node);
            return;
        }
        let mut site = CallSite::new(name, arity(node), line);
        if let Some(receiver) = receiver {
            site = site.with_receiver(receiver.written());
        }
        let caller = self
            .frames
            .last()
            .and_then(|f| f.def_at)
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.def.as_ref())
            .map(|d| d.seq);
        self.calls.push(PendingCall { caller, site });
    }

    /// The receiver of a method call: `None` for an unqualified call, and for a receiver that is
    /// neither a name nor `new T(..)`.
    fn method_receiver(&self, call: Node<'t>) -> Option<Receiver<'_>> {
        let object = call.child_by_field_name("object")?;
        if object.kind() == "object_creation_expression" {
            let ty = object.child_by_field_name("type")?;
            // Such receivers can nest, so the text is counted before it is read, whether or not
            // it turns out to be readable.
            if !self.call_text.charge(ty.byte_range().len()) {
                return None;
            }
            return Some(Receiver::New(text(self.bytes, ty).ok()?));
        }
        let mut out = Vec::new();
        // From the last part to the first. `Outer.super.m()` holds its `super` beside `Outer`.
        let mut node = object;
        if has_super(call, object) {
            out.push("super");
        }
        loop {
            match node.kind() {
                "identifier" | "this" | "super" => {
                    out.push(text(self.bytes, node).ok()?);
                    break;
                }
                "field_access" => {
                    let field = node.child_by_field_name("field")?;
                    out.push(text(self.bytes, field).ok()?);
                    let inner = node.child_by_field_name("object")?;
                    if has_super(node, inner) {
                        out.push("super");
                    }
                    node = inner;
                }
                _ => return None,
            }
        }
        out.reverse();
        Some(Receiver::Dotted(out))
    }
}

/// A receiver as written.
enum Receiver<'b> {
    /// Names joined with dots.
    Dotted(Vec<&'b str>),
    /// `new` and the type.
    New(&'b str),
}

impl Receiver<'_> {
    /// The bytes not counted yet: the type after `new` is counted before it is read.
    fn uncounted(&self) -> usize {
        match self {
            Receiver::Dotted(parts) => parts.iter().fold(parts.len().saturating_sub(1), |n, p| {
                n.saturating_add(p.len())
            }),
            Receiver::New(_) => "new ".len(),
        }
    }

    fn written(&self) -> String {
        match self {
            Receiver::Dotted(parts) => parts.join("."),
            Receiver::New(ty) => format!("new {ty}"),
        }
    }
}

/// Whether `node` holds a `super` of its own, beside its `object`.
fn has_super(node: Node<'_>, object: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|c| c.kind() == "super" && c.id() != object.id())
}

/// The number of arguments of a call.
fn arity(call: Node<'_>) -> u32 {
    let Some(arguments) = call.child_by_field_name("arguments") else {
        return 0;
    };
    let mut cursor = arguments.walk();
    let count = arguments
        .named_children(&mut cursor)
        .filter(|c| !COMMENTS.contains(&c.kind()))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}
