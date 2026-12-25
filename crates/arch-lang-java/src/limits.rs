//! What one file may cost the pack. See "Limits" in the crate docs.

use std::cell::Cell;

/// How many steps the parser takes between two reports of its progress.
const STEPS_PER_CHECK: usize = 100;

/// The most one file may take. Stored results depend on these values, so a change to one needs a
/// new [`JavaPack::VERSION`](crate::JavaPack::VERSION).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The size of the file in bytes, a byte order mark included.
    pub(crate) file_bytes: usize,
    /// How often the parser may report progress, once per [`STEPS_PER_CHECK`] steps.
    pub(crate) parse_checks: usize,
    /// Scopes open at once, the file itself not counted.
    pub(crate) open_scopes: usize,
    /// The length of one id in bytes.
    pub(crate) id_bytes: usize,
    /// All the id text written for the file in bytes: ids, parent ids, parameter types and
    /// erased bounds, whether or not they end up in the output.
    pub(crate) id_text_bytes: usize,
    /// Imports kept per file for the output; the rest are left out of it, and still count for
    /// ids.
    pub(crate) imports: usize,
    /// Call sites kept per file; the rest are left out.
    pub(crate) calls: usize,
    /// All the call text written for the file in bytes: imports, calls' names and receivers,
    /// the types of receivers, arguments, supertypes and variables, and [`ARGUMENT_BYTES`] for
    /// each argument. Past it the rest of the imports, calls and supertypes are left out. A file
    /// gets this much at most: see [`call_text_per_byte`](Self::call_text_per_byte).
    pub(crate) call_text_bytes: usize,
    /// The call text a file may take for each of its own bytes. A stored type can repeat a long
    /// import, so without this a repository of small crafted files could fill the disk.
    pub(crate) call_text_per_byte: usize,
}

/// What one argument of a call counts towards the call text, besides its type's name.
pub(crate) const ARGUMENT_BYTES: usize = 32;

/// The limits the pack runs with.
pub(crate) const LIMITS: Limits = Limits {
    file_bytes: 4 << 20,
    parse_checks: 40_000,
    open_scopes: 256,
    id_bytes: 16 << 10,
    id_text_bytes: 16 << 20,
    imports: 4_096,
    calls: 200_000,
    call_text_bytes: 32 << 20,
    call_text_per_byte: 32,
};

impl Limits {
    /// The parse limit in steps.
    pub(crate) fn parse_steps(&self) -> usize {
        self.parse_checks.saturating_mul(STEPS_PER_CHECK)
    }

    /// The limits for a file of `len` bytes: its call text grows with it, up to the ceiling.
    pub(crate) fn for_file(self, len: usize) -> Self {
        let grown = len.saturating_mul(self.call_text_per_byte);
        Self {
            call_text_bytes: self.call_text_bytes.min(grown),
            ..self
        }
    }
}

/// Why a name or an id cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoId {
    /// It is not valid UTF-8, or it did not parse.
    Unreadable,
    /// It would take an id over its limit, or the file over its total.
    TooLong,
}

/// Writes id text, and counts it. Everything that ends up in an id goes through [`push`], which
/// checks the limits before it copies anything.
///
/// [`push`]: IdText::push
#[derive(Debug)]
pub(crate) struct IdText {
    limits: Limits,
    written: Cell<usize>,
}

impl IdText {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            written: Cell::new(0),
        }
    }

    /// Text for imports and calls, counted against the call text limit instead of the id text
    /// one.
    pub(crate) fn for_calls(limits: Limits) -> Self {
        Self::new(Limits {
            id_text_bytes: limits.call_text_bytes,
            ..limits
        })
    }

    /// Appends `piece` to `out`, which holds an id or a part of one.
    pub(crate) fn push(&self, out: &mut String, piece: &str) -> Result<(), NoId> {
        if out.len().saturating_add(piece.len()) > self.limits.id_bytes {
            return Err(NoId::TooLong);
        }
        self.written
            .set(self.written.get().saturating_add(piece.len()));
        if self.is_over() {
            return Err(NoId::TooLong);
        }
        out.push_str(piece);
        Ok(())
    }

    /// Counts `n` bytes written elsewhere; false once the file is over its total.
    pub(crate) fn charge(&self, n: usize) -> bool {
        self.written.set(self.written.get().saturating_add(n));
        !self.is_over()
    }

    /// Whether the file went over its total. Nothing more is written once it has.
    pub(crate) fn is_over(&self) -> bool {
        self.written.get() > self.limits.id_text_bytes
    }
}

#[cfg(test)]
mod tests {
    //! Where each limit falls, with limits small enough to see. `tests/limits.rs` has the real
    //! values.

    use arch_core::extract::{Definition, FileExtraction};

    use super::{ARGUMENT_BYTES, LIMITS, Limits};
    use crate::walk;

    fn extract(source: &str, limits: &Limits) -> FileExtraction {
        walk::extract(source.as_bytes(), limits).expect("within the limits")
    }

    fn refused(source: &str, limits: &Limits) -> bool {
        walk::extract(source.as_bytes(), limits).is_err()
    }

    fn ids(x: &FileExtraction) -> Vec<&str> {
        let mut ids: Vec<&str> = x.definitions.iter().map(|d| d.id.as_str()).collect();
        ids.sort_unstable();
        ids
    }

    fn problems(x: &FileExtraction) -> Vec<(&str, Option<u32>)> {
        x.problems
            .iter()
            .map(|p| (p.message.as_str(), p.line))
            .collect()
    }

    /// The fewest progress checks `source` can be parsed with.
    fn checks_needed(source: &str) -> usize {
        let (mut low, mut high) = (0, LIMITS.parse_checks);
        while low < high {
            let parse_checks = low.midpoint(high);
            if refused(
                source,
                &Limits {
                    parse_checks,
                    ..LIMITS
                },
            ) {
                low = parse_checks + 1;
            } else {
                high = parse_checks;
            }
        }
        low
    }

    fn repeat(n: usize, unit: impl Fn(usize) -> String) -> String {
        (0..n).map(unit).collect()
    }

    #[test]
    fn the_step_count_is_the_same_everywhere() {
        // CI runs this on Linux x86_64 and macOS arm64. A count that differs between them would
        // give one file two results. When a count changes because tree-sitter or tree-sitter-java
        // was upgraded, raise JavaPack::VERSION with it: the limit now falls elsewhere.
        let statements = repeat(3_000, |i| format!("a{i} = {i};\n"));
        let methods = repeat(500, |i| {
            format!(
                "@A(\"{i}\") public <T extends B<T>> Map<String, T> m{i}(int[] a, T... b) throws E {{ return f(a).g(b); }}\n"
            )
        });
        let concat = format!("\"a\"{}", repeat(2_000, |i| format!(" + \"{i}\"")));
        let bodies = repeat(300, |i| {
            format!(
                "Object o{i} = new O() {{ int k(int x) {{ return switch (x) {{ case 1 -> {{ yield 2; }} default -> h(y -> y + (x < 3 ? 1 : 2)); }}; }} }};\n"
            )
        });
        // An everyday mistake, many times over.
        let typos = repeat(300, |i| {
            format!("class C{i} {{ int x = ; void m() {{ }} }}\n")
        });
        let counts = [
            format!("class C {{ void m() {{ {statements} }} }}"),
            format!("class C {{ {methods} }}"),
            format!("class C {{ String s = {concat}; }}"),
            format!("class C {{ {bodies} }}"),
            typos,
        ]
        .map(|source| checks_needed(&source));
        assert_eq!(counts, [601, 860, 360, 606, 258]);
    }

    #[test]
    fn a_parse_can_stop_anywhere() {
        let source = format!(
            "class C {{ {} }}",
            repeat(100, |i| format!("void m{i}(String s) {{ f(s + {i}); }} "))
        );
        let needed = checks_needed(&source);
        assert!(needed > 20, "only {needed} places to stop");
        let whole = extract(&source, &LIMITS);
        for parse_checks in 0..needed {
            let stopped = Limits {
                parse_checks,
                ..LIMITS
            };
            let error = walk::extract(source.as_bytes(), &stopped).expect_err("stopped");
            assert_eq!(
                error.message,
                format!(
                    "parsing the file takes more than the limit of {} steps",
                    parse_checks * 100
                )
            );
            // Nothing of the stopped parse reaches the next file.
            assert_eq!(ids(&extract("class D { }", &LIMITS)), ["java:D"]);
        }
        let enough = Limits {
            parse_checks: needed,
            ..LIMITS
        };
        assert_eq!(extract(&source, &enough), whole);
    }

    #[test]
    fn scopes_past_the_limit_are_left_out() {
        let limits = Limits {
            open_scopes: 8,
            ..LIMITS
        };
        let nest = |n: usize, open: &str, inside: &str, close: &str| {
            format!("{}{inside}{}", open.repeat(n), close.repeat(n))
        };
        // The scopes around the innermost one: the class, the method and its body.
        let blocks = |n| {
            format!(
                "class C {{ void m() {{\n{} }}\n void after() {{ }} }}",
                nest(n, "{ ", "class Deep { }", " }")
            )
        };
        // Each lambda is two scopes, itself and its block.
        let lambdas = |n| {
            format!(
                "class C {{ void m() {{\n{} }}\n void after() {{ }} }}",
                nest(n, "f(() -> { ", "g();", " });")
            )
        };
        let classes = |n| format!("\n{}", nest(n, "class C { ", "", "}"));
        let one = [(
            "scopes are nested past the limit of 8 in 1 place; the definitions there are left out",
            Some(1),
        )];

        for n in [3, 4] {
            let x = extract(&blocks(n), &limits);
            assert_eq!(
                ids(&x),
                ["java:C", "java:C#after()", "java:C#m()", "java:C$1Deep"]
            );
            assert!(!x.is_flagged());
        }
        for n in [5, 6, 50] {
            let x = extract(&blocks(n), &limits);
            assert_eq!(ids(&x), ["java:C", "java:C#after()", "java:C#m()"]);
            assert_eq!(problems(&x), one);
        }

        assert!(!extract(&lambdas(2), &limits).is_flagged());
        let x = extract(&lambdas(3), &limits);
        assert_eq!(ids(&x), ["java:C", "java:C#after()", "java:C#m()"]);
        assert_eq!(problems(&x), one);

        for n in [7, 8] {
            let x = extract(&classes(n), &limits);
            assert_eq!(x.definitions.len(), n);
            assert!(!x.is_flagged());
        }
        for n in [9, 50] {
            let x = extract(&classes(n), &limits);
            assert_eq!(x.definitions.len(), 8);
            assert_eq!(problems(&x), one);
        }

        // Two deep places: one problem, at the first.
        let twice = format!("{}\n{}", blocks(5), blocks(6).replace("class C", "class D"));
        assert_eq!(
            problems(&extract(&twice, &limits)),
            [(
                "scopes are nested past the limit of 8 in 2 places; the definitions there are left out",
                Some(1)
            )]
        );
    }

    #[test]
    fn every_kind_of_scope_counts() {
        // Each source with its deepest nesting, and what is left one scope short of that.
        let anonymous = "class C { Object a = new Object() { Object b = new Object() { Object c = new Object() { }; }; }; }";
        let switches = "class C { void m(int x) { switch (x) { case 1: switch (x) { case 2: switch (x) { case 3: ; } } } } }";
        let member = "class A { class B { class C { void m() { } } } }";
        let constructor = "class C { C() { } }";
        let lambda = "class C { Object f = a -> b -> c -> 1; }";
        for (source, deepest, kept) in [
            (anonymous, 4, 1),
            (switches, 6, 2),
            (member, 5, 4),
            (constructor, 3, 2),
            (lambda, 4, 1),
        ] {
            let at = |open_scopes| {
                extract(
                    source,
                    &Limits {
                        open_scopes,
                        ..LIMITS
                    },
                )
            };
            assert!(!at(deepest).is_flagged(), "{source}");
            let x = at(deepest - 1);
            assert_eq!(x.problems.len(), 1, "{source}: {:?}", x.problems);
            assert_eq!(x.definitions.len(), kept, "{source}: {:?}", ids(&x));
        }
        // A method past the limit is left out, not only what is inside it.
        let limits = Limits {
            open_scopes: 3,
            ..LIMITS
        };
        assert_eq!(
            ids(&extract(member, &limits)),
            ["java:A", "java:A$B", "java:A$B$C"]
        );
        // A part that did not parse counts too: here it and the block after it are each the
        // fourth.
        let broken = extract("class C { void m() {\n R { } } }", &limits);
        let places = broken
            .problems
            .iter()
            .find(|p| p.message.contains("limit of 3"));
        assert!(
            places.is_some_and(|p| p.message.contains("in 2 places")),
            "{:?}",
            broken.problems
        );
    }

    #[test]
    fn limits_hold_on_files_that_do_not_parse() {
        // Every seventh prefix of a few small files, under limits that cut into them. Whatever
        // comes out must be what comes out with no limit, less some.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/java-edges/p");
        for name in ["Kinds", "Locals", "Names", "Overloads", "Shadow"] {
            let source = std::fs::read(format!("{dir}/{name}.java")).expect("read a fixture");
            for end in (0..=source.len()).step_by(7) {
                let part = &source[..end];
                let whole = walk::extract(part, &LIMITS).expect("within the limits");
                for (open_scopes, id_bytes) in [(1, 64), (3, 64), (256, 12), (256, 20), (4, 20)] {
                    let limits = Limits {
                        open_scopes,
                        id_bytes,
                        ..LIMITS
                    };
                    let x = walk::extract(part, &limits).expect("within the limits");
                    let written = |id: &str| whole.definitions.iter().find(|w| w.id == id);
                    let kept = |id: &str| x.definitions.iter().any(|d| d.id == id);
                    // The same definition, with the nearest one that was kept as its parent.
                    let known = |d: &Definition| {
                        let Some(w) = written(&d.id) else {
                            return false;
                        };
                        let mut parent = w.parent.as_deref();
                        while let Some(id) = parent.filter(|id| !kept(id)) {
                            parent = written(id).and_then(|p| p.parent.as_deref());
                        }
                        d.lines == w.lines && d.parent.as_deref() == parent
                    };
                    assert!(
                        x.definitions.iter().all(known),
                        "{name} to {end}, {open_scopes} scopes, {id_bytes} bytes: {:?}",
                        ids(&x)
                    );
                    assert!(
                        x.definitions.len() == whole.definitions.len()
                            || x.problems.iter().any(|p| p.message.contains("limit of")),
                        "{name} to {end}: something is missing and nothing says so"
                    );
                }
            }
        }
    }

    #[test]
    fn a_change_below_the_scope_limit_changes_the_body_hash() {
        let limits = Limits {
            open_scopes: 4,
            ..LIMITS
        };
        let hash = |inside: &str| {
            let source = format!("class C {{ void m() {{ {{ {{ {{ {inside} }} }} }} }} }}");
            let x = extract(&source, &limits);
            assert_eq!(x.problems.len(), 1);
            let m: Option<&Definition> = x.definitions.iter().find(|d| d.id == "java:C#m()");
            m.expect("the method is kept").body_hash.expect("a body")
        };
        let before = hash("class L { int f() { return 1; } }");
        assert_eq!(
            before,
            hash("class L {  int f() {\n return 1; /* same */ } }")
        );
        assert_ne!(before, hash("class L { int f() { return 2; } }"));
    }

    #[test]
    fn local_types_below_the_scope_limit_keep_their_numbers() {
        // Three local types called L belong to C before the last one. The two inside another
        // class belong to that class, not to C.
        let source = "class C {
            void m() { { { {
                class L { void x() { class L { } } }
                Object o = new Object() { void y() { class L { } } };
                { class L { } }
            } } } }
            void n() { { { class L { } } } }
            void after() { class L { } }
        }";
        let all = extract(source, &LIMITS);
        assert!(!all.is_flagged());
        assert!(ids(&all).contains(&"java:C$4L"));
        for open_scopes in 3..7 {
            let limits = Limits {
                open_scopes,
                ..LIMITS
            };
            let x = extract(source, &limits);
            assert_eq!(x.problems.len(), 1, "{open_scopes}");
            let last = x.definitions.iter().find(|d| d.id == "java:C$4L");
            if open_scopes > 3 {
                assert_eq!(last.map(|d| d.lines.start), Some(7), "{open_scopes}");
            }
            assert!(
                x.definitions.iter().all(|d| all
                    .definitions
                    .iter()
                    .any(|a| (&a.id, &a.lines) == (&d.id, &d.lines))),
                "{open_scopes}: {:?}",
                ids(&x)
            );
        }
    }

    const SHORT_IDS: Limits = Limits {
        id_bytes: 64,
        ..LIMITS
    };

    #[test]
    fn an_id_over_the_limit_is_left_out() {
        // Each source is padded so that its longest id has exactly the length asked for.
        type Source = fn(&str) -> String;
        let cases: [(&str, usize, Source); 8] = [
            ("type name", "java:".len(), |pad| {
                format!("class Keep {{ }}\nclass {pad} {{ }}")
            }),
            ("method name", "java:Keep#()".len(), |pad| {
                format!("class Keep {{\nvoid {pad}() {{ }} }}")
            }),
            ("import", "java:Keep#m(a..B)".len(), |pad| {
                format!("import a.{pad}.B; class Keep {{\nvoid m(B b) {{ }} }}")
            }),
            ("imported segment", "java:Keep#m(a..B.C)".len(), |pad| {
                format!("import a.{pad}.B; class Keep {{\nvoid m(B.C b) {{ }} }}")
            }),
            ("method bound", "java:Keep#m(a.)".len(), |pad| {
                format!("class Keep {{\n<T extends a.{pad}> void m(T t) {{ }} }}")
            }),
            ("class bound", "java:Keep#m(a.)".len(), |pad| {
                format!("class Keep<U extends T, T extends a.{pad}> {{\nvoid m(U t) {{ }} }}")
            }),
            (
                "parameters",
                "java:Keep#(int,int,long,int,int)".len(),
                |pad| {
                    format!(
                        "class Keep {{\nvoid {pad}(int a, int b, long c, int d, int e) {{ }} }}"
                    )
                },
            ),
            ("array brackets", "java:Keep#(int[][][][])".len(), |pad| {
                format!("class Keep {{\nvoid {pad}(int[][]... a[]) {{ }} }}")
            }),
        ];
        for (what, fixed, source) in cases {
            let at = extract(&source(&"x".repeat(64 - fixed)), &SHORT_IDS);
            assert_eq!(at.definitions.len(), 2, "{what}: {:?}", ids(&at));
            assert_eq!(
                at.definitions.iter().map(|d| d.id.len()).max(),
                Some(64),
                "{what}: {:?}",
                ids(&at)
            );
            assert!(!at.is_flagged(), "{what}");

            let over = extract(&source(&"x".repeat(65 - fixed)), &SHORT_IDS);
            assert_eq!(ids(&over), ["java:Keep"], "{what}");
            assert_eq!(
                problems(&over),
                [(
                    "an id would be longer than the limit of 64 bytes in 1 place; the definitions that need it are left out, with everything inside a type",
                    Some(1)
                )],
                "{what}"
            );
        }
    }

    #[test]
    fn a_package_over_the_limit_leaves_nothing() {
        let source = |len: usize| {
            format!(
                "package {}; class C {{ void m() {{ }} }} class D {{ }}",
                "p".repeat(len)
            )
        };
        // "java:" and ".C" leave room for 57 bytes, and for no method.
        let x = extract(&source(57), &SHORT_IDS);
        assert_eq!(x.definitions.len(), 2);
        assert_eq!(x.problems.len(), 1);
        for len in [58, 64, 65] {
            let x = extract(&source(len), &SHORT_IDS);
            assert!(x.definitions.is_empty(), "{len}: {:?}", ids(&x));
            assert_eq!(x.problems.len(), 1, "{len}");
            assert_eq!(x.namespace.is_some(), len <= 64, "{len}");
        }
    }

    #[test]
    fn a_type_over_the_limit_takes_its_members_with_it() {
        let long = "L".repeat(64);
        let source = format!(
            "class Outer {{
                class {long} {{ void m() {{ class In {{ }} }} class Member {{ void n() {{ }} }} }}
                void {long}() {{ class Local {{ }} }}
                void k() {{ Runnable r = () -> {{ class {long} {{ }} }}; }}
                class Also {{ }}
            }}"
        );
        let x = extract(&source, &SHORT_IDS);
        // A method that is too long is left out alone: its local types do not carry its name.
        assert_eq!(
            ids(&x),
            [
                "java:Outer",
                "java:Outer#k()",
                "java:Outer$1Local",
                "java:Outer$Also"
            ]
        );
        assert!(
            x.definitions
                .iter()
                .all(|d| d.parent.as_deref() == (d.id != "java:Outer").then_some("java:Outer"))
        );
        // The class and the method. The one in the lambda is not a definition at any length.
        assert_eq!(
            problems(&x),
            [(
                "an id would be longer than the limit of 64 bytes in 2 places; the definitions that need it are left out, with everything inside a type",
                Some(1)
            )]
        );
    }

    #[test]
    fn id_text_is_counted_to_the_byte() {
        // Ids, parent ids and parameter types, one piece per line of each sum.
        let method = "class C { void m(int a) { } }";
        let method_total = "java:C".len() + "int".len() + "java:C#m(int)".len() + "java:C".len();
        // A record header is worked out once, however many compact constructors use it.
        let record = "record R(String s) { R { } R { } }";
        let record_total =
            "java:R".len() + "String".len() + 2 * ("java:R#<init>(String)".len() + "java:R".len());
        // A bound is written once for its variable and once for each use.
        let bound = "class C<T extends Number> { void m(T a, T b) { } }";
        let bound_total = "java:C".len()
            + "Number".len()
            + "Number,Number".len()
            + "java:C#m(Number,Number)".len()
            + "java:C".len();
        for (source, total) in [
            (method, method_total),
            (record, record_total),
            (bound, bound_total),
        ] {
            let limits = |id_text_bytes| Limits {
                id_text_bytes,
                ..LIMITS
            };
            assert!(!extract(source, &limits(total)).is_flagged(), "{source}");
            assert!(refused(source, &limits(total - 1)), "{source}");
        }
    }

    fn calls(x: &FileExtraction) -> Vec<(&str, Option<&str>)> {
        x.calls
            .iter()
            .map(|c| (c.name.as_str(), c.receiver.as_deref()))
            .collect()
    }

    #[test]
    fn call_limits_are_the_decided_values() {
        // Decision log row 28a. A change here changes stored results: raise JavaPack::VERSION.
        assert_eq!(
            (
                LIMITS.imports,
                LIMITS.calls,
                LIMITS.call_text_bytes,
                LIMITS.call_text_per_byte
            ),
            (4_096, 200_000, 32 << 20, 32)
        );
    }

    #[test]
    fn call_text_grows_with_the_file() {
        let most = |len: usize| LIMITS.for_file(len).call_text_bytes;
        assert_eq!(most(0), 0);
        assert_eq!(most(16 << 10), 512 << 10);
        assert_eq!(most((1 << 20) - 1), (32 << 20) - 32);
        assert_eq!(most(1 << 20), 32 << 20);
        assert_eq!(most(4 << 20), 32 << 20);
        // The densest calls written by hand, one-digit arguments, still fit.
        let digits = vec!["1"; 50_000].join(",");
        let x = extract(
            &format!("class C {{ void m() {{ f({digits}); }} }}"),
            &LIMITS,
        );
        assert_eq!((x.calls.len(), x.is_flagged()), (1, false));
    }

    /// The call text stored for `x`: every name and type, and what each argument counts.
    fn stored(x: &FileExtraction) -> usize {
        let imports: usize = x.imports.iter().map(|i| i.target.len()).sum();
        let calls = x.calls.iter().map(|c| {
            let types = c.arguments.iter().chain([&c.receiver_type]).flatten();
            c.name.len()
                + c.receiver.as_ref().map_or(0, String::len)
                + types.map(|t| t.name.len()).sum::<usize>()
                + ARGUMENT_BYTES * c.arguments.len()
        });
        let supertypes = x.definitions.iter().flat_map(|d| &d.supertypes);
        imports + calls.sum::<usize>() + supertypes.map(|t| t.name.len()).sum::<usize>()
    }

    #[test]
    fn small_files_make_a_bounded_index() {
        // A long import, and as many uses of it as fit in 16 KB, in each place a type is kept.
        let import = format!("import {}B;", "a".repeat(200) + ".");
        for (start, unit, end) in [
            ("", "x.m(x);", ""),
            ("", "new B();", ""),
            ("", "f(x,x);", ""),
            ("", "B y;", ""),
            ("interface D extends B", ",B", " { }"),
        ] {
            let body = format!("{start}{}{end}", unit.repeat(16_000 / unit.len()));
            let source = format!("{import} class C {{ void m(B x) {{ {body} x.m(); }} }}");
            let x = extract(&source, &LIMITS);
            assert!(stored(&x) <= 32 * source.len(), "{unit}: {}", stored(&x));
            assert_eq!(x.problems.len(), 1, "{unit}: {:?}", x.problems);
            let free = Limits {
                call_text_per_byte: usize::MAX,
                ..LIMITS
            };
            assert!(!extract(&source, &free).is_flagged(), "{unit}");
        }
    }

    #[test]
    fn a_type_over_the_limit_is_reported() {
        let long = "T".repeat(LIMITS.id_bytes + 1);
        let import = format!("import a.{}.B;", "b".repeat(LIMITS.id_bytes));
        for source in [
            format!("class C {{\n{long} x; }}"),
            format!("class C {{\n{long}[] x, y; }}"),
            format!("class C {{ Object f =\n({long}... x) -> 1; }}"),
            format!("class C {{ void m() {{\ntry {{ }} catch ({long} x) {{ }} }} }}"),
            format!("class C {{ void m() {{\nnew {long}(); }} }}"),
            format!("class C {{ void m() {{\n{long}.m(); }} }}"),
            format!("class C\nextends {long} {{ }}"),
            format!("{import} class C {{ void m() {{\nf(new B()); }} }}"),
        ] {
            let x = extract(&source, &LIMITS);
            let found: Vec<_> = problems(&x)
                .into_iter()
                .filter(|p| p.0.starts_with("the name of a type"))
                .collect();
            let [(message, line)] = found.as_slice() else {
                panic!("{:?}", x.problems);
            };
            assert!(message.contains("limit of 16384 bytes"), "{message}");
            assert_eq!(*line, Some(1), "{}", &source[..40]);
        }
        // Past the limit for the file: the last supertype does not fit, and nothing follows it.
        let source = "class C\nextends Base { }";
        let limited = |call_text_bytes| {
            let limits = Limits {
                call_text_bytes,
                ..LIMITS
            };
            extract(source, &limits)
        };
        let fits = limited(4);
        assert_eq!(
            (fits.definitions[0].supertypes.len(), fits.is_flagged()),
            (1, false)
        );
        let over = limited(3);
        assert_eq!(over.definitions[0].supertypes.len(), 0);
        assert_eq!(
            problems(&over),
            [(
                "the text of the imports and calls, with their types, takes more than the limit of 3 bytes in 1 place; the ones there are left out",
                Some(1)
            )]
        );
        // A variable's type is reported where it is declared.
        let x = extract(
            "class C {\nBase x; }",
            &Limits {
                call_text_bytes: 3,
                ..LIMITS
            },
        );
        assert_eq!(problems(&x)[0].1, Some(0));
        assert_eq!(x.problems.len(), 1);
    }

    #[test]
    fn a_shared_type_is_counted_once() {
        let least = |source: &str| {
            let (mut low, mut high) = (0usize, 1 << 16);
            while low < high {
                let middle = low.midpoint(high);
                let limits = Limits {
                    call_text_bytes: middle,
                    call_text_per_byte: usize::MAX,
                    ..LIMITS
                };
                if extract(source, &limits).is_flagged() {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            low
        };
        assert_eq!(least("class C { Item a, b, c; }"), "Item".len());
        // One with brackets of its own is another name.
        assert_eq!(
            least("class C { Item a, b[]; }"),
            "Item".len() + "Item[]".len()
        );
        // A call counts its name, its receiver, the receiver's type, each argument's type and 32
        // for each argument.
        let field = "Item".len();
        assert_eq!(
            least("class C { Item a; void m() { a.go(a, x()); } }"),
            field
                + "go".len()
                + "a".len()
                + 2 * "Item".len()
                + 2 * ARGUMENT_BYTES
                + "x".len()
                + "this".len()
        );
    }

    #[test]
    fn calls_past_the_cap_are_left_out_with_one_problem() {
        let source =
            "class C {\n void a() { b(); }\n void b() { a(); a(); }\n void c() { a(); a(); } }";
        let x = extract(source, &Limits { calls: 2, ..LIMITS });
        assert_eq!(calls(&x), [("b", None), ("a", None)]);
        assert_eq!(
            problems(&x),
            [(
                "the file has more calls than the limit of 2 in 3 places; the calls there are left out",
                Some(2)
            )]
        );
        assert_eq!(
            ids(&x),
            ["java:C", "java:C#a()", "java:C#b()", "java:C#c()"]
        );
    }

    #[test]
    fn imports_past_the_limit_are_left_out() {
        // The import left out of the output still qualifies a parameter type, so no id changes.
        let source = "import a.A;\nimport b.*;\nimport c.C;\nclass D { void m(C c) { } }";
        let x = extract(
            source,
            &Limits {
                imports: 2,
                ..LIMITS
            },
        );
        let targets: Vec<&str> = x.imports.iter().map(|i| i.target.as_str()).collect();
        assert_eq!(targets, ["a.A", "b"]);
        assert_eq!(
            problems(&x),
            [(
                "the file has more imports than the limit of 2 in 1 place; the imports there are left out",
                Some(2)
            )]
        );
        assert_eq!(ids(&x), ["java:D", "java:D#m(c.C)"]);
        assert!(
            !extract(
                source,
                &Limits {
                    imports: 3,
                    ..LIMITS
                }
            )
            .is_flagged()
        );
    }

    #[test]
    fn call_text_past_the_limit_is_left_out_with_one_problem() {
        // `a.B` is 3 bytes and `go` on `this.x` 8. `go` on `new T` is 7, and 2 for the type `T`,
        // counted when it is worked out and when it is kept: 20 in all.
        let source = "import a.B;\nclass C {\n void a() { this.x.go(); }\n void b() { new T().go(); }\n void c() { c(); } }";
        let limited = |bytes| {
            extract(
                source,
                &Limits {
                    call_text_bytes: bytes,
                    ..LIMITS
                },
            )
        };
        // The constructor call comes after the call on what it creates.
        let whole = [
            ("go", Some("this.x")),
            ("go", Some("new T")),
            ("<init>", None),
            ("c", None),
        ];
        // `<init>` is 6 bytes and 2 for its type, and `c` 1 with 4 for `this`.
        let x = limited(20 + 8 + 5);
        assert_eq!(calls(&x), whole);
        assert!(!x.is_flagged());
        let x = limited(19);
        assert_eq!((x.imports.len(), calls(&x)), (1, whole[..1].to_vec()));
        // Once over, nothing later is kept, however short.
        assert_eq!(
            problems(&x),
            [(
                "the text of the imports and calls, with their types, takes more than the limit of 19 bytes in 3 places; the ones there are left out",
                Some(3)
            )]
        );
        assert_eq!(ids(&x).len(), 4);
        // Imports count towards it too.
        let x = limited(2);
        assert_eq!((x.imports.len(), x.calls.len()), (0, 0));
    }

    #[test]
    fn a_receiver_that_is_not_utf8_still_counts() {
        // Uncounted, receivers nested in one another would be read again at every level.
        let source = b"class C { void m() { new T<@A(v = /* \xff */ 1) X>().go(); } }";
        let x = walk::extract(source, &LIMITS).expect("within the limits");
        assert_eq!(calls(&x), [("go", None), ("<init>", None)]);
        let limits = Limits {
            call_text_bytes: 20,
            ..LIMITS
        };
        let x = walk::extract(source, &limits).expect("within the limits");
        assert_eq!((x.calls.len(), x.problems.len()), (0, 1));
    }

    #[test]
    fn a_long_call_chain_keeps_each_receiver_small() {
        let chain = repeat(2_000, |_| ".next()".to_owned());
        let x = extract(
            &format!("class C {{ C next() {{ return this{chain}; }} }}"),
            &LIMITS,
        );
        assert_eq!(x.calls.len(), 2_000);
        // Only the innermost call has a receiver; the others are on a call's result.
        let written: Vec<&str> = x
            .calls
            .iter()
            .filter_map(|c| c.receiver.as_deref())
            .collect();
        assert_eq!(written, ["this"]);
    }
}
