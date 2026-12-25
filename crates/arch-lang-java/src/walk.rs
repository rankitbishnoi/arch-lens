//! One pass over the syntax tree, in source order, with an explicit stack and no recursion.

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, Range};
use std::rc::Rc;

use arch_core::extract::{
    BodyHash, CallSite, Definition, DefinitionKind, FileExtraction, Import, PackError, Problem,
    TypeRef, Visibility,
};
use tree_sitter::{Node, ParseOptions, ParseState, Parser, Tree};

use crate::limits::{IdText, Limits, NoId};
use crate::scope::{
    Imports, Resolver, Scope, ScopeKind, Scopes, dimension_count, text, type_segments,
};
use crate::tokens::{ATOMIC, Body, COMMENTS, Signature};
use crate::variables::Variables;

mod calls;
mod generated;

/// Problems of one sort kept per file; the rest are counted in one more problem.
const MAX_REPEATED_PROBLEMS: usize = 20;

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

/// Extracts one file, within `limits`.
pub(crate) fn extract(bytes: &[u8], limits: &Limits) -> Result<FileExtraction, PackError> {
    if bytes.len() > limits.file_bytes {
        return Err(PackError::new(format!(
            "the file is {} bytes, over the limit of {}",
            bytes.len(),
            limits.file_bytes
        )));
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let tree = parse(bytes, limits)?;
    let root = tree.root_node();
    let mut walker = Walker::new(bytes, root, limits);
    walker.run(root);
    if walker.ids.is_over() {
        return Err(PackError::new(format!(
            "the ids in the file take more than the limit of {} bytes",
            limits.id_text_bytes
        )));
    }
    Ok(walker.finish(root))
}

/// Parses `bytes`, and gives up once the parser has taken more steps than allowed.
///
/// The parser is made for this call and dropped with it: one that was stopped would carry on
/// with the old file on its next parse.
fn parse(bytes: &[u8], limits: &Limits) -> Result<Tree, PackError> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .map_err(|e| PackError::new(format!("the Java grammar cannot be loaded: {e}")))?;
    let mut checks = 0usize;
    let mut progress = |_: &ParseState| {
        checks = checks.saturating_add(1);
        if checks > limits.parse_checks {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser.parse_with_options(
        &mut |at, _| bytes.get(at..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    match tree {
        Some(tree) => Ok(tree),
        None if checks > limits.parse_checks => Err(PackError::new(format!(
            "parsing the file takes more than the limit of {} steps",
            limits.parse_steps()
        ))),
        None => Err(PackError::new("the parser returned no syntax tree")),
    }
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
    generated_members: bool,
    supertypes: Vec<TypeRef>,
    /// Numbers definitions in the order the walk opens them, so call sites can name theirs.
    seq: usize,
}

/// A call site, with its caller named by [`Pending::seq`] until the definitions are final.
struct PendingCall {
    caller: Option<usize>,
    site: CallSite,
}

/// What a class-like scope (named or anonymous) carries for its local types.
struct ClassLike<'t> {
    /// The binary name without the package, such as `Outer$1Local`; empty when anonymous.
    binary: String,
    /// The declaration kind, such as `interface_declaration`; empty when anonymous.
    decl_kind: &'t str,
    /// Local types declared so far, per simple name.
    counters: HashMap<String, u32>,
    /// Whether Lombok may add members to it, or to a type around it.
    generated: bool,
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
    /// The one frame past the limit on open scopes. Nothing below it opens a frame.
    sealed: bool,
    /// For a record: its header's parameter types, worked out at its first compact constructor.
    header: Option<Result<Rc<str>, NoId>>,
    /// The index of the innermost class-like frame, this one included.
    class_at: Option<usize>,
    /// The index of the innermost frame with a definition, this one included.
    def_at: Option<usize>,
}

/// How often one limit was passed, and the first line where it was.
#[derive(Default)]
struct Passed {
    places: usize,
    line: Option<u32>,
}

impl Passed {
    fn at(&mut self, node: Node<'_>) {
        if self.places == 0 {
            self.line = line_of(node);
        }
        self.places = self.places.saturating_add(1);
    }

    /// The problem to report, if the limit was passed at all.
    fn problem(&self, message: impl FnOnce(&str) -> String) -> Option<Problem> {
        let places = match self.places {
            0 => return None,
            1 => "1 place".to_owned(),
            n => format!("{n} places"),
        };
        let problem = Problem::new(message(&places));
        Some(match self.line {
            Some(line) => problem.at_line(line),
            None => problem,
        })
    }
}

struct Walker<'b, 't> {
    bytes: &'b [u8],
    limits: Limits,
    ids: IdText,
    package: Option<String>,
    imports: Imports,
    frames: Vec<Frame<'t>>,
    /// Parallel to `frames`: the scope each frame opens.
    scopes: Scopes,
    /// Kinds of the nodes from the root down to the current one's parent.
    kinds: Vec<&'t str>,
    definitions: Vec<Definition>,
    problems: Vec<Problem>,
    syntax_problems: usize,
    unreadable_names: usize,
    stray_constructors: usize,
    lines_out_of_range: usize,
    scopes_too_deep: Passed,
    ids_too_long: Passed,
    /// Below the scope limit: the outermost class-like node the walk is inside, by node id.
    class_below_limit: Option<usize>,
    lombok: generated::Lombok,
    /// The imports as written, for the output.
    import_list: Vec<Import>,
    imports_over: Passed,
    calls: Vec<PendingCall>,
    calls_over: Passed,
    /// Counts the text of imports, calls and their types.
    call_text: IdText,
    call_text_over: Passed,
    types_too_long: Passed,
    variables: Variables<'b>,
    next_seq: usize,
    /// Where each finished definition went in `definitions`, by [`Pending::seq`].
    def_index: HashMap<usize, u32>,
}

impl<'b, 't> Walker<'b, 't> {
    fn new(bytes: &'b [u8], root: Node<'t>, limits: &Limits) -> Self {
        let limits = &limits.for_file(bytes.len());
        let mut walker = Self {
            bytes,
            limits: *limits,
            ids: IdText::new(*limits),
            package: None,
            imports: HashMap::new(),
            frames: Vec::new(),
            scopes: Scopes::default(),
            kinds: Vec::new(),
            definitions: Vec::new(),
            problems: Vec::new(),
            syntax_problems: 0,
            unreadable_names: 0,
            stray_constructors: 0,
            lines_out_of_range: 0,
            scopes_too_deep: Passed::default(),
            ids_too_long: Passed::default(),
            class_below_limit: None,
            lombok: generated::Lombok::default(),
            import_list: Vec::new(),
            imports_over: Passed::default(),
            calls: Vec::new(),
            calls_over: Passed::default(),
            call_text: IdText::for_calls(*limits),
            call_text_over: Passed::default(),
            types_too_long: Passed::default(),
            variables: Variables::default(),
            next_seq: 0,
            def_index: HashMap::new(),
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
                    // Every id holds the package, so none of them would fit.
                    Ok(name) if name.len() > limits.id_bytes => {
                        walker.ids_too_long.at(child);
                        poisoned = true;
                    }
                    Ok(name) if !name.is_empty() => {
                        walker.lombok.package(&name);
                        walker.package = Some(name);
                    }
                    Ok(_) => {}
                    Err(_) => {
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
            sealed: false,
            header: None,
            class_like: None,
            def: None,
            class_at: None,
            def_at: None,
        });
        walker.scopes.push(file);
        walker.variables.open();
        walker
    }

    /// The identifiers under `node`, joined with dots.
    fn dotted_name(&self, node: Node<'_>) -> Result<String, NoId> {
        let mut cursor = node.walk();
        let named = node
            .named_children(&mut cursor)
            .find(|c| matches!(c.kind(), "scoped_identifier" | "identifier"));
        match named {
            Some(name) => Ok(type_segments(self.bytes, name)?.join(".")),
            None => Ok(String::new()),
        }
    }

    /// Records an import: as written for the output, for Lombok, and, for a single-type import
    /// that qualifies names, for rule D (its exceptions left out).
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
        let Ok(full) = self.dotted_name(node) else {
            return;
        };
        let readable = !name_has_error(node);
        if readable && !full.is_empty() {
            self.keep_import(node, &full, is_static, wildcard);
        }
        self.lombok.import(&full, wildcard);
        if is_static || wildcard {
            return;
        }
        let Some((package, simple)) = full.rsplit_once('.') else {
            return;
        };
        if package == "java.lang" || Some(package) == self.package.as_deref() {
            self.lombok.supplied(simple);
            return;
        }
        let readable = readable.then(|| full.clone());
        self.imports.entry(simple.to_owned()).or_insert(readable);
    }

    /// Walks the tree, or stops early once the id text is over its total.
    fn run(&mut self, root: Node<'t>) {
        let mut cursor = root.walk();
        while !self.ids.is_over() {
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
            if !self.past_scope_limit(node) {
                self.open(node, ScopeKind::Other, false, true, None, None);
            }
            return true;
        }
        if COMMENTS.contains(&kind) {
            return false;
        }
        if ATOMIC.contains(&kind) || node.child_count() == 0 {
            self.token(node);
            return false;
        }
        self.observe(node);
        self.declare_variables(node);
        if (self.is_sealed() || self.opens_scope(kind)) && self.past_scope_limit(node) {
            self.enter_below_limit(node);
        } else if TYPE_KINDS.contains(&kind) {
            self.enter_type(node);
        } else if CALLABLE_KINDS.contains(&kind) {
            self.enter_callable(node);
        } else {
            match kind {
                "block" | "constructor_body" | "switch_block_statement_group" => {
                    self.open(node, ScopeKind::Block, false, false, None, None);
                }
                "lambda_expression" => {
                    self.open(node, ScopeKind::Other, true, false, None, None);
                    self.declare_lambda_parameter(node);
                }
                "class_body" if self.is_anonymous_body(kind) => {
                    let mut scope = Scope::new(ScopeKind::Anonymous);
                    scope.types = self.member_type_names(node);
                    let class_like = ClassLike {
                        binary: String::new(),
                        decl_kind: "",
                        counters: HashMap::new(),
                        generated: false,
                    };
                    self.open_scope(node, scope, true, false, Some(class_like), None);
                    self.declare_fields(node);
                }
                _ => {}
            }
        }
        true
    }

    /// Whether a class body belongs to an anonymous class or an enum constant.
    fn is_anonymous_body(&self, kind: &str) -> bool {
        kind == "class_body"
            && matches!(
                self.kinds.last(),
                Some(&"object_creation_expression" | &"enum_constant")
            )
    }

    /// Whether a node of this kind, below the current one, opens a scope.
    fn opens_scope(&self, kind: &str) -> bool {
        TYPE_KINDS.contains(&kind)
            || CALLABLE_KINDS.contains(&kind)
            || matches!(
                kind,
                "block" | "constructor_body" | "switch_block_statement_group" | "lambda_expression"
            )
            || self.is_anonymous_body(kind)
    }

    /// Whether the walk is below the limit on open scopes.
    fn is_sealed(&self) -> bool {
        self.frames.last().is_some_and(|f| f.sealed)
    }

    /// Whether `node`, which would open a scope, is past the limit on open scopes. The first one
    /// past it opens the sealed frame, and nothing opens a frame inside that.
    fn past_scope_limit(&mut self, node: Node<'t>) -> bool {
        if self.is_sealed() {
            return true;
        }
        // The file's own frame does not count.
        if self.frames.len() <= self.limits.open_scopes {
            return false;
        }
        self.scopes_too_deep.at(node);
        self.open(node, ScopeKind::Other, false, false, None, None);
        if let Some(frame) = self.frames.last_mut() {
            frame.sealed = true;
        }
        true
    }

    /// Handles a node below the limit on open scopes. Nothing there is a definition, but a local
    /// type still takes its number, or a later one of the same name in the same class would get
    /// the wrong ID.
    fn enter_below_limit(&mut self, node: Node<'t>) {
        let kind = node.kind();
        let is_type = TYPE_KINDS.contains(&kind);
        if self.class_below_limit.is_some() || !(is_type || self.is_anonymous_body(kind)) {
            return;
        }
        self.class_below_limit = Some(node.id());
        if is_type
            && !self.is_member()
            && let Some(name) = node.child_by_field_name("name")
            && let Ok(name) = text(self.bytes, name)
        {
            self.next_number(name);
        }
    }

    /// Whether a type declared at the current node is a member type or a top-level one.
    fn is_member(&self) -> bool {
        self.kinds
            .last()
            .is_some_and(|k| MEMBER_PARENTS.contains(k))
    }

    /// The number the next local type called `name` takes in the innermost enclosing class.
    fn next_number(&mut self, name: &str) -> Option<u32> {
        let enclosing = self.class_like_index()?;
        let class = self.frames.get_mut(enclosing)?.class_like.as_mut()?;
        Some(class.next_number(name))
    }

    /// Closes the frame `node` opened, if any.
    fn leave(&mut self, node: Node<'t>) {
        if self.class_below_limit == Some(node.id()) {
            self.class_below_limit = None;
        }
        if self.frames.last().is_some_and(|f| f.node_id == node.id()) && self.frames.len() > 1 {
            self.scopes.pop();
            self.variables.close();
            if let Some(frame) = self.frames.pop()
                && let Some(def) = frame.def
            {
                if let Ok(index) = u32::try_from(self.definitions.len()) {
                    self.def_index.insert(def.seq, index);
                }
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
            sealed: false,
            header: None,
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
        self.variables.open();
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
            ids: &self.ids,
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

    /// The next definition's number.
    fn seq(&mut self) -> usize {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        seq
    }

    /// The id of the nearest enclosing definition.
    fn parent_id(&self) -> Result<Option<String>, NoId> {
        let parent = self
            .frames
            .last()
            .and_then(|f| f.def_at)
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.def.as_ref());
        let Some(parent) = parent else {
            return Ok(None);
        };
        let mut out = String::new();
        self.ids.push(&mut out, &parent.id)?;
        Ok(Some(out))
    }

    /// The id of the type with this binary name, with `member` after it.
    fn id(&self, binary: &str, member: &[&str]) -> Result<String, NoId> {
        let mut out = String::new();
        self.ids.push(&mut out, "java:")?;
        if let Some(package) = &self.package {
            self.ids.push(&mut out, package)?;
            self.ids.push(&mut out, ".")?;
        }
        self.ids.push(&mut out, binary)?;
        for piece in member {
            self.ids.push(&mut out, piece)?;
        }
        Ok(out)
    }

    fn enter_type(&mut self, node: Node<'t>) {
        let kind = node.kind();
        let member = self.is_member();
        let name = match node
            .child_by_field_name("name")
            .map(|n| (n, text(self.bytes, n)))
        {
            Some((_, Ok(name))) => Some(name.to_owned()),
            Some((n, Err(_))) => {
                self.unreadable(n);
                None
            }
            None => None,
        };
        let number = match &name {
            Some(name) if !member => {
                let number = self.next_number(name);
                self.scopes.declare_local(name);
                number
            }
            _ => None,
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
        let enclosing = self
            .class_like_index()
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.class_like.as_ref());
        let enclosing_decl = enclosing.map_or("", |c| c.decl_kind);
        let generated = enclosing.is_some_and(|c| c.generated) || self.has_lombok_annotation(node);
        // Not worked out where nothing can come out, so a long name there is not reported.
        let binary = match &name {
            Some(name) if !excluded && !poisoned => match (member, enclosing, number) {
                (true, Some(outer), _) if !outer.binary.is_empty() => {
                    Some(format!("{}${name}", outer.binary))
                }
                (true, _, _) => Some(name.clone()),
                (false, Some(outer), Some(k)) => Some(format!("{}${k}{name}", outer.binary)),
                (false, _, _) => None,
            },
            _ => None,
        };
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
        let ids = match &binary {
            Some(binary) => self
                .id(binary, &[])
                .and_then(|id| Ok(Some((id, self.parent_id()?)))),
            None => Ok(None),
        };
        // Without an id of its own, its members would come out under the type around it.
        poisoned |= binary.is_none() || ids.is_err();
        if ids.is_err() {
            self.ids_too_long
                .at(node.child_by_field_name("name").unwrap_or(node));
        }
        let def = match (ids, name, lines) {
            (Ok(Some((id, parent))), Some(label), Some(lines)) => Some(Pending {
                id,
                kind: DefinitionKind::Type,
                pack_kind: type_pack_kind(kind),
                label,
                parent,
                lines,
                visibility: visibility.0,
                visibility_text: visibility.1,
                body: node.child_by_field_name("body").map(|b| b.byte_range()),
                signature: Signature::default(),
                hash: Body::default(),
                generated_members: false,
                supertypes: self.supertypes(node),
                seq: self.seq(),
            }),
            _ => None,
        };
        let class_like = ClassLike {
            binary: binary.unwrap_or_default(),
            decl_kind: kind,
            counters: HashMap::new(),
            generated,
        };
        self.open_scope(node, scope, false, poisoned, Some(class_like), def);
        if let Some(body) = node.child_by_field_name("body") {
            self.declare_fields(body);
        }
        // Its members' annotations are read from inside its own scope.
        let generated = generated || self.has_lombok_member(node);
        if let Some(frame) = self.frames.last_mut() {
            if let Some(class) = &mut frame.class_like {
                class.generated = generated;
            }
            if let Some(def) = &mut frame.def {
                def.generated_members = generated;
            }
        }
    }

    fn enter_callable(&mut self, node: Node<'t>) {
        let kind = node.kind();
        let type_index = self.class_like_index();
        let type_frame = type_index.and_then(|i| self.frames.get(i));
        let decl_kind = type_frame
            .and_then(|f| f.class_like.as_ref())
            .map_or("", |c| c.decl_kind);
        let compact = kind == "compact_constructor_declaration";
        // A compact constructor's parameters are the record header's, which resolve in the
        // record's own scope, not the constructor's.
        let header = if compact && decl_kind == "record_declaration" {
            self.record_header(type_index)
        } else {
            None
        };

        let mut scope = Scope::new(ScopeKind::Callable);
        scope.vars = self.resolver().erase_all(&self.type_vars(node));
        self.open_scope(node, scope, false, false, None, None);

        let label = match node
            .child_by_field_name("name")
            .map(|n| text(self.bytes, n))
        {
            Some(Ok(name)) => Some(name.to_owned()),
            Some(Err(_)) => {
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
            "annotation_type_element_declaration" => Ok(Rc::from("")),
            "compact_constructor_declaration" => match header {
                Some(params) => params,
                None => {
                    note(
                        &mut self.stray_constructors,
                        &mut self.problems,
                        problem_at("a compact constructor outside a record; left out", node),
                    );
                    return;
                }
            },
            _ => self.parameters(node.child_by_field_name("parameters")),
        };
        if params == Err(NoId::Unreadable) {
            self.unreadable(node);
        }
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
        // With no definition on this frame, its tokens count towards the enclosing one.
        if excluded || poisoned || header_has_error(node) {
            return;
        }
        let binary = type_index
            .and_then(|i| self.frames.get(i))
            .and_then(|f| f.class_like.as_ref())
            .map(|c| c.binary.as_str())
            .filter(|b| !b.is_empty());
        let (Some(binary), Some(label), Some(lines)) = (binary, label, lines) else {
            return;
        };
        let ids = params.and_then(|params| {
            let id = self.id(binary, &["#", &member, "(", &params, ")"])?;
            Ok((id, self.parent_id()?))
        });
        let (id, parent) = match ids {
            Ok(ids) => ids,
            Err(NoId::Unreadable) => return,
            Err(NoId::TooLong) => {
                self.ids_too_long.at(node);
                return;
            }
        };
        let def = Pending {
            id,
            kind: DefinitionKind::Callable,
            pack_kind: callable_pack_kind(kind),
            label,
            parent,
            lines,
            visibility: visibility.0,
            visibility_text: visibility.1,
            body: node.child_by_field_name("body").map(|b| b.byte_range()),
            signature: Signature::default(),
            hash: Body::default(),
            generated_members: false,
            supertypes: Vec::new(),
            seq: self.seq(),
        };
        let index = self.frames.len().saturating_sub(1);
        if let Some(frame) = self.frames.last_mut() {
            frame.def = Some(def);
            frame.def_at = Some(index);
        }
    }

    /// The parameter types in the header of the record at frame `index`. Worked out once: a
    /// record may hold any number of compact constructors, which javac rejects but which parse.
    fn record_header(&mut self, index: Option<usize>) -> Option<Result<Rc<str>, NoId>> {
        let record = self.frames.get(index?)?;
        if let Some(header) = &record.header {
            return Some(header.clone());
        }
        let header = self.parameters(record.node.child_by_field_name("parameters"));
        self.frames.get_mut(index?)?.header = Some(header.clone());
        Some(header)
    }

    /// The parameter types of `params` (a `formal_parameters` node), by rule D, joined with
    /// commas.
    fn parameters(&self, params: Option<Node<'t>>) -> Result<Rc<str>, NoId> {
        let Some(params) = params else {
            return Ok(Rc::from(""));
        };
        let resolver = self.resolver();
        let mut out = String::new();
        let mut first = true;
        let mut cursor = params.walk();
        let mut separate = |out: &mut String| {
            if std::mem::take(&mut first) {
                return Ok(());
            }
            self.ids.push(out, ",")
        };
        for param in params.named_children(&mut cursor) {
            match param.kind() {
                "formal_parameter" => {
                    let Some(ty) = param.child_by_field_name("type") else {
                        continue;
                    };
                    separate(&mut out)?;
                    resolver.render(ty, &mut out)?;
                    let dims = dimension_count(param.child_by_field_name("dimensions"));
                    resolver.brackets(dims, &mut out)?;
                }
                "spread_parameter" => {
                    let Some(ty) = spread_type(param) else {
                        continue;
                    };
                    separate(&mut out)?;
                    resolver.render(ty, &mut out)?;
                    let mut inner = param.walk();
                    let extra = param
                        .named_children(&mut inner)
                        .find(|c| c.kind() == "variable_declarator")
                        .and_then(|d| d.child_by_field_name("dimensions"));
                    let dims = dimension_count(extra).saturating_add(1);
                    resolver.brackets(dims, &mut out)?;
                }
                _ => {}
            }
        }
        Ok(Rc::from(out))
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
                note(
                    &mut self.lines_out_of_range,
                    &mut self.problems,
                    Problem::new(
                        "a definition lies past the last line number that can be stored; left out",
                    ),
                );
                None
            }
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
        note(
            &mut self.syntax_problems,
            &mut self.problems,
            problem_at(message, node),
        );
    }

    fn unreadable(&mut self, node: Node<'_>) {
        note(
            &mut self.unreadable_names,
            &mut self.problems,
            problem_at(
                "a name could not be read; the definitions that need it are left out",
                node,
            ),
        );
    }

    fn finish(mut self, root: Node<'_>) -> FileExtraction {
        for (count, what) in [
            (self.syntax_problems, "syntax problems"),
            (self.unreadable_names, "names that could not be read"),
            (
                self.stray_constructors,
                "compact constructors outside a record",
            ),
            (
                self.lines_out_of_range,
                "definitions past the last line number",
            ),
        ] {
            if count > MAX_REPEATED_PROBLEMS {
                let more = count.saturating_sub(MAX_REPEATED_PROBLEMS);
                self.problems
                    .push(Problem::new(format!("and {more} more {what}")));
            }
        }
        if root.has_error() && self.syntax_problems == 0 {
            self.problems.push(Problem::new("syntax error"));
        }
        self.problems.extend(self.scopes_too_deep.problem(|places| {
            format!(
                "scopes are nested past the limit of {} in {places}; the definitions there are left out",
                self.limits.open_scopes
            )
        }));
        self.problems.extend(self.ids_too_long.problem(|places| {
            format!(
                "an id would be longer than the limit of {} bytes in {places}; the definitions that need it are left out, with everything inside a type",
                self.limits.id_bytes
            )
        }));
        self.problems.extend(self.imports_over.problem(|places| {
            format!(
                "the file has more imports than the limit of {} in {places}; the imports there are left out",
                self.limits.imports
            )
        }));
        self.problems.extend(self.calls_over.problem(|places| {
            format!(
                "the file has more calls than the limit of {} in {places}; the calls there are left out",
                self.limits.calls
            )
        }));
        self.problems.extend(self.call_text_over.problem(|places| {
            format!(
                "the text of the imports and calls, with their types, takes more than the limit of {} bytes in {places}; the ones there are left out",
                self.limits.call_text_bytes
            )
        }));
        self.problems.extend(self.types_too_long.problem(|places| {
            format!(
                "the name of a type would be longer than the limit of {} bytes in {places}; the calls there may have no target",
                self.limits.id_bytes
            )
        }));
        let def_index = &self.def_index;
        let calls = self
            .calls
            .into_iter()
            .map(|c| match c.caller.and_then(|seq| def_index.get(&seq)) {
                Some(&index) => c.site.with_caller(index),
                None => c.site,
            })
            .collect();
        let mut extraction = FileExtraction::new();
        extraction.namespace = self.package;
        extraction.definitions = self.definitions;
        extraction.imports = self.import_list;
        extraction.calls = calls;
        extraction.problems = self.problems;
        extraction
    }
}

/// The type of a varargs parameter, which the grammar gives no field.
fn spread_type(param: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = param.walk();
    param.named_children(&mut cursor).find(|c| {
        !matches!(
            c.kind(),
            "modifiers" | "annotation" | "marker_annotation" | "variable_declarator"
        ) && !COMMENTS.contains(&c.kind())
    })
}

/// The 0-based line `node` starts on, if it fits in `u32`.
fn line_of(node: Node<'_>) -> Option<u32> {
    u32::try_from(node.start_position().row).ok()
}

fn problem_at(message: &str, node: Node<'_>) -> Problem {
    let problem = Problem::new(message);
    match line_of(node) {
        Some(line) => problem.at_line(line),
        None => problem,
    }
}

/// Counts a problem that a file can repeat, and keeps it while there are few of its sort.
fn note(count: &mut usize, problems: &mut Vec<Problem>, problem: Problem) {
    *count = count.saturating_add(1);
    if *count <= MAX_REPEATED_PROBLEMS {
        problems.push(problem);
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
    .with_visibility_text(def.visibility_text)
    .with_supertypes(def.supertypes);
    if let Some(parent) = def.parent {
        out = out.with_parent(parent);
    }
    if let Some(hash) = hash {
        out = out.with_body_hash(hash);
    }
    if def.generated_members {
        out = out.with_generated_members();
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
