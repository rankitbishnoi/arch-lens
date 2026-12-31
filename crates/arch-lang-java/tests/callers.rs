//! The callers the index finds equal every file's call edges turned round, and the rule under
//! "What a change affects" in the crate docs names every unchanged file whose edges changed: on
//! the Spring sample, on cases that broke a draft of either, and on random small lists.
//!
//! By hand, on more random lists or on a real repository:
//! `CALLERS_SEEDS=2000 cargo test -p arch-lang-java --locked --release --test callers random`
//! `CALLERS_REPO=<dir> cargo test -p arch-lang-java --locked --release --test callers of_a_repository -- --ignored --nocapture`
//! `CALLERS_REPO=<dir> cargo test -p arch-lang-java --locked --release --test callers timed -- --ignored --nocapture`

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use arch_core::extract::{Definition, DefinitionKind, LanguagePack as _, PackRegistry};
use arch_core::git_reader::{GitReader, PathFilter, ReaderHandle, Source};
use arch_core::index::{CallEdge, CallLabel, Index, IndexOptions, StoredOutcome};
use arch_lang_java::JavaPack;
use support::{build_history, git, registry, scratch};

/// The files of one list: path to text.
type Files = BTreeMap<String, String>;

/// Lists in one index, each a branch `b<n>`.
struct Lists {
    index: Index,
    registry: PackRegistry,
    handle: ReaderHandle,
}

fn list(n: usize) -> String {
    format!("refs/heads/b{n}")
}

/// Writes each of `lists` as a branch and indexes it.
fn lists(name: &str, lists: &[Files], options: IndexOptions) -> Lists {
    let dir = scratch(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "unused"]);
    let mut stream = Vec::new();
    for (n, files) in lists.iter().enumerate() {
        write!(
            stream,
            "commit refs/heads/b{n}\ncommitter F <f@example.com> 1767225600 +0000\ndata 1\nx\n"
        )
        .unwrap();
        for (path, text) in files {
            write!(
                stream,
                "M 100644 inline {path}\ndata {}\n{text}\n",
                text.len()
            )
            .unwrap();
        }
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&stream).unwrap();
    assert!(child.wait().unwrap().success());
    let mut out = opened(&dir, name, options);
    for n in 0..lists.len() {
        out.add(&format!("b{n}"));
    }
    out
}

fn opened(dir: &Path, name: &str, options: IndexOptions) -> Lists {
    Lists {
        index: Index::open_with(scratch(&format!("{name}-index")), options).unwrap(),
        registry: registry(),
        handle: GitReader::open_isolated(dir).unwrap().handle(),
    }
}

/// A caller: its path, its id, and the label and lines of its calls.
type From = (String, String, CallLabel, Vec<u32>, Vec<u32>);

/// Who calls each definition, by its id.
type Turned = BTreeMap<String, Vec<From>>;

impl Lists {
    fn add(&mut self, rev: &str) -> String {
        let source = Source::Ref(rev.to_owned());
        self.index
            .index_source(&self.handle, &source, &PathFilter::all(), &self.registry)
            .unwrap()
            .list
    }

    fn paths(&self, rev: &str) -> Vec<String> {
        let source = Source::Ref(rev.to_owned());
        let files = self.handle.files(&source, &PathFilter::all()).unwrap();
        let paths = files.entries.iter().map(|e| e.path().to_owned());
        paths.filter(|p| p.ends_with(".java")).collect()
    }

    fn edges(&mut self, list: &str, path: &str) -> (Vec<CallEdge>, bool) {
        let found = self.index.call_edges(&self.registry, list, path).unwrap();
        let found = found.expect("the list holds the path");
        (found.edges, found.truncated)
    }

    fn definitions(&mut self, list: &str, path: &str) -> (Vec<Definition>, Option<String>) {
        match self.index.file(list, path).unwrap().map(|f| f.outcome) {
            Some(StoredOutcome::Extracted(x)) => (x.definitions, x.namespace),
            _ => (Vec::new(), None),
        }
    }

    /// Compares [`Index::callers`] of every callable of `list` with every file's edges turned
    /// round. Returns how many edges were compared.
    fn check_callers(&mut self, list: &str, paths: &[String], what: &str) -> usize {
        let mut turned = Turned::new();
        let mut cut = BTreeSet::new();
        let mut callables = BTreeSet::new();
        let mut compared = 0;
        // A stored file at several paths is searched once, and named by the first.
        let mut stored: BTreeMap<String, Vec<&String>> = BTreeMap::new();
        for path in paths {
            let file = self.index.file(list, path).unwrap().expect("stored");
            stored.entry(file.blob.to_string()).or_default().push(path);
        }
        let mut first: BTreeMap<&String, bool> = BTreeMap::new();
        for mut same in stored.into_values() {
            same.sort();
            first.insert(same[0], same.len() > 1);
        }
        for &path in first.keys() {
            for d in self.definitions(list, path).0 {
                if d.kind == DefinitionKind::Callable {
                    callables.insert(d.id);
                }
            }
            let (edges, truncated) = self.edges(list, path);
            if truncated {
                // Fewer calls are joined for one definition, so more can rightly be found.
                cut.insert(path.clone());
            }
            for edge in edges {
                let callers = turned.entry(edge.to.clone()).or_default();
                callers.push((
                    path.clone(),
                    edge.from,
                    edge.label,
                    edge.resolved_lines,
                    edge.guessed_lines,
                ));
            }
        }
        for id in callables {
            let mut found = Vec::new();
            let mut after = None;
            loop {
                let page = self
                    .index
                    .callers(&self.registry, list, &id, after.as_ref())
                    .unwrap()
                    .expect("the list holds the id");
                assert!(!page.list_changed && !page.not_callable, "{what}: {id}");
                if page.too_many_declarations {
                    break;
                }
                for c in page.callers {
                    assert_eq!(
                        first.get(&c.path.to_string()),
                        Some(&c.more_paths),
                        "{what}: {}",
                        c.path
                    );
                    found.push((
                        c.path.to_string(),
                        c.from,
                        c.label,
                        c.resolved_lines,
                        c.guessed_lines,
                    ));
                }
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            let mut wanted = turned.remove(&id).unwrap_or_default();
            found.retain(|caller| !cut.contains(&caller.0));
            wanted.retain(|caller| !cut.contains(&caller.0));
            found.sort();
            wanted.sort();
            assert_eq!(found, wanted, "{what}: the callers of {id}");
            compared += wanted.len();
        }
        assert!(
            turned.is_empty(),
            "{what}: edges to no callable: {turned:?}"
        );
        compared
    }

    /// The labels that the rule in the crate docs gives for a change from list `old` to list
    /// `new`. `contents` has a path of each content that only the one holds, and only the other.
    fn affected_labels(
        &mut self,
        old: &str,
        new: &str,
        contents: [Vec<String>; 2],
    ) -> BTreeSet<String> {
        // 1. The definitions that are not alike on both sides, each with its package.
        let mut sides = [Vec::new(), Vec::new()];
        for ((side, list), paths) in sides.iter_mut().zip([old, new]).zip(contents) {
            for path in paths {
                let (definitions, package) = self.definitions(list, &path);
                for mut d in definitions {
                    d.lines = 0..0;
                    d.body_hash = None;
                    side.push((d, package.clone()));
                }
            }
        }
        let [before, mut after] = sides;
        let mut differ = Vec::new();
        for d in before {
            match after.iter().position(|a| *a == d) {
                Some(at) => drop(after.swap_remove(at)),
                None => differ.push(d.0),
            }
        }
        differ.extend(after.into_iter().map(|(d, _)| d));
        let mut labels: BTreeSet<String> = differ.iter().map(|d| d.label.clone()).collect();

        // 2. The methods of each type among them and of every type above it, on both sides.
        let types = differ.iter().filter(|d| d.kind == DefinitionKind::Type);
        let mut ids: Vec<String> = types.map(|d| d.id.clone()).collect();
        let mut seen: BTreeSet<String> = ids.iter().cloned().collect();
        let mut named = BTreeSet::new();
        while let Some(id) = ids.pop() {
            for list in [old, new] {
                for member in self.index.children(list, &id, usize::MAX).unwrap() {
                    let d = member.definition;
                    if matches!(&*d.pack_kind, "method" | "annotation_element") {
                        labels.insert(d.label);
                    }
                }
                for declared in self.index.symbol_by_id(list, &id, usize::MAX).unwrap() {
                    for above in declared.definition.supertypes {
                        let name = above.name.rsplit('.').next().unwrap().to_owned();
                        if !named.insert(name.clone()) {
                            continue;
                        }
                        for list in [old, new] {
                            let found = self.index.symbol_by_label(list, &name, usize::MAX);
                            for t in found.unwrap() {
                                let d = t.definition;
                                if d.kind == DefinitionKind::Type && seen.insert(d.id.clone()) {
                                    ids.push(d.id);
                                }
                            }
                        }
                    }
                }
            }
        }
        labels
    }

    /// The files of `new` that call something with one of `labels`.
    fn calling(&mut self, new: &str, labels: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for label in labels {
            let mut after = None;
            loop {
                let page = self.index.files_calling(new, label, after.as_ref());
                let page = page.unwrap().expect("the list is stored");
                assert!(!page.list_changed);
                out.extend(page.files.into_iter().map(|f| f.path));
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
        }
        out
    }

    /// Joins every file of both lists, and fails when one that did not change has other edges
    /// and the rule does not name it. Returns how many had other edges, how many the rule named
    /// and how many did not change.
    fn check_affected(&mut self, old: usize, new: usize, all: &[Files]) -> (usize, usize, usize) {
        let (was, is) = (&all[old], &all[new]);
        let paths: BTreeSet<&String> = was.keys().chain(is.keys()).collect();
        let (same, changed): (Vec<&String>, Vec<&String>) =
            paths.into_iter().partition(|p| was.get(*p) == is.get(*p));
        let changed: Vec<String> = changed.into_iter().cloned().collect();
        let (old, new) = (list(old), list(new));
        // A path of each content that only one of the lists holds.
        let only = |here: &Files, there: &Files| -> Vec<String> {
            let there: BTreeSet<&String> = there.values().collect();
            let mut own: BTreeMap<&String, &String> = BTreeMap::new();
            for (path, text) in here.iter().filter(|(_, text)| !there.contains(text)) {
                own.entry(text).or_insert(path);
            }
            own.into_values().cloned().collect()
        };
        let labels = self.affected_labels(&old, &new, [only(was, is), only(is, was)]);
        // A path stands for every path with its content.
        let texts: BTreeSet<&String> = self
            .calling(&new, &labels)
            .iter()
            .map(|path| &is[path])
            .collect();
        let named: BTreeSet<&String> = is
            .iter()
            .filter(|(_, text)| texts.contains(text))
            .map(|(path, _)| path)
            .collect();
        let mut differ = 0;
        for path in &same {
            let (before, after) = (self.edges(&old, path), self.edges(&new, path));
            if before != after {
                differ += 1;
                assert!(
                    named.contains(path),
                    "{path} has other edges, and the rule does not name it\n\
                     changed: {changed:?}\nlabels: {labels:?}\n\
                     before: {before:#?}\nafter: {after:#?}\nold: {was:#?}\nnew: {is:#?}"
                );
            }
        }
        let named = same.iter().filter(|p| named.contains(**p)).count();
        (differ, named, same.len())
    }
}

fn files(of: &[(&str, &str)]) -> Files {
    let own = |(path, text): &(&str, &str)| ((*path).to_owned(), (*text).to_owned());
    of.iter().map(own).collect()
}

/// `before` with some files replaced, added or, with an empty text, taken away.
fn with(before: &Files, change: &[(&str, &str)]) -> Files {
    let mut out = before.clone();
    for (path, text) in change {
        match *text {
            "" => drop(out.remove(*path)),
            text => drop(out.insert((*path).to_owned(), text.to_owned())),
        }
    }
    out
}

/// The callers of `id` as `caller` ids without `java:`.
fn callers_of(lists: &mut Lists, id: &str) -> Vec<String> {
    let page = lists.index.callers(&lists.registry, &list(0), id, None);
    let page = page.unwrap().expect("the list holds the id");
    let from = |c: arch_core::index::Caller| c.from.replacen("java:", "", 1);
    page.callers.into_iter().map(from).collect()
}

#[test]
fn callers_are_the_call_edges_turned_round() {
    let dir = build_history("callers-sample");
    for (rev, edges) in [("main", 1), ("ticket", 1)] {
        // One file a page, and all of them on one.
        for files in [1, 1_000] {
            let name = format!("callers-sample-{rev}-{files}");
            let options = IndexOptions::default().with_page_files(files);
            let mut lists = opened(&dir, &name, options);
            let list = lists.add(rev);
            let paths = lists.paths(rev);
            assert!(lists.check_callers(&list, &paths, rev) > edges);
        }
    }
}

#[test]
fn constructor_calls_are_found_by_class() {
    let all = [files(&[
        (
            "p/A.java",
            "package p; class A { A() { this(1); } A(int a) { } static class In { In() { } } }",
        ),
        (
            "p/B.java",
            "package p; class B extends A { B() { super(2); } void m() { new A(); new A.In(); new p.A(3); } }",
        ),
        (
            "p/C.java",
            "package p; class C { void m() { class L { L() { } } new L(); new A.In() { }; } }",
        ),
    ])];
    let mut lists = lists("callers-constructors", &all, IndexOptions::default());
    let mut of = |id: &str| callers_of(&mut lists, id);
    assert_eq!(
        of("java:p.A#<init>(int)"),
        ["p.A#<init>()", "p.B#<init>()", "p.B#m()"]
    );
    assert_eq!(of("java:p.A#<init>()"), ["p.B#m()"]);
    assert_eq!(of("java:p.A$In#<init>()"), ["p.B#m()", "p.C#m()"]);
    assert_eq!(of("java:p.C$1L#<init>()"), ["p.C#m()"]);
}

#[test]
fn a_class_with_a_dollar_in_its_name() {
    // `Foo$Bar` at the top level and `Bar` inside `Foo` have the same id.
    let top = "package p; class Foo$Bar { Foo$Bar() { } void go() { } }";
    let nested = "package p; class Foo { static class Bar { Bar() { } void go() { } }
        void own() { new Foo$Bar(); } }";
    let calls = "package p; class C {
        void dollar() { new Foo$Bar(); }
        void dot() { new Foo.Bar(); }
        void goDollar(Foo$Bar b) { b.go(); }
        void goDot(Foo.Bar b) { b.go(); }
    }
    class D extends Foo$Bar { D() { super(); } }
    class E extends Foo.Bar { E() { super(); } }";
    let list = |of: &[(&str, &str)]| {
        let mut out = files(of);
        out.insert("p/C.java".into(), calls.into());
        out
    };
    let with_top = list(&[("p/Foo$Bar.java", top)]);
    let with_nested = list(&[("p/Foo.java", nested)]);
    let with_both = list(&[("p/Foo$Bar.java", top), ("p/Foo.java", nested)]);
    let (new, go) = ("java:p.Foo$Bar#<init>()", "java:p.Foo$Bar#go()");
    // Only the name as the class was declared reaches it.
    let dollar = ["p.C#dollar()", "p.D#<init>()"];
    let dot = ["p.C#dot()", "p.E#<init>()"];
    for (name, files, built, went) in [
        ("top", with_top, &dollar[..], &["p.C#goDollar()"][..]),
        ("nested", with_nested, &dot, &["p.C#goDot()"]),
        (
            "both",
            with_both,
            &[
                "p.C#dollar()",
                "p.C#dot()",
                "p.D#<init>()",
                "p.E#<init>()",
                "p.Foo#own()",
            ],
            &["p.C#goDollar()", "p.C#goDot()"],
        ),
    ] {
        let paths: Vec<String> = files.keys().cloned().collect();
        let mut lists = lists(
            &format!("callers-dollar-{name}"),
            &[files],
            IndexOptions::default(),
        );
        let bare = |found: Vec<String>| -> Vec<String> {
            let cut = |f: String| match f.split_once("go") {
                Some((class, _)) if class.ends_with('#') => {
                    format!("{}()", f.split('(').next().unwrap())
                }
                _ => f,
            };
            found.into_iter().map(cut).collect()
        };
        assert_eq!(bare(callers_of(&mut lists, new)), built, "{name}");
        assert_eq!(bare(callers_of(&mut lists, go)), went, "{name}");
        lists.check_callers(&self::list(0), &paths, name);
    }
}

#[test]
fn labels_read_the_definitions_once() {
    // 20,000 classes that each call their own constructor: looking for the class around each
    // call from the start would read 200 million definitions.
    let mut text = String::from("package p; ");
    for i in 0..20_000 {
        text.push_str(&format!(
            "class C{i} {{ C{i}() {{ this(1); }} C{i}(int a) {{ }} }}\n"
        ));
    }
    let x = support::extract(text.as_bytes());
    let started = std::time::Instant::now();
    let labels = JavaPack::new().call_labels(&x);
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    assert_eq!(labels.len(), 20_000);
    assert!(labels.iter().zip(&x.calls).all(|(label, call)| {
        let caller = &x.definitions[call.caller.unwrap() as usize];
        label.as_deref() == Some(caller.label.as_str())
    }));
}

#[test]
fn a_long_name_shared_by_many_calls_is_read_once() {
    // 60,000 constructors that call `super(..)`, whose name is 16,000 bytes long: read for each
    // call that is 1 GB, and the file has 1.5 MB.
    let time = |name: &str, above: &str| {
        let mut text = format!("package p; class A extends {above} {{ void m(T t) {{ t.hit(); }} ");
        for i in 0..60_000 {
            text.push_str(&format!("A(a{i} x){{super();}}\n"));
        }
        text.push_str("} ");
        let all = [files(&[
            ("p/A.java", text.as_str()),
            ("p/T.java", "package p; class T { void hit() { } }"),
        ])];
        let mut lists = lists(name, &all, IndexOptions::default());
        let search = |_| {
            let started = std::time::Instant::now();
            assert_eq!(callers_of(&mut lists, "java:p.T#hit()"), ["p.A#m(T)"]);
            started.elapsed()
        };
        (0..3).map(search).min().unwrap()
    };
    let short = time("callers-short-name", "S");
    let long = time("callers-long-name", &"S".repeat(16_000));
    assert!(long < 4 * short, "{long:?} against {short:?}");
}

#[test]
fn a_long_path_is_not_read_for_every_caller() {
    // 20,000 callers in one file, whose path is as long as a path may be. The limit on a path is what
    // keeps this cheap: even read for each two callers that are compared, it is 1 GB, too little for
    // the bound below to notice.
    let mut text = String::from("package p; class A { ");
    for i in 0..20_000 {
        // Names in no order, so that sorting has to compare.
        text.push_str(&format!(
            "void m{}(T t) {{ t.hit(); }}\n",
            i * 7_919 % 20_011
        ));
    }
    text.push('}');
    let time = |name: &str, path: &str| {
        let all = [files(&[
            (path, text.as_str()),
            ("p/T.java", "package p; class T { void hit() { } }"),
        ])];
        let mut lists = lists(name, &all, IndexOptions::default());
        let search = |_| {
            let started = std::time::Instant::now();
            assert_eq!(callers_of(&mut lists, "java:p.T#hit()").len(), 20_000);
            started.elapsed()
        };
        (0..3).map(search).min().unwrap()
    };
    let short = time("callers-short-path", "p/A.java");
    let deep = format!("{}/A.java", "d".repeat(4_089));
    assert_eq!(deep.len(), 4_096);
    let long = time("callers-long-path", &deep);
    assert!(long < 4 * short, "{long:?} against {short:?}");
}

/// A case for the rule: what it is, a list, and a change to it.
type Case<'a> = (&'a str, &'a Files, Vec<(&'a str, &'a str)>);

/// Each change gives an unchanged file other edges, there and back.
#[test]
fn affected_files_cover_every_changed_edge() {
    let base = files(&[
        (
            "p/A.java",
            "package p; class A extends B { void own() { } }",
        ),
        (
            "p/B.java",
            "package p; class B { void up() { } void up(int a) { } static class V { void v() { } } }",
        ),
        (
            "p/U.java",
            "package p; class U { void m(A a, D d) {\n a.up();\n a.up(x());\n a.own();\n d.up();\n new A();\n x().only(); } }",
        ),
    ]);
    // 63 methods called `many`: with one more there are too many to guess from.
    let many: String = (0..63)
        .map(|i| match i {
            0 => "package q; class Q { void many() { } ".to_owned(),
            i => format!("void many(int[] a{}) {{ }} ", ", int b".repeat(i)),
        })
        .collect::<String>()
        + "}";
    let guesses = "package q; class G { void m() { x().many(); } }";
    let near = with(&base, &[("q/Q.java", many.as_str()), ("q/G.java", guesses)]);
    // One stored file at two paths is counted once, and two that differ in a comment twice.
    let fewer = many.replace(
        &format!("void many(int[] a{}) {{ }} ", ", int b".repeat(62)),
        "",
    );
    let copy = "package p; class N { void many(int a) { } }";
    let copies = with(
        &near,
        &[
            ("q/Q.java", fewer.as_str()),
            ("p/N.java", copy),
            ("p/N2.java", copy),
        ],
    );
    // `T` is declared twice; the second declaration goes up another way.
    let twice = with(
        &base,
        &[
            ("p/T.java", "package p; class T extends B { }"),
            ("p/W.java", "package p; class W { void m(T t) { t.up(); } }"),
        ],
    );
    // The way up from a changed type leads back into the unchanged file, where names mean the
    // types declared around them.
    let back = with(
        &base,
        &[(
            "p/F.java",
            "package p; class F { static class In extends V { } static class V { void v() { } }
             void m(A a) { a.v(); } }",
        )],
    );
    let cases: Vec<Case> = vec![
        (
            "a new overload",
            &base,
            vec![(
                "p/B.java",
                "package p; class B { void up() { } void up(int a) { } void up(long a) { } }",
            )],
        ),
        (
            "a removed method",
            &base,
            vec![("p/B.java", "package p; class B { }")],
        ),
        (
            "a new class",
            &base,
            vec![("p/D.java", "package p; class D extends B { }")],
        ),
        ("a removed class", &base, vec![("p/A.java", "")]),
        (
            "a new constructor",
            &base,
            vec![(
                "p/A.java",
                "package p; class A extends B { A() { } void own() { } }",
            )],
        ),
        (
            "another supertype",
            &base,
            vec![("p/A.java", "package p; class A { void own() { } }")],
        ),
        (
            "another package",
            &base,
            vec![(
                "p/A.java",
                "package q; class A extends B { void own() { } }",
            )],
        ),
        (
            "a method with a name nobody else has",
            &base,
            vec![("p/N.java", "package p; class N { void only() { } }")],
        ),
        (
            "a method becomes too common",
            &near,
            vec![("p/N.java", "package p; class N { void many(int a) { } }")],
        ),
        (
            "one of two copies changes",
            &copies,
            vec![(
                "p/N2.java",
                "package p; class N { void many(int a) { } } // new",
            )],
        ),
        (
            "a class with the name is counted too",
            &near,
            vec![("p/N.java", "package p; class many { }")],
        ),
        (
            "a second declaration",
            &twice,
            vec![("q/T.java", "package p; class T { }")],
        ),
        (
            "a way back into the file",
            &back,
            vec![("p/A.java", "package p; class A extends F.In { }")],
        ),
    ];
    let all: Vec<Files> = cases
        .iter()
        .flat_map(|(_, before, change)| [(*before).clone(), with(before, change)])
        .collect();
    let mut lists = lists("callers-affected", &all, IndexOptions::default());
    for (n, (what, ..)) in cases.iter().enumerate() {
        let (there, _, _) = lists.check_affected(2 * n, 2 * n + 1, &all);
        let (back, _, _) = lists.check_affected(2 * n + 1, 2 * n, &all);
        assert!(
            there > 0 && back > 0,
            "{what}: no edge changed, so it shows nothing"
        );
    }
    // What changes no definition names no file, however common the names in it.
    let body = with(
        &base,
        &[(
            "p/B.java",
            "package p; class B {\n void up() { int a = 1; } void up(int a) { } static class V { void v() { } } }",
        )],
    );
    let all = [base, body];
    let mut lists = self::lists("callers-affected-body", &all, IndexOptions::default());
    assert_eq!(lists.check_affected(0, 1, &all), (0, 0, 2));
}

/// A small generator of random numbers (SplitMix64), so that a seed gives the same lists.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const PACKAGES: [&str; 3] = ["p", "q", "p.A"];
const CLASSES: [&str; 24] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "A$B", "C$D", "m", "L0", "L1", "L2",
    "L3", "L4", "L5", "L6", "L7", "L8", "L9",
];
/// A method's name: one of a few that many classes have, one that few have, or a class's.
fn method(r: &mut Random) -> String {
    match r.below(10) {
        0 | 1 => r.of(&["m", "n", "get"]).to_owned(),
        2 => r.of(&CLASSES).to_owned(),
        _ => format!("m{}", r.below(40)),
    }
}

/// A type as a file may write it: by itself, inside another, in a package or both.
fn ty(r: &mut Random) -> String {
    let name = r.of(&CLASSES);
    match r.below(10) {
        0 => format!("{}.{name}", r.of(&PACKAGES)),
        1 | 2 => format!("{}.{name}", r.of(&CLASSES)),
        3 => format!("{}.{}.{name}", r.of(&PACKAGES), r.of(&CLASSES)),
        _ => name.to_owned(),
    }
}

/// A class called `name` with random supertypes, members and calls.
fn class(r: &mut Random, name: &str, depth: usize) -> String {
    let mut out = format!(
        "{} {name}",
        if r.chance(80) { "class" } else { "interface" }
    );
    if r.chance(45) {
        out.push_str(&format!(" extends {}", ty(r)));
    }
    if r.chance(25) {
        out.push_str(&format!(" implements {}, {}", ty(r), ty(r)));
    }
    out.push_str(" { ");
    for f in 0..r.below(3) {
        out.push_str(&format!("{} f{f} = new {}(); ", ty(r), ty(r)));
    }
    for _ in 0..r.below(3) {
        out.push_str(&format!("{name}({}) {{ ", parameters(r)));
        match r.below(3) {
            0 => out.push_str(&format!("this({}); ", arguments(r))),
            1 => out.push_str(&format!("super({}); ", arguments(r))),
            _ => {}
        }
        out.push_str(&calls(r));
        out.push_str("} ");
    }
    let names = [method(r), method(r)];
    for _ in 0..r.below(5) {
        let (method, parameters) = (r.of(&[&names[0], &names[1]]), parameters(r));
        out.push_str(&format!("void {method}({parameters}) {{ {} ", calls(r)));
        if depth < 2 && r.chance(10) {
            let local = r.of(&CLASSES);
            out.push_str(&format!("{} new {local}(); ", class(r, local, 2)));
        }
        out.push_str("} ");
    }
    if depth < 2 {
        for _ in 0..r.below(3) {
            let inner = r.of(&CLASSES);
            out.push_str("static ");
            out.push_str(&class(r, inner, depth + 1));
        }
    }
    out.push_str("} ");
    out
}

fn parameters(r: &mut Random) -> String {
    let one = |r: &mut Random, i| {
        let dots = if r.chance(10) { "[]" } else { "" };
        format!("{}{dots} a{i}", ty(r))
    };
    let all: Vec<String> = (0..r.below(3)).map(|i| one(r, i)).collect();
    all.join(", ")
}

fn arguments(r: &mut Random) -> String {
    let all: Vec<&str> = (0..r.below(3))
        .map(|_| r.of(&["1", "a0", "f0", "f1", "x()"]))
        .collect();
    all.join(", ")
}

fn calls(r: &mut Random) -> String {
    let mut out = String::new();
    for _ in 0..r.below(5) {
        let arguments = arguments(r);
        if r.chance(25) {
            out.push_str(&format!("new {}({arguments});\n", ty(r)));
            continue;
        }
        let receiver = r.of(&[
            "",
            "",
            "this.",
            "super.",
            "a0.",
            "a1.",
            "f0.",
            "f1.",
            "x().",
            "A.",
            "A.B.",
            "q.B.",
            "new A().",
            "new B.C().",
            "this.f0.",
        ]);
        out.push_str(&format!("{receiver}{}({arguments});\n", method(r)));
    }
    out
}

fn file(r: &mut Random) -> String {
    let mut out = match r.below(8) {
        0 => String::new(),
        n => format!("package {}; ", PACKAGES[n % PACKAGES.len()]),
    };
    for _ in 0..r.below(3) {
        let (ty, method) = (ty(r), method(r));
        match r.below(3) {
            0 => out.push_str(&format!("import static {ty}.{method}; ")),
            1 => out.push_str(&format!("import static {ty}.*; ")),
            _ => out.push_str(&format!("import {ty}; ")),
        }
    }
    for _ in 0..1 + r.below(2) {
        let name = r.of(&CLASSES);
        out.push_str(&class(r, name, 0));
    }
    // Some files do not parse whole.
    if r.chance(5) {
        out.push_str("class { ");
    }
    out
}

/// `text` with one method more, one renamed, or one supertype changed.
fn edited(r: &mut Random, text: &str) -> String {
    let after = |r: &mut Random, what: &str| {
        let all: Vec<usize> = text
            .match_indices(what)
            .map(|(at, _)| at + what.len())
            .collect();
        (!all.is_empty()).then(|| all[r.below(all.len())])
    };
    let (what, new) = match r.below(3) {
        0 => ("void ", format!("{}() {{ }} void ", method(r))),
        1 => ("void ", method(r) + "x"),
        _ => (" extends ", format!("{}, ", ty(r))),
    };
    match after(r, what) {
        Some(at) => format!("{}{new}{}", &text[..at], &text[at..]),
        None => file(r),
    }
}

/// Random lists, each the one before with one or two files replaced, added or taken away.
fn random_lists(seed: u64, n: usize) -> Vec<Files> {
    let mut r = Random(seed);
    let mut now: Files = (0..12 + r.below(8))
        .map(|i| (format!("f{i}.java"), file(&mut r)))
        .collect();
    let mut out = vec![now.clone()];
    while out.len() < n {
        for _ in 0..1 + r.below(8) / 6 {
            let path = format!("f{}.java", r.below(20));
            if r.chance(8) {
                // The same content at another path.
                let copied = now.values().nth(r.below(now.len().max(1))).cloned();
                now.extend(copied.map(|text| (path, text)));
            } else if r.chance(25) {
                now.remove(&path);
            } else {
                let text = match now.get(&path) {
                    Some(text) if r.chance(75) => edited(&mut r, text),
                    _ => file(&mut r),
                };
                now.insert(path, text);
            }
        }
        out.push(now.clone());
    }
    out
}

#[test]
fn random_lists_agree_with_a_join_of_every_file() {
    let seeds = std::env::var("CALLERS_SEEDS").map_or(2, |s| s.parse().unwrap());
    let from = std::env::var("CALLERS_FROM").map_or(0, |s| s.parse().unwrap());
    const LISTS: usize = 8;
    let (mut edges, mut differ, mut named, mut same) = (0, 0, 0, 0);
    for seed in from..from + seeds {
        let all = random_lists(seed, LISTS);
        // Pages of three files, so that most answers take more than one.
        let options = IndexOptions::default().with_page_files(3);
        let mut lists = lists(&format!("callers-random-{from}"), &all, options);
        for (n, files) in all.iter().enumerate() {
            let paths: Vec<String> = files.keys().cloned().collect();
            let what = format!("seed {seed}, list {n}");
            edges += lists.check_callers(&list(n), &paths, &what);
        }
        for n in 1..all.len() {
            let found = lists.check_affected(n - 1, n, &all);
            differ += found.0;
            named += found.1;
            same += found.2;
        }
    }
    println!(
        "{edges} edges; of {same} unchanged files {differ} had other edges and {named} were named"
    );
    // The lists have to have something to find.
    let lists = seeds as usize * LISTS;
    assert!(
        edges > 10 * lists && differ > lists / 2 && named < same,
        "{edges} {differ} {named} {same}"
    );
}

#[test]
#[ignore = "slow: every definition of a real repository, named by CALLERS_REPO"]
fn callers_of_a_repository() {
    let dir = PathBuf::from(std::env::var_os("CALLERS_REPO").expect("CALLERS_REPO"));
    let mut lists = opened(&dir, "callers-repository", IndexOptions::default());
    let list = lists.add("HEAD");
    let paths = lists.paths("HEAD");
    let edges = lists.check_callers(&list, &paths, "HEAD");
    println!("{} files, {edges} edges", paths.len());
}

#[test]
#[ignore = "slow: times the callers of 1,500 definitions of a repository, named by CALLERS_REPO"]
fn callers_timed() {
    let dir = PathBuf::from(std::env::var_os("CALLERS_REPO").expect("CALLERS_REPO"));
    let mut lists = opened(&dir, "callers-timed", IndexOptions::default());
    let started = std::time::Instant::now();
    let list = lists.add("HEAD");
    println!("indexed in {:?}", started.elapsed());
    let paths = lists.paths("HEAD");
    let mut ids = Vec::new();
    for path in &paths {
        let (definitions, _) = lists.definitions(&list, path);
        let callables = definitions
            .into_iter()
            .filter(|d| d.kind == DefinitionKind::Callable);
        ids.extend(callables.map(|d| d.id));
    }
    println!("{} files, {} callables", paths.len(), ids.len());
    for pass in ["first", "again"] {
        let (mut whole, mut pages, mut searched, mut cut) = (Vec::new(), Vec::new(), 0, 0);
        for i in 0..1_500 {
            let id = &ids[(i * 7_919) % ids.len()];
            let mut after = None;
            let mut total = 0.0;
            loop {
                let started = std::time::Instant::now();
                let page = lists
                    .index
                    .callers(&lists.registry, &list, id, after.as_ref())
                    .unwrap()
                    .unwrap();
                let took = started.elapsed().as_secs_f64() * 1000.0;
                total += took;
                pages.push(took);
                searched += page.files_searched;
                cut += page.files_cut;
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            whole.push(total);
        }
        let at = |of: &mut Vec<f64>, share: f64| {
            of.sort_by(f64::total_cmp);
            of[((of.len() as f64 * share) as usize).min(of.len() - 1)]
        };
        println!(
            "{pass}: whole answer p50 {:.1} p90 {:.0} p99 {:.0} worst {:.0} ms; {} pages, p99 {:.0} worst {:.0} ms; {searched} files searched, {cut} cut",
            at(&mut whole, 0.5),
            at(&mut whole, 0.9),
            at(&mut whole, 0.99),
            at(&mut whole, 1.0),
            pages.len(),
            at(&mut pages, 0.99),
            at(&mut pages, 1.0),
        );
    }
}
