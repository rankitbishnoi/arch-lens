//! Which definition a call probably reaches: the rules under "Calls" in the crate docs. Every
//! answer is a guess, and a call has at most one.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use arch_core::extract::{
    CallLabel, CallLinker, CallSite, CallTarget, Definition, DefinitionKind, FileExtraction,
    Import, ImportKind, ImportTarget, Stop, Symbol, Symbols,
};

use crate::limits::LIMITS;

/// The most types looked at for one call, each once.
const MAX_TYPES: usize = 64;

/// The most supertypes of one type looked at.
const MAX_SUPERTYPES: usize = 64;

/// The most single static imports of one name looked at.
const MAX_STATIC_IMPORTS: usize = 8;

/// The most definitions with one name asked for when a call is matched by its name alone. That
/// many or more is too many to guess from.
const NAME_LOOKUP: usize = 64;

/// What a small step costs, in bytes of work: one scope looked at for a name.
const STEP: usize = 32;

/// A type of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type {
    /// One the joined file declares, by its place there.
    Own(usize),
    /// One from another file, by its place in [`Linker::listed`].
    Listed(usize),
}

/// Where a type name is written.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// In the joined file, inside this definition of it, if inside any.
    Inside(Option<usize>),
    /// In another file of this package, by its number.
    Package(usize),
}

/// A type another file declares.
struct Listed {
    id: String,
    label: String,
    /// Empty when several files declare the type with different ones: which was found first
    /// must not matter.
    supertypes: Vec<Rc<str>>,
    package: usize,
}

/// A package met so far.
struct Package {
    name: Rc<str>,
    /// The types already looked up, by name as written in a file of this package.
    found: HashMap<String, Option<Type>>,
}

/// What one lookup of a method or constructor found for a call.
enum Fit {
    Nothing,
    One(String),
    /// More than one, with nothing to choose by.
    Several,
}

/// Joins the calls of one file.
pub(crate) struct Linker<'a> {
    file: &'a FileExtraction,
    /// The definition around each of the file's definitions. Core puts it first; one that comes
    /// later is not taken, so that following these ends whatever the index holds.
    around: Vec<Option<usize>>,
    /// The innermost type at or around each of the file's definitions.
    class: Vec<Option<usize>>,
    /// The file's types, by id.
    by_id: HashMap<&'a str, usize>,
    /// The file's types, by the definition around them and their name.
    by_name: HashMap<(Option<usize>, &'a str), usize>,
    /// The types the file imports, and those its static imports are from.
    imported: HashSet<&'a str>,
    /// The types that single static imports of a member name are from.
    statics: HashMap<&'a str, Vec<&'a str>>,
    /// The packages met so far, by number. The joined file's is number 0.
    packages: Vec<Package>,
    /// Their numbers, by name.
    numbers: HashMap<Rc<str>, usize>,
    listed: Vec<Listed>,
    /// Their places there, by id: one type can be named from many packages. An id can be that of
    /// two types with different labels (see [`Linker::find`]).
    listed_by_id: HashMap<String, Vec<usize>>,
}

impl<'a> Linker<'a> {
    pub(crate) fn new(file: &'a FileExtraction) -> Self {
        let (around, class) = scopes(file);
        let mut linker = Self {
            file,
            around,
            class,
            by_id: HashMap::new(),
            by_name: HashMap::new(),
            imported: HashSet::new(),
            statics: HashMap::new(),
            packages: Vec::new(),
            numbers: HashMap::new(),
            listed: Vec::new(),
            listed_by_id: HashMap::new(),
        };
        linker.package(file.namespace.as_deref().unwrap_or_default());
        for (place, d) in file.definitions.iter().enumerate() {
            if d.kind == DefinitionKind::Type {
                let around = linker.outside(place);
                linker.by_id.insert(&d.id, place);
                linker.by_name.insert((around, &d.label), place);
            }
        }
        for import in &file.imports {
            let target = import.target.as_str();
            match (import.kind, import.wildcard) {
                (ImportKind::Type, false) | (ImportKind::StaticMember, true) => {
                    linker.imported.insert(target);
                }
                (ImportKind::StaticMember, false) => {
                    if let Some((owner, member)) = target.rsplit_once('.') {
                        linker.imported.insert(owner);
                        linker.statics.entry(member).or_default().push(owner);
                    }
                }
                _ => {}
            }
        }
        linker
    }

    /// The type that `name`, as rule D writes it, probably is when written at `place`: one
    /// declared around it in this file, else one in the package the name gives or, without one,
    /// in the file's own.
    ///
    /// The type found is always labelled with the last part of the name. `Foo.Bar` and a
    /// top-level class named `Foo$Bar` have the same id, and only the label tells them apart;
    /// [`call_labels`] relies on it.
    fn find(
        &mut self,
        name: &str,
        place: Place,
        symbols: &mut dyn Symbols,
    ) -> Result<Option<Type>, Stop> {
        symbols.spend(name.len().saturating_add(STEP))?;
        let package = match place {
            Place::Package(package) => package,
            Place::Inside(around) => {
                let mut parts = name.split('.');
                let first = parts.next().unwrap_or_default();
                let mut around = around;
                loop {
                    symbols.spend(first.len().saturating_add(STEP))?;
                    if let Some(own) = self.by_name.get(&(around, first)) {
                        let own = parts.try_fold(*own, |outer, part| {
                            self.by_name.get(&(Some(outer), part)).copied()
                        });
                        return Ok(own.map(Type::Own));
                    }
                    let Some(at) = around else { break };
                    around = self.around.get(at).copied().flatten();
                }
                0
            }
        };
        if let Some(known) = self.packages.get(package).and_then(|p| p.found.get(name)) {
            return Ok(*known);
        }
        let Some(id) = self.id_of(name, package, symbols)? else {
            return Ok(None);
        };
        let label = last(name);
        let own = self.by_id.get(id.as_str()).copied();
        let labelled = |at: &usize| {
            let d = self.file.definitions.get(*at);
            d.is_some_and(|d| d.label == label)
        };
        let found = match own.filter(labelled) {
            Some(own) => Some(Type::Own(own)),
            None => self.listed(id, label, symbols)?,
        };
        // Kept as long as the join lasts, so counted before it is copied.
        symbols.spend(name.len().saturating_add(STEP))?;
        if let Some(package) = self.packages.get_mut(package) {
            package.found.insert(name.to_owned(), found);
        }
        Ok(found)
    }

    /// The id a type `name` written in a file of `package` would have, unless it is an array or
    /// the id could not exist.
    fn id_of(
        &self,
        name: &str,
        package: usize,
        symbols: &mut dyn Symbols,
    ) -> Result<Option<String>, Stop> {
        if name.ends_with(']') {
            return Ok(None);
        }
        let Some((written, ty)) = name.split_at_checked(type_start(name)) else {
            return Ok(None);
        };
        let (package, dot) = match written {
            "" => {
                let package = self.packages.get(package).map_or("", |p| &*p.name);
                (package, if package.is_empty() { "" } else { "." })
            }
            _ => (written, ""),
        };
        let len = ["java:", package, dot, ty]
            .iter()
            .fold(0usize, |n, piece| n.saturating_add(piece.len()));
        if len > LIMITS.id_bytes {
            return Ok(None);
        }
        symbols.spend(len)?;
        Ok(Some(type_id(package, dot, ty)))
    }

    /// The type with id `id` and label `label` that other files declare, if any does.
    fn listed(
        &mut self,
        id: String,
        label: &str,
        symbols: &mut dyn Symbols,
    ) -> Result<Option<Type>, Stop> {
        let known = self.listed_by_id.get(&id).and_then(|places| {
            let same = |at: &&usize| self.listed.get(**at).is_some_and(|ty| ty.label == label);
            places.iter().find(same)
        });
        if let Some(known) = known {
            return Ok(Some(Type::Listed(*known)));
        }
        let found = symbols.by_id(&id)?;
        let mut types = found
            .iter()
            .filter(|s| s.definition.kind == DefinitionKind::Type && s.definition.label == label);
        let Some(first) = types.next() else {
            return Ok(None);
        };
        let d = &first.definition;
        let agree = types
            .all(|s| s.definition.supertypes == d.supertypes && s.namespace == first.namespace);
        let supertypes = if agree { MAX_SUPERTYPES } else { 0 };
        let supertypes = d.supertypes.iter().take(supertypes);
        // What core counted when it handed the answer over covers these copies too.
        let package = self.package(first.namespace.as_deref().unwrap_or_default());
        let place = self.listed.len();
        let places = self.listed_by_id.entry(id.clone()).or_default();
        places.push(place);
        self.listed.push(Listed {
            id,
            label: d.label.clone(),
            supertypes: supertypes.map(|t| Rc::from(t.name.as_str())).collect(),
            package,
        });
        Ok(Some(Type::Listed(place)))
    }

    /// The number of the package called `name`.
    fn package(&mut self, name: &str) -> usize {
        if let Some(known) = self.numbers.get(name) {
            return *known;
        }
        let number = self.packages.len();
        let name: Rc<str> = Rc::from(name);
        self.numbers.insert(name.clone(), number);
        self.packages.push(Package {
            name,
            found: HashMap::new(),
        });
        number
    }

    /// The definition around `at`, one of the file's.
    fn outside(&self, at: usize) -> Option<usize> {
        self.around.get(at).copied().flatten()
    }

    /// Supertype number `n` of `ty`, `None` past the last. `Some(None)` is one the list does
    /// not have.
    fn supertype(
        &mut self,
        ty: Type,
        n: usize,
        symbols: &mut dyn Symbols,
    ) -> Result<Option<Option<Type>>, Stop> {
        let found = match ty {
            Type::Own(at) => {
                let file = self.file;
                let supertypes = file.definitions.get(at).map(|d| &d.supertypes);
                let name = supertypes.and_then(|s| s.iter().take(MAX_SUPERTYPES).nth(n));
                let Some(name) = name else { return Ok(None) };
                // A type's header does not see the types declared inside it.
                let place = Place::Inside(self.outside(at));
                self.find(&name.name, place, symbols)?
            }
            Type::Listed(at) => {
                let Some(ty) = self.listed.get(at) else {
                    return Ok(None);
                };
                let place = Place::Package(ty.package);
                let Some(name) = ty.supertypes.get(n).cloned() else {
                    return Ok(None);
                };
                self.find(&name, place, symbols)?
            }
        };
        Ok(Some(found))
    }

    /// The members of `ty` itself that `call` fits: its constructors, or its methods with the
    /// name called.
    fn members(&self, ty: Type, call: &CallSite, symbols: &mut dyn Symbols) -> Result<Fit, Stop> {
        let names = match ty {
            Type::Own(at) => {
                let d: Option<&Definition> = self.file.definitions.get(at);
                d.map(|d| (&d.id, &d.label))
            }
            Type::Listed(at) => self.listed.get(at).map(|ty| (&ty.id, &ty.label)),
        };
        let Some((id, label)) = names else {
            return Ok(Fit::Nothing);
        };
        let label = if is_constructor(call) {
            label
        } else {
            &call.name
        };
        let found = symbols.children(id, label)?;
        fitting(&found, call, symbols)
    }

    /// The methods `call` fits in `ty`, or, if there are none, in the first of its supertypes
    /// that has any: the superclass and its own supertypes come before the interfaces. `seen`
    /// holds the types already looked at for this call. With `above`, `ty` itself is left out.
    fn methods(
        &mut self,
        ty: Type,
        above: bool,
        seen: &mut Vec<Type>,
        call: &CallSite,
        symbols: &mut dyn Symbols,
    ) -> Result<Fit, Stop> {
        let mut next = Some(ty);
        // The types whose supertypes are being looked at, each with the number of the next one.
        let mut open: Vec<(Type, usize)> = Vec::new();
        loop {
            if let Some(ty) = next.take()
                && !seen.contains(&ty)
            {
                if seen.len() >= MAX_TYPES {
                    return Ok(Fit::Nothing);
                }
                seen.push(ty);
                if !(above && open.is_empty()) {
                    let found = self.members(ty, call, symbols)?;
                    if !matches!(found, Fit::Nothing) {
                        return Ok(found);
                    }
                }
                open.push((ty, 0));
            }
            let Some((ty, n)) = open.last_mut() else {
                return Ok(Fit::Nothing);
            };
            let (ty, at) = (*ty, *n);
            *n = at.saturating_add(1);
            match self.supertype(ty, at, symbols)? {
                Some(supertype) => next = supertype,
                None => {
                    open.pop();
                }
            }
        }
    }

    /// An unqualified call inside type `class` of the file: a method of that type, of one
    /// around it, or one that a single static import names.
    fn unqualified(
        &mut self,
        class: usize,
        call: &CallSite,
        symbols: &mut dyn Symbols,
    ) -> Result<Fit, Stop> {
        let mut seen = Vec::new();
        let mut class = Some(class);
        while let Some(at) = class {
            symbols.spend(STEP)?;
            let found = self.methods(Type::Own(at), false, &mut seen, call, symbols)?;
            if !matches!(found, Fit::Nothing) {
                return Ok(found);
            }
            let outside = self.outside(at);
            class = outside.and_then(|o| self.class.get(o).copied().flatten());
        }
        for n in 0..MAX_STATIC_IMPORTS {
            let owners = self.statics.get(call.name.as_str());
            let Some(owner) = owners.and_then(|o| o.get(n)).copied() else {
                break;
            };
            if let Some(ty) = self.find(owner, Place::Package(0), symbols)? {
                let found = self.methods(ty, false, &mut seen, call, symbols)?;
                if !matches!(found, Fit::Nothing) {
                    return Ok(found);
                }
            }
        }
        Ok(Fit::Nothing)
    }

    /// A call on something whose type the file does not show: the one method with this name
    /// that it fits, if the file imports the method's top-level class or shares its package.
    fn by_name_alone(&self, call: &CallSite, symbols: &mut dyn Symbols) -> Result<Fit, Stop> {
        let found = symbols.by_label(&call.name, NAME_LOOKUP)?;
        if found.len() >= NAME_LOOKUP {
            return Ok(Fit::Nothing);
        }
        let Fit::One(id) = fitting(&found, call, symbols)? else {
            return Ok(Fit::Nothing);
        };
        let class = id.split_once('#').map_or(id.as_str(), |(class, _)| class);
        let class = class.split_once('$').map_or(class, |(top, _)| top);
        let imported = class
            .strip_prefix("java:")
            .is_some_and(|name| self.imported.contains(name));
        let in_package = || {
            let same = |s: &Symbol| s.definition.id == id && s.namespace == self.file.namespace;
            found.iter().any(same)
        };
        Ok(if imported || in_package() {
            Fit::One(id)
        } else {
            Fit::Nothing
        })
    }

    /// What `call` fits, by the first rule that finds anything.
    fn target(&mut self, call: &CallSite, symbols: &mut dyn Symbols) -> Result<Fit, Stop> {
        let Some(caller) = call.caller.map(|c| c as usize) else {
            return Ok(Fit::Nothing);
        };
        let Some(class) = self.class.get(caller).copied().flatten() else {
            return Ok(Fit::Nothing);
        };
        let Some(receiver) = &call.receiver_type else {
            return if is_constructor(call) {
                Ok(Fit::Nothing)
            } else {
                self.by_name_alone(call, symbols)
            };
        };
        let own = Type::Own(class);
        let inside = Place::Inside(Some(caller));
        if is_constructor(call) {
            let ty = match receiver.name.as_str() {
                "this" => Some(own),
                // The superclass is written before the interfaces.
                "super" => self.supertype(own, 0, symbols)?.flatten(),
                name => self.find(name, inside, symbols)?,
            };
            return match ty {
                Some(ty) => self.members(ty, call, symbols),
                None => Ok(Fit::Nothing),
            };
        }
        let mut seen = Vec::new();
        match receiver.name.as_str() {
            "this" if call.receiver.is_none() => self.unqualified(class, call, symbols),
            "this" => self.methods(own, false, &mut seen, call, symbols),
            "super" => self.methods(own, true, &mut seen, call, symbols),
            name => match self.find(name, inside, symbols)? {
                Some(ty) => self.methods(ty, false, &mut seen, call, symbols),
                None => Ok(Fit::Nothing),
            },
        }
    }
}

impl CallLinker for Linker<'_> {
    fn link(
        &mut self,
        call: &CallSite,
        symbols: &mut dyn Symbols,
    ) -> Result<Vec<CallTarget>, Stop> {
        Ok(match self.target(call, symbols)? {
            Fit::One(id) => vec![CallTarget::new(id, CallLabel::Guessed)],
            // Of several, each would be wrong more often than right.
            Fit::Nothing | Fit::Several => Vec::new(),
        })
    }
}

/// The definition around each of `file`'s definitions, and the innermost type at or around
/// each.
fn scopes(file: &FileExtraction) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    let mut arounds: Vec<Option<usize>> = Vec::with_capacity(file.definitions.len());
    let mut classes: Vec<Option<usize>> = Vec::with_capacity(file.definitions.len());
    let mut places: HashMap<&str, usize> = HashMap::new();
    for (place, d) in file.definitions.iter().enumerate() {
        let around = d.parent.as_deref().and_then(|p| places.get(p)).copied();
        let class = if d.kind == DefinitionKind::Type {
            Some(place)
        } else {
            around.and_then(|a| classes.get(a).copied().flatten())
        };
        arounds.push(around);
        classes.push(class);
        places.insert(&d.id, place);
    }
    (arounds, classes)
}

/// The label of whatever each call of `file` can reach: the name called, or for a constructor,
/// which has the name of its class, the last part of the type's name as [`Linker::target`]
/// takes it.
pub(crate) fn call_labels(file: &FileExtraction) -> Vec<Option<Cow<'_, str>>> {
    let mut classes = None;
    // The last part of a supertype's name, by the class: many constructors can call `super(..)`.
    let mut above: HashMap<usize, Option<&str>> = HashMap::new();
    let mut class = |call: &CallSite| -> Option<usize> {
        let caller = call.caller? as usize;
        let classes = classes.get_or_insert_with(|| scopes(file).1);
        classes.get(caller).copied().flatten()
    };
    file.calls
        .iter()
        .map(|call| {
            if !is_constructor(call) {
                return Some(Cow::Borrowed(call.name.as_str()));
            }
            let name = match call.receiver_type.as_ref()?.name.as_str() {
                "this" => file.definitions.get(class(call)?)?.label.as_str(),
                "super" => {
                    let class = class(call)?;
                    let name = || {
                        let own = file.definitions.get(class)?;
                        Some(last(&own.supertypes.first()?.name))
                    };
                    (*above.entry(class).or_insert_with(name))?
                }
                name => last(name),
            };
            Some(Cow::Borrowed(name))
        })
        .collect()
}

/// Where the type starts in a dotted name: by convention the package ends where the first part
/// with a capital letter starts. Without one, only the last part is the type.
fn type_start(name: &str) -> usize {
    let mut at = 0usize;
    for part in name.split('.') {
        let after = at.saturating_add(part.len()).saturating_add(1);
        if part.starts_with(char::is_uppercase) || after > name.len() {
            break;
        }
        at = after;
    }
    at
}

/// The id of type `ty`, written with the types around it, in `package`.
fn type_id(package: &str, dot: &str, ty: &str) -> String {
    format!("java:{package}{dot}{}", ty.replace('.', "$"))
}

/// What an import names: the rules under "Imports" in the crate docs.
pub(crate) fn import_target(import: &Import) -> Option<ImportTarget> {
    let target = import.target.as_str();
    let name = match (import.kind, import.wildcard) {
        // The member can be a field, several methods or a type, or be inherited, so the class it is
        // imported from is what the import names.
        (ImportKind::StaticMember, false) => target.rsplit_once('.')?.0,
        (ImportKind::Type, true)
            if !target
                .split('.')
                .skip(1)
                .any(|part| part.starts_with(char::is_uppercase)) =>
        {
            return Some(ImportTarget::Namespace(target.to_owned()));
        }
        _ => target,
    };
    // No class of the unnamed package can be imported, so the first part is a package, capital
    // letter or not.
    let first = name.find('.')?.saturating_add(1);
    let start = first.saturating_add(type_start(name.get(first..)?));
    let (package, ty) = name.split_at_checked(start)?;
    let id = type_id(package, "", ty);
    // No type has a longer id.
    (id.len() <= LIMITS.id_bytes).then(|| ImportTarget::Node {
        id,
        label: last(name).to_owned(),
    })
}

fn is_constructor(call: &CallSite) -> bool {
    call.name == "<init>"
}

/// The last part of a type name.
fn last(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// The method or constructor in `found` that `call` fits best. It has to take as many arguments
/// as the call has; as varargs only if none does so exactly. Of several, the one with the most
/// parameters of the argument's type name wins.
fn fitting(found: &[Symbol], call: &CallSite, symbols: &mut dyn Symbols) -> Result<Fit, Stop> {
    // Core counted the definitions; each of them is compared with the arguments.
    symbols.spend(call.arguments.len())?;
    let arity = call.arity as usize;
    let arguments: Vec<Option<&str>> = call
        .arguments
        .iter()
        .map(|a| a.as_ref().map(|a| last(&a.name)))
        .collect();
    let mut taking: Vec<(&str, &str, usize)> = Vec::new();
    for symbol in found {
        let d = &symbol.definition;
        let wanted = match d.pack_kind.as_str() {
            "constructor" | "compact_constructor" => is_constructor(call),
            "method" | "annotation_element" => !is_constructor(call),
            _ => false,
        };
        let parameters =
            d.id.split_once('#')
                .and_then(|(_, member)| member.split_once('('))
                .and_then(|(_, rest)| rest.strip_suffix(')'));
        let (true, Some(parameters)) = (wanted, parameters) else {
            continue;
        };
        let count = match parameters {
            "" => 0,
            _ => parameters.split(',').count(),
        };
        // Varargs are written as an array, so any last array parameter may be one.
        if count == arity || (parameters.ends_with("[]") && arity.saturating_add(1) >= count) {
            taking.push((&d.id, parameters, count));
        }
    }
    // Where a shorter method takes the call as varargs, one that ends in an array and has just
    // as many parameters is most likely varargs too, and no better a fit.
    let shorter = taking.iter().any(|(_, _, count)| *count < arity);
    // Whether it fits only as varargs, how many parameters are not alike, and the id.
    let mut best: Option<((bool, usize), &str)> = None;
    let mut several = false;
    for (id, parameters, count) in taking {
        let varargs = count != arity || (shorter && parameters.ends_with("[]"));
        let alike = arguments
            .iter()
            .zip(parameters.split(','))
            .filter(|(a, p)| **a == Some(last(p)))
            .count();
        let rank = (varargs, arity.saturating_sub(alike));
        match best {
            // One id can be declared in several files.
            Some((r, known)) if rank > r || known == id => {}
            Some((r, _)) if rank == r => several = true,
            _ => {
                best = Some((rank, id));
                several = false;
            }
        }
    }
    Ok(match best {
        None => Fit::Nothing,
        Some(_) if several => Fit::Several,
        Some((_, id)) => Fit::One(id.to_owned()),
    })
}
