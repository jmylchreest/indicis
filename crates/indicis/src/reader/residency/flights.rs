//! Request-local failures never escape to another caller. Dropping the senders
//! wakes waiters on all error and unwind paths, including a failed host callback.
use super::{Any, Arc, Key, Mutex, Objects};
use std::{
    cell::Cell,
    sync::mpsc::{self, Receiver, Sender},
};

type Loaded = (Arc<dyn Any + Send + Sync>, u64);

#[derive(Default)]
pub(super) struct Waiters(Vec<Sender<Loaded>>);

impl Waiters {
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
    pub(super) fn subscribe(&mut self) -> Receiver<Loaded> {
        let (tx, rx) = mpsc::channel();
        self.0.push(tx);
        rx
    }
}

// A synchronous host callback may query this reader or a second reader whose
// loader is waiting on the first. Nested loads must never join another flight.
thread_local! {static LOADING:Cell<bool>=const {Cell::new(false)};}

pub(super) struct Flight<'a> {
    cache: &'a Mutex<Objects>,
    key: Option<Key>,
}

impl<'a> Flight<'a> {
    pub(super) fn nested() -> bool {
        LOADING.get()
    }

    pub(super) fn begin(cache: &'a Mutex<Objects>, state: &mut Objects, key: &Key) -> Self {
        if LOADING.replace(true) {
            return Self { cache, key: None };
        }
        state.flights.insert(key.clone(), Waiters::default());
        Self {
            cache,
            key: Some(key.clone()),
        }
    }

    fn take(&mut self) -> Option<Waiters> {
        let key = self.key.take()?;
        LOADING.set(false);
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .flights
            .remove(&key)
    }

    pub(super) fn complete<T: Any + Send + Sync>(mut self, data: &Arc<T>, decoded: u64) {
        if let Some(waiters) = self.take() {
            for tx in waiters.0 {
                let _ = tx.send((data.clone(), decoded));
            }
        }
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.take();
    }
}
