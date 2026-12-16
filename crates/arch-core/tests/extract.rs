//! Extraction through language packs, over real repositories built with the `git` command line.
//!
//! The packs here are test packs with a line-based toy syntax, so every field of the model can
//! be written directly in a fixture file.

#![allow(
    clippy::disallowed_methods,
    reason = "fixtures are built with git; the code under test is not"
)]

mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use arch_core::extract::{
    self, BodyHash, CallSite, Definition, DefinitionKind, FileExtraction, FileOutcome, Import,
    ImportKind, LanguagePack, PackError, PackRegistry, PackStamp, Problem, RegistryError, TypeRef,
    Visibility, conformance, extract_entry, plan_source, run_in_memory,
};
use arch_core::git_reader::{GitReader, Origin, PathFilter, ReadLimits, ReaderHandle, Source};
use support::{commit_all, git, init, write};

// ---------------------------------------------------------------- the toy pack

/// A pack for a line-based toy syntax. Each line is one of:
///
/// - `ns <name>`
/// - `type <id> <label> <vis> <end> [parent=<id>] [super=<A>,<B?>] [start=<n>]` (`?` marks
///   unresolved)
/// - `fn <id> <label> <vis> <end> <sig> [parent=<id>] [abstract] [start=<n>]`
/// - `import <target> [static] [*] [as=<name>]`
/// - `call <caller-index|-> <name> <arity> [recv=<r>] [type=<T>|type=<T?>]`
/// - `oops <message>`: a problem on that line
/// - `boom`: the whole file fails
/// - `reverse`: returns the definitions in reverse order (call sites still name the same ones)
///
/// A definition starts on its own line (or `start`) and ends before line `<end>`. `<vis>` is `pub`, `pkg`
/// or `priv`. A `fn` body hash is the hash of its line, or none when `abstract`.
struct ToyPack {
    name: &'static str,
    version: u32,
    extensions: &'static [&'static str],
}

const TOY: ToyPack = ToyPack {
    name: "toy",
    version: 1,
    extensions: &["toy"],
};

const OTHER: ToyPack = ToyPack {
    name: "other",
    version: 7,
    extensions: &["alt"],
};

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
                        def = def.with_supertypes(
                            supers
                                .split(',')
                                .map(|s| match s.strip_suffix('?') {
                                    Some(raw) => TypeRef::unresolved(raw),
                                    None => TypeRef::resolved(s),
                                })
                                .collect(),
                        );
                    }
                    if callable && !words.contains(&"abstract") {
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
                        call = call.with_receiver_type(match ty.strip_suffix('?') {
                            Some(raw) => TypeRef::unresolved(raw),
                            None => TypeRef::resolved(ty),
                        });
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
}

/// A pack whose output changes on every call.
struct Restless(AtomicU32);

impl LanguagePack for Restless {
    fn name(&self) -> &'static str {
        "restless"
    }
    fn version(&self) -> u32 {
        1
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["rst"]
    }
    fn extract(&self, _: &[u8]) -> Result<FileExtraction, PackError> {
        let n = self.0.fetch_add(1, Ordering::Relaxed);
        let mut out = FileExtraction::new();
        out.definitions.push(Definition::new(
            format!("r:{n}"),
            DefinitionKind::Type,
            "type",
            "R",
            0..1,
            "R",
            Visibility::Public,
        ));
        Ok(out)
    }
}

// ---------------------------------------------------------------- helpers

/// A toy file that sets every field of the model.
const FULL: &str = "ns com.acme\n\
         import com.acme.base.Base\n\
         import com.acme.util.Strings.join static as=j\n\
         import com.acme.other * \n\
         type t:Full Full pub 9 super=com.acme.base.Base,Mixin?\n\
         fn t:Full#go go pub 8 go(int) parent=t:Full\n\
         call 1 save 2 recv=repo type=com.acme.Repo\n\
         call - helper 0 type=Thing?\n\
         oops half-parsed here\n";

fn registry() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(TOY)).unwrap();
    registry.register(Box::new(OTHER)).unwrap();
    registry
}

fn open(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the fixture")
        .handle()
}

fn main_ref() -> Source {
    Source::Ref("main".to_owned())
}

fn extracted(outcome: &FileOutcome) -> &FileExtraction {
    match outcome {
        FileOutcome::Extracted(x) => x,
        other => panic!("expected an extraction, got {other:?}"),
    }
}

fn ids(x: &FileExtraction) -> Vec<&str> {
    x.definitions.iter().map(|d| d.id.as_str()).collect()
}

/// A repository with two toy files, one `.alt` file and three files no pack claims.
fn mixed_repo(name: &str) -> std::path::PathBuf {
    let dir = init(name);
    write(
        &dir,
        "src/a.toy",
        "ns acme\ntype t:A A pub 3\nfn t:A#run run pub 3 run() parent=t:A\n",
    );
    write(&dir, "src/b.toy", "type t:B B pkg 1\n");
    write(&dir, "lib/c.alt", "type o:C C pub 1\n");
    write(&dir, "README.md", "readme\n");
    write(&dir, "Makefile", "all:\n");
    write(&dir, "src/Upper.TOY", "type t:Upper Upper pub 1\n");
    commit_all(&dir, "first");
    dir
}

// ---------------------------------------------------------------- the model and core's checks

#[test]
fn pack_output_reaches_the_run_with_its_file() {
    let dir = init("extract-every-field");
    write(&dir, "src/full.toy", FULL);
    commit_all(&dir, "first");
    let handle = open(&dir);

    let run = run_in_memory(&handle, &main_ref(), &PathFilter::all(), &registry()).unwrap();

    assert_eq!(run.files.len(), 1);
    let file = &run.files[0];
    assert_eq!(file.path, "src/full.toy");
    let at_ref = handle.files(&main_ref(), &PathFilter::all()).unwrap();
    assert_eq!(file.blob, at_ref.entries[0].id());
    assert_eq!(
        file.pack,
        PackStamp {
            name: "toy",
            version: 1
        }
    );
    let x = extracted(&file.outcome);
    assert_eq!(x.namespace.as_deref(), Some("com.acme"));

    let full = &x.definitions[0];
    assert_eq!(full.id, "t:Full");
    assert_eq!(full.kind, DefinitionKind::Type);
    assert_eq!(full.pack_kind, "type");
    assert_eq!(full.label, "Full");
    assert_eq!(full.parent, None);
    assert_eq!(full.lines, 4..9);
    assert_eq!(full.signature, "Full");
    assert_eq!(full.visibility, Visibility::Public);
    assert_eq!(full.visibility_text, "public");
    assert_eq!(full.body_hash, None);
    assert_eq!(
        full.supertypes,
        [
            TypeRef::resolved("com.acme.base.Base"),
            TypeRef::unresolved("Mixin")
        ]
    );

    let go = &x.definitions[1];
    assert_eq!(go.id, "t:Full#go");
    assert_eq!(go.kind, DefinitionKind::Callable);
    assert_eq!(go.parent.as_deref(), Some("t:Full"));
    assert_eq!(go.lines, 5..8);
    assert_eq!(go.signature, "go(int)");
    assert_eq!(
        go.body_hash,
        Some(BodyHash::of(b"fn t:Full#go go pub 8 go(int) parent=t:Full"))
    );

    assert_eq!(
        x.imports,
        [
            Import::new("com.acme.base.Base", ImportKind::Type, 1),
            Import::new("com.acme.util.Strings.join", ImportKind::StaticMember, 2).with_binds("j"),
            Import::new("com.acme.other", ImportKind::Type, 3).wildcard(),
        ]
    );
    assert_eq!(
        x.calls,
        [
            CallSite::new("save", 2, 6)
                .with_caller(1)
                .with_receiver("repo")
                .with_receiver_type(TypeRef::resolved("com.acme.Repo")),
            CallSite::new("helper", 0, 7).with_receiver_type(TypeRef::unresolved("Thing")),
        ]
    );
    assert_eq!(x.problems, [Problem::new("half-parsed here").at_line(8)]);

    let with_paths: Vec<(&str, &str)> = run
        .definitions()
        .map(|(path, d)| (path, d.id.as_str()))
        .collect();
    assert_eq!(
        with_paths,
        [("src/full.toy", "t:Full"), ("src/full.toy", "t:Full#go")]
    );
}

#[test]
fn abstract_definition_has_no_body_hash() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "x.toy",
            b"type t:I I pub 2\nfn t:I#m m pub 2 m() parent=t:I abstract\n",
        )
        .unwrap();
    let x = result.unwrap();
    assert_eq!(x.definitions[1].body_hash, None);
}

#[test]
fn canonical_order_and_caller_remap() {
    // The pack returns the definitions reversed; core restores the canonical order.
    let registry = registry();
    let (_, result) = registry
        .extract(
            "y.toy",
            b"type t:A A pub 6\n\
              fn t:A#z z pub 3 z() parent=t:A\n\
              call 1 fromZ 0\n\
              fn t:A#y y pub 5 y() parent=t:A\n\
              call 2 fromY 0\n\
              type t:B B pub 6\n\
              reverse\n",
        )
        .unwrap();
    let x = result.unwrap();
    assert_eq!(ids(&x), ["t:A", "t:A#z", "t:A#y", "t:B"]);
    assert!(x.problems.is_empty(), "{:?}", x.problems);
    let callers: Vec<(&str, Option<u32>)> = x
        .calls
        .iter()
        .map(|c| (c.name.as_str(), c.caller))
        .collect();
    assert_eq!(callers, [("fromZ", Some(1)), ("fromY", Some(2))]);
}

#[test]
fn canonical_order_puts_the_wider_range_first_then_the_id() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "w.toy",
            b"type t:zWide Wide pub 5\n\
              type t:m M pub 2 start=0\n\
              type t:n N pub 2 start=0\n\
              reverse\n",
        )
        .unwrap();
    // `t:zWide` sorts last by id, so only the width puts it first; `reverse` hands over `t:n`
    // before `t:m`, so only the id puts `t:m` first.
    assert_eq!(ids(&result.unwrap()), ["t:zWide", "t:m", "t:n"]);
}

#[test]
fn a_parent_comes_before_a_child_on_the_same_lines() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "s.toy",
            b"type t:Z Z pub 1\n\
              type t:M M pub 1 parent=t:Z start=0\n\
              type t:A A pub 1 parent=t:M start=0\n",
        )
        .unwrap();
    let x = result.unwrap();
    // By id alone the children would come first and be dropped as having no parent before them.
    // The grandchild's id sorts first of all, so only the full depth puts it last.
    assert_eq!(ids(&x), ["t:Z", "t:M", "t:A"]);
    assert!(x.problems.is_empty(), "{:?}", x.problems);
}

#[test]
fn a_caller_index_that_names_no_definition_is_cleared_and_flagged() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "c.toy",
            b"type t:A A pub 3\n\
              call 0 ok 0\n\
              call 7 lost 0\n",
        )
        .unwrap();
    let x = result.unwrap();
    let callers: Vec<Option<u32>> = x.calls.iter().map(|c| c.caller).collect();
    assert_eq!(callers, [Some(0), None]);
    assert_eq!(x.problems.len(), 1, "{:?}", x.problems);
    assert_eq!(x.problems[0].line, Some(2));
}

#[test]
fn calls_follow_their_definitions_past_dropped_ones() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "r.toy",
            b"type t:A A pub 9\n\
              fn t:A#m m pub 3 m() parent=t:A\n\
              fn t:A#m m pub 3 m() parent=t:A start=2\n\
              fn t:A#k k pub 5 k() parent=t:A\n\
              call 2 fromDropped 0\n\
              call 3 fromK 0\n\
              call 1 fromM 0\n",
        )
        .unwrap();
    let x = result.unwrap();
    // The second t:A#m (written index 2) is a duplicate and is dropped, so t:A#k moves from
    // written index 3 to 2, and the call from the dropped definition loses its caller.
    assert_eq!(ids(&x), ["t:A", "t:A#m", "t:A#k"]);
    let callers: Vec<(&str, Option<u32>)> = x
        .calls
        .iter()
        .map(|c| (c.name.as_str(), c.caller))
        .collect();
    assert_eq!(
        callers,
        [
            ("fromDropped", None),
            ("fromK", Some(2)),
            ("fromM", Some(1))
        ]
    );
    assert_eq!(x.problems.len(), 1, "{:?}", x.problems);
}

#[test]
fn duplicate_ids_and_bad_parents_are_dropped_and_flagged() {
    let registry = registry();
    let (_, result) = registry
        .extract(
            "d.toy",
            b"type t:A A pub 9\n\
              fn t:A#m m pub 3 m() parent=t:A\n\
              fn t:A#m m pub 4 m() parent=t:A\n\
              fn t:A#n n pub 5 n() parent=t:Missing\n\
              fn t:A#o o pub 2 o() parent=t:A\n\
              type t:Out Out pub 7\n\
              fn t:Out#p p pub 20 p() parent=t:Out\n\
              fn t:A#q q pub 9 q() parent=t:A#n\n",
        )
        .unwrap();
    let x = result.unwrap();
    // Kept: t:A, the first t:A#m. Dropped: the second t:A#m (duplicate), t:A#n (no such
    // parent), t:A#o (ends before it starts), t:Out#p (outside its parent), t:A#q (its parent
    // was dropped). t:Out stays.
    assert_eq!(ids(&x), ["t:A", "t:A#m", "t:Out"]);
    assert_eq!(x.problems.len(), 5, "{:?}", x.problems);
    assert!(x.problems.iter().all(|p| p.line.is_some()));
}

// ---------------------------------------------------------------- conformance

#[test]
#[should_panic(expected = "different output")]
fn conformance_detects_nondeterminism() {
    conformance::assert_deterministic(&Restless(AtomicU32::new(0)), b"anything");
}

#[test]
fn conformance_passes_a_deterministic_pack() {
    conformance::assert_deterministic(&TOY, b"type t:A A pub 1\n");
}

#[test]
fn output_digest_changes_with_output_only() {
    let a: &[&[u8]] = &[b"type t:A A pub 1\n", b"boom\n"];
    let same: &[&[u8]] = &[b"type   t:A A pub 1\n", b"boom\n"];
    let other: &[&[u8]] = &[b"type t:A A priv 1\n", b"boom\n"];
    let digest = conformance::output_digest(&TOY, a);
    assert_eq!(digest, conformance::output_digest(&TOY, a));
    assert_eq!(digest, conformance::output_digest(&TOY, same));
    assert_ne!(digest, conformance::output_digest(&TOY, other));
}

#[test]
fn output_digest_is_pinned_for_a_file_with_every_field() {
    // Pinned: a change here changes every pack's pinned digest, so it must be deliberate.
    assert_eq!(
        conformance::output_digest(
            &TOY,
            &[FULL.as_bytes(), b"boom\n", b"fn t:E#e e pub 1 e(a,b?\\c)\n"]
        ),
        "cd7804e58c491de5"
    );
}

/// A pack that puts every separator the digest text uses in every text field.
struct SeparatorPack;

impl LanguagePack for SeparatorPack {
    fn name(&self) -> &'static str {
        "separators"
    }
    fn version(&self) -> u32 {
        1
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["sep"]
    }
    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        let text = |field: &str| format!("{field}\\a\tb\nc,d?e");
        if bytes == b"fail" {
            return Err(PackError::new(text("error")));
        }
        let mut out = FileExtraction::new().with_namespace(text("namespace"));
        out.definitions.push(Definition::new(
            text("outer"),
            DefinitionKind::Type,
            "type",
            "Outer",
            0..2,
            "Outer",
            Visibility::Public,
        ));
        out.definitions.push(
            Definition::new(
                text("id"),
                DefinitionKind::Callable,
                text("kind"),
                text("label"),
                0..1,
                text("signature"),
                Visibility::Public,
            )
            .with_parent(text("outer"))
            .with_visibility_text(text("visibility"))
            .with_supertypes(vec![TypeRef::resolved(text("supertype"))]),
        );
        out.imports
            .push(Import::new(text("target"), ImportKind::Type, 0).with_binds(text("binds")));
        out.calls.push(
            CallSite::new(text("call"), 0, 0)
                .with_receiver(text("receiver"))
                .with_receiver_type(TypeRef::unresolved(text("type"))),
        );
        out.problems.push(Problem::new(text("problem")));
        Ok(out)
    }
}

#[test]
fn output_digest_escapes_every_text_field() {
    // Pinned: a field written without escaping its separators changes this digest.
    assert_eq!(
        conformance::output_digest(&SeparatorPack, &[b"ok", b"fail"]),
        "dbec432d7553b201"
    );
}

/// A pack that only sets the namespace.
struct NsPack(Option<&'static str>);

impl LanguagePack for NsPack {
    fn name(&self) -> &'static str {
        "ns"
    }
    fn version(&self) -> u32 {
        1
    }
    fn extensions(&self) -> &'static [&'static str] {
        &["ns"]
    }
    fn extract(&self, _: &[u8]) -> Result<FileExtraction, PackError> {
        Ok(match self.0 {
            Some(ns) => FileExtraction::new().with_namespace(ns),
            None => FileExtraction::new(),
        })
    }
}

#[test]
fn output_digest_tells_no_value_from_an_empty_one() {
    let none = conformance::output_digest(&NsPack(None), &[b""]);
    let empty = conformance::output_digest(&NsPack(Some("")), &[b""]);
    let dash = conformance::output_digest(&NsPack(Some("-")), &[b""]);
    assert_ne!(none, empty);
    assert_ne!(none, dash);
}

// ---------------------------------------------------------------- registration by extension

#[test]
fn registry_picks_pack_by_extension() {
    let registry = registry();
    let name = |path: &str| registry.pack_for(path).map(|p| p.name());

    assert_eq!(name("a/B.toy"), Some("toy"));
    assert_eq!(name("x.alt"), Some("other"));
    assert_eq!(name("x.tar.toy"), Some("toy"));
    assert_eq!(name("dir.toy/.hidden.toy"), Some("toy"));
    for none in [
        "Foo.TOY",
        ".toy",
        "src/.toy",
        "toy",
        "Makefile",
        "a.toy/Makefile",
        "foo.",
        "",
    ] {
        assert_eq!(name(none), None, "{none:?}");
    }
    assert!(
        registry
            .extract("README.md", b"type t:A A pub 1\n")
            .is_none()
    );
}

#[test]
fn registry_rejects_duplicate_name_and_extension() {
    let mut registry = registry();

    let err = registry
        .register(Box::new(ToyPack {
            name: "toy",
            version: 2,
            extensions: &["toy2"],
        }))
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::DuplicateName { ref name } if name == "toy"),
        "{err:?}"
    );

    let err = registry
        .register(Box::new(ToyPack {
            name: "third",
            version: 1,
            extensions: &["new", "alt"],
        }))
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::DuplicateExtension { ref extension, ref claimed_by, ref pack }
            if extension == "alt" && claimed_by == "other" && pack == "third"),
        "{err:?}"
    );
    // Nothing of the refused pack was registered, not even its first extension.
    assert!(registry.pack_for("x.new").is_none());
    assert_eq!(registry.packs().count(), 2);

    let err = registry
        .register(Box::new(ToyPack {
            name: "twice",
            version: 1,
            extensions: &["tw", "tw"],
        }))
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::DuplicateExtension { .. }),
        "{err:?}"
    );
}

#[test]
fn registry_rejects_bad_extensions_and_names() {
    for bad in ["", "a.b", "a/b", ".toy"] {
        let leaked: &'static [&'static str] = Box::leak(vec![bad].into_boxed_slice());
        let err = PackRegistry::new()
            .register(Box::new(ToyPack {
                name: "bad",
                version: 1,
                extensions: leaked,
            }))
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidExtension { ref extension, .. } if extension == bad),
            "{bad:?}: {err:?}"
        );
    }
    for bad in ["", "two words", "a@b", "Toy", "tab\there"] {
        let leaked: &'static str = Box::leak(bad.to_owned().into_boxed_str());
        let err = PackRegistry::new()
            .register(Box::new(ToyPack {
                name: leaked,
                version: 1,
                extensions: &["x"],
            }))
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::InvalidName { .. }),
            "{bad:?}: {err:?}"
        );
    }
    PackRegistry::new()
        .register(Box::new(ToyPack {
            name: "go-2_x",
            version: 1,
            extensions: &["x"],
        }))
        .expect("digits, '_' and '-' are allowed");
}

#[cfg(unix)]
#[test]
fn files_without_a_pack_are_counted_not_extracted() {
    use std::os::unix::ffi::OsStrExt;

    let dir = mixed_repo("extract-unclaimed");
    // One more claimed-looking file whose name is not UTF-8: the reader skips it.
    let blob = git(&dir, &["hash-object", "-w", "src/b.toy"]);
    let mut spec = format!("100644,{blob},").into_bytes();
    spec.extend_from_slice(b"bad-\xff.toy");
    let args: [&std::ffi::OsStr; 4] = [
        "update-index".as_ref(),
        "--add".as_ref(),
        "--cacheinfo".as_ref(),
        std::ffi::OsStr::from_bytes(&spec),
    ];
    git(&dir, &args);
    git(&dir, &["commit", "-q", "-m", "a bad name"]);
    let handle = open(&dir);
    let registry = registry();

    let plan = plan_source(&handle, &main_ref(), &PathFilter::all(), &registry).unwrap();

    let claimed: Vec<(&str, &str)> = plan
        .claimed
        .iter()
        .map(|(e, stamp)| (e.path(), stamp.name))
        .collect();
    assert_eq!(
        claimed,
        [
            ("lib/c.alt", "other"),
            ("src/a.toy", "toy"),
            ("src/b.toy", "toy")
        ]
    );
    // README.md, Makefile and src/Upper.TOY.
    assert_eq!(plan.unclaimed, 3);
    assert_eq!(plan.skipped, 1);

    let run = run_in_memory(&handle, &main_ref(), &PathFilter::all(), &registry).unwrap();
    assert_eq!(run.files.len(), 3);
    assert_eq!(run.unclaimed, 3);
    assert_eq!(run.skipped, 1);
    assert_eq!(run.counts().clean, 3);
}

#[test]
fn registry_and_results_are_send_and_sync() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<PackRegistry>();
    send_sync::<extract::FileResult>();
    send_sync::<extract::SourcePlan>();
    send_sync::<extract::InMemoryRun>();
}

// ---------------------------------------------------------------- pack versions

#[test]
fn each_result_carries_its_packs_version() {
    let dir = mixed_repo("extract-versions");
    let run = run_in_memory(&open(&dir), &main_ref(), &PathFilter::all(), &registry()).unwrap();

    let stamps: Vec<(&str, &str, u32)> = run
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.pack.name, f.pack.version))
        .collect();
    assert_eq!(
        stamps,
        [
            ("lib/c.alt", "other", 7),
            ("src/a.toy", "toy", 1),
            ("src/b.toy", "toy", 1)
        ]
    );
}

#[test]
fn registry_lists_pack_versions() {
    let registry = registry();
    let listed: Vec<(PackStamp, &[&str])> = registry
        .packs()
        .map(|p| (PackStamp::of(p), p.extensions()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                PackStamp {
                    name: "toy",
                    version: 1
                },
                &["toy"][..]
            ),
            (
                PackStamp {
                    name: "other",
                    version: 7
                },
                &["alt"][..]
            ),
        ]
    );
}

#[test]
fn format_version_is_exposed() {
    // Pinned: a change of format invalidates every stored result, so it is made on purpose.
    assert_eq!(extract::FORMAT_VERSION, 1);
}

// ---------------------------------------------------------------- the run

#[test]
fn run_over_a_ref_returns_every_definition() {
    let dir = mixed_repo("extract-ref");
    let head = git(&dir, &["rev-parse", "HEAD"]);
    // A later commit on another branch must not leak into the run at main.
    git(&dir, &["checkout", "-q", "-b", "later"]);
    write(&dir, "src/d.toy", "type t:D D pub 1\n");
    commit_all(&dir, "later");

    let run = run_in_memory(&open(&dir), &main_ref(), &PathFilter::all(), &registry()).unwrap();

    let found: BTreeSet<(&str, &str)> = run
        .definitions()
        .map(|(path, d)| (path, d.id.as_str()))
        .collect();
    let expected: BTreeSet<(&str, &str)> = [
        ("lib/c.alt", "o:C"),
        ("src/a.toy", "t:A"),
        ("src/a.toy", "t:A#run"),
        ("src/b.toy", "t:B"),
    ]
    .into_iter()
    .collect();
    assert_eq!(found, expected);
    assert_eq!(run.origin, Origin::Commit(head.parse().unwrap()));
}

#[test]
fn run_honours_the_filter() {
    let dir = mixed_repo("extract-filter");
    let filter = PathFilter::new(&["src/**"], &[]).unwrap();
    let run = run_in_memory(&open(&dir), &main_ref(), &filter, &registry()).unwrap();
    let paths: Vec<&str> = run.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["src/a.toy", "src/b.toy"]);
    // Only src/Upper.TOY is listed and unclaimed; lib/ and the root are filtered out.
    assert_eq!(run.unclaimed, 1);
}

#[test]
fn run_over_worktree_sees_uncommitted_changes() {
    let dir = mixed_repo("extract-worktree");
    write(&dir, ".gitignore", "ignored.toy\n");
    write(&dir, "src/b.toy", "type t:B2 B2 pub 1\n");
    write(&dir, "src/new.toy", "type t:New New pub 1\n");
    write(&dir, "ignored.toy", "type t:Ignored Ignored pub 1\n");

    let run = run_in_memory(
        &open(&dir),
        &Source::Worktree,
        &PathFilter::all(),
        &registry(),
    )
    .unwrap();

    let found: BTreeSet<(&str, &str)> = run
        .definitions()
        .map(|(path, d)| (path, d.id.as_str()))
        .collect();
    let expected: BTreeSet<(&str, &str)> = [
        ("lib/c.alt", "o:C"),
        ("src/a.toy", "t:A"),
        ("src/a.toy", "t:A#run"),
        ("src/b.toy", "t:B2"),
        ("src/new.toy", "t:New"),
    ]
    .into_iter()
    .collect();
    assert_eq!(found, expected);
    assert_eq!(run.origin, Origin::Worktree);
    // README.md, Makefile, src/Upper.TOY and .gitignore.
    assert_eq!(run.unclaimed, 4);
}

#[test]
fn plan_then_extract_entry_equals_run_in_memory() {
    let dir = mixed_repo("extract-two-step");
    let handle = open(&dir);
    let registry = registry();

    let plan = plan_source(&handle, &main_ref(), &PathFilter::all(), &registry).unwrap();
    let files: Vec<_> = plan
        .claimed
        .iter()
        .map(|(entry, stamp)| {
            let result = extract_entry(&handle, &registry, entry).unwrap();
            assert_eq!(result.pack, *stamp);
            result
        })
        .collect();
    let run = run_in_memory(&handle, &main_ref(), &PathFilter::all(), &registry).unwrap();

    assert_eq!(files, run.files);
    assert_eq!(plan.origin, run.origin);
    assert_eq!(plan.unclaimed, run.unclaimed);

    // An entry no pack claims gives nothing.
    let readme = handle
        .files(&main_ref(), &PathFilter::new(&["README.md"], &[]).unwrap())
        .unwrap();
    assert!(extract_entry(&handle, &registry, &readme.entries[0]).is_none());
}

// ---------------------------------------------------------------- flagged files

#[test]
fn pack_error_flags_the_file_and_the_run_goes_on() {
    let dir = mixed_repo("extract-pack-error");
    // `lib/bad.toy` sorts first, so the other three files come after the failure.
    write(&dir, "lib/bad.toy", "type t:Bad Bad pub 1\nboom\n");
    commit_all(&dir, "a bad file");

    let run = run_in_memory(&open(&dir), &main_ref(), &PathFilter::all(), &registry()).unwrap();

    assert_eq!(run.files[0].path, "lib/bad.toy");
    let bad = &run.files[0];
    assert_eq!(
        bad.outcome,
        FileOutcome::Failed(PackError::new("boom").at_line(1))
    );
    let counts = run.counts();
    assert_eq!((counts.clean, counts.failed), (3, 1));
    assert_eq!((counts.with_problems, counts.unreadable), (0, 0));
    let flagged: Vec<&str> = run.flagged().map(|f| f.path.as_str()).collect();
    assert_eq!(flagged, ["lib/bad.toy"]);
    let ids: Vec<&str> = run.definitions().map(|(_, d)| d.id.as_str()).collect();
    assert_eq!(ids, ["o:C", "t:A", "t:A#run", "t:B"]);
}

#[test]
fn problems_keep_definitions_and_flag_the_file() {
    let dir = mixed_repo("extract-problems");
    write(
        &dir,
        "src/half.toy",
        "type t:Half Half pub 2\noops syntax error\n",
    );
    commit_all(&dir, "a half-parsed file");

    let run = run_in_memory(&open(&dir), &main_ref(), &PathFilter::all(), &registry()).unwrap();

    let half = run.files.iter().find(|f| f.path == "src/half.toy").unwrap();
    assert!(half.outcome.is_flagged());
    assert_eq!(ids(extracted(&half.outcome)), ["t:Half"]);
    assert!(run.definitions().any(|(_, d)| d.id == "t:Half"));
    let flagged: Vec<&str> = run.flagged().map(|f| f.path.as_str()).collect();
    assert_eq!(flagged, ["src/half.toy"]);
    assert_eq!(run.counts().with_problems, 1);
}

#[test]
fn file_changed_after_listing_is_flagged() {
    let dir = mixed_repo("extract-changed");
    let handle = open(&dir);
    let registry = registry();
    let plan = plan_source(&handle, &Source::Worktree, &PathFilter::all(), &registry).unwrap();

    write(&dir, "src/a.toy", "type t:Changed Changed pub 1\n");

    let results: Vec<_> = plan
        .claimed
        .iter()
        .map(|(entry, _)| extract_entry(&handle, &registry, entry).unwrap())
        .collect();
    let a = results.iter().find(|f| f.path == "src/a.toy").unwrap();
    assert!(
        matches!(&a.outcome, FileOutcome::Unreadable(failure) if failure.message.contains("src/a.toy")),
        "{:?}",
        a.outcome
    );
    assert!(a.outcome.is_flagged());
    // The others were read and extracted.
    let b = results.iter().find(|f| f.path == "src/b.toy").unwrap();
    assert_eq!(ids(extracted(&b.outcome)), ["t:B"]);
}

#[test]
fn a_missing_blob_is_flagged_and_the_run_goes_on() {
    let dir = mixed_repo("extract-missing-blob");
    // Delete the loose object of src/a.toy. The tree still names it, so listing works and
    // reading it fails.
    let blob = git(&dir, &["rev-parse", "main:src/a.toy"]);
    std::fs::remove_file(dir.join(".git/objects").join(&blob[..2]).join(&blob[2..]))
        .expect("remove the loose blob");

    let run = run_in_memory(&open(&dir), &main_ref(), &PathFilter::all(), &registry()).unwrap();

    let a = run.files.iter().find(|f| f.path == "src/a.toy").unwrap();
    let FileOutcome::Unreadable(failure) = &a.outcome else {
        panic!("expected unreadable, got {:?}", a.outcome);
    };
    // The reader's message, then its cause.
    assert!(
        failure
            .message
            .starts_with("could not read from the git repository: "),
        "{}",
        failure.message
    );
    assert!(failure.message.contains(&blob), "{}", failure.message);
    assert_eq!(a.blob.to_string(), blob);
    let counts = run.counts();
    assert_eq!((counts.clean, counts.unreadable), (2, 1));
    // src/b.toy, after it in path order, was still extracted.
    assert!(
        run.definitions()
            .any(|(p, d)| p == "src/b.toy" && d.id == "t:B")
    );
}

#[test]
fn a_file_over_the_ceiling_is_flagged_and_the_run_goes_on() {
    let dir = mixed_repo("extract-too-large");
    write(&dir, "src/a.toy", "x".repeat(1001));
    commit_all(&dir, "a large file");
    let limits = ReadLimits::default().with_file_bytes(1000);
    let handle = GitReader::open_isolated_with(&dir, limits)
        .unwrap()
        .handle();

    for source in [main_ref(), Source::Worktree] {
        let run = run_in_memory(&handle, &source, &PathFilter::all(), &registry()).unwrap();
        let a = run.files.iter().find(|f| f.path == "src/a.toy").unwrap();
        let FileOutcome::Unreadable(failure) = &a.outcome else {
            panic!("expected unreadable, got {:?}", a.outcome);
        };
        assert_eq!(
            failure.message,
            "\"src/a.toy\" is 1001 bytes, over the limit of 1000 bytes for one file"
        );
        assert_eq!(run.counts().unreadable, 1);
        // src/b.toy, after it in path order, was still extracted.
        assert!(
            run.definitions()
                .any(|(p, d)| p == "src/b.toy" && d.id == "t:B")
        );
    }
}

#[test]
fn an_unknown_ref_fails_the_run() {
    let dir = mixed_repo("extract-unknown-ref");
    let err = run_in_memory(
        &open(&dir),
        &Source::Ref("no-such-branch".to_owned()),
        &PathFilter::all(),
        &registry(),
    )
    .unwrap_err();
    assert!(
        matches!(err, arch_core::git_reader::Error::RefNotFound { .. }),
        "{err:?}"
    );
}

#[test]
fn a_read_failure_can_be_built_by_a_caller() {
    let failure = extract::ReadFailure::new("gone");
    assert_eq!(failure.message, "gone");
}

#[test]
fn pack_error_is_clone_and_eq() {
    fn clone_eq<T: Clone + Eq>() {}
    clone_eq::<PackError>();
    clone_eq::<extract::FileResult>();
    let err = PackError::new("x").at_line(3);
    assert_eq!(err.clone(), err);
    assert_eq!(err.to_string(), "line 4: x");
    assert_eq!(PackError::new("x").to_string(), "x");
    assert_eq!(
        PackError::new("x").at_line(u32::MAX).to_string(),
        "line 4294967296: x"
    );
}
