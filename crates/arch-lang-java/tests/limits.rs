//! The pack's limits at their real values: what each one refuses or leaves out, and what it says.
//!
//! Every large input here is valid Java. The limits bound the pack's own work, not all of the
//! parser's, so a file made to break the parser has no place in a test.

mod support;

use arch_core::extract::{FileOutcome, LanguagePack, PackError, PackRegistry, run_in_memory};
use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_lang_java::JavaPack;
use support::{extract, git, scratch};

const MIB: usize = 1 << 20;

const OVER_SIZE: &str = "the file is 4194305 bytes, over the limit of 4194304";
const OVER_STEPS: &str = "parsing the file takes more than the limit of 4000000 steps";
const OVER_ID_TEXT: &str = "the ids in the file take more than the limit of 16777216 bytes";

/// A class, then a comment that fills the file up to `len` bytes.
fn padded(len: usize) -> String {
    let (start, end) = ("class C { } /*", "*/");
    format!("{start}{}{end}", "x".repeat(len - start.len() - end.len()))
}

/// A method with `n` empty statements: about five parse steps each.
fn statements(n: usize) -> String {
    format!("class C {{ void m() {{ {} }} }}", ";".repeat(n))
}

/// `n` methods in a class whose name alone is 16,000 bytes. Each method takes about 32,000 bytes
/// of id text: its own id, and its parent's.
fn methods_of_a_long_class(n: usize) -> String {
    let methods: String = (0..n).map(|i| format!("void m{i}() {{ }} ")).collect();
    format!("class {} {{ {methods} }}", "C".repeat(16_000))
}

/// One class with `n` type variables, each bounded by an import of about 16,000 bytes.
fn long_bounds(n: usize) -> String {
    let vars: Vec<String> = (0..n).map(|i| format!("T{i} extends B")).collect();
    format!(
        "import {}B; class C<{}> {{ }}",
        "a.".repeat(8_000),
        vars.join(", ")
    )
}

/// `depth` blocks inside a method, with a local class in the innermost.
fn blocks(depth: usize) -> String {
    format!(
        "class C {{\n void m() {{\n{}class Deep {{ }}{}\n }}\n}}",
        "{".repeat(depth),
        "}".repeat(depth)
    )
}

fn refusal(source: &str) -> PackError {
    JavaPack::new()
        .extract(source.as_bytes())
        .expect_err("over a limit")
}

fn count(source: &str) -> usize {
    let x = extract(source.as_bytes());
    assert!(!x.is_flagged(), "{:?}", x.problems);
    x.definitions.len()
}

#[test]
fn a_file_over_the_size_limit_is_refused() {
    let full = padded(4 * MIB);
    assert_eq!(count(&full), 1);
    assert_eq!(refusal(&format!("{full} ")).message, OVER_SIZE);
    // A byte order mark counts, as it does for the reader's own ceiling.
    assert!(
        refusal(&format!("\u{FEFF}{full}"))
            .message
            .contains("over the limit of 4194304")
    );
}

#[test]
fn a_parse_over_the_budget_is_refused() {
    assert_eq!(count(&statements(MIB / 2)), 2);
    assert_eq!(refusal(&statements(MIB)).message, OVER_STEPS);
}

#[test]
fn id_text_over_the_total_is_refused() {
    // By definitions: 500 methods take about 16.0 million bytes, 540 about 17.3 million.
    assert_eq!(count(&methods_of_a_long_class(500)), 501);
    assert_eq!(refusal(&methods_of_a_long_class(540)).message, OVER_ID_TEXT);
    // By type variables alone, with a single definition in the file.
    assert_eq!(count(&long_bounds(1_000)), 1);
    assert_eq!(refusal(&long_bounds(1_100)).message, OVER_ID_TEXT);
}

#[test]
fn each_limit_names_itself() {
    for (source, message) in [
        (padded(4 * MIB + 1), OVER_SIZE),
        (statements(MIB), OVER_STEPS),
        (methods_of_a_long_class(540), OVER_ID_TEXT),
    ] {
        let error = refusal(&source);
        assert_eq!((error.message.as_str(), error.line), (message, None));
    }
    // The class, the method, its body and the local class are four scopes, so 252 blocks fill
    // the limit.
    assert_eq!(count(&blocks(252)), 3);
    let long = format!(
        "class C {{ }}\nclass {} {{ void m() {{ }} }}",
        "D".repeat(16_380)
    );
    for (source, kept, message, line) in [
        (
            blocks(253),
            2,
            "scopes are nested past the limit of 256 in 1 place; the definitions there are left out",
            2,
        ),
        (
            long,
            1,
            "an id would be longer than the limit of 16384 bytes in 1 place; the definitions that need it are left out, with everything inside a type",
            1,
        ),
    ] {
        let x = extract(source.as_bytes());
        assert_eq!(x.definitions.len(), kept);
        assert_eq!(x.problems.len(), 1, "{:?}", x.problems);
        assert_eq!(
            (x.problems[0].message.as_str(), x.problems[0].line),
            (message, Some(line))
        );
    }
}

#[test]
fn a_run_goes_on_past_a_file_over_a_limit() {
    let dir = scratch("limits-run");
    std::fs::create_dir_all(&dir).expect("create the repository");
    git(&dir, &["init", "-q"]);
    for (name, source) in [
        ("A.java", statements(MIB)),
        ("B.java", blocks(300)),
        ("C.java", "class C { void m() { } }".to_owned()),
    ] {
        std::fs::write(dir.join(name), source).expect("write a source file");
    }
    let mut registry = PackRegistry::new();
    registry
        .register(Box::new(JavaPack::new()))
        .expect("register the Java pack");
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let run = run_in_memory(&handle, &Source::Worktree, &PathFilter::all(), &registry)
        .expect("the run finishes");

    let outcomes: Vec<&FileOutcome> = run.files.iter().map(|f| &f.outcome).collect();
    let [
        FileOutcome::Failed(a),
        FileOutcome::Extracted(b),
        FileOutcome::Extracted(c),
    ] = outcomes.as_slice()
    else {
        panic!("{outcomes:?}");
    };
    assert_eq!(a.message, OVER_STEPS);
    assert!(b.is_flagged());
    assert_eq!(b.definitions.len(), 2);
    assert!(!c.is_flagged());
    assert_eq!(c.definitions.len(), 2);
}
