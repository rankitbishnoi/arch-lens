//! The pack's output is deterministic, and pinned next to its version: a change to the output
//! for the same bytes must come with a new `JavaPack::VERSION` and a new digest here.

mod support;

use std::path::Path;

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
    // Every sort of receiver, and types Lombok may add members to.
    out.push(
        b"package p; import lombok.*; import static q.U.of; import q.*; \
          @Data class C { @Getter int x; C() { this(1); } C(int i) { super(); } \
          void m(R r) { of(r); r.go(1, 2); this.r.go(); Outer.super.go(); new C().m(r).n(); } } \
          class D { @Override public String toString() { return super.toString(); } }"
            .to_vec(),
    );
    // One file over each limit: size, parse steps, open scopes, one id, all ids.
    let long = "L".repeat(16_000);
    for source in [
        format!("class C {{ }} //{}", " ".repeat(4 << 20)),
        format!("class C {{ void m() {{ {} }} }}", ";".repeat(1 << 20)),
        format!(
            "class C {{ void m() {{ {} class L {{ }} {} }} void n() {{ class L {{ }} }} }}",
            "{".repeat(300),
            "}".repeat(300)
        ),
        format!("class C {{ void m() {{ }} class D{long}{long} {{ void n() {{ }} }} }}"),
        format!("class {long} {{ {} }}", "void m() { } ".repeat(600)),
    ] {
        out.push(source.into_bytes());
    }
    out
}

/// The version of `package` in the workspace's `Cargo.lock`.
fn locked_version(package: &str) -> String {
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = std::fs::read_to_string(lock).expect("read Cargo.lock");
    let name = format!("name = \"{package}\"");
    let mut lines = lock.lines().skip_while(|line| *line != name).skip(1);
    let version = lines.next().expect("a version after the name");
    version
        .trim_start_matches("version = ")
        .trim_matches('"')
        .to_owned()
}

#[test]
fn the_parser_is_pinned_to_the_version() {
    // The parse limit counts the parser's steps, so an upgrade can change which files are
    // refused even when the digest below stays the same. When this fails, raise
    // JavaPack::VERSION, then update all three values together.
    assert_eq!(
        (
            JavaPack::VERSION,
            locked_version("tree-sitter").as_str(),
            locked_version("tree-sitter-java").as_str()
        ),
        (4, "0.27.2", "0.23.5")
    );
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
        (4, "ac8681b53f123528")
    );
}
