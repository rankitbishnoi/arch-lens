//! What the Java pack extracts from one file: which declarations are definitions, their IDs,
//! lines, signatures, visibility and body hashes, and that reformatting changes none of them.

mod support;

use arch_core::extract::{Definition, DefinitionKind, LanguagePack, Visibility};
use arch_lang_java::JavaPack;
use support::{edges, extract, ids, java_files_under, sample};

fn edge(path: &str) -> String {
    std::fs::read_to_string(edges().join(path)).expect("read an edge file")
}

fn find<'a>(defs: &'a [Definition], id: &str) -> &'a Definition {
    defs.iter()
        .find(|d| d.id == id)
        .unwrap_or_else(|| panic!("{id} not extracted; got {:#?}", ids_of(defs)))
}

/// (id, kind, pack kind, lines, signature, visibility, as written, has a body hash, parent)
type Expected = (
    &'static str,
    DefinitionKind,
    &'static str,
    std::ops::Range<u32>,
    &'static str,
    Visibility,
    &'static str,
    bool,
    Option<&'static str>,
);

/// What must survive reformatting: id, signature, body hash, parent and visibility.
type Shape = (String, String, Option<String>, Option<String>, Visibility);

fn ids_of(defs: &[Definition]) -> Vec<&str> {
    defs.iter().map(|d| d.id.as_str()).collect()
}

#[test]
fn the_pack_is_java_version_4() {
    let pack = JavaPack::new();
    assert_eq!(pack.name(), "java");
    assert_eq!(pack.version(), 4);
    assert_eq!(pack.extensions(), ["java"]);
}

#[test]
fn each_kind_has_lines_signature_visibility_and_hash() {
    use DefinitionKind::{Callable, Type};
    use Visibility::{Private, Public, Restricted};
    let x = extract(edge("p/Kinds.java").as_bytes());
    assert!(x.problems.is_empty(), "{:?}", x.problems);
    assert_eq!(x.namespace.as_deref(), Some("p"));
    // (id, kind, pack kind, lines, signature, visibility, as written, has a body hash, parent)
    let want: [Expected; 15] = [
        (
            "java:p.Kinds",
            Type,
            "class",
            3..56,
            "public class Kinds",
            Public,
            "public",
            true,
            None,
        ),
        (
            "java:p.Kinds$Audited",
            Type,
            "annotation_type",
            4..9,
            "@interface Audited",
            Restricted,
            "",
            true,
            Some("java:p.Kinds"),
        ),
        (
            "java:p.Kinds$Audited#value()",
            Callable,
            "annotation_element",
            5..6,
            "String value() default \"x\"",
            Public,
            "",
            false,
            Some("java:p.Kinds$Audited"),
        ),
        (
            "java:p.Kinds$Audited#levels()",
            Callable,
            "annotation_element",
            7..8,
            "int[] levels()",
            Public,
            "",
            false,
            Some("java:p.Kinds$Audited"),
        ),
        (
            "java:p.Kinds$Op",
            Type,
            "enum",
            10..28,
            "enum Op",
            Restricted,
            "",
            true,
            Some("java:p.Kinds"),
        ),
        (
            "java:p.Kinds$Op#<init>()",
            Callable,
            "constructor",
            24..25,
            "Op()",
            Private,
            "",
            true,
            Some("java:p.Kinds$Op"),
        ),
        (
            "java:p.Kinds$Op#apply(int,int)",
            Callable,
            "method",
            26..27,
            "abstract int apply(int a, int b)",
            Restricted,
            "",
            false,
            Some("java:p.Kinds$Op"),
        ),
        (
            "java:p.Kinds$Api",
            Type,
            "interface",
            29..39,
            "interface Api",
            Restricted,
            "",
            true,
            Some("java:p.Kinds"),
        ),
        (
            "java:p.Kinds$Api#call()",
            Callable,
            "method",
            30..31,
            "void call()",
            Public,
            "",
            false,
            Some("java:p.Kinds$Api"),
        ),
        (
            "java:p.Kinds$Api#twice()",
            Callable,
            "method",
            32..36,
            "default void twice()",
            Public,
            "",
            true,
            Some("java:p.Kinds$Api"),
        ),
        (
            "java:p.Kinds$Api$Helper",
            Type,
            "class",
            37..38,
            "class Helper",
            Public,
            "",
            true,
            Some("java:p.Kinds$Api"),
        ),
        (
            "java:p.Kinds$Range",
            Type,
            "record",
            40..55,
            "record Range(int lo, int hi)",
            Restricted,
            "",
            true,
            Some("java:p.Kinds"),
        ),
        (
            "java:p.Kinds$Range#<init>(int,int)",
            Callable,
            "compact_constructor",
            41..46,
            "Range",
            Restricted,
            "",
            true,
            Some("java:p.Kinds$Range"),
        ),
        (
            "java:p.Kinds$Range#<init>(int)",
            Callable,
            "constructor",
            47..50,
            "Range(int only)",
            Restricted,
            "",
            true,
            Some("java:p.Kinds$Range"),
        ),
        (
            "java:p.Kinds$Range#lo()",
            Callable,
            "method",
            51..54,
            "public int lo()",
            Public,
            "public",
            true,
            Some("java:p.Kinds$Range"),
        ),
    ];
    assert_eq!(
        ids_of(&x.definitions),
        want.iter().map(|w| w.0).collect::<Vec<_>>(),
        "enum constant bodies and their methods are not definitions"
    );
    for (id, kind, pack_kind, lines, signature, visibility, text, hashed, parent) in want {
        let d = find(&x.definitions, id);
        assert_eq!(d.kind, kind, "{id}");
        assert_eq!(d.pack_kind, pack_kind, "{id}");
        assert_eq!(d.lines, lines, "{id}");
        assert_eq!(d.signature, signature, "{id}");
        assert_eq!(d.visibility, visibility, "{id}");
        assert_eq!(d.visibility_text, text, "{id}");
        assert_eq!(d.body_hash.is_some(), hashed, "{id}");
        assert_eq!(d.parent.as_deref(), parent, "{id}");
    }
}

#[test]
fn signatures_keep_annotations_type_parameters_and_throws() {
    let source = "package p;
        import java.util.List;
        class C {
            @Deprecated
            public <T extends Number> List<T> pick(@SuppressWarnings(\"x\") final T first, T... rest)
                    throws java.io.IOException, RuntimeException {
                return null;
            }
        }";
    let x = extract(source.as_bytes());
    let d = find(&x.definitions, "java:p.C#pick(Number,Number[])");
    assert_eq!(
        d.signature,
        "@Deprecated public <T extends Number> List<T> pick(@SuppressWarnings(\"x\") final T first, \
         T... rest) throws java.io.IOException, RuntimeException"
    );
}

#[test]
fn generic_type_signatures_have_no_space_before_their_type_parameters() {
    let source = "package p;
        class Box < T extends Number > extends Base<T> { <U> Box(U u) { } }
        record R<X>(X x) { }
        interface I<X> extends Runnable { }";
    let x = extract(source.as_bytes());
    for (id, signature) in [
        ("java:p.Box", "class Box<T extends Number> extends Base<T>"),
        ("java:p.Box#<init>(Object)", "<U> Box(U u)"),
        ("java:p.R", "record R<X>(X x)"),
        ("java:p.I", "interface I<X> extends Runnable"),
    ] {
        assert_eq!(find(&x.definitions, id).signature, signature);
    }
}

#[test]
fn unwritten_visibility_follows_the_declaring_context() {
    let source = "package p;
        class Top {
            void pkg() { }
            protected void prot() { }
            private void priv() { }
            interface I { void open(); private void hidden() { } class Nested { } }
            @interface A { int n(); }
            enum E { X; E() { } }
            void m() { class L { } }
        }";
    let x = extract(source.as_bytes());
    for (id, visibility, text) in [
        ("java:p.Top", Visibility::Restricted, ""),
        ("java:p.Top#pkg()", Visibility::Restricted, ""),
        ("java:p.Top#prot()", Visibility::Restricted, "protected"),
        ("java:p.Top#priv()", Visibility::Private, "private"),
        ("java:p.Top$I#open()", Visibility::Public, ""),
        ("java:p.Top$I#hidden()", Visibility::Private, "private"),
        ("java:p.Top$I$Nested", Visibility::Public, ""),
        ("java:p.Top$A#n()", Visibility::Public, ""),
        ("java:p.Top$E#<init>()", Visibility::Private, ""),
        ("java:p.Top$1L", Visibility::Private, ""),
    ] {
        let d = find(&x.definitions, id);
        assert_eq!(
            (d.visibility, d.visibility_text.as_str()),
            (visibility, text),
            "{id}"
        );
    }
}

#[test]
fn local_classes_take_javac_style_names() {
    // Two of one name, another name, and one in a member class.
    let source = "package pkg;
        class Outer {
            void a() { class Local { } class Other { } }
            void b() { class Local { } }
            class Member { void c() { class Local { } } }
        }";
    let got: Vec<String> = ids(source)
        .into_iter()
        .filter(|id| !id.contains('#'))
        .collect();
    assert_eq!(
        got,
        [
            "java:pkg.Outer",
            "java:pkg.Outer$1Local",
            "java:pkg.Outer$1Other",
            "java:pkg.Outer$2Local",
            "java:pkg.Outer$Member",
            "java:pkg.Outer$Member$1Local",
        ]
    );

    // Source order, checked through where each one is: javac's numbering for this file,
    // which `javac_names.rs` compiles (static initializer 1, field lambda 2, first() 3, lambda in second() 4, block in
    // second() 5).
    let x = extract(edge("p/Locals.java").as_bytes());
    for (id, parent, first_line) in [
        ("java:p.Locals$1Local", "java:p.Locals", 7),
        ("java:p.Locals$1Switched", "java:p.Locals", 18),
        ("java:p.Locals$3Local", "java:p.Locals#first()", 25),
        ("java:p.Locals$1Point", "java:p.Locals#first()", 27),
        ("java:p.Locals$5Local", "java:p.Locals#second()", 45),
        (
            "java:p.Locals$5Local$1Deeper",
            "java:p.Locals$5Local#inner()",
            47,
        ),
        ("java:p.Locals$1Shape", "java:p.Locals#second()", 52),
        ("java:p.Locals$1Kind", "java:p.Locals#second()", 53),
        ("java:p.Locals$2Visitor", "java:p.Locals#passed()", 71),
        (
            "java:p.Locals$Member$1Local",
            "java:p.Locals$Member#method()",
            77,
        ),
    ] {
        let d = find(&x.definitions, id);
        assert_eq!(d.parent.as_deref(), Some(parent), "{id}");
        assert_eq!(d.lines.start, first_line, "{id}");
    }
}

#[test]
fn lambdas_anonymous_classes_and_their_contents_are_not_definitions() {
    let x = extract(edge("p/Locals.java").as_bytes());
    let all = ids_of(&x.definitions);
    // Inside a lambda (2Local, 4Local, 1Visitor) or an anonymous class (Locals$1, its run()
    // and Locals$1$1Local): numbered by javac, but not definitions.
    for absent in ["$2Local", "$4Local", "$1Visitor", "$1#", "$1$"] {
        assert!(
            !all.iter().any(|id| id.contains(absent)),
            "{absent} was extracted: {all:#?}"
        );
    }
    assert!(!all.iter().any(|id| id.contains("#run(")));

    let source = "package p;
        class C {
            Object o = new Object() { class InAnon { void m() { } } void n() { } };
            Runnable r = () -> { class InLambda { } };
            enum E { A { void body() { } } }
        }";
    assert_eq!(ids(source), ["java:p.C", "java:p.C$E"]);
}

#[test]
fn local_types_count_across_kinds_and_skip_lambdas() {
    let source = "package p;
        class K {
            void a() { record Local(int x) { } }
            void b() { Runnable r = () -> { class Local { } }; class Local { } }
            void c() { interface Local { } }
        }";
    let got: Vec<String> = ids(source)
        .into_iter()
        .filter(|id| id.contains("Local"))
        .collect();
    assert_eq!(
        got,
        ["java:p.K$1Local", "java:p.K$3Local", "java:p.K$4Local"]
    );
}

#[test]
fn default_package_and_files_without_types() {
    let x = extract(edge("Plain.java").as_bytes());
    assert_eq!(x.namespace, None);
    assert_eq!(
        ids_of(&x.definitions),
        ["java:Plain", "java:Plain#m(String)"]
    );

    let info = extract(b"/** Docs. */\n@Deprecated\npackage p.q;\n");
    assert_eq!(info.namespace.as_deref(), Some("p.q"));
    assert!(info.definitions.is_empty() && info.problems.is_empty());

    let module = extract(b"module m { requires java.base; exports p; }\n");
    assert!(module.definitions.is_empty() && module.problems.is_empty());

    assert_eq!(
        ids("package p; class A { } class B { void m() { } }"),
        ["java:p.A", "java:p.B", "java:p.B#m()"]
    );
}

/// Every Java file of both fixtures.
fn all_fixture_sources() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for root in [sample().join("base"), sample().join("ticket"), edges()] {
        for rel in java_files_under(&root) {
            let bytes = std::fs::read(root.join(&rel)).expect("read a fixture file");
            out.push((rel, bytes));
        }
    }
    out
}

/// What must survive reformatting: everything but the lines, sorted by id (the canonical order
/// follows the lines).
fn shape(bytes: &[u8]) -> Vec<Shape> {
    let x = extract(bytes);
    assert!(x.problems.is_empty(), "{:?}", x.problems);
    let mut shape: Vec<Shape> = x
        .definitions
        .into_iter()
        .map(|d| {
            (
                d.id,
                d.signature,
                d.body_hash.map(|h| h.to_string()),
                d.parent,
                d.visibility,
            )
        })
        .collect();
    shape.sort_by(|a, b| a.0.cmp(&b.0));
    shape
}

/// Writes `source` again token by token, with `sep(i)` between tokens; a line comment is always
/// followed by a newline.
fn reflow(source: &[u8], sep: impl Fn(usize) -> &'static str) -> Vec<u8> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_java::LANGUAGE.into())
        .expect("load the grammar");
    let tree = parser.parse(source, None).expect("parse");
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    let mut i = 0;
    loop {
        let node = cursor.node();
        let atomic = matches!(
            node.kind(),
            "string_literal"
                | "character_literal"
                | "text_block"
                | "line_comment"
                | "block_comment"
        );
        if atomic || node.child_count() == 0 {
            out.extend_from_slice(&source[node.byte_range()]);
            out.extend_from_slice(if node.kind() == "line_comment" {
                "\n".as_bytes()
            } else {
                sep(i).as_bytes()
            });
            i += 1;
        } else if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

#[test]
fn reformatting_keeps_ids_signatures_and_hashes() {
    // Written by hand: one compact, one spread out with tabs, comments and CRLF.
    let compact = b"package p;import java.util.List;class C{<T>int m(final List<T> a,int...b)throws E{return a.size()+b.length;}}";
    let spread = b"package p;\r\n\r\nimport java.util.List;\r\n\r\nclass C {\r\n\t/** docs */\r\n\t<T> int m(\r\n\t\t\tfinal List<T> a, // first\r\n\t\t\tint ... b)\r\n\t\t\tthrows E {\r\n\t\treturn a.size()\r\n\t\t\t+ b.length; /* sum */\r\n\t}\r\n}\r\n";
    assert_eq!(shape(compact), shape(spread));
    assert_eq!(
        shape(compact)
            .iter()
            .map(|s| s.0.as_str())
            .collect::<Vec<_>>(),
        ["java:p.C", "java:p.C#m(java.util.List,int[])"]
    );

    for (name, bytes) in all_fixture_sources() {
        let want = shape(&bytes);
        assert!(!want.is_empty(), "{name}: no definitions");
        let crlf: Vec<u8> = String::from_utf8(bytes.clone())
            .expect("UTF-8")
            .replace('\n', "\r\n")
            .into_bytes();
        assert_eq!(shape(&crlf), want, "{name} with CRLF line endings");
        let one_line = reflow(&bytes, |_| " ");
        assert_eq!(shape(&one_line), want, "{name} on one line");
        let ragged = reflow(&bytes, |i| ["\n", "\t", "   ", "\n\n    "][i % 4]);
        assert_eq!(shape(&ragged), want, "{name} with ragged whitespace");
    }
}

#[test]
fn code_changes_change_the_hash() {
    fn hash(body: &str) -> String {
        let source = format!("package p; class C {{ Object m(int a, int b) {{ {body} }} }}");
        let x = extract(source.as_bytes());
        find(&x.definitions, "java:p.C#m(int,int)")
            .body_hash
            .expect("a body")
            .to_string()
    }
    let base = hash("return a + b;");
    assert_eq!(
        base,
        hash("return a+b ;"),
        "whitespace between tokens is not code"
    );
    assert_eq!(
        base,
        hash("return a /* note */ + b; // why\n"),
        "comments are not code"
    );
    for changed in [
        "return a - b;",
        "return a + +b;",
        "return \"a b\";",
        "return 'a';",
        "return \"\"\"\n  a\n  \"\"\";",
    ] {
        assert_ne!(base, hash(changed), "{changed}");
    }
    assert_ne!(
        hash("return \"a b\";"),
        hash("return \"a  b\";"),
        "spaces in a string"
    );
    assert_ne!(hash("return ' ';"), hash("return '\\t';"), "a char literal");
    assert_ne!(
        hash("return \"\"\"\n  a b\n  \"\"\";"),
        hash("return \"\"\"\n  a  b\n  \"\"\";"),
        "spaces in a text block"
    );
    // `+ +` is two tokens and `++` one, so joining tokens cannot make them alike.
    assert_ne!(
        hash("int c = a; c++; return c;"),
        hash("int c = a; c+ +b; return c;")
    );
}

#[test]
fn each_token_counts_towards_its_innermost_definition() {
    let hashes = |source: &str| -> Vec<(String, Option<String>)> {
        extract(source.as_bytes())
            .definitions
            .into_iter()
            .map(|d| (d.id, d.body_hash.map(|h| h.to_string())))
            .collect()
    };
    let before = hashes(
        "package p; class C { int f = 1; void m() { class L { void n() { int x = 1; } } } }",
    );
    let after = hashes(
        "package p; class C { int f = 1; void m() { class L { void n() { int x = 2; } } } }",
    );
    // Only the innermost definition, L#n(), changes: its ancestors "contain changes".
    let changed: Vec<&str> = before
        .iter()
        .zip(&after)
        .filter(|(b, a)| b.1 != a.1)
        .map(|(b, _)| b.0.as_str())
        .collect();
    assert_eq!(changed, ["java:p.C$1L#n()"]);

    // What is declared inside an anonymous class, an enum constant body or a lambda is not a
    // definition, so its code counts towards the definition around it.
    for (body, changed_id) in [
        (
            "void m() { Runnable r = new Runnable() { public void run() { int x = 1; } }; }",
            "java:p.C#m()",
        ),
        (
            "void m() { Runnable r = () -> { class L { void n() { int x = 1; } } }; }",
            "java:p.C#m()",
        ),
        (
            "Runnable r = new Runnable() { public void run() { int x = 1; } };",
            "java:p.C",
        ),
        ("enum E { A { void n() { int x = 1; } } }", "java:p.C$E"),
    ] {
        let before = hashes(&format!("package p; class C {{ {body} }}"));
        let after = hashes(&format!(
            "package p; class C {{ {} }}",
            body.replace("x = 1", "x = 2")
        ));
        let changed: Vec<&str> = before
            .iter()
            .zip(&after)
            .filter(|(b, a)| b.1 != a.1)
            .map(|(b, _)| b.0.as_str())
            .collect();
        assert_eq!(changed, [changed_id], "{body}");
    }

    // The same for a lambda with plain statements.
    let lambda_a = hashes("package p; class C { void m() { Runnable r = () -> { int x = 1; }; } }");
    let lambda_b = hashes("package p; class C { void m() { Runnable r = () -> { int x = 2; }; } }");
    assert_ne!(lambda_a, lambda_b);
    assert_eq!(lambda_a[0], lambda_b[0], "the class itself does not change");
}
