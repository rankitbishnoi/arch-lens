//! Times the first Level 1 on a real repository, by hand, in release:
//! `LEVEL1_REPO=<dir> cargo test -p arch-lang-java --locked --release --test level1_timed -- --ignored --nocapture`

mod support;

use std::path::PathBuf;
use std::time::Instant;

use arch_core::git_reader::{GitReader, PathFilter, Source};
use arch_core::index::Index;
use arch_core::query::{Query, QueryCache};
use support::{registry, scratch};

#[test]
#[ignore = "slow: indexes a real repository, named by LEVEL1_REPO"]
fn first_level1() {
    let dir = PathBuf::from(std::env::var_os("LEVEL1_REPO").expect("LEVEL1_REPO"));
    let handle = GitReader::open_isolated(&dir).expect("open").handle();
    let folder = scratch("level1-index");
    let source = Source::Ref("HEAD".into());
    let started = Instant::now();
    let report = Index::open(&folder)
        .expect("open the index")
        .index_source(&handle, &source, &PathFilter::all(), &registry())
        .expect("index");
    println!("{} files indexed in {:?}", report.listed, started.elapsed());
    let files = std::fs::read_dir(&folder).expect("the index folder");
    let sizes = files.map(|f| f.expect("an entry").metadata().expect("metadata").len());
    println!("{} bytes on disk", sizes.sum::<u64>());
    // Each on a new connection and an empty cache. The system has the file in memory.
    let mut took: Vec<f64> = (0..31)
        .map(|_| {
            let mut index = Index::open(&folder).expect("open the index");
            let mut cache = QueryCache::new();
            let started = Instant::now();
            let level1 = Query::new(&mut index, &handle, &mut cache).level1(&source, None);
            let took = started.elapsed().as_secs_f64() * 1000.0;
            assert!(!level1.expect("Level 1").containers.is_empty());
            took
        })
        .skip(1)
        .collect();
    took.sort_by(f64::total_cmp);
    println!(
        "first Level 1: p50 {:.0}, p90 {:.0}, worst {:.0} ms",
        took[15], took[27], took[29]
    );
}
