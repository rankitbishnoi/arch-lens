//! One pass over the syntax tree, in source order, with an explicit stack and no recursion.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use arch_core::extract::{
    BodyHash, Definition, DefinitionKind, FileExtraction, PackError, Problem, Visibility,
};
use tree_sitter::{Node, Parser, Tree};

use crate::scope::{
    Imports, Resolver, Scope, ScopeKind, Unreadable, dimension_count, text, type_segments,
};
use crate::tokens::{ATOMIC, Body, COMMENTS, Signature};

/// Syntax problems kept per file; the rest are counted in one more problem.
const MAX_SYNTAX_PROBLEMS: usize = 20;

const TYPE_KINDS: [&str; 5] = [
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
];

const CALLABLE_KINDS: [&str; 4] = [
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
    "annotation_type_element_declaration",
];

/// Where a type declaration is a member, not a local type.
const MEMBER_PARENTS: [&str; 5] = [
    "program",
    "class_body",
    "interface_body",
    "enum_body_declarations",
    "annotation_type_body",
];

/// Extracts one file.
pub(crate) fn extract(bytes: &[u8]) -> Result<FileExtraction, PackError> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .map_err(|e| PackError::new(format!("the Java grammar cannot be loaded: {e}")))?;
    let tree: Tree = parser
        .parse(bytes, None)
        .ok_or_else(|| PackError::new("the parser returned no syntax tree"))?;
    let root = tree.root_node();
    let mut walker = Walker::new(bytes, root);
    walker.run(root);
    Ok(walker.finish(root))
}

/// A definition being built while the walk is inside it.
struct Pending {
    id: String,
    kind: DefinitionKind,
    pack_kind: &'static str,
    label: String,
    parent: Option<String>,
    lines: Range<u32>,
    visibility: Visibility,
    visibility_text: String,
    /// The body's bytes; tokens there go to the hash, tokens before it to the signature.
    body: Option<Range<usize>>,
    signature: Signature,
    hash: Body,
}

/// What a class-like scope (named or anonymous) carries for its local types.
struct ClassLike<'t> {
    /// The binary name without the package, such as `Outer$1Local`; empty when anonymous.
    binary: String,
    /// The declaration kind, such as `interface_declaration`; empty when anonymous.
    decl_kind: &'t str,
    /// Local types declared so far, per simple name.
    counters: HashMap<String, u32>,
}

impl ClassLike<'_> {
    fn next_number(&mut self, name: &str) -> u32 {
        let k = self.counters.entry(name.to_owned()).or_insert(0);
        *k = k.saturating_add(1);
        *k
    }
}

/// One open frame of the walk: a node that opened a scope, a definition or both.
struct Frame<'t> {
    node_id: usize,
    node: Node<'t>,
    /// Inside a lambda, an anonymous class or an enum constant body.
    excluded: bool,
    /// Inside a part that did not parse, or under a type whose ID cannot be built.
    poisoned: bool,
    /// Inside a node, below the file itself, that holds a part that did not parse.
    broken: bool,
    class_like: Option<ClassLike<'t>>,
    def: Option<Pending>,
    /// The index of the innermost class-like frame, this one included.
    class_at: Option<usize>,
    /// The index of the innermost frame with a definition, this one included.
    def_at: Option<usize>,
}

struct Walker<'b, 't> {
    bytes: &'b [u8],
    package: Option<String>,
    imports: Imports,
    frames: Vec<Frame<'t>>,
    /// Parallel to `frames`: the scope each frame opens.
    scopes: Vec<Scope>,
    /// Kinds of the nodes from the root down to the current one's parent.
    kinds: Vec<&'t str>,
    definitions: Vec<Definition>,
    problems: Vec<Problem>,
    syntax_problems: usize,
}

impl<'b, 't> Walker<'b, 't> {
    fn new(bytes: &'b [u8], root: Node<'t>) -> Self {
        let mut walker = Self {
            bytes,
            package: None,
            imports: HashMap::new(),
            frames: Vec::new(),
            scopes: Vec::new(),
            kinds: Vec::new(),
            definitions: Vec::new(),
            problems: Vec::new(),
            syntax_problems: 0,
        };
        let mut file = Scope::new(ScopeKind::File);
        let mut poisoned = false;
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            match child.kind() {
                "package_declaration" => match walker.dotted_name(child) {
                    _ if name_has_error(child) => {
                        walker.unreadable(child);
                        poisoned = true;
                    }
                    Ok(name) if !name.is_empty() => walker.package = Some(name),
                    Ok(_) => {}
                    Err(Unreadable) => {
                        walker.unreadable(child);
                        poisoned = true;
                    }
                },
                "import_declaration" => walker.import(child),
                kind if TYPE_KINDS.contains(&kind) => {
                    if let Some(name) = child
                        .child_by_field_name("name")
                        .and_then(|n| text(bytes, n).ok())
                    {
                        file.types.insert(name.to_owned());
                    }
                }
                _ => {}
            }
        }
        walker.frames.push(Frame {
            node_id: root.id(),
            node: root,
            excluded: false,
            poisoned,
            broken: false,
            class_like: None,
            def: None,
            class_at: None,
            def_at: None,
        });
        walker.scopes.push(file);
        walker
    }

    /// The identifiers under `node`, joined with dots.
    fn dotted_name(&self, node: Node<'_>) -> Result<String, Unreadable> {
        let mut cursor = node.walk();
        let named = node
            .named_children(&mut cursor)
            .find(|c| matches!(c.kind(), "scoped_identifier" | "identifier"));
        match named {
            Some(name) => Ok(type_segments(self.bytes, name)?.join(".")),
            None => Ok(String::new()),
        }
    }

    /// Records a single-type import that qualifies names (rule D's exceptions left out).
    fn import(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let mut is_static = false;
        let mut wildcard = false;
        for child in node.children(&mut cursor) {
            match child.kind() {
                "static" => is_static = true,
                "asterisk" => wildcard = true,
                _ => {}
            }
        }
        if is_static || wildcard {
            return;
        }
        let Ok(full) = self.dotted_name(node) else {
            return;
        };
        let Some((package, simple)) = full.rsplit_once('.') else {
            return;
        };
        if package == "java.lang" || Some(package) == self.package.as_deref() {
            return;
        }
        let readable = (!name_has_error(node)).then(|| full.clone());
        self.imports.entry(simple.to_owned()).or_insert(readable);
    }

    fn run(&mut self, root: Node<'t>) {
        let mut cursor = root.walk();
        loop {
            let node = cursor.node();
            if self.enter(node) && cursor.goto_first_child() {
                self.kinds.push(node.kind());
                continue;
            }
            self.leave(node);
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return;
                }
                self.kinds.pop();
                self.leave(cursor.node());
            }
        }
    }

    /// Handles a node on the way down; returns whether to walk its children.
    fn enter(&mut self, node: Node<'t>) -> bool {
        let kind = node.kind();
        if node.is_missing() {
            self.syntax_problem(node, &format!("missing {kind}"));
            return false;
        }
        if node.is_error() {
            self.syntax_problem(node, "syntax error");
            self.open(node, ScopeKind::Other, false, true, None, None);
            return true;
        }
        if COMMENTS.contains(&kind) {
            return false;
        }
        if ATOMIC.contains(&kind) || node.child_count() == 0 {
            self.token(node);
            return false;
        }
        if TYPE_KINDS.contains(&kind) {
            self.enter_type(node);
        } else if CALLABLE_KINDS.contains(&kind) {
            self.enter_callable(node);
        } else {
            match kind {
                "block" | "constructor_body" | "switch_block_statement_group" => {
                    self.open(node, ScopeKind::Block, false, false, None, None);
                }
                "lambda_expression" => self.open(node, ScopeKind::Other, true, false, None, None),
                "class_body"
                    if matches!(
                        self.kinds.last(),
                        Some(&"object_creation_expression" | &"enum_constant")
                    ) =>
                {
                    let mut scope = Scope::new(ScopeKind::Anonymous);
                    scope.types = self.member_type_names(node);
                    let class_like = ClassLike {
                        binary: String::new(),
                        decl_kind: "",
                        counters: HashMap::new(),
                    };
                    self.open_scope(node, scope, true, false, Some(class_like), None);
                }
                _ => {}
            }
        }
        true
    }

    /// Closes the frame `node` opened, if any.
    fn leave(&mut self, node: Node<'t>) {
        if self.frames.last().is_some_and(|f| f.node_id == node.id()) && self.frames.len() > 1 {
            self.scopes.pop();
            if let Some(frame) = self.frames.pop()
                && let Some(def) = frame.def
            {
                self.definitions.push(finish_definition(def));
            }
        }
    }

    fn open(
        &mut self,
        node: Node<'t>,
        kind: ScopeKind,
        excluded: bool,
        poisoned: bool,
        class_like: Option<ClassLike<'t>>,
        def: Option<Pending>,
    ) {
        self.open_scope(node, Scope::new(kind), excluded, poisoned, class_like, def);
    }

    fn open_scope(
        &mut self,
        node: Node<'t>,
        scope: Scope,
        excluded: bool,
        poisoned: bool,
        class_like: Option<ClassLike<'t>>,
        def: Option<Pending>,
    ) {
        let index = self.frames.len();
        let outer = self.frames.last();
        let frame = Frame {
            node_id: node.id(),
            node,
            excluded: excluded || outer.is_some_and(|f| f.excluded),
            poisoned: poisoned || outer.is_some_and(|f| f.poisoned),
            broken: node.has_error() || outer.is_some_and(|f| f.broken),
            class_at: match class_like {
                Some(_) => Some(index),
                None => outer.and_then(|f| f.class_at),
            },
            def_at: match def {
                Some(_) => Some(index),
                None => outer.and_then(|f| f.def_at),
            },
            class_like,
            def,
        };
        self.frames.push(frame);
        self.scopes.push(scope);
    }

    /// The names of the types declared directly in a type body.
    fn member_type_names(&self, body: Node<'_>) -> HashSet<String> {
        let mut names = HashSet::new();
        let mut cursor = body.walk();
        let mut inner = body.walk();
        for child in body.named_children(&mut cursor) {
            let candidates: Vec<Node<'_>> = if child.kind() == "enum_body_declarations" {
                child.named_children(&mut inner).collect()
            } else {
                vec![child]
            };
            for c in candidates {
                if TYPE_KINDS.contains(&c.kind())
                    && let Some(name) = c
                        .child_by_field_name("name")
                        .and_then(|n| text(self.bytes, n).ok())
                {
                    names.insert(name.to_owned());
                }
            }
        }
        names
    }

    /// Parameter types as seen from the scopes open now.
    fn resolver(&self) -> Resolver<'_> {
        Resolver {
            bytes: self.bytes,
            scopes: &self.scopes,
            imports: &self.imports,
        }
    }

    /// The type variables declared by `node`'s `type_parameters`, with their first bounds.
    fn type_vars(&self, node: Node<'t>) -> Vec<(String, Option<Node<'t>>)> {
        let Some(params) = node.child_by_field_name("type_parameters") else {
            return Vec::new();
        };
        let mut vars = Vec::new();
        let mut cursor = params.walk();
        let mut inner = params.walk();
        for param in params.named_children(&mut cursor) {
            if param.kind() != "type_parameter" {
                continue;
            }
            let children: Vec<Node<'t>> = param.named_children(&mut inner).collect();
            let name = children
                .iter()
                .find(|c| matches!(c.kind(), "type_identifier" | "identifier"))
                .and_then(|n| text(self.bytes, *n).ok());
            let bound = children
                .iter()
                .find(|c| c.kind() == "type_bound")
                .and_then(|b| {
                    let mut c = b.walk();
                    b.named_children(&mut c).find(|t| {
                        !matches!(t.kind(), "annotation" | "marker_annotation")
                            && !COMMENTS.contains(&t.kind())
                    })
                });
            if let Some(name) = name {
                vars.push((name.to_owned(), bound));
            }
        }
        vars
    }

    /// The index of the innermost class-like frame (named or anonymous).
    fn class_like_index(&self) -> Option<usize> {
        self.frames.last().and_then(|f| f.class_at)
    }

    /// The id of the nearest enclosing definition.
    fn parent_id(&self) -> Option<String> {
        let index = self.frames.last().and_then(|f| f.def_at)?;
        let def = self.frames.get(index)?.def.as_ref()?;
        Some(def.id.clone())
    }

    fn enter_type(&mut self, node: Node<'t>) {
        let kind = node.kind();
        let member = self
            .kinds
            .last()
            .is_some_and(|k| MEMBER_PARENTS.contains(k));
        let name = match node
            .child_by_field_name("name")
            .map(|n| (n, text(self.bytes, n)))
        {
            Some((_, Ok(name))) => Some(name.to_owned()),
            Some((n, Err(Unreadable))) => {
                self.unreadable(n);
                None
            }
            None => None,
        };
        let enclosing = self.class_like_index();
        let enclosing_binary = enclosing
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.class_like.as_ref())
            .map(|c| c.binary.clone());
        let enclosing_decl = enclosing
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.class_like.as_ref())
            .map_or("", |c| c.decl_kind);
        let binary = match (&name, member) {
            (None, _) => None,
            (Some(name), true) => Some(match &enclosing_binary {
                Some(outer) if !outer.is_empty() => format!("{outer}${name}"),
                _ => name.clone(),
            }),
            (Some(name), false) => {
                let k = enclosing
                    .and_then(|i| self.frames.get_mut(i))
                    .and_then(|f| f.class_like.as_mut())
                    .map(|c| c.next_number(name));
                if let Some(block) = self
                    .scopes
                    .iter_mut()
                    .rev()
                    .find(|s| s.kind == ScopeKind::Block)
                {
                    block.types.insert(name.clone());
                }
                match (k, &enclosing_binary) {
                    (Some(k), Some(outer)) => Some(format!("{outer}${k}{name}")),
                    _ => None,
                }
            }
        };

        let mut scope = Scope::new(ScopeKind::Type);
        scope.vars = self.resolver().erase_all(&self.type_vars(node));
        if let Some(body) = node.child_by_field_name("body") {
            scope.types = self.member_type_names(body);
        }

        let (excluded, mut poisoned) = self
            .frames
            .last()
            .map_or((false, false), |f| (f.excluded, f.poisoned));
        // A missing brace is reported on an enclosing body, not where it belongs, and can turn a
        // member type into a local one. So a local type anywhere in a top-level type that did not
        // fully parse has an ID that cannot be trusted.
        let unsure_local = !member && self.frames.last().is_some_and(|f| f.broken);
        poisoned |= unsure_local || header_has_error(node);
        let visibility = self.visibility(node, || {
            if !member {
                (Visibility::Private, "")
            } else if matches!(
                enclosing_decl,
                "interface_declaration" | "annotation_type_declaration"
            ) {
                (Visibility::Public, "")
            } else {
                (Visibility::Restricted, "")
            }
        });
        let lines = self.lines(node);
        let def = match (&binary, &name, lines) {
            (Some(binary), Some(name), Some(lines)) if !excluded && !poisoned => Some(Pending {
                id: format!("java:{}", self.qualified(binary)),
                kind: DefinitionKind::Type,
                pack_kind: type_pack_kind(kind),
                label: name.clone(),
                parent: self.parent_id(),
                lines,
                visibility: visibility.0,
                visibility_text: visibility.1,
                body: node.child_by_field_name("body").map(|b| b.byte_range()),
                signature: Signature::default(),
                hash: Body::default(),
            }),
            _ => None,
        };
        let class_like = ClassLike {
            binary: binary.clone().unwrap_or_default(),
            decl_kind: kind,
            counters: HashMap::new(),
        };
        self.open_scope(
            node,
            scope,
            false,
            binary.is_none() || poisoned,
            Some(class_like),
            def,
        );
    }

    fn enter_callable(&mut self, node: Node<'t>) {
        let kind = node.kind();
        let type_index = self.class_like_index();
        let type_frame = type_index.and_then(|i| self.frames.get(i));
        let decl_kind = type_frame
            .and_then(|f| f.class_like.as_ref())
            .map_or("", |c| c.decl_kind);
        let type_id = type_frame
            .and_then(|f| f.class_like.as_ref())
            .filter(|c| !c.binary.is_empty())
            .map(|c| format!("java:{}", self.qualified(&c.binary)));
        let record = type_frame
            .filter(|_| {
                kind == "compact_constructor_declaration" && decl_kind == "record_declaration"
            })
            .map(|f| f.node);
        // A compact constructor's parameters are the record header's, which resolve in the
        // record's own scope, not the constructor's.
        let header_params = record.map(|r| self.parameters(r.child_by_field_name("parameters")));

        let mut scope = Scope::new(ScopeKind::Callable);
        scope.vars = self.resolver().erase_all(&self.type_vars(node));
        self.open_scope(node, scope, false, false, None, None);

        let label = match node
            .child_by_field_name("name")
            .map(|n| text(self.bytes, n))
        {
            Some(Ok(name)) => Some(name.to_owned()),
            Some(Err(Unreadable)) => {
                if let Some(n) = node.child_by_field_name("name") {
                    self.unreadable(n);
                }
                None
            }
            None => None,
        };
        let member = match kind {
            "constructor_declaration" | "compact_constructor_declaration" => "<init>".to_owned(),
            _ => label.clone().unwrap_or_default(),
        };
        let params = match kind {
            "annotation_type_element_declaration" => Ok(Vec::new()),
            "compact_constructor_declaration" => match header_params {
                Some(params) => params,
                None => {
                    let mut problem =
                        Problem::new("a compact constructor outside a record; left out");
                    if let Ok(line) = u32::try_from(node.start_position().row) {
                        problem = problem.at_line(line);
                    }
                    self.problems.push(problem);
                    return;
                }
            },
            _ => self.parameters(node.child_by_field_name("parameters")),
        };
        let params = match params {
            Ok(p) => Some(p),
            Err(Unreadable) => {
                self.unreadable(node);
                None
            }
        };
        let visibility = self.visibility(node, || {
            if matches!(
                decl_kind,
                "interface_declaration" | "annotation_type_declaration"
            ) {
                (Visibility::Public, "")
            } else if decl_kind == "enum_declaration" && kind == "constructor_declaration" {
                (Visibility::Private, "")
            } else {
                (Visibility::Restricted, "")
            }
        });
        let lines = self.lines(node);
        let (excluded, poisoned) = self
            .frames
            .last()
            .map_or((false, false), |f| (f.excluded, f.poisoned));
        let (Some(type_id), Some(label), Some(params), Some(lines)) =
            (type_id, label, params, lines)
        else {
            return;
        };
        // With no definition on this frame, its tokens count towards the enclosing one.
        if excluded || poisoned || header_has_error(node) {
            return;
        }
        let def = Pending {
            id: format!("{type_id}#{member}({})", params.join(",")),
            kind: DefinitionKind::Callable,
            pack_kind: callable_pack_kind(kind),
            label,
            parent: self.parent_id(),
            lines,
            visibility: visibility.0,
            visibility_text: visibility.1,
            body: node.child_by_field_name("body").map(|b| b.byte_range()),
            signature: Signature::default(),
            hash: Body::default(),
        };
        let index = self.frames.len().saturating_sub(1);
        if let Some(frame) = self.frames.last_mut() {
            frame.def = Some(def);
            frame.def_at = Some(index);
        }
    }

    /// The parameter types of `params` (a `formal_parameters` node), by rule D.
    fn parameters(&self, params: Option<Node<'t>>) -> Result<Vec<String>, Unreadable> {
        let Some(params) = params else {
            return Ok(Vec::new());
        };
        let resolver = self.resolver();
        let mut out = Vec::new();
        let mut cursor = params.walk();
        for param in params.named_children(&mut cursor) {
            match param.kind() {
                "formal_parameter" => {
                    let Some(ty) = param.child_by_field_name("type") else {
                        continue;
                    };
                    let mut written = resolver.render(ty)?;
                    for _ in 0..dimension_count(param.child_by_field_name("dimensions")) {
                        written.push_str("[]");
                    }
                    out.push(written);
                }
                "spread_parameter" => {
                    let mut inner = param.walk();
                    let children: Vec<Node<'t>> = param.named_children(&mut inner).collect();
                    let Some(ty) = children.iter().find(|c| {
                        !matches!(
                            c.kind(),
                            "modifiers"
                                | "annotation"
                                | "marker_annotation"
                                | "variable_declarator"
                        ) && !COMMENTS.contains(&c.kind())
                    }) else {
                        continue;
                    };
                    let mut written = resolver.render(*ty)?;
                    written.push_str("[]");
                    let extra = children
                        .iter()
                        .find(|c| c.kind() == "variable_declarator")
                        .and_then(|d| d.child_by_field_name("dimensions"));
                    for _ in 0..dimension_count(extra) {
                        written.push_str("[]");
                    }
                    out.push(written);
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The visibility as written, or `default` when nothing is written.
    fn visibility(
        &self,
        node: Node<'_>,
        default: impl FnOnce() -> (Visibility, &'static str),
    ) -> (Visibility, String) {
        let mut cursor = node.walk();
        let modifiers = node.children(&mut cursor).find(|c| c.kind() == "modifiers");
        if let Some(modifiers) = modifiers {
            let mut inner = modifiers.walk();
            for m in modifiers.children(&mut inner) {
                let found = match m.kind() {
                    "public" => Some(Visibility::Public),
                    "protected" => Some(Visibility::Restricted),
                    "private" => Some(Visibility::Private),
                    _ => None,
                };
                if let Some(v) = found {
                    return (v, m.kind().to_owned());
                }
            }
        }
        let (v, t) = default();
        (v, t.to_owned())
    }

    /// The 0-based, half-open line range of `node`, if it fits in `u32`.
    fn lines(&mut self, node: Node<'_>) -> Option<Range<u32>> {
        let start = u32::try_from(node.start_position().row).ok();
        let end = u32::try_from(node.end_position().row)
            .ok()
            .and_then(|e| e.checked_add(1));
        match (start, end) {
            (Some(start), Some(end)) => Some(start..end),
            _ => {
                self.problems.push(Problem::new(
                    "a definition lies past the last line number that can be stored; left out",
                ));
                None
            }
        }
    }

    /// `binary` with the package in front.
    fn qualified(&self, binary: &str) -> String {
        match &self.package {
            Some(package) => format!("{package}.{binary}"),
            None => binary.to_owned(),
        }
    }

    /// Sends one token to the innermost definition: its signature before the body, its hash
    /// inside.
    fn token(&mut self, node: Node<'_>) {
        let Some(bytes) = self.bytes.get(node.byte_range()) else {
            return;
        };
        // A method's type parameters stand apart from the word before them; a type's follow its
        // name directly.
        let opens_type_parameters = node.kind() == "<"
            && matches!(
                self.kinds.as_slice(),
                [.., owner, "type_parameters"] if CALLABLE_KINDS.contains(owner)
            );
        let def_at = self.frames.last().and_then(|f| f.def_at);
        let Some(def) = def_at
            .and_then(|i| self.frames.get_mut(i))
            .and_then(|f| f.def.as_mut())
        else {
            return;
        };
        let start = node.start_byte();
        match &def.body {
            Some(body) if body.contains(&start) => def.hash.push(bytes),
            Some(body) if start >= body.end => {}
            _ => def
                .signature
                .push(&String::from_utf8_lossy(bytes), opens_type_parameters),
        }
    }

    fn syntax_problem(&mut self, node: Node<'_>, message: &str) {
        self.syntax_problems = self.syntax_problems.saturating_add(1);
        if self.syntax_problems <= MAX_SYNTAX_PROBLEMS {
            let mut problem = Problem::new(message);
            if let Ok(line) = u32::try_from(node.start_position().row) {
                problem = problem.at_line(line);
            }
            self.problems.push(problem);
        }
    }

    fn unreadable(&mut self, node: Node<'_>) {
        let mut problem =
            Problem::new("a name could not be read; the definitions that need it are left out");
        if let Ok(line) = u32::try_from(node.start_position().row) {
            problem = problem.at_line(line);
        }
        self.problems.push(problem);
    }

    fn finish(mut self, root: Node<'_>) -> FileExtraction {
        if self.syntax_problems > MAX_SYNTAX_PROBLEMS {
            let more = self.syntax_problems.saturating_sub(MAX_SYNTAX_PROBLEMS);
            self.problems
                .push(Problem::new(format!("and {more} more syntax problems")));
        }
        if root.has_error() && self.syntax_problems == 0 {
            self.problems.push(Problem::new("syntax error"));
        }
        let mut extraction = FileExtraction::new();
        extraction.namespace = self.package;
        extraction.definitions = self.definitions;
        extraction.problems = self.problems;
        extraction
    }
}

/// Whether the declaration's header (everything but its body) holds a part that did not parse.
/// Its ID could then be wrong, for example a name cut short at a byte that is not UTF-8.
fn header_has_error(node: Node<'_>) -> bool {
    let body = node.child_by_field_name("body").map(|b| b.id());
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .filter(|c| Some(c.id()) != body)
        .any(|c| c.is_error() || c.is_missing() || c.has_error())
}

/// Whether a package or import declaration holds a part that did not parse, so its name may be
/// cut short. A missing `;` alone does not count.
fn name_has_error(node: Node<'_>) -> bool {
    if !node.has_error() {
        return false;
    }
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        if current.is_error() || (current.is_missing() && current.is_named()) {
            return true;
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
        }
    }
}

fn finish_definition(def: Pending) -> Definition {
    let hash = def.body.as_ref().map(|_| BodyHash::of(def.hash.bytes()));
    let mut out = Definition::new(
        def.id,
        def.kind,
        def.pack_kind,
        def.label,
        def.lines,
        def.signature.finish(),
        def.visibility,
    )
    .with_visibility_text(def.visibility_text);
    if let Some(parent) = def.parent {
        out = out.with_parent(parent);
    }
    if let Some(hash) = hash {
        out = out.with_body_hash(hash);
    }
    out
}

fn type_pack_kind(kind: &str) -> &'static str {
    match kind {
        "interface_declaration" => "interface",
        "enum_declaration" => "enum",
        "record_declaration" => "record",
        "annotation_type_declaration" => "annotation_type",
        _ => "class",
    }
}

fn callable_pack_kind(kind: &str) -> &'static str {
    match kind {
        "constructor_declaration" => "constructor",
        "compact_constructor_declaration" => "compact_constructor",
        "annotation_type_element_declaration" => "annotation_element",
        _ => "method",
    }
}
