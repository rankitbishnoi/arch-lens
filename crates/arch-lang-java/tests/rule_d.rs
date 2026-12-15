//! Rule D: how parameter types are written in method and constructor IDs.
//!
//! The overload set and the rewrite groups follow page 03's description of the tree-sitter
//! spike. The spike's own sample was not kept, so they are rebuilt here by hand; the overloads
//! are also compiled by javac in `javac_names.rs`, which shows they are legal Java.

mod support;

use std::collections::BTreeSet;

use support::{edges, extract, ids, ids_under};

fn edge(path: &str) -> String {
    std::fs::read_to_string(edges().join(path)).expect("read an edge file")
}

/// The callable ids under `prefix` (a type id followed by `#`), prefix removed, sorted.
fn members(source: &str, prefix: &str) -> BTreeSet<String> {
    ids_under(source, prefix)
        .into_iter()
        .filter(|id| !id.contains('#') && id.contains('('))
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn each_rule_d_component() {
    // Imports, wildcard, java.lang and same-package imports, generics, every type variable in
    // scope, intersections, arrays, receiver, annotations, comments.
    let got = members(&edge("p/Names.java"), "java:p.Names#");
    let want = set(&[
        "member(Box)",
        "typeVar(Number)",
        "selfBound(Comparable)",
        "chain(Number)",
        "unbounded(Object,Object[])",
        "intersection(java.util.List)",
        "imported(java.util.List,java.util.Map.Entry,java.util.Map.Entry)",
        "qualified(java.util.List)",
        "redundant(java.lang.reflect.Method,java.lang.Thread.State,Other)",
        "wildcard(File)",
        "arrays(int[],int[],String[])",
        "receiver(int)",
        "comments(int)",
        "useEntry()",
    ]);
    assert_eq!(got, want);
}

#[test]
fn a_cyclic_bound_erases_to_object() {
    // javac rejects this, but it parses, and the pack must not loop.
    let source = "package p; class C { <A extends B, B extends A> void m(A a, B b) { } }";
    assert_eq!(ids_under(source, "java:p.C#"), ["m(Object,Object)"]);
}

#[test]
fn comments_and_annotations_in_a_bound_are_dropped() {
    for bound in [
        "/* note */ Number",
        "// why\n Number",
        "@Deprecated Number",
        "Number /* after */",
    ] {
        let source = format!("package p; class C {{ <T extends {bound}> void m(T t) {{ }} }}");
        assert_eq!(ids_under(&source, "java:p.C#"), ["m(Number)"], "{bound}");
    }
}

#[test]
fn two_legal_collisions_are_known_limits() {
    // Rule D cannot tell these apart from one file. Both pairs compile; the second overload is
    // dropped and the file flagged, never silently merged.
    let inherited = "package p; import java.util.Map.Entry;
        class Sub extends Base { void m(Entry e) { } void m(java.util.Map.Entry<String, String> e) { } }";
    let bound = "package p;
        class C<T extends Foo> { class Foo { } void m(T t) { } void m(Foo f) { } }";
    for (source, prefix, id) in [
        (inherited, "java:p.Sub#", "m(java.util.Map.Entry)"),
        (bound, "java:p.C#", "m(Foo)"),
    ] {
        assert_eq!(ids_under(source, prefix), [id]);
        let problems = extract(source.as_bytes()).problems;
        assert!(
            problems
                .iter()
                .any(|p| p.message.contains("more than once")),
            "{problems:?}"
        );
    }
}

#[test]
fn a_static_import_never_qualifies_a_type() {
    let source = "package p; import static java.util.Map.Entry; class C { void m(Entry e) { } }";
    assert_eq!(ids_under(source, "java:p.C#"), ["m(Entry)"]);
}

#[test]
fn class_type_variables_are_erased_wherever_they_are_used() {
    let source = "package p;
        class Box<T, N extends Number> {
            void put(T t, N n) { }
            Box(N n) { }
            class Inner { void get(N n) { } }
            <M extends N> void narrower(M m) { }
            void local() { class Uses { void see(T t) { } } }
            <K> void method() { class Sees { void k(K k, N n) { } } }
        }";
    let got: BTreeSet<String> = ids_under(source, "java:p.Box")
        .into_iter()
        .filter(|id| id.contains('('))
        .collect();
    assert_eq!(
        got,
        set(&[
            "#<init>(Number)",
            "#local()",
            "#method()",
            "#narrower(Number)",
            "#put(Object,Number)",
            "$1Sees#k(Object,Number)",
            "$1Uses#see(Object)",
            "$Inner#get(Number)",
        ])
    );
}

#[test]
fn in_file_types_shadow_imports_and_the_nearest_declaration_wins() {
    let source = edge("p/Shadow.java");
    let got: BTreeSet<String> = ids_under(&source, "java:p.Shadow")
        .into_iter()
        .filter(|id| id.contains('('))
        .collect();
    assert_eq!(
        got,
        set(&[
            // A member class Entry beats the single-type import of java.util.Map.Entry, so the
            // legal overload pair own/imported keeps two different IDs.
            "#own(Entry)",
            "#imported(java.util.Map.Entry)",
            // A type's member type beats its own type variable (javac: Shadow$T).
            "#memberBeatsVar(T)",
            // A method's own type variable beats the member type.
            "#methodVarBeatsMember(Object)",
            // A qualified name's first segment resolves to the member Map, not an import.
            "#firstSegment(Map.Entry)",
            // A class's bounds see the enclosing scope; the bound is an in-file type.
            "$Bound#b(Bound.Inner)",
            // A record header resolves in the record body: Part is the member type.
            "$Rec#<init>(Comparable,Part)",
            // An inherited member type is not seen lexically and stays as written.
            "$Sub#i(Inherited)",
            "#locals()",
            // A local type is in scope only from its declaration on.
            "$1Early#use(java.util.List)",
            "$1Late#use(List)",
        ])
    );
    assert!(extract(source.as_bytes()).problems.is_empty());
}

#[test]
fn an_inherited_member_type_stays_as_written() {
    // A known limit: the pack does not look into supertypes, however they are written.
    let a = "package p; class Sub extends Base { void i(Inherited x) { } }";
    let b = "package p;\nclass Sub extends p.Base {\n  void i(Inherited  x) {}\n}";
    assert_eq!(ids(a), ids(b));
    assert_eq!(ids_under(a, "java:p.Sub#"), ["i(Inherited)"]);
}

#[test]
fn page_03_overloads_get_distinct_ids() {
    let got = ids_under(&edge("p/Overloads.java"), "java:p.Overloads#");
    let distinct: BTreeSet<&String> = got.iter().collect();
    assert_eq!(got.len(), 16, "{got:#?}");
    assert_eq!(distinct.len(), 16, "{got:#?}");
    assert!(got.contains(&"m(p.a.Foo)".to_owned()) && got.contains(&"m(p.b.Foo)".to_owned()));
    assert!(got.contains(&"m(Number,Number)".to_owned()));
    assert!(got.contains(&"m(java.util.List)".to_owned()));
}

#[test]
fn page_03_rewrites_keep_ids() {
    let groups: [&[&str]; 8] = [
        &[
            "void m(String[] a) { }",
            "void m(String a[]) { }",
            "void m(String... a) { }",
            "void m(String [ ] a) { }",
        ],
        &[
            "void m(List<String> a) { }",
            "void m(java.util.List<String> a) { }",
        ],
        &[
            "void m(String a) { }",
            "void m(final String a) { }",
            "void m(@Deprecated final String a) { }",
        ],
        &["<T> void m(T a) { }", "<U> void m(U a) { }"],
        &[
            "<T, U extends T> void m(U a) { }",
            "<A, B extends A> void m(B a) { }",
        ],
        &["void m(Map.Entry<K, V> a) { }", "void m(Entry<K, V> a) { }"],
        &["void m(int a) { }", "void m(C this, int a) { }"],
        &[
            "void m(int a, String b) { }",
            "void m ( int  a ,/* x */ String\n b ) { }",
        ],
    ];
    for group in groups {
        let rendered: BTreeSet<Vec<String>> = group
            .iter()
            .map(|method| {
                let source = format!(
                    "package p; import java.util.List; import java.util.Map; \
                     import java.util.Map.Entry; class C {{ {method} }}"
                );
                let got = ids_under(&source, "java:p.C#");
                assert_eq!(got.len(), 1, "{method}: {got:?}");
                got
            })
            .collect();
        assert_eq!(rendered.len(), 1, "{group:?} gave {rendered:?}");
    }
}
