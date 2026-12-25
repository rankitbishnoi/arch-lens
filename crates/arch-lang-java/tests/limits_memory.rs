//! What the pack itself holds on files of about 1 MB written to make it hold much more: long
//! names, packages, imports and type bounds, repeated or nested as often as fits.
//!
//! Only Rust's allocations are counted. The parser allocates in C, and what it may take on a
//! crafted file is not bounded yet, so every file here is valid Java that it handles easily.
//!
//! Its own binary with a single test, because the allocator that counts is process-wide.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use arch_core::extract::{PackError, PackRegistry};
use arch_lang_java::JavaPack;

const MIB: usize = 1 << 20;

/// Past this the allocator refuses, so a limit that stops working ends this binary at once
/// instead of filling the machine's memory.
const CEILING: usize = 1024 * MIB;

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// Every byte ever asked for: text or lists copied again and again show up here.
static ASKED: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator unchanged, or returns null, which the trait
// allows. Only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), SeqCst) + layout.size();
        if now > CEILING {
            NOW.fetch_sub(layout.size(), SeqCst);
            return std::ptr::null_mut();
        }
        PEAK.fetch_max(now, SeqCst);
        ASKED.fetch_add(layout.size(), SeqCst);
        // SAFETY: the caller's layout, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), SeqCst);
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn repeat(n: usize, unit: impl Fn(usize) -> String) -> String {
    (0..n).map(unit).collect()
}

/// What a file is expected to come to.
enum Expected {
    /// Refused for its total id text.
    Refused,
    /// This many definitions, and whether the file is flagged.
    Kept(usize, bool),
}
use Expected::{Kept, Refused};

const SHORTEST: &str = "the shortest definition, over and over";

#[test]
fn crafted_files_stay_bounded() {
    let segments = |bytes: usize| "a.".repeat(bytes / 2);
    let methods = |n: usize| repeat(n, |i| format!("void m{i}() {{ }} "));
    let classes = |n: usize| repeat(n, |i| format!("class C{i} {{ }} "));
    let of_b = |n: usize| vec!["B b"; n].join(",");

    let files = [
        (
            "a long import, many parameters",
            format!(
                "import {}B; class C {{ void m({}) {{ }} }}",
                segments(MIB / 2),
                of_b(MIB / 8)
            ),
            Kept(1, true),
        ),
        (
            "a long bound, many parameters",
            format!(
                "class C {{ <B extends {}X> void m({}) {{ }} }}",
                segments(MIB / 2),
                of_b(MIB / 8)
            ),
            Kept(1, true),
        ),
        (
            "an import just under the limit, many methods",
            format!(
                "import {}B; class C {{ {} }}",
                segments(16_000),
                repeat(50_000, |i| format!("void m{i}(B b) {{ }} "))
            ),
            Refused,
        ),
        (
            "an import just under the limit, many type variables",
            format!(
                "import {}B; class C<{}> {{ }}",
                segments(16_000),
                repeat(50_000, |i| format!("T{i} extends B, ")) + "T"
            ),
            Refused,
        ),
        (
            "a long class name, many methods",
            format!("class {} {{ {} }}", "C".repeat(MIB / 2), methods(25_000)),
            Kept(0, true),
        ),
        (
            "a class name just under the limit, many methods",
            format!("class {} {{ {} }}", "C".repeat(16_000), methods(50_000)),
            Refused,
        ),
        (
            "a long package, many classes",
            format!("package {}a; {}", segments(MIB / 2), classes(30_000)),
            Kept(0, true),
        ),
        (
            "a package just under the limit, many classes",
            format!("package {}a; {}", segments(16_000), classes(60_000)),
            Refused,
        ),
        (
            "nested classes",
            repeat(60_000, |i| format!("class C{i} {{ ")) + &"}".repeat(60_000),
            Kept(256, true),
        ),
        (
            "nested classes with long names",
            repeat(256, |i| format!("class C{i}{} {{ ", "x".repeat(4_000))) + &"}".repeat(256),
            Kept(4, true),
        ),
        (
            "nested blocks around a long parameter list",
            format!(
                "class C {{ void m() {{ {}class D {{ void n({}) {{ }} }}{} }} }}",
                "{".repeat(MIB / 4),
                of_b(MIB / 8),
                "}".repeat(MIB / 4)
            ),
            Kept(2, true),
        ),
        (
            "a long record header, many compact constructors",
            format!(
                "record R({}) {{ {} }}",
                vec!["int i"; 3_000].join(","),
                "R { } ".repeat(MIB / 6)
            ),
            Refused,
        ),
        (
            "compact constructors outside a record",
            format!("class C {{ {} }}", "C { } ".repeat(MIB / 6)),
            Kept(1, true),
        ),
        (
            "nothing but short methods",
            format!(
                "class C {{ {} }}",
                repeat(60_000, |i| format!("A a{i}(){{}} "))
            ),
            Kept(60_001, false),
        ),
        (
            "a call with many arguments",
            format!(
                "class C {{ void m() {{ f({}); }} }}",
                vec!["a"; 250_000].join(",")
            ),
            Kept(2, false),
        ),
        // Each argument's type is stored.
        (
            "a call with many arguments of known type",
            format!(
                "class C {{ void m() {{ f({}); }} }}",
                vec!["1"; 250_000].join(",")
            ),
            Kept(2, false),
        ),
        (
            "a variable with a long type name, used many times",
            format!(
                "class C {{ void m({} v) {{ {} }} }}",
                "B".repeat(14_000),
                "v.f();".repeat(100_000)
            ),
            Kept(2, true),
        ),
        (
            "a long import, given to many calls",
            format!(
                "import {}B; class C {{ void m(B b) {{ {} }} }}",
                segments(16_000),
                "f(b,b,b,b);".repeat(50_000)
            ),
            Kept(2, true),
        ),
        // The type is read once: over 1 GB, were it read again for each variable.
        (
            "a long type shared by many variables",
            format!(
                "class C {{ {}B {}; }}",
                segments(17_000),
                vec!["x"; 6_000].join(",")
            ),
            Kept(1, true),
        ),
        // What each scope declares is kept while it is open.
        (
            "calls inside many nested types",
            format!(
                "{}{}{}",
                "class A { class Q { } ".repeat(250),
                "Object o = f(".to_owned() + &vec!["new Z()"; 30_000].join(",") + ");",
                "}".repeat(250)
            ),
            Kept(500, false),
        ),
        (
            "many calls",
            format!("class C {{ void m() {{ {} }} }}", "b();".repeat(100_000)),
            Kept(2, false),
        ),
        (
            "many imports",
            "import a.B; ".repeat(80_000) + "class C { }",
            Kept(1, true),
        ),
        // Each receiver holds every one inside it: 13 GB of text, were they all read.
        (
            "receivers inside receivers",
            format!(
                "class C {{ void m() {{ {}null{}; }} }}",
                "new T<@A(v = ".repeat(26_000),
                ") X>().m()".repeat(26_000)
            ),
            Kept(2, true),
        ),
        (
            "annotations deep inside types with a Lombok import",
            format!(
                "import lombok.*; {} @interface Z {{ }} {} {}",
                repeat(200, |i| format!("class C{i} {{ ")),
                "@Z int x; ".repeat(90_000),
                "}".repeat(200)
            ),
            Kept(201, false),
        ),
        // The most a file was seen to cost: as many of these as the parse limit lets through, and
        // core adds a problem for each repeat of an id.
        (
            SHORTEST,
            format!("record R() {{ {} }}", "R{}".repeat(440_000)),
            Kept(2, true),
        ),
    ];

    let mut registry = PackRegistry::new();
    registry
        .register(Box::new(JavaPack::new()))
        .expect("register the Java pack");
    for (what, source, expected) in files {
        let before = NOW.load(SeqCst);
        PEAK.store(before, SeqCst);
        ASKED.store(0, SeqCst);
        let (_, result) = registry
            .extract("Test.java", source.as_bytes())
            .expect("the Java pack claims .java");
        let held = PEAK.load(SeqCst) - before;
        match (&result, expected) {
            (Err(PackError { message, .. }), Refused) => {
                assert!(message.contains("limit of 16777216"), "{what}: {message}");
            }
            (Ok(x), Kept(definitions, flagged)) => {
                assert_eq!(
                    (x.definitions.len(), x.is_flagged()),
                    (definitions, flagged),
                    "{what}: {:?}",
                    x.problems
                );
            }
            (Err(e), Kept(..)) => panic!("{what}: refused: {e}"),
            (Ok(x), Refused) => panic!("{what}: kept {} definitions", x.definitions.len()),
        }
        let (most, most_asked) = if what == SHORTEST {
            (320, 1_024)
        } else {
            (64, 256)
        };
        assert!(held < most * MIB, "{what}: held {held} bytes");
        let asked = ASKED.load(SeqCst);
        assert!(
            asked < most_asked * MIB,
            "{what}: asked for {asked} bytes in all"
        );
    }
}
