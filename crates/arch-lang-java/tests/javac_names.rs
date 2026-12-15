//! Local and member type IDs against the class files javac writes for the `java-edges` fixture.
//!
//! Without `javac` on `PATH` these tests print a skip line and pass; set
//! `ARCH_LENS_REQUIRE_JAVAC=1` to make a missing `javac` fail instead. The expected numbering
//! was checked against javac 25.

mod support;

use std::collections::BTreeSet;
use std::process::Command;

use support::{
    class_names, edges, extract, is_anonymous, java_files_under, javac_available, scratch,
};

/// Named types javac writes that are not definitions: each sits inside a lambda.
const INSIDE_LAMBDAS: [&str; 3] = ["p.Locals$2Local", "p.Locals$4Local", "p.Locals$1Visitor"];

#[test]
fn edge_type_ids_match_javac_class_files() {
    if !javac_available() {
        return;
    }
    let root = edges();
    let files = java_files_under(&root);
    let out = scratch("javac_edges");
    let status = Command::new("javac")
        .args(["--release", "17", "-d"])
        .arg(&out)
        .args(files.iter().map(|f| root.join(f)))
        .output()
        .expect("run javac");
    assert!(
        status.status.success(),
        "javac failed:\n{}",
        String::from_utf8_lossy(&status.stderr)
    );

    let mut extracted = BTreeSet::new();
    for file in &files {
        let x = extract(&std::fs::read(root.join(file)).expect("read"));
        assert!(x.problems.is_empty(), "{file}: {:?}", x.problems);
        for d in x.definitions {
            if !d.id.contains('#') {
                extracted.insert(d.id.strip_prefix("java:").expect("java: prefix").to_owned());
            }
        }
    }
    let javac = class_names(&out);
    let named: BTreeSet<String> = javac.iter().filter(|c| !is_anonymous(c)).cloned().collect();
    let excluded: BTreeSet<String> = INSIDE_LAMBDAS.iter().map(|s| (*s).to_owned()).collect();

    // Every type the pack extracts is a class javac writes, under the same name.
    let unknown: Vec<_> = extracted.difference(&javac).collect();
    assert!(unknown.is_empty(), "not in javac's output: {unknown:#?}");
    // Every named class javac writes is extracted, except those inside a lambda.
    let missing: Vec<_> = named
        .difference(&extracted)
        .filter(|c| !excluded.contains(*c))
        .collect();
    assert!(
        missing.is_empty(),
        "javac writes these, the pack does not: {missing:#?}"
    );
    // The ones left out are really there, so their numbers are taken.
    for c in &excluded {
        assert!(javac.contains(c), "javac did not write {c}");
    }
    // Anonymous classes and what is inside them are left out.
    assert!(javac.contains("p.Locals$1$1Local") && javac.contains("p.Kinds$Op$1"));
}
