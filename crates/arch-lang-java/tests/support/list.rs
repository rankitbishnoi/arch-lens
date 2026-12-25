//! A file list held in memory: the lookups a linker makes, without an index or its limits.

use std::collections::HashMap;
use std::rc::Rc;

use arch_core::extract::{
    CallLabel, CallTarget, FileExtraction, LanguagePack, Stop, Symbol, Symbols,
};

/// The definitions of some files.
#[derive(Default)]
pub struct List {
    symbols: Vec<Symbol>,
    by_id: HashMap<String, Vec<usize>>,
    by_member: HashMap<(String, String), Vec<usize>>,
    by_label: HashMap<String, Vec<usize>>,
    /// Lookups answered so far.
    pub lookups: usize,
    /// Bytes the linker has counted so far.
    pub spent: usize,
}

impl List {
    pub fn new<'x>(files: impl IntoIterator<Item = &'x FileExtraction>) -> Self {
        let mut out = Self::default();
        for x in files {
            for d in &x.definitions {
                let mut symbol = Symbol::new(d.clone());
                if let Some(namespace) = &x.namespace {
                    symbol = symbol.with_namespace(namespace.clone());
                }
                if x.is_flagged() {
                    symbol = symbol.flagged();
                }
                let at = out.symbols.len();
                out.by_id.entry(d.id.clone()).or_default().push(at);
                out.by_label.entry(d.label.clone()).or_default().push(at);
                if let Some(parent) = &d.parent {
                    let key = (parent.clone(), d.label.clone());
                    out.by_member.entry(key).or_default().push(at);
                }
                out.symbols.push(symbol);
            }
        }
        out
    }

    fn answer(&mut self, at: Option<Vec<usize>>) -> Rc<[Symbol]> {
        self.lookups += 1;
        let mut found: Vec<Symbol> = at
            .unwrap_or_default()
            .into_iter()
            .map(|i| self.symbols[i].clone())
            .collect();
        found.sort_by(|a, b| {
            (&a.definition.id, &a.namespace).cmp(&(&b.definition.id, &b.namespace))
        });
        found.into()
    }

    /// What each call of `file` that has a caller may reach, by the call's place in the file.
    pub fn link(&mut self, pack: &dyn LanguagePack, file: &FileExtraction) -> Vec<Linked> {
        let mut linker = pack.call_linker(file).expect("the pack links calls");
        file.calls
            .iter()
            .enumerate()
            .filter(|(_, call)| call.caller.is_some())
            .map(|(at, call)| {
                let targets = linker.link(call, self).expect("this list never stops");
                Linked { at, targets }
            })
            .collect()
    }
}

/// What one call may reach.
#[derive(Debug, Clone)]
pub struct Linked {
    pub at: usize,
    pub targets: Vec<CallTarget>,
}

impl Linked {
    /// The target of a resolved call.
    #[allow(dead_code, reason = "not every user of this file asks")]
    pub fn resolved(&self) -> Option<&str> {
        self.targets
            .iter()
            .find(|t| t.label == CallLabel::Resolved)
            .map(|t| t.id.as_str())
    }
}

impl Symbols for List {
    fn by_id(&mut self, id: &str) -> Result<Rc<[Symbol]>, Stop> {
        Ok(self.answer(self.by_id.get(id).cloned()))
    }

    fn children(&mut self, parent: &str, label: &str) -> Result<Rc<[Symbol]>, Stop> {
        let key = (parent.to_owned(), label.to_owned());
        Ok(self.answer(self.by_member.get(&key).cloned()))
    }

    fn by_label(&mut self, label: &str, limit: usize) -> Result<Rc<[Symbol]>, Stop> {
        let found = self.by_label.get(label);
        Ok(self.answer(found.map(|at| at.iter().copied().take(limit).collect())))
    }

    fn spend(&mut self, bytes: usize) -> Result<(), Stop> {
        self.spent += bytes;
        // Far past any case here: a loop that would not end fails instead of hanging.
        assert!(self.spent < 1 << 30, "the linker does not come to an end");
        Ok(())
    }
}
