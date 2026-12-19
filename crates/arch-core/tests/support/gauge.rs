//! A pack that measures the parallel indexer from inside: how many parses run at once, how many
//! bytes they hold, and in what order they start. It extracts like the toy pack and reads these
//! lines too:
//!
//! - `gauge-sleep <ms>`: the parse takes that long;
//! - `gauge-hold`: the parse waits until a second parse has reached a `gauge-hold` too. Give it
//!   to two files and each waits for the other, so the two run at once however the threads
//!   are scheduled and whatever else parses meanwhile. A hold that waits 30 s gives up, and so
//!   does every hold after it;
//! - `gauge-panic`: the parse panics;
//! - `gauge-count`: once the lines before it have run, records how many parses have started;
//! - `gauge-expand <n>`: the result gains `n` definitions with 16 KiB ids, so a small file has
//!   a large result.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use arch_core::extract::{
    Definition, DefinitionKind, FileExtraction, LanguagePack, PackError, Visibility,
};

use super::toy::TOY;

/// What the gauge saw. Shared between the pack and the test.
#[derive(Debug, Default)]
pub struct Seen {
    /// Parses running now, and the bytes they hold.
    pub running: usize,
    pub running_bytes: u64,
    /// The most at once.
    pub max_running: usize,
    pub max_running_bytes: u64,
    /// Parses started, in order, by the first definition's id.
    pub started: Vec<String>,
    /// A parse of a file over `big` bytes overlapped another parse.
    pub big_overlapped: bool,
    /// A `gauge-hold` parse gave up waiting for a second one.
    pub hold_timed_out: bool,
    /// Parses that have reached a `gauge-hold`.
    pub holds_reached: usize,
    /// Parses started when a `gauge-count` line ran.
    pub counted: Option<usize>,
    /// Big parses running now.
    big_running: usize,
}

#[derive(Default)]
pub struct State {
    seen: Mutex<Seen>,
    changed: Condvar,
    /// Files over this many bytes are "big".
    pub big: u64,
}

impl State {
    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The gauge, as the `toy` pack on `.toy` files.
#[derive(Clone)]
pub struct Gauge(pub Arc<State>);

impl Gauge {
    pub fn new(big: u64) -> Self {
        Gauge(Arc::new(State {
            big,
            ..State::default()
        }))
    }
}

impl LanguagePack for Gauge {
    fn name(&self) -> &'static str {
        TOY.name
    }

    fn version(&self) -> u32 {
        TOY.version
    }

    fn extensions(&self) -> &'static [&'static str] {
        TOY.extensions
    }

    fn extract(&self, bytes: &[u8]) -> Result<FileExtraction, PackError> {
        let text = String::from_utf8_lossy(bytes);
        let id = text
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        let size = bytes.len() as u64;
        let big = size > self.0.big;
        {
            let mut seen = self.0.seen();
            if (big && seen.running > 0) || (!big && seen.big_running > 0) {
                seen.big_overlapped = true;
            }
            seen.running += 1;
            seen.running_bytes += size;
            seen.max_running = seen.max_running.max(seen.running);
            seen.max_running_bytes = seen.max_running_bytes.max(seen.running_bytes);
            seen.started.push(id.clone());
            seen.big_running += usize::from(big);
        }
        self.0.changed.notify_all();
        let _leave = Leave(&self.0, size, big);
        let mut expand = 0usize;
        for line in text.lines() {
            let mut words = line.split_whitespace();
            match words.next() {
                Some("gauge-sleep") => {
                    let ms = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
                    std::thread::sleep(Duration::from_millis(ms));
                }
                Some("gauge-hold") => {
                    let mut seen = self.0.seen();
                    seen.holds_reached += 1;
                    self.0.changed.notify_all();
                    let (seen, wait) = self
                        .0
                        .changed
                        .wait_timeout_while(seen, Duration::from_secs(30), |s| {
                            s.holds_reached < 2 && !s.hold_timed_out
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    drop(seen);
                    if wait.timed_out() {
                        self.0.seen().hold_timed_out = true;
                        self.0.changed.notify_all();
                    }
                }
                Some("gauge-panic") => panic!("the gauge was asked to panic"),
                Some("gauge-count") => {
                    let mut seen = self.0.seen();
                    seen.counted = Some(seen.started.len());
                }
                Some("gauge-expand") => {
                    expand = words.next().and_then(|w| w.parse().ok()).unwrap_or(0);
                }
                _ => {}
            }
        }
        let mut out = TOY.extract(bytes)?;
        let long = "x".repeat(16 << 10);
        for i in 0..expand {
            out.definitions.push(Definition::new(
                format!("t:{id}.expanded{i}.{long}"),
                DefinitionKind::Type,
                "type",
                format!("expanded{i}"),
                0..1,
                "type",
                Visibility::Public,
            ));
        }
        Ok(out)
    }
}

/// Marks a parse as finished, also when it panics.
struct Leave<'a>(&'a State, u64, bool);

impl Drop for Leave<'_> {
    fn drop(&mut self) {
        let mut seen = self.0.seen();
        seen.running -= 1;
        seen.running_bytes -= self.1;
        seen.big_running -= usize::from(self.2);
        drop(seen);
        self.0.changed.notify_all();
    }
}

/// A toy file declaring type `id`, padded with comment lines to `size` bytes, with `extra`
/// lines (gauge directives) after the declaration.
pub fn file(id: &str, size: usize, extra: &str) -> String {
    let mut text = format!("type t:{id} {id} pub 1\n{extra}\n");
    while text.len() < size {
        let n = (size - text.len()).min(1000);
        if n < 2 {
            text.push('\n');
            continue;
        }
        text.push_str(&"#".repeat(n - 1));
        text.push('\n');
    }
    text
}
