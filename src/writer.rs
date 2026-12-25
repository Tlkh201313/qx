//! Logs written by a thread of their own, so that a call never waits for the disk.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// Entries waiting for the disk. When it stalls and this many wait, new ones are dropped.
const QUEUE: usize = 1024;

/// A log and the thread that writes it, which starts with the first entry.
pub(crate) struct Writer<T: 'static> {
    name: &'static str,
    /// Writes a batch, oldest entry first.
    write: fn(Vec<T>),
    state: Mutex<State<T>>,
}

enum State<T> {
    Unused,
    Open(SyncSender<Message<T>>, JoinHandle<()>),
    Closed,
}

enum Message<T> {
    Entry(T),
    /// Answered once everything sent before it is written.
    Settle(SyncSender<()>),
}

impl<T: Send> Writer<T> {
    pub(crate) const fn new(name: &'static str, write: fn(Vec<T>)) -> Self {
        Writer { name, write, state: Mutex::new(State::Unused) }
    }

    /// Queues an entry. Never waits.
    pub(crate) fn send(&self, entry: T) {
        let mut state = self.state();
        if matches!(*state, State::Unused) {
            let ((tx, rx), write) = (sync_channel(QUEUE), self.write);
            let thread = std::thread::Builder::new().name(self.name.into()).spawn(move || write_all(&rx, write));
            // Refused for lack of memory: this entry is lost, and the next one tries again.
            if let Ok(thread) = thread {
                *state = State::Open(tx, thread);
            }
        }
        if let State::Open(tx, _) = &*state {
            // A panic ended the thread: the next entry starts a new one.
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(Message::Entry(entry)) {
                *state = State::Unused;
            }
        }
    }

    /// Waits until every entry sent so far is written. Call it before reading the log.
    pub(crate) fn settle(&self) {
        let tx = match &*self.state() {
            State::Open(tx, _) => tx.clone(),
            _ => return,
        };
        let (done, wait) = sync_channel(1);
        if tx.send(Message::Settle(done)).is_ok() {
            let _ = wait.recv();
        }
    }

    /// Writes what is queued and ends the thread. Call it once, when the process ends: later entries are dropped.
    pub(crate) fn close(&self) {
        let state = std::mem::replace(&mut *self.state(), State::Closed);
        if let State::Open(tx, thread) = state {
            drop(tx);
            let _ = thread.join();
        }
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn write_all<T>(rx: &Receiver<Message<T>>, write: fn(Vec<T>)) {
    while let Ok(first) = rx.recv() {
        let (mut entries, mut waiting) = (Vec::new(), Vec::new());
        for message in std::iter::once(first).chain(rx.try_iter().take(QUEUE)) {
            match message {
                Message::Entry(entry) => entries.push(entry),
                Message::Settle(done) => waiting.push(done),
            }
        }
        if !entries.is_empty() {
            write(entries);
        }
        for done in waiting {
            let _ = done.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_written_in_order_before_settle_and_close_return() {
        static WRITTEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        static LOG: Writer<u32> = Writer::new("qx-test-order", |entries| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            WRITTEN.lock().unwrap().extend(entries);
        });
        let written = || WRITTEN.lock().unwrap().clone();
        LOG.settle();
        for i in 0..100 {
            LOG.send(i);
        }
        LOG.settle();
        assert_eq!(written(), Vec::from_iter(0..100));
        LOG.send(100);
        LOG.close();
        LOG.send(101);
        LOG.settle();
        assert_eq!(written(), Vec::from_iter(0..=100));
    }

    #[test]
    fn a_stalled_disk_holds_up_no_call_and_the_queue_does_not_grow() {
        static DISK: Mutex<()> = Mutex::new(());
        static WRITTEN: Mutex<usize> = Mutex::new(0);
        static LOG: Writer<usize> = Writer::new("qx-test-stall", |entries| {
            let _disk = DISK.lock().unwrap();
            *WRITTEN.lock().unwrap() += entries.len();
        });
        let stalled = DISK.lock().unwrap();
        for i in 0..10 * QUEUE {
            LOG.send(i);
        }
        drop(stalled);
        LOG.close();
        // One batch was already taken from the queue when the disk stalled.
        assert!((QUEUE..=2 * QUEUE + 1).contains(&*WRITTEN.lock().unwrap()));
    }

    #[test]
    fn a_panic_loses_a_few_entries_and_not_the_log() {
        static WRITTEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        static LOG: Writer<u32> = Writer::new("qx-test-panic", |entries| {
            assert!(!entries.contains(&0));
            WRITTEN.lock().unwrap().extend(entries);
        });
        for i in 0..100 {
            LOG.send(i);
            LOG.settle();
        }
        assert!(WRITTEN.lock().unwrap().ends_with(&[98, 99]));
    }
}
