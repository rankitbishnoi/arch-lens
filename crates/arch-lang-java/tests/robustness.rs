//! The Java pack on input it cannot fully read: it keeps what parses, flags the file, and does not
//! panic or recurse. This is about the pack's own code: the parser it calls is not bounded yet (see
//! "Limits" in the crate docs), so nothing here tries to break that.

mod support;

use arch_core::extract::LanguagePack;
use arch_lang_java::JavaPack;
use support::{edges, extract, ids, java_files_under, sample};

#[test]
fn syntax_error_keeps_what_parses_and_flags_the_file() {
    let source = "package p;
class C {
    void before(int a) { }
    void broken( { int x = ; }
    void after(String s) { }
}
";
    let x = extract(source.as_bytes());
    assert!(x.is_flagged(), "a file with a syntax error is flagged");
    assert!(
        x.problems
            .iter()
            .all(|p| p.line.is_some() || p.message.contains("more")),
        "{:?}",
        x.problems
    );
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    // `broken` has no closed parameter list, so its ID cannot be trusted and it is left out.
    assert_eq!(
        got,
        ["java:p.C", "java:p.C#before(int)", "java:p.C#after(String)"]
    );
}

#[test]
fn a_definition_inside_an_unparsed_part_is_left_out() {
    // The member class after an unclosed method must not come out under a wrong ID.
    let source = "package p; class C { void m() { if (x { } class Member { void n() { } } }";
    let x = extract(source.as_bytes());
    assert!(x.is_flagged());
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(got, ["java:p.C", "java:p.C#m()"]);
}

#[test]
fn a_missing_brace_does_not_turn_a_member_type_into_a_local_one() {
    // m()'s closing brace is missing, which the parser reports at the end of the class.
    let source = "package p; class C { void m() { class Member { void n() { } } }";
    let x = extract(source.as_bytes());
    assert!(x.is_flagged());
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(got, ["java:p.C", "java:p.C#m()"]);

    // Another top-level type in the same file is not affected.
    let source = "package p; class Good { void m() { class L { } } } class Bad { int x = ; }";
    assert!(ids(source).contains(&"java:p.Good$1L".to_owned()));
}

#[test]
fn valid_java_the_grammar_cannot_parse_loses_its_local_types() {
    // A known limit. javac 25 accepts a statement before super(); the grammar does not.
    let source = "package p; class C { C() { int x = 1; super(); } void m() { class L { } } }";
    let x = extract(source.as_bytes());
    assert!(x.is_flagged());
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(got, ["java:p.C", "java:p.C#<init>()", "java:p.C#m()"]);
}

#[test]
fn a_package_or_import_cut_short_gives_no_ids() {
    let latin1 = |text: &str| -> Vec<u8> {
        text.chars()
            .map(|c| u8::try_from(u32::from(c)).expect("Latin-1"))
            .collect()
    };
    let x = extract(&latin1("package com.acme.caf\u{e9}.web; class C { }"));
    assert!(x.is_flagged());
    assert_eq!(x.namespace, None);
    assert!(x.definitions.is_empty(), "{:?}", x.definitions);

    let x = extract(&latin1(
        "package p; import com.acme.mod\u{e8}le.Article;
         class C { void save(Article a) { } void keep(String s) { } }",
    ));
    assert!(x.is_flagged());
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(got, ["java:p.C", "java:p.C#keep(String)"]);

    // A missing `;` leaves the name whole.
    assert!(ids("package p class C { }").contains(&"java:p.C".to_owned()));
}

#[test]
fn a_compact_constructor_outside_a_record_is_left_out() {
    let x = extract(b"package p; class C { C { } void m() { } }");
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(got, ["java:p.C", "java:p.C#m()"]);
    assert_eq!(x.problems.len(), 1);
    assert!(x.problems[0].message.contains("outside a record"));
}

#[test]
fn many_type_variables_blocks_and_imports_are_not_slow() {
    // Each of these took seconds when the work grew faster than the input.
    let chain: Vec<String> = (0..3_000)
        .map(|i| format!("T{i} extends T{}", i + 1))
        .collect();
    // As many as fit in one id.
    let params: Vec<String> = (0..2_000).map(|i| format!("T0 a{i}")).collect();
    let vars = format!(
        "package p; class C {{ <{}, T3000 extends Number> void m({}) {{ }} }}",
        chain.join(", "),
        params.join(", ")
    );
    let blocks = format!(
        "package p; class C {{ void m() {{ {} {} }} }}",
        "{ ".repeat(20_000),
        "; } ".repeat(20_000)
    );
    // A record header full of comments, and many compact constructors that each need it.
    let record = format!(
        "package p; record R(int a{}) {{ {} }}",
        "/**/".repeat(20_000),
        "R { } ".repeat(20_000)
    );
    let imports: String = (0..20_000).map(|i| format!("import a.b.C{i};\n")).collect();
    let started = std::time::Instant::now();
    assert!(ids(&vars).iter().any(|id| id.contains("m(Number,Number,")));
    assert_eq!(ids(&blocks).len(), 2);
    assert_eq!(ids(&record), ["java:p.R", "java:p.R#<init>(int)"]);
    assert_eq!(
        ids(&format!("{imports} class C {{ void m(C7 c) {{ }} }}"))[1],
        "java:C#m(a.b.C7)"
    );
    // Generous: it takes well under a second, even unoptimised.
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(20), "took {took:?}");
}

#[test]
fn syntax_problems_are_capped() {
    let source: String = std::iter::repeat_n("class { ", 200).collect();
    let x = extract(source.as_bytes());
    assert!(x.is_flagged());
    assert!(x.problems.len() <= 21, "{} problems", x.problems.len());
}

#[test]
fn other_repeated_problems_are_capped() {
    let outside = format!("class C {{ {} }}", "C { } ".repeat(200));
    let mut unreadable = b"import a.mod\xE8le.B; class C { ".to_vec();
    for i in 0..200 {
        unreadable.extend_from_slice(format!("void m{i}(B b) {{ }} ").as_bytes());
    }
    unreadable.push(b'}');
    for (source, text, more) in [
        (
            outside.into_bytes(),
            "a compact constructor outside a record",
            "and 180 more compact constructors outside a record",
        ),
        (
            unreadable,
            "a name could not be read",
            "and 180 more names that could not be read",
        ),
    ] {
        let x = extract(&source);
        let kept = x.problems.iter().filter(|p| p.message.contains(text));
        assert_eq!(kept.count(), 20, "{:?}", x.problems);
        assert!(
            x.problems.iter().any(|p| p.message == more),
            "{:?}",
            x.problems
        );
    }
}

#[test]
fn non_utf8_names_are_skipped_and_flagged() {
    // tree-sitter never puts a byte that is not UTF-8 inside a name: it cuts the name short and
    // marks the byte as a syntax error. The definition whose header holds it is left out, with
    // everything that needs its name, rather than given a cut-short ID.
    let mut source = b"package p;\nclass Ok { void fine() { } }\nclass Bad".to_vec();
    source.push(0xFF);
    source.extend_from_slice(b" { void m() { } }\nclass Also { void m(Bad");
    source.push(0xFE);
    source.extend_from_slice(b" b) { } void keep() { } }\n");
    let x = extract(&source);
    let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        got,
        [
            "java:p.Ok",
            "java:p.Ok#fine()",
            "java:p.Also",
            "java:p.Also#keep()"
        ],
        "no lossy id"
    );
    assert!(x.is_flagged());
    assert!(got.iter().all(|id| !id.contains('\u{FFFD}')));
}

#[test]
fn a_leading_byte_order_mark_is_skipped() {
    let plain = "package p; class C { void m() { } }";
    let mut with_bom = b"\xEF\xBB\xBF".to_vec();
    with_bom.extend_from_slice(plain.as_bytes());
    let x = extract(&with_bom);
    assert!(x.problems.is_empty(), "{:?}", x.problems);
    assert_eq!(
        x.definitions
            .iter()
            .map(|d| d.id.as_str())
            .collect::<Vec<_>>(),
        ids(plain)
    );
}

#[test]
fn no_input_panics() {
    let pack = JavaPack::new();
    for odd in [
        &b""[..],
        b"\0\0\0",
        b"\xFF\xFE\xFD",
        b"class",
        b"package ;",
        b"import static ;",
        b"class C<T extends> { <U extends T> void m(U... ) {} }",
        b"record R( { R { } }",
        b"@interface A { int x() default; }",
        b"enum E { A { , }",
    ] {
        let _ = pack.extract(odd);
    }
    // Every seventh prefix of every fixture file: each cut is a different broken file.
    for root in [sample().join("base"), edges()] {
        for rel in java_files_under(&root) {
            let bytes = std::fs::read(root.join(&rel)).expect("read");
            for end in (0..=bytes.len()).step_by(7) {
                let _ = pack.extract(&bytes[..end]);
            }
        }
    }
}

#[test]
fn deep_input_does_not_overflow() {
    // Run on a thread with a small stack, so recursion in the pack would show here.
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let depth = 2_000;
            let mut classes = String::from("package p; ");
            for i in 0..depth {
                classes.push_str(&format!("class C{i} {{ "));
            }
            classes.push_str(&"} ".repeat(depth));
            let x = extract(classes.as_bytes());
            // As many as the limit on open scopes allows, and one problem for the rest.
            assert_eq!(x.definitions.len(), 256);
            assert_eq!(x.problems.len(), 1);
            assert!(x.problems[0].message.contains("limit of 256"));

            let mut blocks = String::from("package p; class B { void m() { ");
            blocks.push_str(&"{ ".repeat(10_000));
            blocks.push_str("class Deep { } ");
            blocks.push_str(&"} ".repeat(10_000));
            blocks.push_str("} }");
            let x = extract(blocks.as_bytes());
            let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
            assert_eq!(got, ["java:p.B", "java:p.B#m()"]);
            assert_eq!(x.problems.len(), 1);
            assert!(x.problems[0].message.contains("limit of 256"));

            let parens = format!(
                "package p; class P {{ int m() {{ return {}1{}; }} }}",
                "(".repeat(10_000),
                ")".repeat(10_000)
            );
            let _ = extract(parens.as_bytes());

            let segments: Vec<String> = (0..100_000).map(|i| format!("s{i}")).collect();
            let qualified = format!(
                "package p; class Q {{ void m({} x) {{ }} }}",
                segments.join(".")
            );
            let x = extract(qualified.as_bytes());
            let got: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
            assert_eq!(got, ["java:p.Q"]);
            assert_eq!(x.problems.len(), 1);
            assert!(x.problems[0].message.contains("limit of 16384 bytes"));
        })
        .expect("spawn");
    handle.join().expect("no stack overflow or panic");
}
