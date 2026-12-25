//! The Spring sample's hand-written golden node lists: well-formed, Java ID rule syntax, and
//! consistent with the fixture's source by name.
//!
//! These checks cannot tell whether a list is complete or whether each parameter type was
//! erased and qualified correctly: that needs an extractor to compare with, and is checked
//! where Java definitions are extracted.

mod support;

use std::collections::BTreeSet;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use support::{
    Node, SERVICE, Version, build_history, golden, golden_edges, java_files, parse_golden,
    parse_golden_edges, source,
};

const GOLDENS: [(&str, Version); 2] = [
    ("base.nodes", Version::Base),
    ("ticket.nodes", Version::Ticket),
];

// ------------------------------------------------------------------ ID syntax

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A segment after the top-level type: a member type's name, or a local type's `<k>Name` with k
/// from 1 and no leading zero. A bare number (an anonymous class) is not a node.
fn is_type_segment(s: &str) -> bool {
    let name = s.trim_start_matches(|c: char| c.is_ascii_digit());
    let k = &s[..s.len() - name.len()];
    (k.is_empty() || !k.starts_with('0')) && is_identifier(name)
}

fn is_dotted_name(s: &str) -> bool {
    s.split('.').all(is_identifier)
}

/// A parameter type: a primitive, simple or dotted name, then any number of `[]`.
fn check_param(p: &str) -> Result<(), String> {
    let base = p.trim_end_matches("[]");
    if is_dotted_name(base) {
        Ok(())
    } else {
        Err(format!(
            "parameter type {p:?} is not a name followed by []s"
        ))
    }
}

/// The syntax of a Java node ID under the agreed rule: `java:` + package + `Type($Inner|$<k>Local)*`,
/// then optionally `#name(params)` or `#<init>(params)`, params comma-separated with no spaces,
/// generics or varargs.
fn check_id(id: &str) -> Result<(), String> {
    let rest = id
        .strip_prefix("java:")
        .ok_or_else(|| format!("{id}: no java: prefix"))?;
    let (class, member) = match rest.split_once('#') {
        Some((c, m)) => (c, Some(m)),
        None => (rest, None),
    };
    let (package, types) = class
        .rsplit_once('.')
        .ok_or_else(|| format!("{id}: no package"))?;
    if !is_dotted_name(package) {
        return Err(format!("{id}: bad package {package:?}"));
    }
    let mut chain = types.split('$');
    let top_level_ok = chain.next().is_some_and(is_identifier);
    if !top_level_ok || !chain.all(is_type_segment) {
        return Err(format!("{id}: bad type chain {types:?}"));
    }
    if let Some(member) = member {
        let (name, params) = member
            .split_once('(')
            .ok_or_else(|| format!("{id}: no parameter list"))?;
        let params = params
            .strip_suffix(')')
            .ok_or_else(|| format!("{id}: parameter list not closed at the end"))?;
        if name != "<init>" && !is_identifier(name) {
            return Err(format!("{id}: bad member name {name:?}"));
        }
        if !params.is_empty() {
            for p in params.split(',') {
                check_param(p).map_err(|e| format!("{id}: {e}"))?;
            }
        }
    }
    Ok(())
}

fn param_count(id: &str) -> Option<usize> {
    let (_, member) = id.split_once('#')?;
    let params = member.split_once('(')?.1.strip_suffix(')')?;
    Some(if params.is_empty() {
        0
    } else {
        params.split(',').count()
    })
}

// ------------------------------------------------------------------ source by name

/// Splits `java:pkg.A$B#m(..)` into the package, the type chain and the member name.
fn parts(id: &str) -> (&str, Vec<&str>, Option<&str>) {
    let rest = id.strip_prefix("java:").expect("checked prefix");
    let (class, member) = match rest.split_once('#') {
        Some((c, m)) => (c, Some(m.split_once('(').expect("checked").0)),
        None => (rest, None),
    };
    let (package, types) = class.rsplit_once('.').expect("checked package");
    (package, types.split('$').collect(), member)
}

fn followed_by_boundary(text: &str, at: usize) -> bool {
    text[at..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

fn declares_type(source: &str, name: &str) -> bool {
    ["class", "interface", "enum", "record"].iter().any(|kw| {
        let needle = format!("{kw} {name}");
        source
            .match_indices(&needle)
            .any(|(at, _)| followed_by_boundary(source, at + needle.len()))
    })
}

/// The number of parameters in a declaration's list, starting just after its `(`.
fn arity(after_paren: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut commas = 0;
    let mut any = false;
    for c in after_paren.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => commas += 1,
            ')' if depth == 0 => return Some(if any { commas + 1 } else { 0 }),
            c if !c.is_whitespace() => any = true,
            _ => {}
        }
    }
    None
}

const MODIFIERS: [&str; 9] = [
    "public",
    "protected",
    "private",
    "static",
    "final",
    "abstract",
    "synchronized",
    "default",
    "native",
];

/// The arities of every declaration of `name` in `source`. A declaration is `name(` on a line
/// where what comes before is modifiers only (a constructor) or modifiers plus a return type
/// (a method), not a call, an assignment or a `return`.
fn declared_arities(source: &str, name: &str, constructor: bool) -> Vec<usize> {
    let needle = format!("{name}(");
    let mut found = Vec::new();
    for line in source.lines() {
        for (at, _) in line.match_indices(&needle) {
            let before = line[..at].trim();
            if at > 0 && !line[..at].ends_with(' ') {
                continue; // `.name(` or part of a longer identifier
            }
            if before.starts_with("return") || before.contains('=') || before.ends_with("new") {
                continue;
            }
            let words: Vec<&str> = before.split_whitespace().collect();
            let non_modifiers = words.iter().filter(|w| !MODIFIERS.contains(w)).count();
            let shape_ok = if constructor {
                non_modifiers == 0
            } else {
                non_modifiers >= 1
            };
            if shape_ok && let Some(n) = arity(&line[at + needle.len()..]) {
                found.push(n);
            }
        }
    }
    found
}

fn check_in_source(node: &Node, version: Version) -> Result<(), String> {
    let id = &node.id;
    let text =
        source(version, &node.path).ok_or_else(|| format!("{id}: {} does not exist", node.path))?;
    let (package, types, member) = parts(id);
    let stem = node
        .path
        .rsplit('/')
        .next()
        .and_then(|f| f.strip_suffix(".java"))
        .unwrap_or_default();
    if types[0] != stem {
        return Err(format!(
            "{id}: the outermost type is not {stem}, the file's top-level type"
        ));
    }
    if !text.contains(&format!("package {package};")) {
        return Err(format!("{id}: {} is not in package {package}", node.path));
    }
    for t in &types {
        // A local type's segment is `<k>Name`; the source declares `Name`.
        let t = t.trim_start_matches(|c: char| c.is_ascii_digit());
        if !declares_type(&text, t) {
            return Err(format!("{id}: no type {t} declared in {}", node.path));
        }
    }
    if let Some(member) = member {
        let (name, constructor) = if member == "<init>" {
            let last = types.last().expect("a type");
            (last.trim_start_matches(|c: char| c.is_ascii_digit()), true)
        } else {
            (member, false)
        };
        let want = param_count(id).expect("checked parameter list");
        let arities = declared_arities(&text, name, constructor);
        if !arities.contains(&want) {
            return Err(format!(
                "{id}: no declaration of {name} with {want} parameter(s) in {} (found {arities:?})",
                node.path
            ));
        }
    }
    Ok(())
}

fn ids(nodes: &[Node]) -> BTreeSet<&str> {
    nodes.iter().map(|n| n.id.as_str()).collect()
}

// ------------------------------------------------------------------ tests

#[test]
fn goldens_are_sorted_unique_and_clean() {
    for (name, _) in GOLDENS {
        let nodes = golden(name);
        assert!(!nodes.is_empty(), "{name} lists no nodes");
        for pair in nodes.windows(2) {
            assert!(
                pair[0].id < pair[1].id,
                "{name}: {} must sort strictly before {}",
                pair[0].id,
                pair[1].id
            );
        }
        for n in &nodes {
            assert!(
                n.path.starts_with("src/"),
                "{name}: {} is not under src/",
                n.path
            );
            assert!(
                n.path.ends_with(".java"),
                "{name}: {} is not a .java file",
                n.path
            );
        }
    }
}

#[test]
fn golden_parser_rejects_malformed_lines() {
    let ok = "# header\njava:a.B\tsrc/a/B.java\n";
    assert!(parse_golden(ok).is_ok());
    for bad in [
        "java:a.B\tsrc/a/B.java",                             // no final newline
        "java:a.B src/a/B.java\n",                            // space, not a tab
        "java:a.B\tsrc/a/B.java\textra\n",                    // three fields
        "java:a.B\tsrc/a/B.java\n\njava:a.C\tsrc/a/C.java\n", // blank line
        "java:a.B\tsrc/a/B.java\n# late comment\n",           // comment after nodes
        "java:a.B\tsrc/a/B.java \n",                          // trailing space
    ] {
        assert!(parse_golden(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn golden_ids_follow_rule_d_syntax() {
    for (name, _) in GOLDENS {
        for n in golden(name) {
            if let Err(e) = check_id(&n.id) {
                panic!("{name}: {e}");
            }
        }
    }
}

#[test]
fn rule_d_syntax_rejects_bad_ids() {
    for good in [
        "java:a.b.C",
        "java:a.C$D",
        "java:a.C#<init>()",
        "java:a.C#m(int,String[][],java.util.Map.Entry)",
        "java:a.C$1Local",
        "java:a.C$12Local#m()",
        "java:a.C$Member$1Local$Inner",
    ] {
        assert_eq!(check_id(good), Ok(()), "{good}");
    }
    for bad in [
        "a.C",                                // no prefix
        "java:C",                             // no package
        "java:a.C#m(java.util.List<String>)", // generics kept
        "java:a.C#m(String...)",              // varargs kept
        "java:a.C#m(int, String)",            // space
        "java:a.C#m(a.B$C)",                  // binary name in a parameter
        "java:a.C#m(int,)",                   // empty parameter
        "java:a.C#m",                         // no parameter list
        "java:a.C#m(int",                     // unclosed
        "java:a..C",                          // empty package part
        "java:a.C$",                          // empty inner name
        "java:a.C#<clinit>()",                // not a member name
        "java:a.C$1",                         // an anonymous class
        "java:a.C$0Local",                    // local classes count from 1
        "java:a.C$01Local",                   // leading zero
        "java:a.1C",                          // a top-level type with a number
    ] {
        assert!(check_id(bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn golden_nodes_exist_in_source_by_name() {
    for (name, version) in GOLDENS {
        for n in golden(name) {
            if let Err(e) = check_in_source(&n, version) {
                panic!("{name}: {e}");
            }
        }
    }
}

#[test]
fn source_check_rejects_nodes_that_are_not_there() {
    let service = SERVICE.to_owned();
    for (id, path) in [
        (
            "java:com.acme.articles.service.ArticleService#missing()",
            service.clone(),
        ),
        (
            "java:com.acme.articles.service.ArticleService#find(long,long)",
            service.clone(),
        ),
        (
            "java:com.acme.articles.other.ArticleService",
            service.clone(),
        ),
        (
            "java:com.acme.articles.service.ArticleService$Cache",
            service.clone(),
        ),
        (
            "java:com.acme.articles.service.ArticleService#<init>()",
            service.clone(),
        ),
        (
            "java:com.acme.articles.repository.Entry",
            "src/main/java/com/acme/articles/repository/CachingArticleRepository.java".to_owned(),
        ),
        (
            "java:com.acme.articles.service.ArticleService#nope()",
            "src/nope.java".to_owned(),
        ),
    ] {
        let node = Node {
            id: id.to_owned(),
            path,
        };
        assert!(
            check_in_source(&node, Version::Base).is_err(),
            "accepted {id}"
        );
    }
    let removed = Node {
        id: "java:com.acme.articles.service.ArticleService#count()".to_owned(),
        path: service,
    };
    assert!(check_in_source(&removed, Version::Base).is_ok());
    assert!(check_in_source(&removed, Version::Ticket).is_err());
}

#[test]
fn every_java_file_has_its_top_level_type() {
    let files = java_files();
    assert!(!files.is_empty());
    for (name, _) in GOLDENS {
        let nodes = golden(name);
        for file in &files {
            let stem = file.rsplit('/').next().unwrap().trim_end_matches(".java");
            assert!(
                nodes
                    .iter()
                    .any(|n| n.path == *file && n.id.ends_with(&format!(".{stem}"))),
                "{name}: no node for the top-level type of {file}"
            );
        }
        for n in &nodes {
            assert!(
                files.contains(&n.path),
                "{name}: {} is not a fixture file",
                n.path
            );
        }
    }
}

#[test]
fn fixture_has_each_required_construct() {
    let nodes = golden("base.nodes");
    let all = ids(&nodes);
    let text = |path: &str| source(Version::Base, path).expect("a fixture file");
    let path_of = |id: &str| {
        nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap_or_else(|| panic!("{id} is not in the golden"))
            .path
            .clone()
    };

    // An inner (non-static) member class.
    let inner = "java:com.acme.articles.repository.CachingArticleRepository$Entry";
    assert!(all.contains(inner));
    let caching = text(&path_of(inner));
    assert!(
        caching.contains("    class Entry {"),
        "Entry is not a non-static member class"
    );

    // Local classes: two of one name in different methods of one class, numbered in source
    // order, and one in a method of a member class.
    let caching = "java:com.acme.articles.repository.CachingArticleRepository";
    for (local, method, declared) in [
        (
            "$1Lookup",
            "findById(long id)",
            "boolean matches(Article article)",
        ),
        (
            "$2Lookup",
            "findBySlug(String slug)",
            "boolean matches(String wanted)",
        ),
        ("$Entry$1Age", "isFresh(long now)", "long of(long at)"),
    ] {
        let id = format!("{caching}{local}");
        assert!(all.contains(id.as_str()), "missing local class {id}");
        let source = text(&path_of(&id));
        let opens = source.find(method).unwrap_or_else(|| panic!("no {method}"));
        let declares = source
            .find(declared)
            .unwrap_or_else(|| panic!("no {declared}"));
        let next_method = source[opens + method.len()..]
            .find("    public ")
            .map_or(source.len(), |at| opens + method.len() + at);
        assert!(
            opens < declares && declares < next_method,
            "{id}'s {declared} is not inside {method}"
        );
    }

    // Overloads: one method name with two parameter lists.
    let mut by_name = std::collections::BTreeMap::<&str, usize>::new();
    for id in all.iter().filter(|id| id.contains('#')) {
        *by_name.entry(id.split_once('(').unwrap().0).or_default() += 1;
    }
    assert!(by_name.values().any(|&n| n >= 2), "no overloaded method");

    // A record, an enum and an interface.
    for (id, keyword) in [
        (
            "java:com.acme.articles.model.Article",
            "public record Article(",
        ),
        (
            "java:com.acme.articles.model.ArticleStatus",
            "public enum ArticleStatus ",
        ),
        (
            "java:com.acme.articles.repository.ArticleRepository",
            "public interface ArticleRepository ",
        ),
    ] {
        assert!(
            text(&path_of(id)).contains(keyword),
            "{id} is not declared as {keyword:?}"
        );
    }

    // An interface with exactly two implementations.
    let implementations = java_files()
        .iter()
        .filter(|f| text(f).contains("implements ArticleRepository"))
        .count();
    assert_eq!(implementations, 2);

    // Controller -> service -> repository, each injected through the constructor.
    for id in [
        "java:com.acme.articles.web.ArticleController#<init>(com.acme.articles.service.ArticleService)",
        "java:com.acme.articles.service.ArticleService#<init>(com.acme.articles.repository.ArticleRepository)",
        "java:com.acme.articles.repository.CachingArticleRepository#<init>(ArticleRepository)",
    ] {
        assert!(all.contains(id), "missing constructor injection {id}");
    }

    // Unit tests under src/test.
    assert!(
        nodes
            .iter()
            .any(|n| n.path.starts_with("src/test/java/") && n.id.contains("Test#")),
        "no test methods under src/test"
    );
}

#[test]
fn goldens_leave_out_lambdas_and_anonymous_classes() {
    // The source keeps one anonymous class and lambdas on purpose: they are the cases an
    // extractor must not turn into nodes.
    for (name, version) in GOLDENS {
        let service = source(version, SERVICE).expect("the service");
        assert!(
            service.contains("new Comparator<Article>() {"),
            "{version:?}: the anonymous class is gone"
        );
        assert!(
            service.contains("public int compare(Article left, Article right) {"),
            "{version:?}: the anonymous class's method is gone"
        );
        assert!(
            service.contains("article -> "),
            "{version:?}: the lambda is gone"
        );
        for n in golden(name) {
            assert!(
                !n.id.contains("#compare("),
                "{name}: {} is declared inside an anonymous class",
                n.id
            );
            assert!(!n.id.contains("lambda"), "{name}: {} names a lambda", n.id);
        }
    }
}

#[test]
fn goldens_differ_by_the_ticket_change() {
    let base = golden("base.nodes");
    let ticket = golden("ticket.nodes");
    let (b, t) = (ids(&base), ids(&ticket));
    let removed: Vec<&str> = b.difference(&t).copied().collect();
    let added: Vec<&str> = t.difference(&b).copied().collect();
    assert_eq!(
        removed,
        ["java:com.acme.articles.service.ArticleService#count()"]
    );
    assert_eq!(
        added,
        ["java:com.acme.articles.service.ArticleService#normalise(String)"]
    );
    let changed = "java:com.acme.articles.service.ArticleService#find(String)";
    assert!(b.contains(changed) && t.contains(changed));

    // Every node the ticket touches sits in a file the history reports as changed.
    let dir = build_history("golden_diff");
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let changes = handle
        .changed_files(
            &Source::Ref("main".into()),
            &Source::Ref("ticket".into()),
            &PathFilter::all(),
        )
        .expect("diff");
    let changed_paths: BTreeSet<&str> = changes.changes.iter().map(|c| c.path()).collect();
    for id in removed
        .iter()
        .chain(&added)
        .chain(std::iter::once(&changed))
    {
        let path = base
            .iter()
            .chain(&ticket)
            .find(|n| n.id == *id)
            .expect("listed")
            .path
            .as_str();
        assert!(
            changed_paths.contains(path),
            "{id} is in {path}, which the ticket does not change"
        );
    }
}

// ------------------------------------------------------------------ edges

const EDGE_GOLDENS: [(&str, &str); 2] = [
    ("base.edges", "base.nodes"),
    ("ticket.edges", "ticket.nodes"),
];

#[test]
fn edge_goldens_are_sorted_unique_and_point_at_golden_nodes() {
    for (name, nodes) in EDGE_GOLDENS {
        let edges = golden_edges(name);
        assert!(!edges.is_empty(), "{name} lists no edges");
        let lines: Vec<String> = edges
            .iter()
            .map(|e| format!("{}\t{}\t{}", e.from, e.to, e.label))
            .collect();
        for pair in lines.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{name}: {} must sort before {}",
                pair[0],
                pair[1]
            );
        }
        assert!(edges.iter().all(|e| e.label == "guessed"), "{name}");
        let pairs: BTreeSet<(&str, &str)> = edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        assert_eq!(pairs.len(), edges.len(), "{name}: one edge per (from, to)");
        let nodes = golden(nodes);
        let ids = ids(&nodes);
        for e in &edges {
            for end in [&e.from, &e.to] {
                assert!(
                    ids.contains(end.as_str()),
                    "{name}: {end} is not a golden node"
                );
                assert!(end.contains('#'), "{name}: {end} is not a callable");
            }
        }
    }
}

#[test]
fn edge_golden_parser_rejects_malformed_lines() {
    let ok = "# header\njava:a.B#m()\tjava:a.B#n()\tresolved\n";
    assert!(parse_golden_edges(ok).is_ok());
    for bad in [
        "java:a.B#m()\tjava:a.B#n()\tresolved", // no final newline
        "java:a.B#m()\tjava:a.B#n()\tsure\n",   // unknown label
        "java:a.B#m()\tjava:a.B#n()\n",         // two fields
        "java:a.B#m() java:a.B#n()\tguessed\n", // space, not a tab
        "java:a.B#m()\tjava:a.B#n()\tguessed\n# late\n", // comment after edges
    ] {
        assert!(parse_golden_edges(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn edge_goldens_differ_by_the_ticket_change() {
    let set = |name| -> BTreeSet<String> {
        golden_edges(name)
            .into_iter()
            .map(|e| format!("{}\t{}\t{}", e.from, e.to, e.label))
            .collect()
    };
    let (base, ticket) = (set("base.edges"), set("ticket.edges"));
    let service = "java:com.acme.articles.service.ArticleService#";
    assert_eq!(
        base.difference(&ticket).cloned().collect::<Vec<_>>(),
        [format!(
            "{service}count()\tjava:com.acme.articles.repository.ArticleRepository#findAll()\tguessed"
        )]
    );
    assert_eq!(
        ticket.difference(&base).cloned().collect::<Vec<_>>(),
        [format!(
            "{service}find(String)\t{service}normalise(String)\tguessed"
        )]
    );
}
