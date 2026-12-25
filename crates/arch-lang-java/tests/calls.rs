//! What the Java pack returns for imports and call sites, from one file alone, and which
//! types it marks as having generated members.

mod support;

use arch_core::extract::{FileExtraction, ImportKind, TypeRef};
use support::extract;

/// One call site: caller id, name, receiver, arity, line.
type Site<'a> = (Option<&'a str>, &'a str, Option<&'a str>, u32, u32);

fn sites(x: &FileExtraction) -> Vec<Site<'_>> {
    x.calls
        .iter()
        .map(|c| {
            let caller = c.caller.map(|i| x.definitions[i as usize].id.as_str());
            (
                caller,
                c.name.as_str(),
                c.receiver.as_deref(),
                c.arity,
                c.line,
            )
        })
        .collect()
}

#[test]
fn imports_are_returned_as_written() {
    let x = extract(
        b"package p;\n\
          import static java.util.Objects.requireNonNull;\n\
          import java.util.*;\n\
          import static org.junit.Assert.*;\n\
          import java.lang.String;\n\
          import p.Same;\n\
          class C { }\n",
    );
    let got: Vec<(&str, ImportKind, bool, u32)> = x
        .imports
        .iter()
        .map(|i| {
            assert_eq!(i.binds, None);
            (i.target.as_str(), i.kind, i.wildcard, i.line)
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "java.util.Objects.requireNonNull",
                ImportKind::StaticMember,
                false,
                1
            ),
            ("java.util", ImportKind::Type, true, 2),
            ("org.junit.Assert", ImportKind::StaticMember, true, 3),
            ("java.lang.String", ImportKind::Type, false, 4),
            ("p.Same", ImportKind::Type, false, 5),
        ]
    );
    // An import that did not parse is left out.
    let broken = extract(b"package p;\nimport java.util.;\nimport a.B;\nclass C { }\n");
    let targets: Vec<&str> = broken.imports.iter().map(|i| i.target.as_str()).collect();
    assert_eq!(targets, ["a.B"]);
}

#[test]
fn call_sites_carry_caller_receiver_and_arity() {
    let x = extract(
        b"package p;
class C extends B {
  C() { this(1, /* two */ 2); }
  C(int a, int b) { super(a); }
  void names(Repo repo) {
    helper();
    repo.find(1L);
    this.repo.find(1L, 2);
    Outer.Inner.make();
    Outer.this.run();
    super.run();
    Outer.super.run();
    Outer.super.field.run();
  }
  void others() {
    new Item(3).go();
    first().second();
    list[0].go();
    (repo).go();
    \"text\".length();
  }
}
",
    );
    assert!(!x.is_flagged(), "{:?}", x.problems);
    let (one, two) = (Some("java:p.C#<init>()"), Some("java:p.C#<init>(int,int)"));
    let names = Some("java:p.C#names(Repo)");
    let others = Some("java:p.C#others()");
    assert_eq!(
        sites(&x),
        [
            (one, "<init>", Some("this"), 2, 2),
            (two, "<init>", Some("super"), 1, 3),
            (names, "helper", None, 0, 5),
            (names, "find", Some("repo"), 1, 6),
            (names, "find", Some("this.repo"), 2, 7),
            (names, "make", Some("Outer.Inner"), 0, 8),
            (names, "run", Some("Outer.this"), 0, 9),
            (names, "run", Some("super"), 0, 10),
            (names, "run", Some("Outer.super"), 0, 11),
            (names, "run", Some("Outer.super.field"), 0, 12),
            (others, "go", Some("new Item"), 0, 15),
            (others, "<init>", None, 1, 15),
            (others, "second", None, 0, 16),
            (others, "first", None, 0, 16),
            (others, "go", None, 0, 17),
            (others, "go", None, 0, 18),
            (others, "length", None, 0, 19),
        ]
    );
}

#[test]
fn a_call_belongs_to_the_innermost_definition_around_it() {
    let x = extract(
        b"package p;
class C {
  int f = field();
  static { init(); }
  void m() {
    Runnable r = () -> lambda();
    new Thread() { public void run() { anonymous(); } };
    class L { void n() { local(); } }
    after();
  }
}
enum E { A(constant()) { void x() { body(); } }; E(int i) { } }
",
    );
    assert!(!x.is_flagged(), "{:?}", x.problems);
    let got: Vec<(Option<&str>, &str)> = sites(&x).into_iter().map(|s| (s.0, s.1)).collect();
    let m = Some("java:p.C#m()");
    assert_eq!(
        got,
        [
            (Some("java:p.C"), "field"),
            (Some("java:p.C"), "init"),
            (m, "lambda"),
            (m, "<init>"),
            (m, "anonymous"),
            (Some("java:p.C$1L#n()"), "local"),
            (m, "after"),
            (Some("java:p.E"), "constant"),
            (Some("java:p.E"), "body"),
        ]
    );
}

/// The receiver type and the argument types stored for each call to a method named `m`.
fn types(source: &str) -> Vec<(String, String)> {
    let x = extract(source.as_bytes());
    assert!(!x.is_flagged(), "{source}: {:?}", x.problems);
    let name = |ty: &Option<TypeRef>| match ty {
        Some(ty) => {
            assert!(!ty.resolved);
            ty.name.clone()
        }
        None => "?".to_owned(),
    };
    x.calls
        .iter()
        .filter(|c| c.name == "m")
        .map(|c| {
            assert!(c.arguments.is_empty() || c.arguments.len() == c.arity as usize);
            let arguments: Vec<String> = c.arguments.iter().map(name).collect();
            (name(&c.receiver_type), arguments.join(","))
        })
        .collect()
}

/// The receiver types of the calls to `m` in `body`, inside a method of a class with a few
/// fields.
fn receivers(body: &str) -> Vec<String> {
    let source = format!(
        "package p; import q.Repo; import r.Outer; class C<T extends Repo> {{
           Repo repo; T bound; java.util.List<Repo> list; Repo[] many;
           void f(String repo2, T t, int... n) {{ {body} }} }}"
    );
    types(&source).into_iter().map(|t| t.0).collect()
}

#[test]
fn call_sites_carry_likely_types() {
    for (body, expected) in [
        // No receiver, `this`, `super`.
        (
            "m(); this.m(); super.m(); (this).m();",
            &["this", "this", "super", "this"][..],
        ),
        // In a class that is not a definition they stand for something else.
        (
            "new Object() { Item i; void k() { m(); this.m(); super.m(); this.i.m(); this.repo.m(); } };",
            &["this", "?", "?", "Item", "?"],
        ),
        (
            "Runnable r = () -> { class L { void k() { this.m(); } } };",
            &["?"],
        ),
        // Fields, parameters, locals; a type variable is erased to its bound.
        (
            "repo.m(); this.repo.m(); repo2.m(); t.m(); bound.m(); list.m(); many.m(); n.m();",
            &[
                "q.Repo",
                "q.Repo",
                "String",
                "q.Repo",
                "q.Repo",
                "java.util.List",
                "q.Repo[]",
                "int[]",
            ],
        ),
        (
            "Item a, b[], c[][]; a.m(); b.m(); c.m();",
            &["Item", "Item[]", "Item[][]"],
        ),
        // `var` from what it is given, where that is `new` or a cast.
        (
            "var a = new Item(1); var b = (Repo) x(); var c = x(); var d = \"\"; a.m(); b.m(); c.m(); d.m();",
            &["Item", "q.Repo", "?", "?"],
        ),
        // A nearer variable hides one further out until its scope ends, also one of no type.
        (
            "{ Item repo = null; repo.m(); this.repo.m(); } repo.m();",
            &["Item", "q.Repo", "q.Repo"],
        ),
        (
            "x(repo -> repo.m()); x((repo, a) -> { repo.m(); }); x((Item repo) -> repo.m()); repo.m();",
            &["?", "?", "Item", "q.Repo"],
        ),
        ("repo.m(); Item repo = null; repo.m();", &["q.Repo", "Item"]),
        // Loops, `catch`, resources and patterns.
        (
            "for (Item i : x()) i.m(); for (var i : new Item()) i.m(); for (Repo i = null;;) i.m();",
            &["Item", "?", "q.Repo"],
        ),
        (
            "try (Item i = x(); var j = new Repo()) { i.m(); j.m(); } catch (A | B e) { e.m(); }",
            &["Item", "q.Repo", "A"],
        ),
        (
            "if (x() instanceof Item i && i.m()) { } if (x() instanceof Pair(Item a, var b)) { a.m(); b.m(); }",
            &["Item", "Item", "?"],
        ),
        (
            "switch (x()) { case Item i -> i.m(); case Repo i -> i.m(); default -> { } }",
            &["Item", "q.Repo"],
        ),
        // Expressions that name their type.
        (
            "new Repo().m(); ((Item) x()).m(); \"\".m(); (/* c */ new Item()).m(); new Item() { }.m();",
            &["q.Repo", "Item", "String", "Item", "Item"],
        ),
        // A name that is no variable and starts with a capital is a type.
        (
            "Repo.m(); Outer.Inner.m(); C.this.m(); a.b.Item.m();",
            &["q.Repo", "r.Outer.Inner", "C", "a.b.Item"],
        ),
        // Nothing shows these.
        (
            "other.m(); x().m(); repo.x.m(); repo.Kind.m(); Outer.CONSTANT.m(); Outer.super.m(); this.none.m(); many[0].m(); C.this.repo.m();",
            &["?"; 9],
        ),
    ] {
        assert_eq!(receivers(body), expected, "{body}");
    }
    // Fields written after the method, an enum's, an interface's constants, a record's
    // components.
    for source in [
        "class C { void f() { i.m(); } Item i; }",
        "enum E { A, B; void f() { i.m(); } Item i; }",
        "interface I { Item i = null; default void f() { i.m(); } }",
        "record R(Item i) { void f() { i.m(); } }",
        "class C { Item i; class D { void f() { i.m(); } } }",
    ] {
        assert_eq!(
            types(source),
            [("Item".to_owned(), String::new())],
            "{source}"
        );
    }
}

#[test]
fn call_sites_carry_likely_argument_types() {
    let source = "import q.Repo; class C { void f(Repo r, String[] s) {
        m(r, s, 1, 0x1F, 1L, true, \"\", C.class, new Item(), (long) 1, 'c', null, 1.0, r.x, x(), /* c */ this);
        m(x(), null);
    } }";
    assert_eq!(
        types(source),
        [
            (
                "this".to_owned(),
                "q.Repo,String[],int,int,long,boolean,String,Class,Item,long,?,?,?,?,?,this"
                    .to_owned()
            ),
            // None known: nothing is stored.
            ("this".to_owned(), String::new()),
        ]
    );
}

#[test]
fn types_carry_their_supertypes() {
    let x = extract(
        b"package p; import q.Base; import q.One;
class A<T extends Base> extends Base<T> implements One, /* c */ b.Two<T>, Three { class Three { } }
interface I extends One, Three { }
enum E implements One { X { }; }
record R(int a) implements One { }
class N { class Three { } class M extends Three { } }
class P { }
",
    );
    assert!(!x.is_flagged(), "{:?}", x.problems);
    let supertypes = |label: &str| -> Vec<&str> {
        let d = x.definitions.iter().find(|d| d.label == label);
        let d = d.expect("the type is a definition");
        assert!(d.supertypes.iter().all(|t| !t.resolved));
        d.supertypes.iter().map(|t| t.name.as_str()).collect()
    };
    assert_eq!(supertypes("A"), ["q.Base", "q.One", "b.Two", "Three"]);
    assert_eq!(supertypes("I"), ["q.One", "Three"]);
    assert_eq!(supertypes("E"), ["q.One"]);
    assert_eq!(supertypes("R"), ["q.One"]);
    assert_eq!(supertypes("M"), ["Three"]);
    assert!(supertypes("P").is_empty());
}

/// The ids of the types marked as having generated members.
fn generated(source: &str) -> Vec<String> {
    let x = extract(source.as_bytes());
    assert!(!x.is_flagged(), "{source}: {:?}", x.problems);
    x.definitions
        .iter()
        .filter(|d| d.generated_members)
        .map(|d| d.id.trim_start_matches("java:").to_owned())
        .collect()
}

#[test]
fn a_lombok_annotation_marks_its_type() {
    for (source, expected) in [
        // How the annotation can be written.
        (
            "import lombok.Data; @Data class A { } class B { }",
            &["A"][..],
        ),
        ("@lombok.Data class A { }", &["A"]),
        ("import lombok.Builder; @Builder.Weird class A { }", &["A"]),
        (
            "import lombok.experimental.SuperBuilder; @SuperBuilder(toBuilder = true) class A { }",
            &["A"],
        ),
        (
            "import static lombok.Builder.Default; class A { @Default int x = 1; }",
            &["A"],
        ),
        // Where it can be.
        ("import lombok.Getter; class A { @Getter int x; }", &["A"]),
        (
            "import lombok.Builder; class A { @Builder static A of() { return null; } }",
            &["A"],
        ),
        (
            "import lombok.Builder; class A { @Builder A() { } }",
            &["A"],
        ),
        (
            "import lombok.Builder; class A { static <T> @Builder A of(T t) { return null; } }",
            &["A"],
        ),
        (
            "class A { static <T> @lombok.Builder() A of(T t) { return null; } }",
            &["A"],
        ),
        ("import lombok.With; record A(@With int x) { }", &["A"]),
        ("import lombok.Getter; enum A { @Getter X; }", &["A"]),
        ("import lombok.Getter; enum A { X; @Getter int x; }", &["A"]),
        (
            "import lombok.Data; interface A { } @Data @Deprecated class B { }",
            &["B"],
        ),
        // A type inside is marked with the one around it, a local type too.
        (
            "import lombok.Builder; @Builder class A { static class ABuilder { class C { } } void m() { class L { } } }",
            &["A", "A$ABuilder", "A$1L", "A$ABuilder$C"],
        ),
        // A member type is a member, so it marks the type around it, and through it its
        // siblings.
        (
            "import lombok.Data; class A { @Data static class B { } static class C { } }",
            &["A", "A$B", "A$C"],
        ),
        // Not on a member: a parameter, a local.
        (
            "import lombok.NonNull; class A { void m(@NonNull String s) { @NonNull String t = s; } }",
            &[],
        ),
        // Someone else's annotation of a Lombok name.
        (
            "import org.springframework.beans.factory.annotation.Value; class A { @Value(\"x\") int x; }",
            &[],
        ),
        ("import lombokish.Data; @Data class A { }", &[]),
        ("@Data class A { }", &[]),
    ] {
        assert_eq!(generated(source), expected, "{source}");
    }
}

#[test]
fn an_on_demand_lombok_import_marks_every_annotation_nothing_else_supplies() {
    for (source, expected) in [
        ("import lombok.*; @Data class A { }", &["A"][..]),
        ("import lombok.extern.slf4j.*; @Slf4j class A { }", &["A"]),
        (
            "import static lombok.Builder.*; class A { @Default int x = 1; }",
            &["A"],
        ),
        // Unknown: it may be the package's own, but nothing here says so.
        ("package p; import lombok.*; @Marker class A { }", &["p.A"]),
        (
            "package lombok.eclipse; @Data class A { }",
            &["lombok.eclipse.A"],
        ),
        // `java.lang`, a single import, the file.
        (
            "import lombok.*; class A { @Override public String toString() { return null; } }",
            &[],
        ),
        (
            "import lombok.*; import x.Value; class A { @Value int x; }",
            &[],
        ),
        (
            "package p; import lombok.*; import p.Value; class A { @Value int x; }",
            &[],
        ),
        (
            "import lombok.*; @Value class A { } @interface Value { }",
            &[],
        ),
        (
            "import lombok.*; class A { @Value int x; @interface Value { } }",
            &[],
        ),
        // A static import can bring in a method of that name, so it settles nothing.
        (
            "import lombok.*; import static x.Y.Value; class A { @Value int x; }",
            &["A"],
        ),
        // No annotation at all.
        ("import lombok.*; class A { val x; }", &[]),
    ] {
        assert_eq!(generated(source), expected, "{source}");
    }
}
