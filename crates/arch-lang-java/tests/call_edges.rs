//! Which definition the Java pack links a call to: each rule under "Calls" in the crate docs, on
//! small files. Most cases use a list held in memory, which counts the linker's lookups; the
//! Spring sample's edge lists (`spring_sample_edges.rs`) go through the index.

mod support;

use arch_core::extract::{
    CallLabel, CallSite, Definition, DefinitionKind, FileExtraction, LanguagePack as _, TypeRef,
    Visibility,
};
use arch_lang_java::JavaPack;
use support::list::List;
use support::{indexed, registry};

/// What the pack and core make of each file.
fn files(sources: &[&str]) -> Vec<FileExtraction> {
    sources
        .iter()
        .map(|source| {
            let (_, result) = registry()
                .extract("A.java", source.as_bytes())
                .expect("the Java pack claims .java");
            let x = result.expect("within the limits");
            assert!(!x.is_flagged(), "{source}: {:?}", x.problems);
            x
        })
        .collect()
}

fn bare(id: &str) -> String {
    id.strip_prefix("java:").expect("a Java id").to_owned()
}

/// The edges of `x`'s calls, in order, as `caller -> target`. Every one must be a guess, and a
/// call may have only one.
fn links(list: &mut List, x: &FileExtraction) -> Vec<String> {
    let mut out = Vec::new();
    for linked in list.link(&JavaPack::new(), x) {
        assert!(linked.targets.len() <= 1, "{:?}", linked.targets);
        for target in linked.targets {
            assert_eq!(target.label, CallLabel::Guessed);
            let caller = x.calls[linked.at].caller.expect("a caller") as usize;
            out.push(format!(
                "{} -> {}",
                bare(&x.definitions[caller].id),
                bare(&target.id)
            ));
        }
    }
    out
}

/// The targets of the calls in the first of `sources`, joined to them all.
fn targets(sources: &[&str]) -> Vec<String> {
    let files = files(sources);
    links(&mut List::new(&files), &files[0])
        .into_iter()
        .map(|link| link.split_once(" -> ").expect("a link").1.to_owned())
        .collect()
}

#[test]
fn own_members() {
    assert_eq!(
        targets(&["package p; class C {
            C() { this(1); }
            C(int a) { }
            int f = a();
            int a() { return this.b(2); }
            int b(int x) { return c() + new C(3).a(); }
        }"]),
        [
            "p.C#<init>(int)",
            "p.C#a()",
            "p.C#b(int)",
            "p.C#a()",
            "p.C#<init>(int)"
        ]
    );
}

#[test]
fn a_variables_type_names_the_class() {
    let repo = "package q; public class Repo { public void save() { } public static Repo of() { return null; } }";
    let other = "package p; class Repo { void save() { } }";
    // A field, `this.field`, a parameter that hides it, a local with `var`, the type itself.
    assert_eq!(
        targets(&[
            "package p; import q.Repo; class C {
                Repo r;
                void a() { r.save(); this.r.save(); }
                void b(String r) { r.save(); this.r.save(); }
                void c() { var x = (Repo) null; x.save(); }
                void d() { Repo.of(); q.Repo.of(); }
            }",
            repo,
            other,
        ]),
        [
            "q.Repo#save()",
            "q.Repo#save()",
            "q.Repo#save()",
            "q.Repo#save()",
            "q.Repo#of()",
            "q.Repo#of()",
        ]
    );
    // Without the import it is the one in the package.
    assert_eq!(
        targets(&[
            "package p; class C { void a(Repo r) { r.save(); } }",
            repo,
            other
        ]),
        ["p.Repo#save()"]
    );
}

#[test]
fn inherited_members() {
    let base = "package q; public class Base extends Root { public void m() { } }";
    let root = "package q; class Root { public void r() { } public void m() { } }";
    let caller = "package p; import q.Base; class C extends Base {
        void a(C c) { r(); c.r(); super.m(); this.m(); }
        public void m() { }
    }";
    // The nearest class that declares the method: its own `m`, or for `super` the one above.
    assert_eq!(
        targets(&[caller, base, root]),
        ["q.Root#r()", "q.Root#r()", "q.Base#m()", "p.C#m()"]
    );
    // A supertype outside the list ends the search there, and nothing else is tried.
    let elsewhere = "package p; class Other { public void r() { } }";
    assert_eq!(
        targets(&[caller, base, elsewhere]),
        ["q.Base#m()", "p.C#m()"]
    );
    assert_eq!(targets(&[caller, root, elsewhere]), ["p.C#m()"]);
    // Constructors are not inherited, and `super(..)` is the superclass's own.
    assert_eq!(
        targets(&[
            "class D extends E implements I { D() { super(1); new D(1); } }",
            "class E extends F { E(int a) { } }",
            "class F { F(int a) { } }",
            "interface I { }",
        ]),
        ["E#<init>(int)"]
    );
}

#[test]
fn a_method_with_an_override_links_to_the_receivers_type() {
    let types = [
        "class Base { void m() { } }",
        "class Sub extends Base { @Override void m() { } }",
        "class Last extends Sub { }",
    ];
    for (receiver, target) in [
        ("Base", "Base#m()"),
        ("Sub", "Sub#m()"),
        ("Last", "Sub#m()"),
    ] {
        let caller = format!("class C {{ void a({receiver} x) {{ x.m(); }} }}");
        assert_eq!(targets(&[&caller, types[0], types[1], types[2]]), [target]);
    }
}

#[test]
fn superclass_before_interface() {
    let caller = "class C extends B implements I { void a() { m(); } }";
    let list = [
        caller,
        "class B extends A { }",
        "class A { void m() { } }",
        "interface I { default void m() { } }",
    ];
    assert_eq!(targets(&list), ["A#m()"]);
    assert_eq!(targets(&[caller, list[1], list[3]]), ["I#m()"]);
    // Interfaces in the order written.
    assert_eq!(
        targets(&[
            "interface K extends J, I { default void a() { m(); } }",
            "interface I { void m(); }",
            "interface J { void m(); }",
        ]),
        ["J#m()"]
    );
}

#[test]
fn outer_classes() {
    assert_eq!(
        targets(&["class C {
            void m() { }
            void n() { }
            class In {
                void n() { }
                class Deep { void a() { m(); n(); C.this.n(); } }
            }
            void b() { new Object() { void k() { m(); this.m(); super.m(); } }; }
        }
        class D { void m(int a) { } void a() { m(1); } }"]),
        // `this.m()` in an anonymous class is a call on a type without a name; matched by its
        // name alone, it finds the one method the file could mean.
        [
            "C#m()", "C$In#n()", "C#n()", "C#m()", "C#m()", "C#m()", "D#m(int)"
        ]
    );
}

#[test]
fn a_call_on_this_stays_in_the_class() {
    let source = "import static u.Util.b; class C { void m() { } void b(int a) { }
        class In { void a() { this.m(); this.b(); } } }";
    let util = "package u; public class Util { public static void b() { } }";
    assert!(targets(&[source, util]).is_empty());
}

#[test]
fn static_imports() {
    let util = "package u; public class Util extends Up { public static void a() { } }";
    let up = "package u; public class Up { public static void b() { } }";
    let caller =
        |imports: &str| format!("package p; {imports} class C {{ void m() {{ a(); b(); }} }}");
    let single = caller("import static u.Util.a; import static u.Util.b;");
    assert_eq!(targets(&[&single, util, up]), ["u.Util#a()", "u.Up#b()"]);
    // An on-demand import gives none, and neither does an import of another name.
    assert!(targets(&[&caller("import static u.Util.*;"), util, up]).is_empty());
    assert_eq!(
        targets(&[&caller("import static u.Util.a;"), util, up]),
        ["u.Util#a()"]
    );
    // The class around the call comes first.
    assert_eq!(
        targets(&[
            "package p; import static u.Util.a; class C { void a() { a(); } }",
            util
        ]),
        ["p.C#a()"]
    );
}

#[test]
fn local_and_member_types() {
    let elsewhere = "package p; class Item { void go() { } }";
    // A type declared around the call comes before one of the package, innermost first.
    assert_eq!(
        targets(&[
            "package p; class C {
                class Item { void go() { } class Part { void go() { } } }
                void a(Item i, Item.Part j) { i.go(); j.go(); }
                void b() { class Item { void go() { } } new Item().go(); }
            }
            class D { void c(Item i, C.Item j) { i.go(); j.go(); } }",
            elsewhere,
        ]),
        [
            "p.C$Item#go()",
            "p.C$Item$Part#go()",
            "p.C$1Item#go()",
            "p.Item#go()",
            "p.C$Item#go()",
        ]
    );
    // A class's header does not see the types inside it.
    assert_eq!(
        targets(&[
            "package p; class C extends Item { class Item { void go() { } } void a() { go(); } }",
            elsewhere,
        ]),
        ["p.Item#go()"]
    );
    // An imported member type.
    assert_eq!(
        targets(&[
            "package q; import p.C.Item; class E { void a(Item i) { i.go(); } }",
            "package p; public class C { public static class Item { public void go() { } } }",
        ]),
        ["p.C$Item#go()"]
    );
}

#[test]
fn constructors() {
    assert_eq!(
        targets(&["class C {
            C() { }
            C(String a) { }
            static class In { In(long a) { } }
            record R(int a) { R { } }
            enum E { A(1); E(int a) { } }
            void m() { new C(); new C(\"\"); new In(1L); new C.In(2L) { }; new R(1); }
        }"]),
        [
            "C#<init>()",
            "C#<init>(String)",
            "C$In#<init>(long)",
            "C$In#<init>(long)",
            "C$R#<init>(int)",
        ]
    );
}

#[test]
fn argument_count_then_types_pick_an_overload() {
    let list = "package p; class T {
        void f() { }
        void f(int a) { }
        void f(String a) { }
        void f(String a, java.util.List b) { }
        void f(String a, java.util.Set b) { }
        void f(boolean a, Class b) { }
    }";
    let caller = "package p; import java.util.*; class C {
        void m(T t, String s, java.util.List<String> l) {
            t.f(); t.f(1); t.f(s); t.f(\"\", l); t.f(true, C.class); t.f(0x1F); t.f((String) null);
        }
    }";
    assert_eq!(
        targets(&[caller, list]),
        [
            "p.T#f()",
            "p.T#f(int)",
            "p.T#f(String)",
            "p.T#f(String,java.util.List)",
            "p.T#f(boolean,Class)",
            "p.T#f(int)",
            "p.T#f(String)",
        ]
    );
    // The count alone is enough when one method takes that many, whatever the types.
    assert_eq!(
        targets(&["class C { void f(long a) { } void m(String s) { f(s); } }"]),
        ["C#f(long)"]
    );
}

#[test]
fn several_left_give_no_edge() {
    let source = "class C {
        void f(int a, String b) { }
        void f(long a, String b) { }
        void m(short s) { f(s, \"\"); f(g(), \"\"); f(1, null); }
        void f(int a) { }
    }";
    // Only the last can be told: its first argument is an int.
    assert_eq!(targets(&[source]), ["C#f(int,String)"]);
    // Several in a subclass hide one that would fit further up.
    assert!(
        targets(&[
            "class C extends B { void f(int a) { } void f(long a) { } void m() { f(g()); } }",
            "class B { void f(Object a) { } }",
        ])
        .is_empty()
    );
}

#[test]
fn varargs_only_when_nothing_else_fits() {
    // An array at the end may be varargs: with as many parameters as arguments it is still no
    // better than a shorter one, and the types decide.
    assert_eq!(
        targets(&[
            "class C { void m(Msg m, Locale l, Object x) {
                m.of(\"\", x, x); m.of(l, \"\", x); m.of(\"\", new Object[] { });
            } }",
            "class Msg {
                String of(String a, Object... b) { return a; }
                String of(Locale l, String a, Object... b) { return a; }
                Msg(Object... a) { }
            }",
        ]),
        [
            "Msg#of(String,Object[])",
            "Msg#of(Locale,String,Object[])",
            "Msg#of(String,Object[])",
        ]
    );
    let source = "class C {
        void f(String a) { }
        void f(String... a) { }
        void g(int a, String... b) { }
        void h(int a, int b) { }
        void h(int... a) { }
        void m(Object o) { f(o); f(\"\"); f(); f(o, o); g(1); g(1, o, o); g(); h(x(), x()); }
    }";
    // `f(o)` fits both by its count, and nothing tells them apart.
    assert_eq!(
        targets(&[source]),
        [
            "C#f(String)",
            "C#f(String[])",
            "C#f(String[])",
            "C#g(int,String[])",
            "C#g(int,String[])",
            "C#h(int,int)",
        ]
    );
}

#[test]
fn a_name_alone_needs_one_method_of_a_known_class() {
    let call = |import: &str| format!("package p; {import} class C {{ void m() {{ x().go(); }} }}");
    let away = "package q; public class T { public void go() { } }";
    let near = "package p; class U { static class In { void go() { } } }";
    assert_eq!(targets(&[&call("import q.T;"), away]), ["q.T#go()"]);
    assert_eq!(
        targets(&[&call("import static q.T.k;"), away]),
        ["q.T#go()"]
    );
    assert_eq!(targets(&[&call(""), near]), ["p.U$In#go()"]);
    assert_eq!(
        targets(&[&call("import static q.T.*;"), away]),
        ["q.T#go()"]
    );
    let inside = "package q; public class T { public static class In { public void go() { } } }";
    assert_eq!(targets(&[&call("import q.T;"), inside]), ["q.T$In#go()"]);
    // Of several, the argument's type picks one.
    assert_eq!(
        targets(&[
            "class C { void m(User[] u, User v) { u[0].save(v); } }",
            "class User { void save(User u) { } } class Order { void save(Order o) { } }",
        ]),
        ["User#save(User)"]
    );
    // Neither imported nor in the package.
    assert!(targets(&[&call(""), away]).is_empty());
    assert!(targets(&[&call("import q.*;"), away]).is_empty());
    // Two methods, whichever class the file knows; one with another count does not matter.
    assert!(targets(&[&call("import q.T;"), away, near]).is_empty());
    let other = "package p; class U { void go(int a) { } }";
    assert_eq!(targets(&[&call("import q.T;"), away, other]), ["q.T#go()"]);
    // 63 definitions of the name are looked at, 64 are too many.
    let crowd = |n: usize| -> String {
        let methods: String = (1..n)
            .map(|i| format!("void go({}) {{ }} ", vec!["int a"; i].join(",")))
            .collect();
        format!("package z; class Z {{ {methods} }}")
    };
    let call = call("import q.T;");
    assert_eq!(targets(&[&call, away, &crowd(63)]), ["q.T#go()"]);
    assert!(targets(&[&call, away, &crowd(64)]).is_empty());
}

#[test]
fn an_interface_receiver_links_to_the_interface_method() {
    assert_eq!(
        targets(&[
            "class C { void m(Repo r) { r.save(); } }",
            "interface Repo { void save(); }",
            "class Stored implements Repo { public void save() { } }",
        ]),
        ["Repo#save()"]
    );
}

#[test]
fn calls_out_of_the_list_give_no_edge() {
    let elsewhere =
        "package p; class Mine { void add() { } int a() { return 1; } void println() { } }";
    let source = "package p; import java.util.List; class C {
        record R(int a) { }
        void m(List<String> l, R r, String[] s, Missing x) {
            l.add(); r.a(); new C(); new R(1); s.add(); x.add(); String.add(); \"\".add();
            System.out.println(1); add(); this.add(); super.add();
        }
    }";
    assert!(
        targets(&[source, elsewhere]).is_empty(),
        "{:?}",
        targets(&[source, elsewhere])
    );
}

#[test]
fn indexing_order_does_not_change_the_edges() {
    // One id in two files, as in two modules, with different supertypes: neither is followed.
    let sources = [
        "package p; class C { void m(T t) { t.a(); t.b(); t.own(); } }",
        "package p; class T extends A { void own() { } }",
        "package p; class T extends B { void own() { } }",
        "package p; class A { void a() { } }",
        "package p; class B { void b() { } }",
    ];
    let own = |method: &str| vec![format!("p.C#m(T) -> p.T#{method}")];
    let mut found = Vec::new();
    for order in [[0, 1, 2, 3, 4], [4, 3, 2, 1, 0]] {
        let files = files(&order.map(|i| sources[i]));
        let caller = &files[order.iter().position(|i| *i == 0).expect("the caller")];
        found.push(links(&mut List::new(&files), caller));
    }
    assert_eq!(found, [own("own()"), own("own()")]);
    // The same supertypes are followed, and a file's own type is taken from the file.
    assert_eq!(
        targets(&[sources[0], sources[1], sources[1], sources[3]]),
        ["p.A#a()", "p.T#own()"]
    );
    let within = "package p; class T extends A { void own() { a(); b(); ((p.T) this).a(); } }";
    assert_eq!(
        targets(&[within, sources[2], sources[3], sources[4]]),
        ["p.A#a()", "p.A#a()"]
    );

    // The calls of a file in either order.
    let files = files(&[
        "package p; import q.X; class C extends D { void m(X x, T t) {
            a(); x.a(); t.a(); go().a(); new T().own(); this.a(); super.a(); X.a(); T.a();
            class L { void a() { } } new L().a();
        } }",
        "package q; public class X { public void a() { } }",
        "package p; class D { void a() { } }",
        sources[1],
        sources[3],
    ]);
    let forwards = links(&mut List::new(&files), &files[0]);
    assert_eq!(forwards.len(), 9, "{forwards:?}");
    let mut turned = files[0].clone();
    turned.calls.reverse();
    let mut backwards = links(&mut List::new(&files), &turned);
    backwards.reverse();
    assert_eq!(forwards, backwards);
}

// ------------------------------------------------------------------ cost

fn repeat(n: usize, unit: impl Fn(usize) -> String) -> String {
    (0..n).map(unit).collect()
}

/// Joins the calls of the first file; gives the edges, the lookups and the bytes counted.
fn cost(sources: &[&str]) -> (usize, usize, usize) {
    let files = files(sources);
    let mut list = List::new(&files);
    let edges = links(&mut list, &files[0]).len();
    (edges, list.lookups, list.spent)
}

#[test]
fn a_long_chain_of_supertypes_stops() {
    let chain = |n: usize| {
        let types = repeat(n, |i| format!("class S{i} extends S{} {{ }} ", i + 1));
        format!("{types} class S{n} {{ void m() {{ }} }}")
    };
    let caller = "class C { void a(S0 s) { s.m(); } }";
    // 64 types are looked at, the receiver's own among them.
    assert_eq!(cost(&[caller, &chain(63)]).0, 1);
    let (edges, lookups, _) = cost(&[caller, &chain(64)]);
    assert_eq!(edges, 0);
    // Each is found once, and asked once for the method. Finding the 65th is the last lookup.
    assert_eq!(lookups, 2 * 64 + 1);
    // A type is looked at once however often it is a supertype.
    let caller = "class C { void a(S s) { s.m(); } }";
    let (_, lookups, _) = cost(&[
        caller,
        &format!("interface S extends {} {{ }}", vec!["T"; 60].join(",")),
        "interface T extends S { }",
    ]);
    assert_eq!(lookups, 2 * 2);
    // Of 70 supertypes that are not in the list, the first 64 are looked for, whether the
    // file declares the type or another one does.
    let names: Vec<String> = (0..70).map(|i| format!("I{i}")).collect();
    let wide = format!("interface S extends {} {{ }}", names.join(","));
    assert_eq!(cost(&[&format!("{caller} {wide}")]).1, 1 + 64);
    assert_eq!(cost(&[caller, &wide]).1, 2 + 64);
}

#[test]
fn a_type_is_looked_up_once() {
    let caller = |n: usize| format!("class C {{ void a(T t) {{ {} }} }}", "t.m();".repeat(n));
    let types = "class T extends B { } class B { void m() { } }";
    // Each call asks both types for the method, which core answers from memory. The types
    // themselves are found by the first call alone.
    let (one, many) = (cost(&[&caller(1), types]), cost(&[&caller(101), types]));
    assert_eq!((one.0, one.1), (1, 4));
    assert_eq!((many.0, many.1), (101, 4 + 2 * 100));
    // Finding them again is counted: `T` where the call is and around it, and `B` for `T`.
    assert!(many.2 - one.2 >= 100 * 5 * 32, "{} {}", one.2, many.2);
}

#[test]
fn static_imports_are_looked_up_by_name() {
    let caller = |imports: &str| {
        format!(
            "{imports} class C {{ void a() {{ {} }} }}",
            "m();".repeat(100)
        )
    };
    let few = cost(&[&caller("import static p.T.m;")]);
    let others = repeat(4_000, |i| format!("import static p.C{i}.n{i};"));
    assert_eq!(
        cost(&[&caller(&format!("{others} import static p.T.m;"))]),
        few
    );
    // Of one name, eight are tried.
    let same = repeat(4_000, |i| format!("import static p.C{i}.m;"));
    let (_, lookups, _) = cost(&[&caller(&same)]);
    assert_eq!(lookups, 100 + 8);
}

#[test]
fn a_type_named_from_many_packages_is_kept_once() {
    // One big type, extended by one in each of 20 packages; each names it on its own.
    let big = "package z; public interface Big { }".to_owned();
    let users = (0..20).map(|i| format!("package p{i}; public interface T extends z.Big {{ }}"));
    let calls = repeat(20, |i| format!("((p{i}.T) null).m();"));
    let mut sources = vec![format!("class C {{ void a() {{ {calls} }} }}"), big];
    sources.extend(users);
    let sources: Vec<&str> = sources.iter().map(String::as_str).collect();
    // Each T is found once, Big once in all, and both are asked for the method.
    assert_eq!(cost(&sources).1, 20 + 1 + 2 * 20);
}

#[test]
fn every_step_outwards_is_counted() {
    let nest = |n: usize, inside: &str| {
        let classes = repeat(n, |i| format!("class N{i} {{ "));
        format!("{classes} void a(Q q) {{ {inside} }} {}", "}".repeat(n))
    };
    let spent = |n: usize, inside: &str| cost(&[&nest(n, inside)]).2;
    for call in ["q.m();", "m();"] {
        let (near, far) = (spent(1, call), spent(201, call));
        assert!(far - near >= 200 * 32, "{call}: {near} {far}");
    }
    // An answer that is kept counts more than one that was kept before.
    let one = spent(1, "q.m();");
    let two = spent(1, "q.m(); q.m();");
    // The id, `java:Q`, and the entry are written for the first call only.
    assert_eq!(one - (two - one), "java:Q".len() + "Q".len() + 32);
}

#[test]
fn a_long_package_is_not_copied_per_supertype() {
    let package = "p".repeat(15_000);
    let source = |calls: usize| {
        let names: Vec<String> = (0..60).map(|i| format!("I{i}")).collect();
        [
            format!(
                "package {package}; class C {{ void a(S s) {{ {} }} }}",
                "s.m();".repeat(calls)
            ),
            format!(
                "package {package}; interface S extends {} {{ }}",
                names.join(",")
            ),
        ]
    };
    let spent = |calls: usize| {
        let [caller, types] = source(calls);
        cost(&[&caller, &types]).2
    };
    // The first call writes the 61 ids, each with the package. No later one writes any.
    let (one, two) = (spent(1), spent(2));
    assert!((61 * 15_000..63 * 15_000).contains(&one), "{one}");
    assert!(two - one < 15_000, "{}", two - one);
}

#[test]
fn overloads_and_arguments_are_counted() {
    let arguments = vec!["1"; 5_000].join(",");
    let caller = format!("class C extends B {{ void a() {{ m({arguments}); }} }}");
    // Two types are asked for the method, and what each has is compared with every argument.
    let (_, _, spent) = cost(&[&caller, "class B { }"]);
    assert!((10_000..11_000).contains(&spent), "{spent}");
}

#[test]
fn ids_too_long_to_exist_are_not_built() {
    let caller = |name: &str| format!("class C {{ void a() {{ new {name}(); }} }}");
    // `java:` and the name come to the limit of 16 KiB, or to one byte more.
    let fits = "T".repeat((16 << 10) - 5);
    assert_eq!(cost(&[&caller(&fits)]).1, 1);
    assert_eq!(cost(&[&caller(&format!("{fits}T"))]).1, 0);
}

/// A definition as only a crafted index could hold it.
fn crafted(id: &str, parent: Option<&str>) -> Definition {
    let d = Definition::new(
        id,
        DefinitionKind::Type,
        "class",
        "X",
        0..1,
        "",
        Visibility::Public,
    );
    match parent {
        Some(parent) => d.with_parent(parent),
        None => d,
    }
}

#[test]
fn a_definition_inside_itself_ends_the_walk() {
    let mut x = FileExtraction::new();
    // One id twice, each inside the other, and one inside a later one.
    x.definitions = vec![
        crafted("java:X", Some("java:X")),
        crafted("java:X", Some("java:X")),
        crafted("java:Y", Some("java:Z")),
        crafted("java:Z", Some("java:Y")),
    ];
    for caller in 0..4 {
        let on = |ty: &str| {
            CallSite::new("m", 0, 0)
                .with_caller(caller)
                .with_receiver_type(TypeRef::unresolved(ty))
        };
        x.calls.extend([
            on("this"),
            on("Missing"),
            on("super").with_receiver("super"),
        ]);
    }
    let mut list = List::new([&x]);
    assert!(links(&mut list, &x).is_empty());
    assert!(list.spent < 10_000, "{}", list.spent);
}

#[test]
fn a_join_past_cores_limits_says_so() {
    // Every call climbs 60 types: past core's limit on answers the join stops, and says so.
    let chain = repeat(60, |i| format!("class S{i} extends S{} {{ }} ", i + 1));
    let calls = repeat(40_000, |i| format!("s.m{}();", i % 400));
    let files = [
        (
            "C.java".to_owned(),
            format!("class C {{ void a(S0 s) {{ {calls} }} }}"),
        ),
        ("S.java".to_owned(), chain),
    ];
    let (mut index, list) = indexed("edges-truncated", &files, Default::default());
    let edges = index
        .call_edges(&registry(), &list, "C.java")
        .expect("join")
        .expect("the list holds the path");
    assert!(edges.truncated && edges.edges.is_empty() && !edges.unlinked);
    assert!(
        JavaPack::new()
            .call_linker(&FileExtraction::new())
            .is_some()
    );
}
