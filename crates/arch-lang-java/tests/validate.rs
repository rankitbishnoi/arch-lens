//! Validation of `.arch` files about Java, through the index: the Spring sample with a flow and
//! annotations written by the test.

mod support;

use std::path::{Path, PathBuf};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, ReaderHandle, Source};
use arch_core::index::Index;
use arch_core::query::{DoubtReason, Query, QueryCache, Renames, Validation};
use arch_lang_java::JavaPack;
use support::{SERVICE, build_history, sample, scratch};

const TYPE: &str = "java:com.acme.articles.service.ArticleService";

fn write(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, text).unwrap();
}

/// A flow that calls the service's `count()`, and an annotation on it and on the service.
fn describe(dir: &Path) {
    let count = format!("{TYPE}#count()");
    write(
        dir,
        ".arch/flows/count.arch.json",
        &format!(
            r#"{{ "flows": [{{ "id": "api:count", "type": "api",
                "steps": [{{ "from": "{TYPE}", "to": "{count}" }}] }}] }}"#
        ),
    );
    write(
        dir,
        ".arch.json",
        &format!(
            r#"{{ "module": "articles", "annotations": {{ "{TYPE}": {{}}, "{count}": {{}} }} }}"#
        ),
    );
}

/// An index of `main` and the working tree of the repository at `dir`, and a report on the second,
/// with the first as its base when `with_base` is set.
fn validate(name: &str, dir: &Path, with_base: bool) -> Validation {
    let (mut index, handle, _) = indexed(name, dir);
    let mut cache = QueryCache::new();
    let main = Source::Ref("main".to_owned());
    Query::new(&mut index, &handle, &mut cache)
        .validate(&Source::Worktree, with_base.then_some(&main))
        .unwrap()
}

fn indexed(name: &str, dir: &Path) -> (Index, ReaderHandle, PathBuf) {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(JavaPack::new())).unwrap();
    let handle = GitReader::open_isolated(dir).unwrap().handle();
    let folder = scratch(&format!("{name}-index"));
    let mut index = Index::open(&folder).unwrap();
    for source in [Source::Ref("main".to_owned()), Source::Worktree] {
        index
            .index_source(&handle, &source, &PathFilter::all(), &registry)
            .unwrap();
    }
    (index, handle, folder)
}

/// Puts `to` for the first `from` in the service, as it is on `main`.
fn edit(dir: &Path, from: &str, to: &str) {
    let text = std::fs::read_to_string(sample().join("base").join(SERVICE)).unwrap();
    assert!(text.contains(from));
    write(dir, SERVICE, &text.replacen(from, to, 1));
}

#[test]
fn a_renamed_method_names_its_new_id() {
    let dir = build_history("validate-renamed");
    describe(&dir);
    edit(&dir, "count()", "total()");
    let v = validate("validate-renamed", &dir, true);
    assert_eq!(v.renames, Renames::Compared);
    assert_eq!((v.summary.steps, v.summary.annotations), (1, 1));
    let step = &v.steps[0];
    assert_eq!(
        (&step.from, &step.to),
        (&None, &Some(format!("{TYPE}#count()")))
    );
    let node = &v.missing[&format!("{TYPE}#count()")];
    assert_eq!(node.doubt, None);
    let to = &node.renamed_to.items;
    assert_eq!(to.len(), 1);
    assert_eq!(
        (to[0].id.as_str(), to[0].path.as_str()),
        (format!("{TYPE}#total()").as_str(), SERVICE)
    );
}

/// A method whose header no longer parses is left out of the list. It is still in the file, so it
/// is in doubt, with a base and without.
#[test]
fn a_broken_method_header_is_doubt_not_orphaned() {
    let dir = build_history("validate-broken-header");
    describe(&dir);
    edit(&dir, "count()", "count(");
    for with_base in [false, true] {
        let v = validate("validate-broken-header", &dir, with_base);
        assert_eq!((v.summary.steps, v.summary.steps_in_doubt), (1, 1));
        assert_eq!(
            (v.summary.annotations, v.summary.annotations_in_doubt),
            (1, 1)
        );
        let doubt = v.missing[&format!("{TYPE}#count()")]
            .doubt
            .as_ref()
            .unwrap();
        assert_eq!(
            (doubt.reason, doubt.path.as_str()),
            (DoubtReason::Flagged, SERVICE)
        );
    }
}

/// A package line that does not parse takes the namespace and every id of the file with it. The
/// types named like the file are in doubt; the file is listed for the others.
#[test]
fn a_broken_package_line_is_doubt_not_orphaned() {
    for broken in [
        "package com.acme.articles.;",
        "package com..acme.articles.service;",
        "pakage com.acme.articles.service;",
        "package com.acme.articles.service",
        "package com.acme.articles service;",
        "package com.acme.articles.service.1;",
    ] {
        let dir = build_history("validate-broken-package");
        describe(&dir);
        edit(&dir, "package com.acme.articles.service;", broken);
        let v = validate("validate-broken-package", &dir, false);
        assert_eq!(
            v.summary.annotations_in_doubt, v.summary.annotations,
            "{broken}"
        );
        if v.summary.annotations > 0 {
            let listed: Vec<&str> = v
                .unread_sources
                .items
                .iter()
                .map(|s| s.path.as_str())
                .collect();
            assert_eq!(listed, [SERVICE], "{broken}");
        }
    }
}

/// A broken package line can also read as another package. Nothing then ties the file to the ids of a
/// second class in it, but the file is listed, so nothing is said to be gone for certain.
#[test]
fn a_package_line_read_wrong_leaves_the_file_listed() {
    const PACKAGE: &str = "package com.acme.articles.service;";
    let id = "java:com.acme.articles.service.Helper";
    let other = "src/main/java/com/acme/articles/service/Other.java";
    for (n, broken) in [
        "package com.acme.articles;.service;",
        "package com.acme.articles-service;",
        "<<<<<<< a\npackage com.acme.articles.service;\n=======\npackage com.acme.articles.svc;\n>>>>>>> b",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("validate-wrong-package-{n}");
        let dir = build_history(&name);
        write(&dir, other, &format!("{PACKAGE}\nclass Other {{}}\n"));
        write(
            &dir,
            ".arch.json",
            &format!(r#"{{ "module": "articles", "annotations": {{ "{id}": {{}} }} }}"#),
        );
        edit(&dir, PACKAGE, broken);
        let full = dir.join(SERVICE);
        let text = std::fs::read_to_string(&full).unwrap() + "\nclass Helper { void help() {} }\n";
        std::fs::write(&full, text).unwrap();
        for with_base in [false, true] {
            let v = validate(&name, &dir, with_base);
            assert_eq!(v.summary.annotations, 1, "{broken}");
            let listed = v.unread_sources.items.iter().any(|s| s.path == SERVICE);
            assert!(listed, "{broken}: {v:?}");
        }
    }
}

/// What a report on the sample costs, for 09 · Tech Stack and Resource Budget:
/// `cargo test -p arch-lang-java --locked --release --test validate time_on_the_sample -- --ignored --nocapture`.
#[test]
#[ignore = "timing: run by hand, in release"]
fn time_on_the_sample() {
    const SAMPLES: usize = 15;
    let load = || {
        let out = std::process::Command::new("uptime").output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    println!("before: {}", load());
    let main = Source::Ref("main".to_owned());
    for (what, method) in [
        ("nothing missing", "count()"),
        ("one method renamed", "total()"),
    ] {
        let dir = build_history("validate-time");
        describe(&dir);
        edit(&dir, "count()", method);
        let (index, handle, folder) = indexed("validate-time", &dir);
        drop(index);
        for base in [None, Some(&main)] {
            let (mut cold, mut warm) = (Vec::new(), Vec::new());
            for _ in 0..SAMPLES {
                let mut index = Index::open(&folder).unwrap();
                let mut cache = QueryCache::new();
                let mut q = Query::new(&mut index, &handle, &mut cache);
                for samples in [&mut cold, &mut warm] {
                    let t = std::time::Instant::now();
                    q.validate(&Source::Worktree, base).unwrap();
                    samples.push(t.elapsed());
                }
            }
            cold.sort_unstable();
            warm.sort_unstable();
            println!(
                "{what}, {}: cold p50 {:?} max {:?}, warm p50 {:?} max {:?}",
                if base.is_some() {
                    "with a base"
                } else {
                    "no base"
                },
                cold[SAMPLES / 2],
                cold[SAMPLES - 1],
                warm[SAMPLES / 2],
                warm[SAMPLES - 1],
            );
        }
    }
    println!("after: {}", load());
}
