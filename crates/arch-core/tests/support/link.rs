//! A test pack that joins calls, on the toy syntax. Shared by the tests of call edges and of
//! callers.

use std::borrow::Cow;
use std::collections::BTreeSet;

use arch_core::extract::{
    CallLabel, CallLinker, CallSite, CallTarget, DefinitionKind, FileExtraction, LanguagePack,
    PackError, PackRegistry, Stop, Symbols,
};

use super::toy::{TOY, ToyPack};

/// The toy syntax, on `.lnk` files, with simple joining rules:
///
/// - a call with a receiver type: the children of that type with the call's name, `Resolved`
///   when there is one and `Guessed` for each when there are more;
/// - a call without one: `Guessed` when exactly one callable in the list has that name;
/// - a call named `spin`: looks up new labels until the lookups stop;
/// - a call named `hammer`: looks up the same id until the lookups stop;
/// - a call named `fan`: names 10,000 targets with ids of 8 KiB, without looking them up;
/// - a call named `quit`: stops on its own, with no lookup;
/// - `longkeys` and `sweep`: look up long keys, and many labels under one parent;
/// - `each`: reads its caller's id through, counting it, then guesses `t:B#go`;
/// - `once`: the same, but reads each caller's id once for all of its calls;
/// - a call whose name starts with `idle`: finds nothing, with no lookup.
///
/// A file with an import of `labels.short` gives one label too few, as no pack may.
pub struct LinkPack(pub u32);

const LINK: ToyPack = ToyPack {
    name: "link",
    version: 1,
    extensions: &["lnk"],
};

impl LanguagePack for LinkPack {
    fn name(&self) -> &'static str {
        "link"
    }

    fn version(&self) -> u32 {
        self.0
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["lnk"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        LINK.extract(bytes)
    }

    fn call_linker<'a>(&'a self, file: &'a FileExtraction) -> Option<Box<dyn CallLinker + 'a>> {
        Some(Box::new(Linker {
            file,
            read: BTreeSet::new(),
        }))
    }

    fn call_labels<'a>(&self, file: &'a FileExtraction) -> Vec<Option<Cow<'a, str>>> {
        let mut labels = LINK.call_labels(file);
        if file.imports.iter().any(|i| i.target == "labels.short") {
            labels.pop();
        }
        labels
    }
}

/// The linker for one file.
struct Linker<'a> {
    file: &'a FileExtraction,
    /// The callers whose ids `once` has read.
    read: BTreeSet<u32>,
}

impl Linker<'_> {
    /// Reads the caller's id through, counting it.
    fn read_caller(&self, call: &CallSite, symbols: &mut dyn Symbols) -> Result<(), Stop> {
        let caller = call.caller.expect("core joins calls with a caller");
        symbols.spend(self.file.definitions[caller as usize].id.len())
    }
}

impl CallLinker for Linker<'_> {
    fn link(
        &mut self,
        call: &CallSite,
        symbols: &mut dyn Symbols,
    ) -> Result<Vec<CallTarget>, Stop> {
        match call.name.as_str() {
            "spin" => {
                for i in 0.. {
                    symbols.by_label(&format!("nothing{i}"), 2)?;
                }
            }
            "longkeys" => {
                let key = "k".repeat(100_000);
                for _ in 0..50 {
                    symbols.by_id(&key)?;
                }
                return Ok(Vec::new());
            }
            "sweep" => {
                for i in 0..100 {
                    symbols.children("t:B", &format!("l{i}"))?;
                }
                return Ok(Vec::new());
            }
            "quit" => return Err(Stop::new()),
            "hammer" => loop {
                symbols.by_id("t:B")?;
            },
            "once" => {
                if self.read.insert(call.caller.expect("a caller")) {
                    self.read_caller(call, symbols)?;
                }
                return Ok(vec![CallTarget::new("t:B#go", CallLabel::Guessed)]);
            }
            "each" => {
                self.read_caller(call, symbols)?;
                return Ok(vec![CallTarget::new("t:B#go", CallLabel::Guessed)]);
            }
            "fan" => {
                let long = "x".repeat(8 << 10);
                return Ok((0..10_000)
                    .map(|i| CallTarget::new(format!("t:{i:05}{long}"), CallLabel::Guessed))
                    .collect());
            }
            name if name.starts_with("idle") => return Ok(Vec::new()),
            _ => {}
        }
        if let Some(t) = &call.receiver_type {
            let found = symbols.children(&t.name, &call.name)?;
            let label = if found.len() == 1 {
                CallLabel::Resolved
            } else {
                CallLabel::Guessed
            };
            return Ok(found
                .iter()
                .map(|s| CallTarget::new(s.definition.id.clone(), label))
                .collect());
        }
        let all = symbols.by_label(&call.name, 3)?;
        let found: Vec<_> = all
            .iter()
            .filter(|s| s.definition.kind == DefinitionKind::Callable)
            .collect();
        Ok(match found.as_slice() {
            [only] => vec![CallTarget::new(
                only.definition.id.clone(),
                CallLabel::Guessed,
            )],
            _ => Vec::new(),
        })
    }
}

/// The toy pack, and the joining pack at `version`.
pub fn registry(version: u32) -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(TOY)).unwrap();
    registry.register(Box::new(LinkPack(version))).unwrap();
    registry
}
