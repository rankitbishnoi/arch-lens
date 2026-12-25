//! Imports as written, and call sites: who calls, the name, the receiver as written, how many
//! arguments, and the line. Also the likely types of receivers and arguments, by rule D, from the
//! variables in scope (see "Calls" in the crate docs).

use std::rc::Rc;

use arch_core::extract::{CallSite, Import, ImportKind, TypeRef};
use tree_sitter::Node;

use super::{CALLABLE_KINDS, PendingCall, Walker, line_of, spread_type};
use crate::limits::{ARGUMENT_BYTES, NoId};
use crate::scope::{Resolver, dimension_count, text};
use crate::tokens::COMMENTS;
use crate::variables::TypeName;

impl<'b, 't> Walker<'b, 't> {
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
        let receiver_type = self.receiver_type(node);
        let arguments = self.argument_types(node);
        // Counted before it is copied.
        let types = std::iter::once(&receiver_type).chain(&arguments).flatten();
        let size = types.fold(
            name.len()
                .saturating_add(receiver.as_ref().map_or(0, Receiver::uncounted))
                .saturating_add(arguments.len().saturating_mul(ARGUMENT_BYTES)),
            |n, ty| n.saturating_add(ty.len()),
        );
        if !self.call_text.charge(size) {
            self.call_text_over.at(node);
            return;
        }
        let stored = |ty: Rc<str>| TypeRef::unresolved(&*ty);
        let mut site = CallSite::new(name, arity(node), line)
            .with_arguments(arguments.into_iter().map(|a| a.map(stored)).collect());
        if let Some(receiver) = receiver {
            site = site.with_receiver(receiver.written());
        }
        if let Some(ty) = receiver_type {
            site = site.with_receiver_type(stored(ty));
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
    fn method_receiver(&self, call: Node<'t>) -> Option<Receiver<'b>> {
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

    /// The likely type of what `call` is made on: `this`, `super`, or a type by rule D.
    fn receiver_type(&mut self, call: Node<'t>) -> TypeName {
        match call.kind() {
            "object_creation_expression" => self.written_type(call.child_by_field_name("type")?),
            "explicit_constructor_invocation" => {
                self.own(call.child_by_field_name("constructor")?.kind())
            }
            _ => match call.child_by_field_name("object") {
                None => Some(Rc::from("this")),
                Some(object) if has_super(call, object) => None,
                Some(object) => self.expression_type(object),
            },
        }
    }

    /// The likely types of `call`'s arguments, or nothing when none is known.
    fn argument_types(&mut self, call: Node<'t>) -> Vec<TypeName> {
        let Some(list) = call.child_by_field_name("arguments") else {
            return Vec::new();
        };
        let mut cursor = list.walk();
        let types: Vec<TypeName> = list
            .named_children(&mut cursor)
            .filter(|c| !COMMENTS.contains(&c.kind()))
            .map(|argument| self.expression_type(argument))
            .collect();
        if types.iter().all(Option::is_none) {
            return Vec::new();
        }
        types
    }

    /// `this` or `super`, unless the class it stands for is not a definition (an anonymous
    /// class, say): the call then belongs to the method around that class.
    fn own(&self, keyword: &str) -> TypeName {
        let class = self.frames.get(self.class_like_index()?)?;
        (class.def.is_some() && self.class_below_limit.is_none()).then(|| Rc::from(keyword))
    }

    /// The likely type of an expression, where the file shows one.
    fn expression_type(&mut self, expression: Node<'t>) -> TypeName {
        let bytes = self.bytes;
        let mut node = expression;
        while node.kind() == "parenthesized_expression" {
            let mut cursor = node.walk();
            node = node
                .named_children(&mut cursor)
                .find(|c| !COMMENTS.contains(&c.kind()))?;
        }
        match node.kind() {
            "this" | "super" => self.own(node.kind()),
            "string_literal" => Some(Rc::from("String")),
            "true" | "false" => Some(Rc::from("boolean")),
            "class_literal" => Some(Rc::from("Class")),
            "decimal_integer_literal"
            | "hex_integer_literal"
            | "octal_integer_literal"
            | "binary_integer_literal" => {
                let long = text(bytes, node).is_ok_and(|t| t.ends_with(['l', 'L']));
                Some(Rc::from(if long { "long" } else { "int" }))
            }
            "object_creation_expression" | "cast_expression" => {
                self.written_type(node.child_by_field_name("type")?)
            }
            "identifier" => {
                let name = text(bytes, node).ok()?;
                match self.variables.find(name) {
                    Some(ty) => ty.clone(),
                    None => self.type_called(node, &[name]),
                }
            }
            "field_access" => self.field_type(node),
            _ => None,
        }
    }

    /// The likely type of `this.x`, or `Outer.this`, or the type that `Outer.Inner` names.
    fn field_type(&mut self, node: Node<'t>) -> TypeName {
        let bytes = self.bytes;
        let object = node.child_by_field_name("object")?;
        let field = text(bytes, node.child_by_field_name("field")?).ok()?;
        if object.kind() == "this" {
            if self.class_below_limit.is_some() {
                return None;
            }
            // Scopes are counted from 1.
            let depth = self.class_like_index()?.saturating_add(1);
            return self.variables.find_at(field, depth)?.clone();
        }
        let mut parts = Vec::new();
        if field != "this" {
            parts.push(field);
        }
        let mut at = object;
        while at.kind() == "field_access" {
            parts.push(text(bytes, at.child_by_field_name("field")?).ok()?);
            at = at.child_by_field_name("object")?;
        }
        if at.kind() != "identifier" {
            return None;
        }
        let first = text(bytes, at).ok()?;
        if self.variables.find(first).is_some() {
            return None;
        }
        parts.push(first);
        parts.reverse();
        self.type_called(node, &parts)
    }

    /// `parts` as a type, if the last looks like the name of one and not of a constant.
    fn type_called(&mut self, node: Node<'t>, parts: &[&str]) -> TypeName {
        let last = parts.last()?;
        let constant = parts.len() > 1 && last.len() > 1 && !last.chars().any(char::is_lowercase);
        if constant || !last.starts_with(char::is_uppercase) {
            return None;
        }
        let mut out = String::new();
        let written = self.call_resolver().name(parts, &mut out);
        self.named(node, written.map(|()| out))
    }

    /// Type `node` by rule D.
    fn written_type(&mut self, node: Node<'t>) -> TypeName {
        let mut out = String::new();
        let written = self.call_resolver().render(node, &mut out);
        self.named(node, written.map(|()| out))
    }

    /// Writes types as seen from the scopes open now, counted as call text.
    fn call_resolver(&self) -> Resolver<'_> {
        Resolver {
            ids: &self.call_text,
            ..self.resolver()
        }
    }

    /// A type name that was written, noting one that is too long. One past the limit on all
    /// call text is noted by whoever asked for it, and a parameter's was when its method got no
    /// id.
    fn named(&mut self, node: Node<'t>, written: Result<String, NoId>) -> TypeName {
        match written {
            Ok(name) => Some(Rc::from(name)),
            Err(why) => {
                let in_header = matches!(
                    self.kinds.as_slice(),
                    [.., owner, "formal_parameters"] if CALLABLE_KINDS.contains(owner)
                );
                if why == NoId::TooLong && !self.call_text.is_over() && !in_header {
                    self.types_too_long.at(node);
                }
                None
            }
        }
    }

    /// The type of a variable declared as `ty`, with `value` for one declared with `var`.
    fn declared_type(&mut self, ty: Node<'t>, value: Option<Node<'t>>) -> TypeName {
        if self.bytes.get(ty.byte_range()) != Some(b"var") {
            return self.written_type(ty);
        }
        let value = value?;
        matches!(
            value.kind(),
            "object_creation_expression" | "cast_expression"
        )
        .then(|| self.expression_type(value))?
    }

    /// Declares the variable `name` names, in the innermost scope, with `dims` array
    /// dimensions more than `ty`.
    fn declare(&mut self, name: Option<Node<'t>>, ty: TypeName, dims: usize) {
        let Some(node) = name else { return };
        let Ok(name) = text(self.bytes, node) else {
            return;
        };
        let ty = match ty {
            Some(ty) if dims > 0 => {
                let mut out = String::new();
                let resolver = self.call_resolver();
                let written = resolver
                    .ids
                    .push(&mut out, &ty)
                    .and_then(|()| resolver.brackets(dims, &mut out));
                self.named(node, written.map(|()| out))
            }
            ty => ty,
        };
        self.variables.declare(name, ty);
    }

    /// Declares every variable of a field, a local declaration or a varargs parameter.
    fn declare_all(&mut self, node: Node<'t>) {
        let spread = node.kind() == "spread_parameter";
        let ty = match spread {
            true => spread_type(node),
            false => node.child_by_field_name("type"),
        };
        // Read once, however many variables share it.
        let shared = ty.and_then(|ty| self.declared_type(ty, None));
        let mut cursor = node.walk();
        for d in node.named_children(&mut cursor) {
            if d.kind() != "variable_declarator" {
                continue;
            }
            let ty = match (&shared, ty) {
                (None, Some(ty)) => self.inferred_type(ty, d),
                (shared, _) => shared.clone(),
            };
            let dims = dimension_count(d.child_by_field_name("dimensions"));
            let dims = dims.saturating_add(usize::from(spread));
            self.declare(d.child_by_field_name("name"), ty, dims);
        }
    }

    /// The type `var` stands for in declarator `d`; nothing for any other `ty`, which has been
    /// read already.
    fn inferred_type(&mut self, ty: Node<'t>, d: Node<'t>) -> TypeName {
        if self.bytes.get(ty.byte_range()) != Some(b"var") {
            return None;
        }
        self.declared_type(ty, d.child_by_field_name("value"))
    }

    /// Declares the fields in class body `body`, whose scope is open: a method sees those
    /// written after it too.
    pub(super) fn declare_fields(&mut self, body: Node<'t>) {
        if self.call_text.is_over() {
            return;
        }
        let mut cursor = body.walk();
        let mut inner = body.walk();
        for child in body.named_children(&mut cursor) {
            match child.kind() {
                "field_declaration" | "constant_declaration" => self.declare_all(child),
                "enum_body_declarations" => {
                    for c in child.named_children(&mut inner) {
                        if c.kind() == "field_declaration" {
                            self.declare_all(c);
                        }
                    }
                }
                _ => {}
            }
        }
        self.note_over(body);
    }

    /// Declares the variables that `node` itself declares, in the innermost scope. That is the
    /// block around a loop, a `try`, a `catch` or a pattern, so they stay known until its end or
    /// until another variable takes the name.
    pub(super) fn declare_variables(&mut self, node: Node<'t>) {
        // No call is kept any more, so no type is needed.
        if self.call_text.is_over() {
            return;
        }
        let field = |name| node.child_by_field_name(name);
        let mut cursor = node.walk();
        match node.kind() {
            "local_variable_declaration" | "spread_parameter" => self.declare_all(node),
            "formal_parameter"
            | "enhanced_for_statement"
            | "resource"
            | "instanceof_expression" => {
                let ty = match node.kind() {
                    "instanceof_expression" => field("right"),
                    _ => field("type"),
                };
                // `for (var x : xs)` does not make `x` what `xs` is.
                let value = (node.kind() == "resource")
                    .then(|| field("value"))
                    .flatten();
                if let Some(name) = field("name") {
                    let ty = ty.and_then(|ty| self.declared_type(ty, value));
                    let dims = dimension_count(field("dimensions"));
                    self.declare(Some(name), ty, dims);
                }
            }
            "catch_formal_parameter" => {
                let caught = node
                    .named_children(&mut cursor)
                    .find(|n| n.kind() == "catch_type");
                let ty = caught
                    .and_then(|c| c.named_child(0))
                    .and_then(|ty| self.written_type(ty));
                self.declare(field("name"), ty, 0);
            }
            "type_pattern" | "record_pattern_component" => {
                let parts: Vec<Node<'t>> = node
                    .named_children(&mut cursor)
                    .filter(|c| !COMMENTS.contains(&c.kind()))
                    .collect();
                if let [.., ty, name] = parts.as_slice()
                    && name.kind() == "identifier"
                {
                    let ty = self.declared_type(*ty, None);
                    self.declare(Some(*name), ty, 0);
                }
            }
            "inferred_parameters" => {
                for name in node.named_children(&mut cursor) {
                    self.declare(Some(name), None, 0);
                }
            }
            _ => return,
        }
        self.note_over(node);
    }

    /// Declares the parameter of `x -> ..`, whose scope is open.
    pub(super) fn declare_lambda_parameter(&mut self, lambda: Node<'t>) {
        let parameter = lambda.child_by_field_name("parameters");
        self.declare(parameter.filter(|p| p.kind() == "identifier"), None, 0);
    }

    /// Notes `node` when writing its types went past the limit on call text.
    fn note_over(&mut self, node: Node<'t>) {
        if self.call_text.is_over() {
            self.call_text_over.at(node);
        }
    }

    /// The supertypes of type declaration `node`, by rule D, as seen from outside it: the
    /// superclass, then the interfaces.
    pub(super) fn supertypes(&mut self, node: Node<'t>) -> Vec<TypeRef> {
        let mut out = Vec::new();
        let mut cursor = node.walk();
        for part in node.named_children(&mut cursor) {
            if !matches!(
                part.kind(),
                "superclass" | "super_interfaces" | "extends_interfaces"
            ) {
                continue;
            }
            let mut inner = part.walk();
            let list = part
                .named_children(&mut inner)
                .find(|c| c.kind() == "type_list")
                .unwrap_or(part);
            let mut inner = list.walk();
            for ty in list.named_children(&mut inner) {
                if self.call_text.is_over() {
                    break;
                }
                if !COMMENTS.contains(&ty.kind()) {
                    let ty = self.written_type(ty);
                    out.extend(ty.map(|ty| TypeRef::unresolved(&*ty)));
                }
            }
            self.note_over(part);
        }
        out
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
