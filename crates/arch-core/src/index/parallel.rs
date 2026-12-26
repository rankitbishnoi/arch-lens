//! The parallel indexer: a lookup pass, workers that read and parse the files with no stored
//! result inside a parse budget, and one writer, on the calling thread, that stores the results
//! in path order.
//!
//! # Why it cannot deadlock
//!
//! The budget grants strictly in task order, and a permit is given back only once the writer
//! has stored its file. So the lowest task not yet written was granted before any later task
//! was: it never waits for budget that later, buffered results hold. Every task a worker takes
//! is asked for in its turn, and a worker that stops early (a panic, or the writer gone) closes
//! the budget, which wakes every waiter.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard};

use rusqlite::{Connection, TransactionBehavior};

use crate::extract::{
    FORMAT_VERSION, FileOutcome, FileResult, PackRegistry, PackStamp, extract_entry,
};
use crate::git_reader::{BlobId, FileEntry, GitReader, ReaderHandle};

use super::call_names::CallNames;
use super::store::{self, BlobKey};
use super::wal::Wal;
use super::{IndexError, IndexOptions, IndexReport, Reporter};

/// The least a permit counts, so a stalled head holds back at most budget ÷ 4 KiB results.
pub(crate) const PERMIT_FLOOR: u64 = 4 << 10;

/// Stack for each worker thread: a deep parse overflows the 2 MiB a spawned thread gets.
const WORKER_STACK: usize = 8 << 20;

/// The most newly stored files per commit, whatever their size.
pub(crate) const FILES_PER_COMMIT: usize = 256;

/// Bytes of source being read, parsed or waiting to be written, granted strictly in task order,
/// with at most `window` files granted and not yet written: a file's result can be far larger
/// than its source, so bytes alone do not bound what waits for the writer.
pub(crate) struct Budget {
    capacity: u64,
    window: usize,
    state: Mutex<BudgetState>,
    changed: Condvar,
}

struct BudgetState {
    available: u64,
    next_ticket: usize,
    /// Permits given back; the writer gives them back in task order.
    released: usize,
    closed: bool,
}

/// A share of the budget, given back when dropped.
pub(crate) struct Permit<'b> {
    budget: &'b Budget,
    bytes: u64,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.budget.lock();
        state.available += self.bytes;
        state.released += 1;
        drop(state);
        self.budget.changed.notify_all();
    }
}

impl Budget {
    pub(crate) fn new(capacity: u64, window: usize) -> Self {
        let capacity = capacity.max(1);
        Budget {
            capacity,
            window: window.max(1),
            state: Mutex::new(BudgetState {
                available: capacity,
                next_ticket: 0,
                released: 0,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    /// A poisoned lock only means a holder panicked; the counts are still whole.
    fn lock(&self) -> MutexGuard<'_, BudgetState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for ticket `ticket`'s turn, for `bytes` (at least the floor, at most the whole
    /// budget) to be free, and for the ticket to be within the window of the files written.
    /// `None` once the budget is closed.
    pub(crate) fn request(&self, ticket: usize, bytes: u64) -> Option<Permit<'_>> {
        let bytes = bytes.max(PERMIT_FLOOR).min(self.capacity);
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if state.next_ticket == ticket
                && state.available >= bytes
                && ticket.saturating_sub(state.released) < self.window
            {
                state.available -= bytes;
                state.next_ticket += 1;
                drop(state);
                // The next ticket may fit now, with no release to wake it.
                self.changed.notify_all();
                return Some(Permit {
                    budget: self,
                    bytes,
                });
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Wakes every waiter with no permit, now and from now on.
    pub(crate) fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }
}

/// What a worker sends the writer.
enum Msg<'b> {
    Done {
        task: usize,
        result: Option<Box<FileResult>>,
        names: CallNames,
        estimate: u64,
        /// Held until the writer has stored the file.
        _permit: Permit<'b>,
    },
    /// The worker that took this task stopped without a result.
    Died(usize),
}

/// One file to parse: the first claimed path with its content, and how many paths share it.
struct Task {
    first: usize,
    paths: usize,
}

/// Where a claimed path's stored file comes from.
#[derive(Clone, Copy)]
enum Slot {
    Reused(i64),
    Task(usize),
}

/// Closes the budget and drops the receiver on every way out of the writer: return, error or
/// panic. Declared after the buffer of results, so it is dropped first and no waiting worker
/// is granted a permit the buffer gives back.
struct Shutdown<'b> {
    budget: &'b Budget,
    rx: Option<Receiver<Msg<'b>>>,
}

impl Drop for Shutdown<'_> {
    fn drop(&mut self) {
        self.budget.close();
        self.rx = None;
    }
}

/// In a worker: on a panic, closes the budget and tells the writer which task is lost.
struct WorkerGuard<'b> {
    budget: &'b Budget,
    tx: SyncSender<Msg<'b>>,
    task: Option<usize>,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.budget.close();
            if let Some(task) = self.task {
                let _ = self.tx.try_send(Msg::Died(task));
            }
        }
    }
}

/// Stores every claimed file that has no stored result and returns each readable path with its
/// stored file's id, in path order. Counts go into `report`; progress into `reporter`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn index_files(
    conn: &mut Connection,
    handle: &ReaderHandle,
    registry: &PackRegistry,
    claimed: &[(FileEntry, PackStamp)],
    options: &IndexOptions,
    wal: &mut Wal,
    report: &mut IndexReport,
    reporter: &mut Reporter<'_>,
) -> Result<Vec<(String, i64)>, IndexError> {
    // Lookup pass, in one read transaction ended before the first write.
    let mut slots = Vec::with_capacity(claimed.len());
    let mut tasks: Vec<Task> = Vec::new();
    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let mut first_of: HashMap<(BlobId, &str, u32), usize> = HashMap::new();
        for (i, (entry, stamp)) in claimed.iter().enumerate() {
            let hash = entry.id().to_gix();
            let key = BlobKey {
                hash: hash.as_bytes(),
                pack: stamp.name,
                pack_version: stamp.version,
                format_version: FORMAT_VERSION,
            };
            if let Some(blob_id) = store::lookup(&tx, key)? {
                report.reused += 1;
                slots.push(Slot::Reused(blob_id));
                continue;
            }
            let task = *first_of
                .entry((entry.id(), stamp.name, stamp.version))
                .or_insert_with(|| {
                    tasks.push(Task { first: i, paths: 0 });
                    tasks.len() - 1
                });
            tasks[task].paths += 1;
            slots.push(Slot::Task(task));
        }
        tx.commit()?;
    }
    reporter.now.done = report.reused;

    let mut stored: Vec<Option<i64>> = vec![None; tasks.len()];
    if !tasks.is_empty() {
        let shared = handle.share();
        write_tasks(
            conn,
            &shared,
            registry,
            claimed,
            &tasks,
            options,
            wal,
            report,
            reporter,
            &mut stored,
        )?;
    }

    let mut entries = Vec::with_capacity(claimed.len());
    for ((entry, _), slot) in claimed.iter().zip(slots) {
        let blob_id = match slot {
            Slot::Reused(id) => Some(id),
            Slot::Task(t) => stored[t],
        };
        if let Some(id) = blob_id {
            entries.push((entry.path().to_owned(), id));
        }
    }
    Ok(entries)
}

/// Runs the workers and the writer. Fills `stored` with each task's blob id, `None` for a file
/// that could not be read.
#[allow(clippy::too_many_arguments)]
fn write_tasks(
    conn: &mut Connection,
    shared: &GitReader,
    registry: &PackRegistry,
    claimed: &[(FileEntry, PackStamp)],
    tasks: &[Task],
    options: &IndexOptions,
    wal: &mut Wal,
    report: &mut IndexReport,
    reporter: &mut Reporter<'_>,
    stored: &mut [Option<i64>],
) -> Result<(), IndexError> {
    // Two files per worker: one being parsed, one waiting for the writer.
    let budget = Budget::new(options.parse_budget_bytes, 2 * options.workers.max(1));
    let next = AtomicUsize::new(0);
    let workers = options.workers.clamp(1, tasks.len());
    std::thread::scope(|scope| {
        // Results that arrived before their turn. Declared before the shutdown guard, so the
        // guard closes the budget before these permits are given back.
        let mut buffer: BTreeMap<usize, Msg<'_>> = BTreeMap::new();
        let (tx, rx) = sync_channel::<Msg<'_>>(workers);
        let shutdown = Shutdown {
            budget: &budget,
            rx: Some(rx),
        };
        for n in 0..workers {
            let tx = tx.clone();
            let (budget, next) = (&budget, &next);
            let spawned = std::thread::Builder::new()
                .name(format!("arch-lens-index-{n}"))
                .stack_size(WORKER_STACK)
                .spawn_scoped(scope, move || {
                    work(shared, registry, claimed, tasks, budget, next, tx);
                });
            if let Err(source) = spawned {
                return Err(IndexError::Io {
                    path: shared.handle().path().to_path_buf(),
                    source,
                });
            }
        }
        drop(tx);
        let rx = shutdown.rx.as_ref().expect("held until the guard drops");
        write_in_order(
            conn,
            rx,
            &mut buffer,
            claimed,
            tasks,
            options,
            wal,
            report,
            reporter,
            stored,
        )
    })
}

/// One worker: takes tasks in order, waits for each one's permit, reads and parses it, and
/// sends the result with the permit.
fn work<'b>(
    shared: &GitReader,
    registry: &PackRegistry,
    claimed: &[(FileEntry, PackStamp)],
    tasks: &[Task],
    budget: &'b Budget,
    next: &AtomicUsize,
    tx: SyncSender<Msg<'b>>,
) {
    let handle = shared.handle();
    let mut guard = WorkerGuard {
        budget,
        tx,
        task: None,
    };
    loop {
        let task = next.fetch_add(1, Ordering::Relaxed);
        let Some(Task { first, .. }) = tasks.get(task) else {
            return;
        };
        guard.task = Some(task);
        let entry = &claimed[*first].0;
        // A size that cannot be found asks for the floor; reading the file reports why.
        let size = handle.size_of(entry).unwrap_or(0);
        let Some(permit) = budget.request(task, size) else {
            return;
        };
        let result = extract_entry(&handle, registry, entry).map(Box::new);
        let names = match (registry.pack_for(entry.path()), &result) {
            (Some(pack), Some(r)) => match &r.outcome {
                FileOutcome::Extracted(x) => CallNames::of(pack, x),
                _ => CallNames::default(),
            },
            _ => CallNames::default(),
        };
        let estimate = match result.as_ref().map(|r| &r.outcome) {
            Some(FileOutcome::Extracted(x)) => store::wal_estimate(Ok(x), &names),
            Some(FileOutcome::Failed(e)) => store::wal_estimate(Err(e), &names),
            _ => 0,
        };
        let msg = Msg::Done {
            task,
            result,
            names,
            estimate,
            _permit: permit,
        };
        if guard.tx.send(msg).is_err() {
            return;
        }
        guard.task = None;
    }
}

/// The writer: stores results in task order, committing by estimated size, with the WAL
/// policy after every commit. Every permit is dropped only after its file is written.
#[allow(clippy::too_many_arguments)]
fn write_in_order<'b>(
    conn: &mut Connection,
    rx: &Receiver<Msg<'b>>,
    buffer: &mut BTreeMap<usize, Msg<'b>>,
    claimed: &[(FileEntry, PackStamp)],
    tasks: &[Task],
    options: &IndexOptions,
    wal: &mut Wal,
    report: &mut IndexReport,
    reporter: &mut Reporter<'_>,
    stored: &mut [Option<i64>],
) -> Result<(), IndexError> {
    reporter.tick_now();
    let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut pending, mut batch) = (0usize, 0u64);
    let mut next = 0;
    while next < tasks.len() {
        let Some(msg) = buffer.get(&next) else {
            match rx.recv() {
                Ok(Msg::Died(task)) => {
                    return Err(stopped(claimed, tasks, task, "its worker stopped"));
                }
                Ok(msg @ Msg::Done { task, .. }) => {
                    buffer.insert(task, msg);
                }
                Err(_) => {
                    return Err(stopped(claimed, tasks, next, "every worker stopped"));
                }
            }
            continue;
        };
        let Msg::Done {
            result,
            names,
            estimate,
            ..
        } = msg
        else {
            unreachable!("only results are buffered");
        };
        let paths = tasks[next].paths;
        let outcome = match result.as_ref().map(|r| &r.outcome) {
            Some(FileOutcome::Extracted(x)) => Some(Ok(x)),
            Some(FileOutcome::Failed(e)) => Some(Err(e)),
            _ => None,
        };
        match (result, outcome) {
            (Some(result), Some(outcome)) => {
                let estimate = *estimate;
                if pending > 0
                    && (batch + estimate > options.commit_bytes || pending >= FILES_PER_COMMIT)
                {
                    tx.commit()?;
                    wal.after_commit(conn)?;
                    tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    (pending, batch) = (0, 0);
                }
                let read = result.blob.to_gix();
                let key = BlobKey {
                    hash: read.as_bytes(),
                    pack: result.pack.name,
                    pack_version: result.pack.version,
                    format_version: FORMAT_VERSION,
                };
                stored[next] = Some(store::insert(&tx, key, outcome, names)?);
                pending += 1;
                batch += estimate;
                report.parsed += 1;
                if outcome.is_err() {
                    report.failed += 1;
                }
                // Every other path with the same content uses this row.
                report.reused += paths - 1;
                reporter.now.parsed += 1;
                reporter.now.done += paths;
            }
            // Unreadable: every path that shares it is left out, and tried again next run.
            _ => report.unreadable += paths,
        }
        // The permit goes back only now that the file's rows are written.
        buffer.remove(&next);
        next += 1;
        reporter.now.busy_checkpoints = wal.stats.busy_checkpoints;
        reporter.tick();
    }
    tx.commit()?;
    wal.after_commit(conn)?;
    Ok(())
}

fn stopped(
    claimed: &[(FileEntry, PackStamp)],
    tasks: &[Task],
    task: usize,
    why: &str,
) -> IndexError {
    let path = tasks
        .get(task)
        .map_or("", |t| claimed[t.first].0.path())
        .to_owned();
    IndexError::Io {
        path: path.into(),
        source: std::io::Error::other(format!("indexing stopped: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn two_fitting_tickets_are_granted_without_a_release() {
        let budget = Arc::new(Budget::new(100 << 10, usize::MAX));
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let budget = budget.clone();
            std::thread::spawn(move || {
                // Ticket 1 waits for ticket 0's turn, then fits beside it.
                let permit = budget.request(1, 10 << 10);
                tx.send(permit.is_some()).unwrap();
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        let first = budget.request(0, 10 << 10).expect("ticket 0");
        let granted = rx.recv_timeout(Duration::from_secs(2));
        drop(first);
        assert_eq!(granted, Ok(true), "ticket 1 was not woken by the grant");
        waiter.join().unwrap();
    }

    #[test]
    fn a_closed_budget_wakes_every_waiter() {
        let budget = Arc::new(Budget::new(PERMIT_FLOOR, usize::MAX));
        let held = budget.request(0, 1).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiters: Vec<_> = (1..4)
            .map(|ticket| {
                let (budget, tx) = (budget.clone(), tx.clone());
                std::thread::spawn(move || tx.send(budget.request(ticket, 1).is_none()).unwrap())
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        budget.close();
        for _ in 0..3 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(true));
        }
        drop(held);
        for w in waiters {
            w.join().unwrap();
        }
        assert!(budget.request(4, 1).is_none(), "closed stays closed");
    }

    #[test]
    fn tiny_files_behind_a_stalled_head_are_bounded() {
        let budget = Arc::new(Budget::new(64 << 10, usize::MAX));
        let granted = Arc::new(AtomicUsize::new(0));
        let taker = {
            let (budget, granted) = (budget.clone(), granted.clone());
            std::thread::spawn(move || {
                // Nothing is ever written, so every permit stays held.
                let mut held = Vec::new();
                for ticket in 0..1000 {
                    match budget.request(ticket, 1) {
                        Some(p) => held.push(p),
                        None => return,
                    }
                    granted.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        let n = granted.load(Ordering::SeqCst);
        budget.close();
        taker.join().unwrap();
        assert_eq!(n, 16, "64 KiB at the 4 KiB floor holds 16 results");
    }

    #[test]
    fn a_ticket_past_the_window_waits_for_a_file_to_be_written() {
        // Plenty of bytes; only two files may be granted and not yet written.
        let budget = Arc::new(Budget::new(1 << 30, 2));
        let first = budget.request(0, 1).unwrap();
        let _second = budget.request(1, 1).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let budget = budget.clone();
            std::thread::spawn(move || tx.send(budget.request(2, 1).is_some()).unwrap())
        };
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "a third file was granted with two unwritten"
        );
        drop(first);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(true));
        waiter.join().unwrap();
    }

    #[test]
    fn a_request_over_the_budget_is_clamped_to_all_of_it() {
        let budget = Budget::new(64 << 10, usize::MAX);
        let whole = budget
            .request(0, 1 << 30)
            .expect("clamped, so it fits alone");
        drop(whole);
        assert!(budget.request(1, 1).is_some());
    }
}
