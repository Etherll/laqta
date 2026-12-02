//! Admission and status. `Queue` decides when a job leaves `InQueue`. `Reporter` sends the status
//! changes and results as `TaskEvent`s.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_broadcast::Sender;
use futures_channel::oneshot;
use laqta_ports::{AppError, TaskEvent, TaskId, TaskStatus};

/// Admits at most `slots` jobs at once. Waiting jobs are admitted first in, first out.
pub(super) struct Queue {
    slots: usize,
    state: Mutex<QueueState>,
}

#[derive(Default)]
struct QueueState {
    running: usize,
    waiting: VecDeque<oneshot::Sender<()>>,
}

impl Queue {
    pub(super) fn new(slots: usize) -> Queue {
        Queue { slots, state: Mutex::new(QueueState::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a free slot. The slot is held until the returned `Permit` is dropped.
    pub(super) async fn acquire(self: Arc<Self>) -> Permit {
        let wait = {
            let mut state = self.lock();
            if state.running < self.slots {
                state.running += 1;
                None
            } else {
                let (tx, rx) = oneshot::channel();
                state.waiting.push_back(tx);
                Some(rx)
            }
        };
        if let Some(rx) = wait {
            // The releasing permit hands its slot to this job, so `running` already counts it.
            // The sender lives in `self`, which this future keeps alive, so the wait is not cancelled.
            let mut waiting = Waiting { rx: Some(rx), queue: Arc::clone(&self) };
            if let Some(rx) = waiting.rx.as_mut() {
                let _ = rx.await;
            }
            // Handed over: the permit below holds it now.
            waiting.rx = None;
        }
        Permit { queue: self }
    }
}

/// A wait for a slot. Dropped before it ends (a stop won the race), it closes the wait, and a slot already handed to
/// it goes on to the next waiter: otherwise it would stay counted as running for good.
struct Waiting {
    rx: Option<oneshot::Receiver<()>>,
    queue: Arc<Queue>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let Some(mut rx) = self.rx.take() else { return };
        rx.close();
        if let Ok(Some(())) = rx.try_recv() {
            drop(Permit { queue: Arc::clone(&self.queue) });
        }
    }
}

/// A held slot. Dropping it hands the slot to the next waiter, or frees it.
pub(super) struct Permit {
    queue: Arc<Queue>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.queue.lock();
        while let Some(next) = state.waiting.pop_front() {
            if next.send(()).is_ok() {
                return;
            }
        }
        state.running -= 1;
    }
}

/// A job's slot, which it gives up while it waits for the user: an open editor holds up no other capture.
pub(super) struct Slot {
    queue: Arc<Queue>,
    held: Mutex<Option<Permit>>,
}

impl Slot {
    pub(super) async fn take(queue: Arc<Queue>) -> Slot {
        let permit = Arc::clone(&queue).acquire().await;
        Slot { queue, held: Mutex::new(Some(permit)) }
    }

    fn hold(&self, permit: Option<Permit>) -> Option<Permit> {
        std::mem::replace(&mut *self.held.lock().unwrap_or_else(PoisonError::into_inner), permit)
    }

    /// Gives the slot up, waits for `answer`, and takes a slot again. A job stopped meanwhile does not wait for
    /// one: it ends at its next checkpoint.
    pub(super) async fn lend<T>(&self, stop: &StopFlag, answer: impl Future<Output = T>) -> T {
        drop(self.hold(None));
        let answer = answer.await;
        let acquire = async { Some(Arc::clone(&self.queue).acquire().await) };
        let stopped = async {
            stop.wait().await;
            None
        };
        if let Some(permit) = futures_lite::future::or(stopped, acquire).await {
            drop(self.hold(Some(permit)));
        }
        answer
    }
}

/// Jobs that have not finished, with their stop flags. A job leaves the map when it finishes, or when a
/// stop request finds it still queued.
#[derive(Default)]
pub(super) struct Jobs {
    entries: Mutex<HashMap<TaskId, Entry>>,
}

struct Entry {
    running: bool,
    stop: Arc<StopFlag>,
}

/// Whether a job was asked to stop.
#[derive(Default)]
pub(super) struct StopFlag {
    set: AtomicBool,
    waiting: Mutex<Vec<oneshot::Sender<()>>>,
}

impl StopFlag {
    pub(super) fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }

    fn set(&self) {
        self.set.store(true, Ordering::SeqCst);
        for waiter in self.waiting.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            let _ = waiter.send(());
        }
    }

    /// Ends when the stop is asked for.
    pub(super) async fn wait(&self) {
        let (tx, rx) = oneshot::channel();
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).push(tx);
        if !self.is_set() {
            let _ = rx.await;
        }
    }
}

/// What a stop request found.
pub(super) enum Stop {
    Unknown,
    /// Still waiting for a capture slot. It is removed, so it never runs.
    Queued,
    /// Running. Its flag is set, and it stops at its next checkpoint, or in the middle of its upload.
    Running,
}

impl Jobs {
    fn lock(&self) -> MutexGuard<'_, HashMap<TaskId, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn add(&self, id: TaskId) {
        self.lock().insert(id, Entry { running: false, stop: Arc::default() });
    }

    pub(super) fn contains(&self, id: TaskId) -> bool {
        self.lock().contains_key(&id)
    }

    /// Marks the job running and returns its stop flag. `None` if it was stopped while queued.
    pub(super) fn start(&self, id: TaskId) -> Option<Arc<StopFlag>> {
        let mut entries = self.lock();
        let entry = entries.get_mut(&id)?;
        entry.running = true;
        Some(Arc::clone(&entry.stop))
    }

    pub(super) fn finish(&self, id: TaskId) {
        self.lock().remove(&id);
    }

    pub(super) fn request_stop(&self, id: TaskId) -> Stop {
        let mut entries = self.lock();
        let Some(entry) = entries.get(&id) else { return Stop::Unknown };
        if entry.running {
            entry.stop.set();
            return Stop::Running;
        }
        entries.remove(&id);
        Stop::Queued
    }

    /// Every unfinished job, lowest id first.
    pub(super) fn ids(&self) -> Vec<TaskId> {
        let mut ids: Vec<TaskId> = self.lock().keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        ids
    }
}

/// Sends task events. Sending never blocks or fails: with no listener the event is dropped.
#[derive(Clone)]
pub(super) struct Reporter {
    events: Sender<TaskEvent>,
}

impl Reporter {
    pub(super) fn new(events: Sender<TaskEvent>) -> Reporter {
        Reporter { events }
    }

    pub(super) fn status(&self, id: TaskId, status: TaskStatus) {
        self.emit(TaskEvent::StatusChanged { id, status });
    }

    /// The error, then `Failed`.
    pub(super) fn fail(&self, id: TaskId, error: AppError) {
        self.emit(TaskEvent::Failed { id, error });
        self.status(id, TaskStatus::Failed);
    }

    pub(super) fn emit(&self, event: TaskEvent) {
        let _ = self.events.try_broadcast(event);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures_lite::future::{block_on, poll_once};

    use super::Queue;

    /// A wait dropped after the slot was handed to it (a stop won the race) passes the slot on.
    #[test]
    fn a_wait_given_up_after_its_slot_came_frees_it() {
        let queue = Arc::new(Queue::new(1));
        let first = block_on(Arc::clone(&queue).acquire());
        let mut second = Box::pin(Arc::clone(&queue).acquire());
        assert!(block_on(poll_once(&mut second)).is_none(), "the one slot is taken");
        drop(first);
        drop(second);
        let third = block_on(poll_once(Box::pin(Arc::clone(&queue).acquire())));
        assert!(third.is_some(), "the slot is free again");
    }
}
