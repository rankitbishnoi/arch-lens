//! The pack's output is deterministic, and pinned next to its version: a change to the output
//! for the same bytes must come with a new `JavaPack::VERSION` and a new digest here.

mod support;

use arch_core::extract::conformance::{assert_deterministic, output_digest};
use arch_lang_java::JavaPack;
use support::{edges, java_files_under, sample};

fn inputs() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for root in [sample().join("base"), sample().join("ticket"), edges()] {
        for rel in java_files_under(&root) {
            out.push(std::fs::read(root.join(rel)).expect("read a fixture file"));
        }
    }
    out.push(b"package p; class C { void broken( { } void after(String s) { } }".to_vec());
    out
}

#[test]
fn output_is_deterministic() {
    for input in inputs() {
        assert_deterministic(&JavaPack::new(), &input);
    }
}

#[test]
fn output_is_pinned_to_the_version() {
    let inputs = inputs();
    let refs: Vec<&[u8]> = inputs.iter().map(Vec::as_slice).collect();
    let digest = output_digest(&JavaPack::new(), &refs);
    // When this fails because the output changed on purpose, raise JavaPack::VERSION first,
    // then update both values together.
    assert_eq!(
        (JavaPack::VERSION, digest.as_str()),
        (1, "c8197dc8e8a00d7c")
    );
}
