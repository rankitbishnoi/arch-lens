//! Lexical scopes and rule D: how a parameter type is written in an ID.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tree_sitter::Node;

use crate::limits::{IdText, NoId};
use crate::tokens::COMMENTS;

/// What kind of scope a [`Scope`] is, which decides what it declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    /// The compilation unit: its top-level types.
    File,
    /// A named class, interface, enum, record or annotation type: its member types, then its
    /// type variables.
    Type,
    /// An anonymous class or enum constant body: its member types.
    Anonymous,
    /// A method or constructor: its type variables.
    Callable,
    /// A block: the local types declared in it so far.
    Block,
    /// Declares nothing (a lambda, a part that did not parse).
    Other,
}

/// A type variable as rule D writes it: its first bound, erased.
pub(crate) type Erased = Result<Rc<str>, NoId>;

/// One lexical scope, innermost last in the walker's stack. The maps are only looked up, never
/// iterated, so their order cannot reach the output.
#[derive(Debug)]
pub(crate) struct Scope {
    pub(crate) kind: ScopeKind,
    /// Types declared here, by simple name.
    pub(crate) types: HashSet<String>,
    /// Type variables declared here.
    pub(crate) vars: HashMap<String, Erased>,
}

impl Scope {
    pub(crate) fn new(kind: ScopeKind) -> Self {
        Self {
            kind,
            types: HashSet::new(),
            vars: HashMap::new(),
        }
    }
}

/// Single-type imports that qualify a name, by simple name. `None` when the import could not be
/// read, so nothing that needs it gets an ID.
pub(crate) type Imports = HashMap<String, Option<String>>;

/// What a simple name refers to.
enum Found<'a> {
    /// A type variable, already erased.
    Var(&'a Erased),
    /// A type declared in the file.
    InFile,
    /// A single-type import, with its full name if it could be read.
    Import(Option<&'a str>),
    /// Nothing the file can see: same package, `java.lang`, a wildcard import, or unknown.
    Unknown,
}

/// Writes parameter types by rule D, against the scopes open at one point of the walk.
pub(crate) struct Resolver<'a> {
    pub(crate) bytes: &'a [u8],
    /// The open scopes, innermost last.
    pub(crate) scopes: &'a [Scope],
    pub(crate) imports: &'a Imports,
    pub(crate) ids: &'a IdText,
}

/// The text of `node`, if it is valid UTF-8.
pub(crate) fn text<'b>(bytes: &'b [u8], node: Node<'_>) -> Result<&'b str, NoId> {
    bytes
        .get(node.byte_range())
        .and_then(|b| std::str::from_utf8(b).ok())
        .ok_or(NoId::Unreadable)
}

/// The type identifiers of a (possibly qualified, possibly generic) type name, in order, leaving
/// out type arguments and annotations. `Outer<String>.Inner` gives `["Outer", "Inner"]`.
pub(crate) fn type_segments<'b>(bytes: &'b [u8], node: Node<'_>) -> Result<Vec<&'b str>, NoId> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        let skip = matches!(
            current.kind(),
            "type_arguments" | "annotation" | "marker_annotation"
        ) || COMMENTS.contains(&current.kind());
        if current.kind() == "type_identifier" || current.kind() == "identifier" {
            out.push(text(bytes, current)?);
        } else if !skip && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.node().id() == node.id() {
                return Ok(out);
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Ok(out);
            }
        }
    }
}

/// The number of `[` tokens in a `dimensions` node.
pub(crate) fn dimension_count(node: Option<Node<'_>>) -> usize {
    let Some(node) = node else { return 0 };
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .filter(|c| c.kind() == "[")
        .count()
}

impl<'a> Resolver<'a> {
    /// Looks `name` up from the innermost scope outwards, then in the imports.
    fn lookup(&self, name: &str) -> Found<'a> {
        for scope in self.scopes.iter().rev() {
            // A type's member types come before its own type variables. Every other scope
            // declares only one of the two.
            if scope.types.contains(name) {
                return Found::InFile;
            }
            if let Some(erased) = scope.vars.get(name) {
                return Found::Var(erased);
            }
        }
        match self.imports.get(name) {
            Some(full) => Found::Import(full.as_deref()),
            None => Found::Unknown,
        }
    }

    /// Appends `type_node` to `out`, written by rule D as seen from the innermost scope.
    pub(crate) fn render(&self, type_node: Node<'_>, out: &mut String) -> Result<(), NoId> {
        let mut node = type_node;
        let mut dims = 0usize;
        loop {
            let inner = match node.kind() {
                "array_type" => {
                    dims = dims
                        .saturating_add(dimension_count(node.child_by_field_name("dimensions")));
                    node.child_by_field_name("element")
                }
                "annotated_type" => {
                    let mut cursor = node.walk();
                    node.named_children(&mut cursor)
                        .filter(|c| {
                            !matches!(c.kind(), "annotation" | "marker_annotation")
                                && !COMMENTS.contains(&c.kind())
                        })
                        .last()
                }
                _ => None,
            };
            match inner {
                Some(inner) => node = inner,
                None => break,
            }
        }
        let segments = type_segments(self.bytes, node)?;
        if segments.is_empty() {
            // A primitive type.
            for word in text(self.bytes, node)?.split_whitespace() {
                self.ids.push(out, word)?;
            }
        } else {
            self.name(&segments, out)?;
        }
        self.brackets(dims, out)
    }

    /// Appends `[]` once per array dimension.
    pub(crate) fn brackets(&self, dims: usize, out: &mut String) -> Result<(), NoId> {
        for _ in 0..dims {
            self.ids.push(out, "[]")?;
        }
        Ok(())
    }

    /// Appends a type name given as its segments.
    fn name(&self, segments: &[&str], out: &mut String) -> Result<(), NoId> {
        let Some((first, rest)) = segments.split_first() else {
            return Err(NoId::Unreadable);
        };
        match self.lookup(first) {
            Found::Var(erased) if rest.is_empty() => {
                return self.ids.push(out, erased.as_ref().map_err(|e| *e)?);
            }
            Found::Import(Some(full)) => self.ids.push(out, full)?,
            Found::Import(None) => return Err(NoId::Unreadable),
            Found::Var(_) | Found::InFile | Found::Unknown => self.ids.push(out, first)?,
        }
        for segment in rest {
            self.ids.push(out, ".")?;
            self.ids.push(out, segment)?;
        }
        Ok(())
    }

    /// The bound of a type variable, written by rule D.
    fn erased(&self, bound: Node<'_>) -> Erased {
        let mut out = String::new();
        self.render(bound, &mut out)?;
        Ok(Rc::from(out))
    }

    /// Erases the type variables one declaration declares, given with their first bounds. The
    /// declaration's own scope is not open yet: its bounds see its own type variables and the
    /// enclosing scopes, but not its member types. Each variable is worked out once.
    pub(crate) fn erase_all(&self, vars: &[(String, Option<Node<'_>>)]) -> HashMap<String, Erased> {
        let object: Rc<str> = Rc::from("Object");
        let mut own: HashMap<&str, Option<Node<'_>>> = HashMap::new();
        for (name, bound) in vars {
            own.entry(name.as_str()).or_insert(*bound);
        }
        let mut done: HashMap<String, Erased> = HashMap::new();
        for (name, _) in vars {
            let mut chain: Vec<&str> = Vec::new();
            let mut on_chain: HashSet<&str> = HashSet::new();
            let mut current = name.as_str();
            let erased = loop {
                if let Some(erased) = done.get(current) {
                    break erased.clone();
                }
                let bound = match own.get_key_value(current) {
                    // A cycle: javac rejects it, but it parses.
                    Some((key, _)) if !on_chain.insert(key) => break Ok(object.clone()),
                    Some((key, Some(bound))) => {
                        chain.push(key);
                        *bound
                    }
                    Some((key, None)) => {
                        chain.push(key);
                        break Ok(object.clone());
                    }
                    None => break Ok(object.clone()),
                };
                let segments = match type_segments(self.bytes, bound) {
                    Ok(segments) => segments,
                    Err(e) => break Err(e),
                };
                match segments.as_slice() {
                    [single] => match own.get_key_value(single) {
                        Some((key, _)) => current = key,
                        None => break self.erased(bound),
                    },
                    _ => break self.erased(bound),
                }
            };
            for link in chain {
                done.insert(link.to_owned(), erased.clone());
            }
        }
        done
    }
}
