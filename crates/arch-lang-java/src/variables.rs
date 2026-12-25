//! The variables in scope at one point of the walk, each with its type.

use std::collections::HashMap;
use std::rc::Rc;

/// A type as rule D writes it, or `None` when the file does not show one.
pub(crate) type TypeName = Option<Rc<str>>;

/// Looking a name up costs the same however deep the scopes are.
#[derive(Default)]
pub(crate) struct Variables<'b> {
    /// Each name's declarations, innermost last, with the number of scopes open at each.
    known: HashMap<&'b str, Vec<(usize, TypeName)>>,
    /// The names each open scope declares.
    declared: Vec<Vec<&'b str>>,
}

impl<'b> Variables<'b> {
    pub(crate) fn open(&mut self) {
        self.declared.push(Vec::new());
    }

    /// Closes the innermost scope: the names it declared mean what they did before it.
    pub(crate) fn close(&mut self) {
        for name in self.declared.pop().unwrap_or_default() {
            if let Some(known) = self.known.get_mut(name) {
                known.pop();
            }
        }
    }

    /// Declares `name` in the innermost scope. A second declaration there replaces the first:
    /// two loops one after the other may use one name.
    pub(crate) fn declare(&mut self, name: &'b str, ty: TypeName) {
        let depth = self.declared.len();
        let known = self.known.entry(name).or_default();
        match known.last_mut() {
            Some(last) if last.0 == depth => last.1 = ty,
            _ => {
                known.push((depth, ty));
                if let Some(names) = self.declared.last_mut() {
                    names.push(name);
                }
            }
        }
    }

    /// The type of the nearest variable called `name`, if there is such a variable.
    pub(crate) fn find(&self, name: &str) -> Option<&TypeName> {
        self.known.get(name)?.last().map(|(_, ty)| ty)
    }

    /// The type of the variable called `name` that the scope at `depth` declares; the outermost
    /// scope is at 1.
    pub(crate) fn find_at(&self, name: &str, depth: usize) -> Option<&TypeName> {
        let known = self.known.get(name)?;
        let at = known.binary_search_by_key(&depth, |(d, _)| *d).ok()?;
        known.get(at).map(|(_, ty)| ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ty(name: &str) -> TypeName {
        Some(Rc::from(name))
    }

    #[test]
    fn the_nearest_declaration_counts_until_its_scope_closes() {
        let mut v = Variables::default();
        v.open();
        v.declare("x", ty("A"));
        v.open();
        assert_eq!(v.find("x"), Some(&ty("A")));
        // One whose type is not shown hides the one further out.
        v.declare("x", None);
        assert_eq!(v.find("x"), Some(&None));
        assert_eq!(v.find_at("x", 1), Some(&ty("A")));
        assert_eq!(v.find_at("x", 2), Some(&None));
        assert_eq!(v.find_at("x", 3), None);
        v.close();
        assert_eq!(v.find("x"), Some(&ty("A")));
        v.close();
        assert_eq!(v.find("x"), None);
        assert_eq!(v.find("y"), None);
    }

    #[test]
    fn a_name_has_one_entry_per_scope() {
        let mut v = Variables::default();
        v.open();
        v.declare("x", ty("A"));
        v.open();
        for _ in 0..1_000 {
            v.declare("x", ty("B"));
        }
        v.declare("x", ty("C"));
        assert_eq!(v.known["x"].len(), 2);
        assert_eq!(v.declared[1].len(), 1);
        assert_eq!(v.find("x"), Some(&ty("C")));
        v.close();
        assert_eq!(v.find("x"), Some(&ty("A")));
    }
}
