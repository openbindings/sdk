//! Wake registrations shared by independently polled channel halves.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Wake, Waker},
};
// One invocation's handles register here, so a signal holds a few waiters at
// most; a list keyed by waiter identity needs no hashing or table allocation.
#[derive(Default)]
pub(super) struct Signal {
    next: AtomicUsize,
    waiters: Mutex<Vec<(usize, Arc<Waker>)>>,
}
impl Signal {
    pub(super) fn notify(&self) {
        let waiters: Vec<_> = self
            .waiters
            .lock()
            .unwrap()
            .iter()
            .map(|(_, waker)| waker.clone())
            .collect();
        for w in waiters {
            w.wake_by_ref();
        }
    }
}
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.notify();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.notify();
    }
}
pub(super) struct Waiter {
    signal: Arc<Signal>,
    id: Option<usize>,
}
impl Waiter {
    pub(super) fn new(signal: Arc<Signal>) -> Self {
        Self { signal, id: None }
    }
    pub(super) fn clear(&mut self) {
        if let Some(id) = self.id.take() {
            let removed = {
                let mut waiters = self.signal.waiters.lock().unwrap();
                let at = waiters.iter().position(|(key, _)| *key == id);
                at.map(|at| waiters.swap_remove(at))
            };
            drop(removed); // A Waker destructor can reenter just like wake().
        }
    }
    pub(super) fn register(&mut self, waker: &Waker) {
        let id = {
            let waiters = self.signal.waiters.lock().unwrap();
            let id = *self.id.get_or_insert_with(|| {
                loop {
                    let id = self.signal.next.fetch_add(1, Ordering::Relaxed);
                    if !waiters.iter().any(|(key, _)| *key == id) {
                        break id;
                    }
                }
            });
            if waiters
                .iter()
                .any(|(key, old)| *key == id && old.will_wake(waker))
            {
                return;
            }
            id
        };
        let new = Arc::new(waker.clone()); // RawWaker clone may also reenter.
        let old = {
            let mut waiters = self.signal.waiters.lock().unwrap();
            match waiters.iter_mut().find(|(key, _)| *key == id) {
                Some((_, slot)) => Some(std::mem::replace(slot, new)),
                None => {
                    waiters.push((id, new));
                    None
                }
            }
        };
        drop(old);
    }
}
impl Drop for Waiter {
    fn drop(&mut self) {
        self.clear();
    }
}
