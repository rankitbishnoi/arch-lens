//! Renames in Java, with the pack's real ids and body hashes: a class renamed with its file, one
//! moved to another package, a method moved between classes, and what must not pair.

mod support;

use std::path::Path;

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::Index;
use arch_core::query::{Query, QueryCache};
use arch_lang_java::JavaPack;
use support::{git, scratch};

fn commit(dir: &Path, files: &[(&str, &str)]) {
    let src = dir.join("src");
    if src.exists() {
        std::fs::remove_dir_all(&src).unwrap();
    }
    for (path, text) in files {
        let full = src.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    git(dir, &["add", "-A"]);
    let who = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.com",
    ];
    git(dir, &[&who[..], &["commit", "-q", "-m", "files"]].concat());
}

/// `<change> <id>`, with `<old id> => <new id> by <link>` and the changed fields for a rename.
/// The `java:` prefix is left out.
fn diff(name: &str, base: &[(&str, &str)], compare: &[(&str, &str)]) -> Vec<String> {
    let dir = scratch(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    commit(&dir, base);
    git(&dir, &["branch", "base"]);
    commit(&dir, compare);
    let mut registry = PackRegistry::new();
    registry.register(Box::new(JavaPack::new())).unwrap();
    let handle = GitReader::open_isolated(&dir).unwrap().handle();
    let mut index = Index::open(scratch(&format!("{name}-index"))).unwrap();
    let [base, compare] = ["base", "main"].map(|b| Source::Ref(b.to_owned()));
    for source in [&base, &compare] {
        index
            .index_source(&handle, source, &PathFilter::all(), &registry)
            .unwrap();
    }
    let mut cache = QueryCache::new();
    let d = Query::new(&mut index, &handle, &mut cache)
        .diff(&compare, &base)
        .unwrap();
    for f in &d.files {
        assert!(f.base.is_none() && f.compare.is_none(), "{f:?}");
    }
    let mut out: Vec<String> = d
        .nodes
        .iter()
        .map(|n| {
            let id = |s: &Option<arch_core::query::NodeSide>| {
                s.as_ref()
                    .map(|s| s.id.strip_prefix("java:").unwrap().to_owned())
            };
            let ids = match (id(&n.base), id(&n.compare)) {
                (Some(b), Some(c)) if b != c => format!("{b} => {c}"),
                (b, c) => c.or(b).unwrap(),
            };
            let mut line = format!("{:?} {ids}", n.change);
            if let Some(link) = n.linked_by {
                line.push_str(&format!(" by {link:?}"));
            }
            for f in &n.fields {
                line.push_str(&format!(" {f:?}"));
            }
            line
        })
        .collect();
    out.sort();
    out
}

const ORDER: &str = "package p;\npublic class Order {\n  private final long id;\n  \
    public Order(long id) { this.id = id; }\n  public long getId() { return id; }\n  \
    public Order copy() { return new Order(id); }\n  boolean same(Order o) { return o.id == id; }\n  \
    static class Line { int n; int count() { return n; } }\n}\n";

#[test]
fn a_renamed_class_takes_its_members_along() {
    let purchase = ORDER.replace("Order", "Purchase");
    assert_eq!(
        diff(
            "rename-class",
            &[("p/Order.java", ORDER)],
            &[("p/Purchase.java", &purchase)],
        ),
        [
            "Renamed p.Order => p.Purchase by Members",
            "Renamed p.Order#<init>(long) => p.Purchase#<init>(long) by Parent",
            // Its body names the class, and so does its signature, beside its own name.
            "Renamed p.Order#copy() => p.Purchase#copy() by Parent Signature Body",
            "Renamed p.Order#getId() => p.Purchase#getId() by Parent",
            "Renamed p.Order#same(Order) => p.Purchase#same(Purchase) by Parent Signature",
            "Renamed p.Order$Line => p.Purchase$Line by Parent",
            "Renamed p.Order$Line#count() => p.Purchase$Line#count() by Parent",
        ]
    );
}

#[test]
fn a_class_moved_to_another_package_is_renamed() {
    let moved = ORDER.replace("package p;", "package q;");
    let got = diff(
        "rename-package",
        &[("p/Order.java", ORDER)],
        &[("q/Order.java", &moved)],
    );
    assert_eq!(got.len(), 7);
    assert_eq!(got[0], "Renamed p.Order => q.Order by Members");
    assert!(
        got[1..].iter().all(|l| l.ends_with(" by Parent")),
        "{got:?}"
    );
}

/// A signature holds annotations, whose text can be the definition's name. When that changes with
/// the name, it is more than a name, and the pair says so.
#[test]
fn a_rename_never_hides_a_changed_annotation() {
    // The class, and in it a method whose annotation has the class's name.
    let role = |n: &str| {
        format!(
            "package p;\n@PreAuthorize(\"hasRole('{n}')\")\nclass {n} {{\n  void keep() {{ int k = 1; }}\n  \
             @RolesAllowed(\"{n}\") void wipe(String s) {{ s.trim(); }}\n}}\n"
        )
    };
    assert_eq!(
        diff(
            "rename-guarded-class",
            &[("p/Admin.java", &role("Admin"))],
            &[("p/User.java", &role("User"))],
        ),
        [
            "Renamed p.Admin => p.User by Members Signature",
            "Renamed p.Admin#keep() => p.User#keep() by Parent",
            "Renamed p.Admin#wipe(String) => p.User#wipe(String) by Parent Signature",
        ]
    );
    let extends = |n: &str| {
        format!(
            "package p;\nclass {n} extends safe.{n} {{\n  void keep(safe.{n} f) {{ int k = 1; }}\n}}\n"
        )
    };
    let got = diff(
        "rename-guarded-super",
        &[("p/Filter.java", &extends("Filter"))],
        &[("p/Pass.java", &extends("Pass"))],
    );
    assert!(
        got[0].ends_with("Signature") && got[1].ends_with("Signature"),
        "{got:?}"
    );
    let method = |n: &str| {
        format!(
            "package p;\nclass A {{\n  @RolesAllowed(\"{n}\") void {n}() {{ int k = 1; }}\n}}\n"
        )
    };
    assert_eq!(
        diff(
            "rename-guarded-method",
            &[("p/A.java", &method("admin"))],
            &[("p/A.java", &method("guest"))],
        ),
        ["Renamed p.A#admin() => p.A#guest() by Parent Signature"]
    );
}

/// A parameter type written the same can be another type by its import. The ids differ in it, and
/// nothing else does, so the pair has to say that this is not a mere name.
#[test]
fn a_rename_says_when_an_import_changed_a_parameter_type() {
    let of = |from: &str| {
        format!(
            "package p;\nimport {from}.Token;\nclass K {{\n  \
             boolean ok(Token t) {{ return t.valid(); }}\n}}\n"
        )
    };
    assert_eq!(
        diff(
            "rename-import",
            &[("p/K.java", &of("safe"))],
            &[("p/K.java", &of("other"))],
        ),
        ["Renamed p.K#ok(safe.Token) => p.K#ok(other.Token) by Parent Signature"]
    );
}

/// A constructor and a setter have the same body, and are not each other.
#[test]
fn a_constructor_is_not_a_renamed_method() {
    let of = |member: &str| {
        format!("package p;\nclass A {{\n  int x;\n  {member} {{ this.x = x; }}\n}}\n")
    };
    assert_eq!(
        diff(
            "rename-constructor",
            &[("p/A.java", &of("A(int x)"))],
            &[("p/A.java", &of("void setX(int x)"))],
        ),
        ["Added p.A#setX(int)", "Removed p.A#<init>(int)"]
    );
}

/// Two exceptions, or two repositories, each with one trivial member: what they extend tells
/// them apart.
#[test]
fn small_types_that_extend_other_types_are_not_renamed() {
    for (name, old, new) in [
        (
            "exception",
            "class NoOrder extends NotFound { NoOrder(String m) { super(m); } }",
            "class NoPayment extends IllegalState { NoPayment(String m) { super(m); } }",
        ),
        (
            "repository",
            "interface Orders extends Repo<Order> { int count(); }",
            "interface Users extends Repo<User> { int count(); }",
        ),
    ] {
        let of = |text: &str| format!("package p;\n{text}\n");
        let got = diff(
            &format!("rename-small-{name}"),
            &[("p/Old.java", &of(old))],
            &[("p/New.java", &of(new))],
        );
        assert_eq!(got.len(), 4, "{got:?}");
        assert!(!got.iter().any(|l| l.contains("Renamed")), "{got:?}");
    }
}

/// A class is renamed while another of its old name comes elsewhere, with the same constructor
/// but another parent class. Either could be the old one, so neither is.
#[test]
fn a_namesake_that_extends_another_type_does_not_win() {
    let of = |package: &str, name: &str, parent: &str| {
        format!(
            "package {package};\nclass {name} extends {parent} {{\n  \
             {name}(String m) {{ super(m); }}\n}}\n"
        )
    };
    let got = diff(
        "rename-namesake",
        &[("p/NotFound.java", &of("p", "NotFound", "ApiException"))],
        &[
            ("p/Missing.java", &of("p", "Missing", "ApiException")),
            ("q/NotFound.java", &of("q", "NotFound", "IllegalState")),
        ],
    );
    assert_eq!(got.len(), 6, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("Renamed")), "{got:?}");
}

/// `Order` goes and `Customer` comes, with the same field and the same getter for it. Neither
/// is the other.
#[test]
fn getters_of_unrelated_classes_do_not_pair() {
    let customer = "package p;\npublic class Customer {\n  private final long id;\n  \
        public Customer(long id) { this.id = id; }\n  public long getId() { return id; }\n  \
        public String email() { return \"\"; }\n}\n";
    let got = diff(
        "rename-getters",
        &[("p/Order.java", ORDER)],
        &[("p/Customer.java", customer)],
    );
    assert_eq!(got.len(), 7 + 4, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("Renamed")), "{got:?}");
}

/// Two implementations of one interface: no fields, the same members, other code.
#[test]
fn another_implementation_is_not_a_rename() {
    let handler = |name: &str, body: &str| {
        format!(
            "package p;\nclass {name} implements Handler {{\n  {name}() {{ }}\n  \
             public void handle(Event e) {{ {body} }}\n}}\n"
        )
    };
    let got = diff(
        "rename-handlers",
        &[("p/Create.java", &handler("Create", "e.create();"))],
        &[("p/Delete.java", &handler("Delete", "e.delete();"))],
    );
    assert_eq!(got.len(), 6, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("Renamed")), "{got:?}");
}

/// A record's fields are in its header, not in its body: with no methods, the header must agree.
#[test]
fn a_record_moves_with_its_header_only() {
    let record = |package: &str, field: &str| {
        format!("package {package};\nrecord Id({field} value) {{ }}\n")
    };
    let long = record("p", "long");
    for (name, field, want) in [
        (
            "rename-record",
            "long",
            &["Renamed p.Id => q.Id by Name"][..],
        ),
        (
            "rename-other-record",
            "String",
            &["Added q.Id", "Removed p.Id"],
        ),
    ] {
        let got = diff(
            name,
            &[("p/Id.java", &long)],
            &[("q/Id.java", &record("q", field))],
        );
        assert_eq!(got, want);
    }
}

#[test]
fn a_method_moved_or_renamed_between_classes_that_stay() {
    let class = |name: &str, more: &str| {
        format!(
            "package p;\nclass {name} {{\n  int n = 1;\n  int kept{name}() {{ return n; }}\n{more}}}\n"
        )
    };
    let trim = "  String trim(String s) { return s == null ? null : s.trim(); }\n";
    let strip = trim.replace("trim(String", "strip(String");
    let moved = diff(
        "rename-move-method",
        &[
            ("p/A.java", &class("A", trim)),
            ("p/B.java", &class("B", "")),
        ],
        &[
            ("p/A.java", &class("A", "")),
            ("p/B.java", &class("B", trim)),
        ],
    );
    assert_eq!(
        moved,
        ["Renamed p.A#trim(String) => p.B#trim(String) by Name"]
    );
    let renamed = diff(
        "rename-method",
        &[("p/A.java", &class("A", trim))],
        &[("p/A.java", &class("A", &strip))],
    );
    assert_eq!(
        renamed,
        ["Renamed p.A#trim(String) => p.A#strip(String) by Parent"]
    );
    // Both at once is more than one shared body can prove.
    let both = diff(
        "rename-move-and-rename",
        &[
            ("p/A.java", &class("A", trim)),
            ("p/B.java", &class("B", "")),
        ],
        &[
            ("p/A.java", &class("A", "")),
            ("p/B.java", &class("B", &strip)),
        ],
    );
    assert_eq!(
        both,
        ["Added p.B#strip(String)", "Removed p.A#trim(String)"]
    );
}
