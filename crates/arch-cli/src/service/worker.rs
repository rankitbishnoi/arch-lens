//! A thread that works out answers one after another, so that the thread which talks to clients
//! never waits for a disk.

use std::io;
use std::thread;

use tokio::sync::{mpsc, oneshot};

/// As much stack as a process's main thread has.
const STACK: usize = 8 << 20;

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;

/// A thread with a state `S` of its own and a queue in front of it. It ends once the worker is
/// dropped and the queue is empty.
#[derive(Debug)]
pub struct Worker<S> {
    queue: mpsc::Sender<Job<S>>,
}

/// Why a [`Worker`] gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAnswer {
    /// The queue is full. Nothing was done.
    Busy,
    /// The thread is gone, because a request before this one or this one panicked.
    Gone,
}

impl<S: Send + 'static> Worker<S> {
    /// Starts the thread `name`. Beside the request it works on, `waiting` more can wait.
    pub fn start(name: &str, waiting: usize, mut state: S) -> io::Result<Self> {
        let (queue, mut jobs) = mpsc::channel::<Job<S>>(waiting);
        thread::Builder::new()
            .name(name.to_owned())
            .stack_size(STACK)
            .spawn(move || {
                while let Some(job) = jobs.blocking_recv() {
                    job(&mut state);
                }
            })?;
        Ok(Worker { queue })
    }

    /// Runs `work` on the thread when its turn comes. When the caller stops waiting before that,
    /// `work` is not run; once begun, it runs to its end.
    pub async fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> Result<T, NoAnswer> {
        let (reply, answer) = oneshot::channel();
        let job: Job<S> = Box::new(move |state| {
            if !reply.is_closed() {
                let _ = reply.send(work(state));
            }
        });
        self.queue.try_send(job).map_err(|refused| match refused {
            mpsc::error::TrySendError::Full(_) => NoAnswer::Busy,
            mpsc::error::TrySendError::Closed(_) => NoAnswer::Gone,
        })?;
        answer.await.map_err(|_| NoAnswer::Gone)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Duration;

    use super::*;

    /// A worker with room for one that waits, busy until something is sent.
    async fn held() -> (
        Arc<Worker<Vec<u32>>>,
        Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let worker = Arc::new(Worker::start("test", 1, Vec::new()).unwrap());
        let (release, held) = channel::<()>();
        let (begun, has_begun) = oneshot::channel();
        let busy = tokio::spawn({
            let worker = worker.clone();
            async move {
                let work = move |seen: &mut Vec<u32>| {
                    let _ = begun.send(());
                    held.recv_timeout(Duration::from_secs(60)).unwrap();
                    seen.push(1);
                };
                worker.ask(work).await.unwrap();
            }
        });
        has_begun.await.unwrap();
        (worker, release, busy)
    }

    #[tokio::test]
    async fn a_full_queue_says_busy() {
        let (worker, release, busy) = held().await;
        let mut waits = Box::pin(worker.ask(|seen| seen.push(2)));
        // Polled once, so that it is in the queue.
        assert!(
            tokio::time::timeout(Duration::ZERO, &mut waits)
                .await
                .is_err()
        );

        assert_eq!(worker.ask(|seen| seen.push(3)).await, Err(NoAnswer::Busy));

        release.send(()).unwrap();
        busy.await.unwrap();
        assert_eq!(waits.await, Ok(()));
        assert_eq!(worker.ask(|seen| seen.clone()).await, Ok(vec![1, 2]));
    }

    #[tokio::test]
    async fn work_that_nobody_waits_for_is_not_begun() {
        let (worker, release, busy) = held().await;
        let mut left = Box::pin(worker.ask(|seen| seen.push(2)));
        assert!(
            tokio::time::timeout(Duration::ZERO, &mut left)
                .await
                .is_err()
        );
        drop(left);

        release.send(()).unwrap();
        busy.await.unwrap();
        // The one that left may still have its place.
        let seen = loop {
            match worker.ask(|seen| seen.clone()).await {
                Err(NoAnswer::Busy) => tokio::task::yield_now().await,
                answer => break answer.unwrap(),
            }
        };
        assert_eq!(seen, [1]);
    }
}
