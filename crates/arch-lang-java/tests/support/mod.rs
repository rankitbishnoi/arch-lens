//! The Spring sample fixture: where its files are, building its history, and reading its golden
//! node lists.
//!
//! The history is built by the fixture's own `build-history.sh`, which carries the hermetic git
//! environment itself, so a person running it by hand gets the same commits as the tests.

#![allow(
    dead_code,
    reason = "each test binary uses a different part of the support code"
)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

pub mod list;

/// Path of a changed file the ticket branch touches, relative to the project root.
pub const SERVICE: &str = "src/main/java/com/acme/articles/service/ArticleService.java";

/// The fixture directory: `base/`, `ticket/`, `golden/` and the history script.
pub fn sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spring-sample")
}

/// The JUnit stub the fixture's tests compile against. Kept outside the fixture on purpose.
pub fn junit_stub() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/junit-stub")
}

/// A path for one test under the target's temp dir, removed first and not created.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("spring-sample")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("remove the old scratch directory");
    }
    std::fs::create_dir_all(dir.parent().expect("a parent")).expect("create the scratch root");
    dir
}

/// Runs `build-history.sh` into `dest` with nothing from the caller's environment but `PATH`.
pub fn run_history_script(dest: &Path) -> std::process::Output {
    Command::new("sh")
        .arg(sample().join("build-history.sh"))
        .arg(dest)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("run sh")
}

/// Builds the fixture's history in a fresh directory named `name`; panics if the script fails.
pub fn build_history(name: &str) -> PathBuf {
    let dest = scratch(name);
    let out = run_history_script(&dest);
    assert!(
        out.status.success(),
        "build-history.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    dest
}

/// Runs `git` in `dir` with the same hermetic environment the script uses; returns trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let parent = dir.parent().expect("a parent");
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", parent)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CEILING_DIRECTORIES", parent)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Which version of the fixture to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// `base/`, the `main` commit.
    Base,
    /// `base/` with `ticket/` laid over it, the `ticket` branch.
    Ticket,
}

/// The text of `path` (relative to the project root) in `version`, if the file exists.
pub fn source(version: Version, path: &str) -> Option<String> {
    let overlay = sample().join("ticket").join(path);
    let file = if version == Version::Ticket && overlay.is_file() {
        overlay
    } else {
        sample().join("base").join(path)
    };
    std::fs::read_to_string(file).ok()
}

/// Every `.java` file of the project, relative to its root, sorted. The overlay never adds or
/// deletes files, so both versions have the same list.
pub fn java_files() -> Vec<String> {
    java_files_under(&sample().join("base"))
}

/// One line of a golden node list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Node {
    /// The node ID, such as `java:com.acme.articles.Application`.
    pub id: String,
    /// The file that declares it, relative to the project root.
    pub path: String,
}

/// The raw text of `golden/<name>`.
pub fn golden_text(name: &str) -> String {
    std::fs::read_to_string(sample().join("golden").join(name)).expect("read a golden file")
}

/// Parses a golden node list: `#` comment lines at the top only, then one `<id>\t<path>` per
/// line, no blank lines, no surrounding whitespace, ending in a newline.
pub fn parse_golden(text: &str) -> Result<Vec<Node>, String> {
    if !text.ends_with('\n') {
        return Err("the file does not end in a newline".into());
    }
    let mut nodes = Vec::new();
    let mut in_header = true;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.starts_with('#') {
            if !in_header {
                return Err(format!("line {n}: a comment after the first node"));
            }
            continue;
        }
        in_header = false;
        if line.trim() != line || line.is_empty() {
            return Err(format!(
                "line {n}: blank, or leading or trailing whitespace"
            ));
        }
        let mut parts = line.split('\t');
        let (Some(id), Some(path), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("line {n}: not exactly <id> TAB <path>"));
        };
        if id.is_empty() || path.is_empty() || id.contains(' ') || path.contains(' ') {
            return Err(format!("line {n}: an empty field or a space"));
        }
        nodes.push(Node {
            id: id.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(nodes)
}

/// The parsed golden list `golden/<name>`; panics if it is malformed.
pub fn golden(name: &str) -> Vec<Node> {
    parse_golden(&golden_text(name)).unwrap_or_else(|e| panic!("golden/{name}: {e}"))
}

/// One line of a golden edge list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    /// The calling node's ID.
    pub from: String,
    /// The called node's ID.
    pub to: String,
    /// `resolved` or `guessed`.
    pub label: String,
}

/// Parses a golden edge list: `#` comment lines at the top only, then one
/// `<from>\t<to>\t<label>` per line, no blank lines, no surrounding whitespace, ending in a
/// newline.
pub fn parse_golden_edges(text: &str) -> Result<Vec<Edge>, String> {
    if !text.ends_with('\n') {
        return Err("the file does not end in a newline".into());
    }
    let mut edges = Vec::new();
    let mut in_header = true;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.starts_with('#') {
            if !in_header {
                return Err(format!("line {n}: a comment after the first edge"));
            }
            continue;
        }
        in_header = false;
        if line.trim() != line || line.is_empty() {
            return Err(format!(
                "line {n}: blank, or leading or trailing whitespace"
            ));
        }
        let mut parts = line.split('\t');
        let (Some(from), Some(to), Some(label), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(format!("line {n}: not exactly <from> TAB <to> TAB <label>"));
        };
        if from.is_empty() || to.is_empty() || from.contains(' ') || to.contains(' ') {
            return Err(format!("line {n}: an empty field or a space"));
        }
        if !matches!(label, "resolved" | "guessed") {
            return Err(format!(
                "line {n}: the label is neither resolved nor guessed"
            ));
        }
        edges.push(Edge {
            from: from.to_owned(),
            to: to.to_owned(),
            label: label.to_owned(),
        });
    }
    Ok(edges)
}

/// The parsed golden edge list `golden/<name>`; panics if it is malformed.
pub fn golden_edges(name: &str) -> Vec<Edge> {
    parse_golden_edges(&golden_text(name)).unwrap_or_else(|e| panic!("golden/{name}: {e}"))
}

/// The `java-edges` fixture directory: small javac-valid files for the ID rule's edge cases.
pub fn edges() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/java-edges")
}

/// Every `.java` file under `dir`, relative to it with `/` separators, sorted.
pub fn java_files_under(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read a fixture directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_some_and(|e| e == "java") {
                let rel = path.strip_prefix(root).expect("under the root");
                out.push(rel.to_str().expect("a UTF-8 path").replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Runs the Java pack on `source` with core's checks applied, as a run would.
pub fn extract(source: &[u8]) -> arch_core::extract::FileExtraction {
    let mut registry = arch_core::extract::PackRegistry::new();
    registry
        .register(Box::new(arch_lang_java::JavaPack::new()))
        .expect("register the Java pack");
    let (_, result) = registry
        .extract("Test.java", source)
        .expect("the Java pack claims .java");
    result.expect("the pack returns an extraction")
}

/// The ids the Java pack extracts from `source`, in canonical order.
pub fn ids(source: &str) -> Vec<String> {
    extract(source.as_bytes())
        .definitions
        .into_iter()
        .map(|d| d.id)
        .collect()
}

/// The ids extracted from `source` that start with `prefix`, with the prefix removed.
pub fn ids_under(source: &str, prefix: &str) -> Vec<String> {
    ids(source)
        .into_iter()
        .filter_map(|id| id.strip_prefix(prefix).map(str::to_owned))
        .collect()
}

/// The binary names of the class files under `dir` (`p/Outer$1Local.class` gives
/// `p.Outer$1Local`).
pub fn class_names(dir: &Path) -> std::collections::BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).expect("read a class directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.extension().is_some_and(|e| e == "class") {
                let rel = path.strip_prefix(root).expect("under the root");
                let rel = rel.to_str().expect("a UTF-8 path").replace('\\', "/");
                let name = rel.strip_suffix(".class").expect("a class file");
                out.insert(name.replace('/', "."));
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

/// Whether a binary name has an all-digit segment: an anonymous class, or something inside one.
pub fn is_anonymous(binary: &str) -> bool {
    binary
        .split('$')
        .skip(1)
        .any(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `javac` can run; panics instead of skipping when `ARCH_LENS_REQUIRE_JAVAC` is set.
pub fn javac_available() -> bool {
    let found = Command::new("javac")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    let required =
        std::env::var("ARCH_LENS_REQUIRE_JAVAC").is_ok_and(|v| !v.is_empty() && v != "0");
    if !found {
        assert!(
            !required,
            "javac not found and ARCH_LENS_REQUIRE_JAVAC is set"
        );
        // Straight to stderr: the test harness captures `eprintln!` from passing tests, which
        // would hide the skip.
        let _ = writeln!(std::io::stderr(), "skipped: javac not found");
    }
    found
}

/// One `invoke*` instruction: owner (binary name), method name, and the simple names of its
/// parameter types with `[]` per array dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invoke {
    pub owner: String,
    pub name: String,
    pub params: Vec<String>,
}

/// The simple names of the types in a JVM method descriptor's parameter list.
fn descriptor_params(descriptor: &str) -> Vec<String> {
    let inside = descriptor
        .strip_prefix('(')
        .and_then(|d| d.split_once(')'))
        .map_or("", |(p, _)| p);
    let mut out = Vec::new();
    let mut chars = inside.chars().peekable();
    let mut dims = 0;
    while let Some(c) = chars.next() {
        let base = match c {
            '[' => {
                dims += 1;
                continue;
            }
            'J' => "long".to_owned(),
            'I' => "int".to_owned(),
            'Z' => "boolean".to_owned(),
            'B' => "byte".to_owned(),
            'C' => "char".to_owned(),
            'S' => "short".to_owned(),
            'F' => "float".to_owned(),
            'D' => "double".to_owned(),
            'L' => {
                let name: String = chars.by_ref().take_while(|c| *c != ';').collect();
                name.replace(['/', '$'], ".")
            }
            other => panic!("unexpected descriptor character {other:?} in {descriptor}"),
        };
        out.push(format!("{base}{}", "[]".repeat(dims)));
        dims = 0;
    }
    out
}

/// The last segment of a type name written with `.`, `/` or `$`, generics left out.
fn simple_name(name: &str) -> String {
    let name = name.split('<').next().unwrap_or(name);
    name.rsplit(['.', '/', '$'])
        .next()
        .unwrap_or(name)
        .to_owned()
}

/// The parameter types of a callable id, as written there.
fn id_params_written(member: &str) -> Vec<String> {
    let inside = member
        .split_once('(')
        .map_or("", |(_, rest)| rest.trim_end_matches(')'));
    if inside.is_empty() {
        return Vec::new();
    }
    inside.split(',').map(str::to_owned).collect()
}

/// The parameter types of a callable id, as simple names.
fn id_params(id: &str) -> Vec<String> {
    let inside = id
        .split_once('(')
        .map_or("", |(_, rest)| rest.trim_end_matches(')'));
    if inside.is_empty() {
        return Vec::new();
    }
    inside
        .split(',')
        .map(|p| {
            let dims = p.matches("[]").count();
            format!(
                "{}{}",
                simple_name(p.trim_end_matches("[]")),
                "[]".repeat(dims)
            )
        })
        .collect()
}

/// A method javac wrote: class binary name, method name (`<init>` for a constructor), and
/// parameter simple names.
pub type Method = (String, String, Vec<String>);

/// The invocations in each method of every class javac wrote.
pub fn invokes_by_method(classes: &Path, prefix: &str) -> Vec<(Method, Vec<Invoke>)> {
    let mut out = Vec::new();
    for class in class_names(classes) {
        if !class.starts_with(prefix) {
            continue;
        }
        let file = classes.join(format!("{}.class", class.replace('.', "/")));
        let output = Command::new("javap")
            .args(["-c", "-p"])
            .arg(&file)
            .output()
            .expect("run javap");
        assert!(
            output.status.success(),
            "javap failed on {}",
            file.display()
        );
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let simple_class = simple_name(&class);
        let mut current: Option<(Method, Vec<Invoke>)> = None;
        for line in text.lines() {
            let is_header = line.starts_with("  ")
                && !line.starts_with("   ")
                && line.contains('(')
                && line.trim_end().ends_with(';');
            if is_header {
                if let Some(done) = current.take() {
                    out.push(done);
                }
                let (before, after) = line.split_once('(').expect("a parameter list");
                let name = before.rsplit(' ').next().expect("a method name");
                let name = if simple_name(name) == simple_class && !name.contains("lambda$") {
                    "<init>".to_owned()
                } else {
                    name.to_owned()
                };
                let inside = after.split_once(')').map_or("", |(p, _)| p);
                let params: Vec<String> = if inside.is_empty() {
                    Vec::new()
                } else {
                    inside
                        .split(", ")
                        .map(|p| {
                            let p = p.replace("...", "[]");
                            let dims = p.matches("[]").count();
                            format!(
                                "{}{}",
                                simple_name(p.trim_end_matches("[]")),
                                "[]".repeat(dims)
                            )
                        })
                        .collect()
                };
                current = Some(((class.clone(), name, params), Vec::new()));
                continue;
            }
            let Some((_, comment)) = line.split_once("// ") else {
                continue;
            };
            if !line.contains("invoke") {
                continue;
            }
            let Some(target) = comment
                .strip_prefix("Method ")
                .or_else(|| comment.strip_prefix("InterfaceMethod "))
            else {
                continue;
            };
            let (owner_name, descriptor) = target.split_once(':').expect("owner.name:descriptor");
            // javac leaves the owner out when it is the class itself.
            let (owner, name) = owner_name
                .rsplit_once('.')
                .map_or((class.clone(), owner_name), |(o, n)| {
                    (o.replace('/', "."), n)
                });
            if let Some((_, invokes)) = current.as_mut() {
                invokes.push(Invoke {
                    owner,
                    name: name.trim_matches('"').to_owned(),
                    params: descriptor_params(descriptor),
                });
            }
        }
        if let Some(done) = current.take() {
            out.push(done);
        }
    }
    out
}

/// The full name, with `.` for `$`, that a parameter type written in callable `owner`'s id
/// stands for, among the classes javac wrote: a member type of `owner` or a class around it,
/// then a type of its package, then `java.lang`.
fn full_param(param: &str, owner: &str, classes: &std::collections::BTreeSet<String>) -> String {
    let dims = param.matches("[]").count();
    let element = param.trim_end_matches("[]");
    let brackets = "[]".repeat(dims);
    let primitive = [
        "boolean", "byte", "char", "short", "int", "long", "float", "double",
    ];
    if primitive.contains(&element) || element.contains('.') {
        return format!("{element}{brackets}");
    }
    let mut scope = owner.to_owned();
    loop {
        let member = format!("{scope}${element}");
        if classes.contains(&member) {
            return format!("{}{brackets}", member.replace('$', "."));
        }
        match scope.rsplit_once('$') {
            Some((outer, _)) => scope = outer.to_owned(),
            None => break,
        }
    }
    let package = owner.rsplit_once('.').map_or("", |(p, _)| p);
    let in_package = format!("{package}.{element}");
    if classes.contains(&in_package) {
        return format!("{in_package}{brackets}");
    }
    format!("java.lang.{element}{brackets}")
}

/// Whether `invoke` is a constructor of an inner class that takes its outer instance first
/// and then exactly `params`: only one extra parameter, only for a nested class.
fn outer_instance_first(invoke: &Invoke, class: &str, name: &str, params: &[String]) -> bool {
    let outer = class.rsplit_once('$').map(|(o, _)| o.replace('$', "."));
    name == "<init>"
        && invoke.params.len() == params.len() + 1
        && invoke.params.first().map(String::as_str) == outer.as_deref()
        && invoke.params.get(1..) == Some(params)
}

/// Checks that javac compiled a call from callable `from` to callable `to` (ids without the
/// `java:` prefix): `from`'s method, or a lambda javac moved out of it, invokes `to`'s class,
/// name and parameter types. An inner class's constructor may take its outer instance first, and
/// nothing else extra.
pub fn javac_calls(
    methods: &[(Method, Vec<Invoke>)],
    classes: &std::collections::BTreeSet<String>,
    from: &str,
    to: &str,
) -> Result<(), String> {
    let (from_class, from_member) = from.split_once('#').ok_or("not a callable")?;
    let from_name = from_member.split('(').next().unwrap_or_default();
    let from_params = id_params(from_member);
    let invokes: Vec<&Invoke> = methods
        .iter()
        .filter(|((class, name, params), _)| {
            class == from_class
                && ((name == from_name && *params == from_params)
                    || name.starts_with(&format!("lambda${from_name}$")))
        })
        .flat_map(|(_, invokes)| invokes)
        .collect();
    if invokes.is_empty() {
        return Err(format!("no method of javac's for {from}"));
    }
    let (to_class, to_member) = to.split_once('#').ok_or("not a callable")?;
    let to_name = to_member.split('(').next().unwrap_or_default();
    let to_params: Vec<String> = id_params_written(to_member)
        .iter()
        .map(|p| full_param(p, to_class, classes))
        .collect();
    let found = invokes.iter().any(|i| {
        i.owner == to_class
            && i.name == to_name
            && (i.params == to_params || outer_instance_first(i, to_class, to_name, &to_params))
    });
    if found {
        Ok(())
    } else {
        Err(format!(
            "javac compiled no call from {from} to {to}: {invokes:#?}"
        ))
    }
}

/// Writes `files` under `dir`.
pub fn write_files(dir: &Path, files: &[(String, String)]) {
    for (path, text) in files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().expect("a parent")).expect("create parents");
        std::fs::write(full, text).expect("write a file");
    }
}

/// A registry with the Java pack.
pub fn registry() -> arch_core::extract::PackRegistry {
    let mut registry = arch_core::extract::PackRegistry::new();
    registry
        .register(Box::new(arch_lang_java::JavaPack::new()))
        .expect("register the Java pack");
    registry
}

/// An index of a new repository that holds `files`, and the name of its list.
pub fn indexed(
    name: &str,
    files: &[(String, String)],
    options: arch_core::index::IndexOptions,
) -> (arch_core::index::Index, String) {
    use arch_core::git_reader::{GitReader, PathFilter, Source};
    let dir = scratch(name);
    std::fs::create_dir_all(&dir).expect("create the repository");
    git(&dir, &["init", "-q", "-b", "main"]);
    write_files(&dir, files);
    git(&dir, &["add", "-A"]);
    let who = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.com",
    ];
    git(&dir, &[&who[..], &["commit", "-q", "-m", "files"]].concat());
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let folder = scratch(&format!("{name}-index"));
    let mut index = arch_core::index::Index::open_with(folder, options).expect("open the index");
    let source = Source::Ref("main".into());
    let report = index
        .index_source(&handle, &source, &PathFilter::all(), &registry())
        .expect("index");
    (index, report.list)
}
