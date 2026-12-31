//! A test pack with a line-based toy syntax, so every field of the extraction model can be
//! written directly in a fixture file. Shared by the extraction and index tests.

use arch_core::extract::{
    BodyHash, CallSite, Definition, DefinitionKind, FileExtraction, Import, ImportKind,
    ImportTarget, LanguagePack, PackError, Problem, TypeRef, Visibility,
};

/// A pack for a line-based toy syntax. Each line is one of:
///
/// - `ns <name>`
/// - `type <id> <label> <vis> <end> [parent=<id>] [super=<A>,<B?>] [start=<n>] [body=<text>]
///   [generated]` (`?` marks unresolved)
/// - `fn <id> <label> <vis> <end> <sig> [parent=<id>] [abstract] [start=<n>] [body=<text>]`
/// - `import <target> [static] [*] [as=<name>]`
///   names the namespace `<target>` with `*`, the type before the last `.` with `static`, nothing
///   it can tell when the target starts with `?`, and else the type with that id, labelled with
///   what follows its last `.` or `:`
/// - `call <caller-index|-> <name> <arity> [recv=<r>] [type=<T>|type=<T?>]
///   [args=<T>,<T?>,-]` (`-` marks an argument of unknown type)
/// - `oops <message>`: a problem on that line
/// - `boom`: the whole file fails
/// - `reverse`: returns the definitions in reverse order (call sites still name the same ones)
///
/// A definition starts on its own line (or `start`) and ends before line `<end>`. `<vis>` is `pub`, `pkg`
/// or `priv`. `body` gives the text the body hash is taken of. Without it, a `type` has no body hash
/// and a `fn` has the hash of its whole line, or none when `abstract`.
pub struct ToyPack {
    /// The pack's name.
    pub name: &'static str,
    /// The pack's version.
    pub version: u32,
    /// The extensions it claims.
    pub extensions: &'static [&'static str],
}

/// The toy pack on `.toy` files.
pub const TOY: ToyPack = ToyPack {
    name: "toy",
    version: 1,
    extensions: &["toy"],
};

/// A second toy pack, on `.alt` files.
pub const OTHER: ToyPack = ToyPack {
    name: "other",
    version: 7,
    extensions: &["alt"],
};

/// A type as the toy syntax writes it: `T`, or `T?` when unresolved.
fn type_ref(written: &str) -> TypeRef {
    match written.strip_suffix('?') {
        Some(raw) => TypeRef::unresolved(raw),
        None => TypeRef::resolved(written),
    }
}

impl LanguagePack for ToyPack {
    fn name(&self) -> &'static str {
        self.name
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn extensions(&self) -> &'static [&'static str] {
        self.extensions
    }

    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        let text = std::str::from_utf8(bytes).map_err(|_| PackError::new("not UTF-8"))?;
        let mut out = FileExtraction::new();
        for (n, line) in text.lines().enumerate() {
            let n = n as u32;
            let words: Vec<&str> = line.split_whitespace().collect();
            let opt = |key: &str| {
                words
                    .iter()
                    .find_map(|w| w.strip_prefix(key).and_then(|w| w.strip_prefix('=')))
            };
            match words.first().copied() {
                Some("ns") => out = out.with_namespace(words[1]),
                Some("type") | Some("fn") => {
                    let callable = words[0] == "fn";
                    let (vis, vis_text) = match words[3] {
                        "pub" => (Visibility::Public, "public"),
                        "pkg" => (Visibility::Restricted, ""),
                        _ => (Visibility::Private, "private"),
                    };
                    let end: u32 = words[4].parse().map_err(|_| {
                        PackError::new(format!("bad end {:?}", words[4])).at_line(n)
                    })?;
                    let start: u32 = opt("start").map_or(n, |s| s.parse().unwrap_or(n));
                    let (kind, pack_kind, signature) = if callable {
                        (DefinitionKind::Callable, "function", words[5].to_owned())
                    } else {
                        (DefinitionKind::Type, "type", words[2].to_owned())
                    };
                    let mut def = Definition::new(
                        words[1],
                        kind,
                        pack_kind,
                        words[2],
                        start..end,
                        signature,
                        vis,
                    )
                    .with_visibility_text(vis_text);
                    if let Some(parent) = opt("parent") {
                        def = def.with_parent(parent);
                    }
                    if let Some(supers) = opt("super") {
                        def = def.with_supertypes(supers.split(',').map(type_ref).collect());
                    }
                    if words.contains(&"generated") {
                        def = def.with_generated_members();
                    }
                    if let Some(body) = opt("body") {
                        def = def.with_body_hash(BodyHash::of(body.as_bytes()));
                    } else if callable && !words.contains(&"abstract") {
                        def = def.with_body_hash(BodyHash::of(line.as_bytes()));
                    }
                    out.definitions.push(def);
                }
                Some("import") => {
                    let kind = if words.contains(&"static") {
                        ImportKind::StaticMember
                    } else {
                        ImportKind::Type
                    };
                    let mut import = Import::new(words[1], kind, n);
                    if words.contains(&"*") {
                        import = import.wildcard();
                    }
                    if let Some(alias) = opt("as") {
                        import = import.with_binds(alias);
                    }
                    out.imports.push(import);
                }
                Some("call") => {
                    let arity: u32 = words[3].parse().unwrap_or(0);
                    let mut call = CallSite::new(words[2], arity, n);
                    if let Ok(index) = words[1].parse() {
                        call = call.with_caller(index);
                    }
                    if let Some(recv) = opt("recv") {
                        call = call.with_receiver(recv);
                    }
                    if let Some(ty) = opt("type") {
                        call = call.with_receiver_type(type_ref(ty));
                    }
                    if let Some(args) = opt("args") {
                        call = call.with_arguments(
                            args.split(',')
                                .map(|a| (a != "-").then(|| type_ref(a)))
                                .collect(),
                        );
                    }
                    out.calls.push(call);
                }
                Some("oops") => out
                    .problems
                    .push(Problem::new(words[1..].join(" ")).at_line(n)),
                Some("boom") => return Err(PackError::new("boom").at_line(n)),
                Some("reverse") => {
                    let last = out.definitions.len() as u32 - 1;
                    out.definitions.reverse();
                    for call in &mut out.calls {
                        if let Some(caller) = call.caller {
                            *call = call.clone().with_caller(last - caller);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn import_target(&self, _: &FileExtraction, import: &Import) -> Option<ImportTarget> {
        let mut id = import.target.as_str();
        if id.starts_with('?') {
            return None;
        }
        if import.wildcard {
            return Some(ImportTarget::Namespace(id.to_owned()));
        }
        if import.kind == ImportKind::StaticMember {
            id = id.rsplit_once('.')?.0;
        }
        Some(ImportTarget::Node {
            id: id.to_owned(),
            label: id.rsplit(['.', ':']).next()?.to_owned(),
        })
    }
}

/// A toy file that sets every field of the model.
pub const FULL: &str = "ns com.acme\n\
         import com.acme.base.Base\n\
         import com.acme.util.Strings.join static as=j\n\
         import com.acme.other * \n\
         type t:Full Full pub 9 super=com.acme.base.Base,Mixin? generated\n\
         fn t:Full#go go pub 8 go(int) parent=t:Full\n\
         call 1 save 2 recv=repo type=com.acme.Repo args=long,-\n\
         call - helper 0 type=Thing?\n\
         oops half-parsed here\n";
