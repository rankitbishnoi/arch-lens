//! The Java pack through the on-disk index, on the Spring sample's history: a file is parsed
//! once per version of its content.

mod support;

use std::path::{Path, PathBuf};

use arch_core::extract::PackRegistry;
use arch_core::git_reader::{GitReader, PathFilter, ReaderHandle, Source};
use arch_core::index::{CallLabel, Index, IndexReport, StoredOutcome};
use arch_lang_java::JavaPack;
use support::{Version, build_history, extract, git, java_files, scratch, source};

fn registry() -> PackRegistry {
    let mut registry = PackRegistry::new();
    registry.register(Box::new(JavaPack::new())).unwrap();
    registry
}

fn open(dir: &Path) -> ReaderHandle {
    GitReader::open_isolated(dir)
        .expect("open the built history")
        .handle()
}

fn index(folder: &Path, handle: &ReaderHandle, rev: &str) -> IndexReport {
    // A new `Index` each time: nothing is carried over in memory between runs.
    Index::open(folder)
        .expect("open the index")
        .index_source(
            handle,
            &Source::Ref(rev.to_owned()),
            &PathFilter::all(),
            &registry(),
        )
        .expect("index the source")
}

/// The sample's history plus a branch `three` off `main` that changes exactly three `.java`
/// files, and an empty index folder.
fn history(name: &str) -> (PathBuf, PathBuf) {
    let dir = build_history(name);
    git(&dir, &["checkout", "-q", "-b", "three", "main"]);
    let files = java_files();
    for path in &files[..3] {
        let full = dir.join(path);
        let mut text = std::fs::read_to_string(&full).expect("read a sample file");
        text.push_str("// changed on the three branch\n");
        std::fs::write(&full, text).expect("change a sample file");
    }
    git(&dir, &["add", "-A"]);
    git(
        &dir,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "-m",
            "change three files",
        ],
    );
    git(&dir, &["checkout", "-q", "main"]);
    (dir, scratch(&format!("{name}-index")))
}

#[test]
fn reopen_parses_nothing() {
    let (dir, folder) = history("index-reopen");
    let handle = open(&dir);
    let files = java_files().len();
    let first = index(&folder, &handle, "main");
    assert_eq!(
        (first.listed, first.parsed, first.reused),
        (files, files, 0)
    );
    assert_eq!((first.failed, first.unreadable), (0, 0));
    let again = index(&folder, &handle, "main");
    assert_eq!((again.parsed, again.reused), (0, files));

    let mut idx = Index::open(&folder).unwrap();
    let found = idx
        .symbol_by_label("refs/heads/main", "ArticleService", 10)
        .unwrap();
    // The class, and its constructor, which has the same label.
    let ids: Vec<&str> = found.iter().map(|f| f.definition.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "java:com.acme.articles.service.ArticleService",
            "java:com.acme.articles.service.ArticleService#<init>(com.acme.articles.repository.ArticleRepository)",
        ]
    );
    assert!(found.iter().all(|f| f.path == support::SERVICE));
    assert!(!idx.search("refs/heads/main", "article").unwrap().is_empty());
}

#[test]
fn branch_changing_three_files_parses_three() {
    let (dir, folder) = history("index-three");
    let handle = open(&dir);
    let files = java_files().len();
    index(&folder, &handle, "main");
    let three = index(&folder, &handle, "three");
    assert_eq!((three.parsed, three.reused), (3, files - 3));
    // Both lists stay; going back to main parses nothing.
    let back = index(&folder, &handle, "main");
    assert_eq!(back.parsed, 0);
}

#[test]
fn java_calls_are_stored_and_joined() {
    let (dir, folder) = history("index_java_calls");
    index(&folder, &open(&dir), "refs/heads/main");
    let mut idx = Index::open(&folder).expect("open the index");
    let list = "refs/heads/main";
    let path = "src/main/java/com/acme/articles/service/ArticleService.java";
    let stored = idx.file(list, path).unwrap().expect("the file is stored");
    let StoredOutcome::Extracted(x) = &stored.outcome else {
        panic!("{:?}", stored.outcome)
    };
    let source = source(Version::Base, path).expect("the sample has the file");
    assert_eq!(x, &extract(source.as_bytes()));
    assert!(!x.imports.is_empty() && !x.calls.is_empty());
    let edges = idx.call_edges(&registry(), list, path).unwrap().unwrap();
    assert!(!edges.unlinked && !edges.truncated);
    // One of them; `spring_sample_edges.rs` has them all.
    let find = edges
        .edges
        .iter()
        .find(|e| e.to.ends_with(".ArticleRepository#findById(long)"))
        .expect("an edge to another file");
    assert_eq!(
        (find.from.as_str(), find.label),
        (
            "java:com.acme.articles.service.ArticleService#find(long)",
            CallLabel::Guessed
        )
    );
}
