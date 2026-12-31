//! How much processor time the watcher takes while nothing changes. Its own binary with one test, because
//! it is measured for the whole process.
//!
//! ```text
//! ARCH_LENS_IDLE_REPO=<a repository> cargo test --release -p arch-cli --test watcher_idle -- --ignored --nocapture
//! ```
#![cfg(unix)]

mod support;

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use arch_cli::watcher::{Event, Watcher};
use arch_core::git_reader::{GitReader, PathFilter};
use rustix::time::{ClockId, clock_gettime};
use support::{fresh, registry};

/// The processor time this process has taken so far.
fn cpu() -> Duration {
    let time = clock_gettime(ClockId::ProcessCPUTime);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

#[test]
#[ignore = "takes over ten minutes and needs a large repository"]
fn ten_minutes() {
    let repo = std::env::var_os("ARCH_LENS_IDLE_REPO").expect("ARCH_LENS_IDLE_REPO");
    let seconds = std::env::var("ARCH_LENS_IDLE_SECONDS").ok();
    let seconds = seconds.map_or(600, |s| s.parse().expect("a number of seconds"));
    let reader = GitReader::open_isolated(PathBuf::from(repo)).unwrap();
    let index = fresh("idle").join("index");
    let (send, events) = channel();
    let on_event = move |event| {
        let _ = send.send(event);
    };
    let start = Instant::now();
    let filter = PathFilter::all();
    let _watcher = Watcher::start(&reader, &index, registry(), filter, on_event).unwrap();
    let report = loop {
        match events.recv().unwrap() {
            Event::Refreshed { report, .. } => break report,
            Event::RefsChanged(_) => {}
            other => panic!("{other:?}"),
        }
    };
    println!(
        "indexed {} files in {:?}, {:?} of processor time",
        report.listed,
        start.elapsed(),
        cpu()
    );
    // Late events about the time before, if any.
    std::thread::sleep(Duration::from_secs(10));
    let late = events.try_iter().count();

    let (before, start) = (cpu(), Instant::now());
    std::thread::sleep(Duration::from_secs(seconds));
    let (used, time) = (cpu() - before, start.elapsed());
    let told: Vec<_> = events.try_iter().collect();
    let share = used.as_secs_f64() / time.as_secs_f64();
    println!(
        "{used:?} of processor time in {time:?}: {:.5}%",
        share * 100.0
    );
    println!(
        "{late} events while settling, {} during the measurement",
        told.len()
    );
    assert!(told.is_empty(), "something changed meanwhile: {told:?}");
    assert!(share < 0.000_1, "not idle");
}
