use super::{Error, Host, Mutex, Object, State, cancelled, failure, object, store};
use indicis::{CompactionBudget, MaintenanceStats};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Clone, Copy)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(in crate::bindings) enum Work {
    Plan {
        budget: CompactionBudget,
    },
    Prepare {
        expected: u64,
        budget: CompactionBudget,
    },
    Publish {
        ticket: u64,
    },
    Discard {
        ticket: u64,
    },
    Collect {
        expected: u64,
        keep: usize,
        apply: bool,
    },
    Pin,
}

#[derive(Serialize)]
struct Ready {
    ticket: u64,
    #[serde(flatten)]
    progress: MaintenanceStats,
}

fn prepare(
    host: &Host,
    lock: &Mutex<State>,
    expected: u64,
    budget: CompactionBudget,
) -> Result<(), Error> {
    let job = {
        let state = lock.lock().map_err(|_| Error::Unavailable)?;
        if state.uncertain {
            return failure(host, "ambiguous");
        }
        if state.stats.generation != expected {
            return Err(Error::Cancelled);
        }
        state
            .db
            .as_ref()
            .ok_or(Error::Invalid)?
            .plan_compaction(budget)?
    };
    // No registry or database mutex spans a progress callback.
    let ready = job.prepare(|progress| {
        let Ok(data) = serde_json::to_vec(&progress) else {
            return true;
        };
        host.send(5, "", &data) != 0 || cancelled(host)
    })?;
    let mut state = lock.lock().map_err(|_| Error::Unavailable)?;
    if state.uncertain {
        return failure(host, "ambiguous");
    }
    if state.stats.generation != expected {
        return Err(Error::Cancelled);
    }
    let ticket = crate::NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let progress = ready.stats();
    state.job = Some((ticket, ready));
    drop(state);
    host.reply(&Ready { ticket, progress })
}

pub(super) fn run(host: &Host, id: u64, work: Work) -> Result<(), Error> {
    let obj = object(id)?;
    let Object::Database(lock) = &*obj else {
        return Err(Error::Invalid);
    };
    if let Work::Prepare { expected, budget } = work {
        return prepare(host, lock, expected, budget);
    }
    let mut state = lock.lock().map_err(|_| Error::Unavailable)?;
    if state.uncertain {
        return failure(host, "ambiguous");
    }
    match work {
        Work::Plan { budget } => host.reply(
            &state
                .db
                .as_ref()
                .ok_or(Error::Invalid)?
                .plan_compaction(budget)?
                .stats(),
        ),
        Work::Pin => {
            state.ensure_view()?;
            let pin = state
                .db
                .as_ref()
                .ok_or(Error::Invalid)?
                .pin(state.view.as_ref().ok_or(Error::Invalid)?)?;
            let copy = State {
                view: Some(pin.view().clone()),
                stats: state.stats,
                db: None,
                replay: None,
                job: None,
                pin: Some(pin),
                uncertain: false,
            };
            drop(state);
            store(host, Object::Database(Box::new(Mutex::new(copy))))
        }
        Work::Publish { ticket } | Work::Discard { ticket } => {
            let (_, ready) = state
                .job
                .take_if(|(key, _)| *key == ticket)
                .ok_or(Error::Cancelled)?;
            if matches!(work, Work::Discard { .. }) {
                return host.reply(&state.stats);
            }
            state.advance(host, |db| db.publish_compaction(ready))
        }
        Work::Collect {
            expected,
            keep,
            apply,
        } => {
            let db = state.db.as_mut().ok_or(Error::Invalid)?;
            if apply && db.collection_blocked() {
                return failure(host, "busy");
            }
            let objects = db.collect(expected, keep, apply)?;
            drop(state);
            host.reply(&serde_json::json!({"objects":objects,"generation":expected}))
        }
        Work::Prepare { .. } => Err(Error::Invalid),
    }
}
