//! What each form of import names, as text and against the classes javac finds.
//!
//! Without `javac` on `PATH` the second kind print a skip line and pass; set
//! `ARCH_LENS_REQUIRE_JAVAC=1` to make a missing `javac` fail instead.

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use arch_core::extract::{DefinitionKind, ImportTarget, LanguagePack as _};
use arch_lang_java::JavaPack;
use support::{
    class_names, edges, extract, java_files_under, javac_available, junit_stub, sample, scratch,
};

/// What each import of `source` names: `id label`, `package name`, or `-`.
fn targets(source: &str) -> Vec<String> {
    let x = extract(source.as_bytes());
    let name = |import| match JavaPack::new().import_target(&x, import) {
        Some(ImportTarget::Node { id, label }) => format!("{id} {label}"),
        Some(ImportTarget::Namespace(name)) => format!("package {name}"),
        None => "-".to_owned(),
        other => panic!("{other:?}"),
    };
    x.imports.iter().map(name).collect()
}

#[test]
fn each_import_form_names_its_target() {
    for (import, expected) in [
        ("a.b.C", "java:a.b.C C"),
        ("a.b.C.D", "java:a.b.C$D D"),
        ("a.b.C.D.E", "java:a.b.C$D$E E"),
        ("a.b.C.*", "java:a.b.C C"),
        ("a.b.C.D.*", "java:a.b.C$D D"),
        ("static a.b.C.m", "java:a.b.C C"),
        ("static a.b.C.CONSTANT", "java:a.b.C C"),
        ("static a.b.C.D", "java:a.b.C C"),
        ("static a.b.C.D.m", "java:a.b.C$D D"),
        ("static a.b.C.*", "java:a.b.C C"),
        ("a.b.*", "package a.b"),
        ("a.*", "package a"),
        // Classes whose names start with a small letter.
        ("a.b.c", "java:a.b.c c"),
        ("a.b.C.d", "java:a.b.C$d d"),
        ("static a.b.c.m", "java:a.b.c c"),
        ("static a.b.c.*", "java:a.b.c c"),
        ("a.b._C", "java:a.b._C _C"),
        // One id for two classes, told apart by the label.
        ("a.Foo.Bar", "java:a.Foo$Bar Bar"),
        ("a.Foo$Bar", "java:a.Foo$Bar Foo$Bar"),
        // Spaces and comments are not part of the name.
        ("a . b /* x */ . C", "java:a.b.C C"),
        // No class of the unnamed package can be imported, so the first part is a package.
        ("C.D", "java:C.D D"),
        ("C.D.E", "java:C.D$E E"),
        ("C.d.E", "java:C.d.E E"),
        ("C.D.*", "java:C.D D"),
        ("C.*", "package C"),
        ("static C.D.m", "java:C.D D"),
        ("static C.m", "-"),
        ("static C.*", "-"),
        // Known to be read wrongly: names that break the convention.
        ("a.b.c.D", "java:a.b.c.D D"),
        ("a.Pkg.b.C", "java:a.Pkg$b$C C"),
        ("a.Pkg.b.*", "java:a.Pkg$b b"),
    ] {
        let source = format!("package p; import {import}; class X {{ }}");
        assert_eq!(targets(&source), [expected], "{import}");
    }
}

#[test]
fn a_name_over_the_id_limit_names_nothing() {
    let named = |pad: usize| {
        let long = "x".repeat(pad);
        let found = targets(&format!("import a.{long}.B;\n// {}\n", " ".repeat(pad)));
        found[0] != "-"
    };
    // "java:a." and ".B" around it, and the limit of 16 KiB for one id.
    let most = (16 << 10) - 9;
    assert!(named(most) && !named(most + 1));
}

/// Compiles the sources under `roots` and returns the names of the classes they declare.
fn compiled(roots: &[PathBuf], name: &str) -> BTreeSet<String> {
    let out = scratch(name);
    let files = roots.iter().flat_map(|root| {
        let files = java_files_under(root).into_iter();
        files.map(|f| root.join(f))
    });
    let done = Command::new("javac")
        .args(["--release", "17", "-d"])
        .arg(&out)
        .args(files)
        .output()
        .expect("run javac");
    let errors = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "javac failed:\n{errors}");
    class_names(&out)
}

#[test]
fn the_sample_imports_name_classes_that_are_there() {
    if !javac_available() {
        return;
    }
    let mut classes = compiled(&[sample().join("base"), junit_stub()], "imports_sample");
    classes.extend(compiled(&[edges()], "imports_edges"));
    // What an import is joined with: the id and the label of a type.
    let mut declared = BTreeSet::new();
    for root in [sample().join("base"), junit_stub(), edges()] {
        for file in java_files_under(&root) {
            let x = extract(&std::fs::read(root.join(&file)).expect("read"));
            let types = x.definitions.into_iter();
            let types = types.filter(|d| d.kind == DefinitionKind::Type);
            declared.extend(types.map(|d| (d.id, d.label)));
        }
    }
    let (mut own, mut outside, mut packages) = (0, BTreeSet::new(), BTreeSet::new());
    for root in [sample().join("base"), edges()] {
        for file in java_files_under(&root) {
            let x = extract(&std::fs::read(root.join(&file)).expect("read"));
            for import in &x.imports {
                match JavaPack::new().import_target(&x, import) {
                    Some(ImportTarget::Node { id, label }) => {
                        let class = id.strip_prefix("java:").expect("java: prefix").to_owned();
                        assert!(class.ends_with(&label), "{class} {label}");
                        if classes.contains(&class) {
                            assert!(declared.contains(&(id, label)), "{class}");
                            own += 1;
                        } else {
                            outside.insert(class);
                        }
                    }
                    Some(ImportTarget::Namespace(name)) => {
                        packages.insert(name);
                    }
                    other => panic!("{file}: {import:?} gives {other:?}"),
                }
            }
        }
    }
    assert!(own > 20, "only {own}");
    assert_eq!(packages, BTreeSet::from(["java.io".to_owned()]));
    // The rest are the JDK's: every one of them is a class it has, by that name.
    assert!(outside.contains("java.util.Map$Entry") && outside.contains("java.util.Map"));
    let found = Command::new("javap").args(&outside).output();
    let found = found.expect("run javap, which comes with javac");
    let errors = String::from_utf8_lossy(&found.stderr);
    assert!(found.status.success(), "{outside:?}:\n{errors}");
}
