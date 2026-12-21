//! Synchronous ABI. The host owns the handle and copies both buffers during callbacks.
use indicis::v1;
use zeroize::Zeroizing;

/// Run one batch. Zero indicates success. Both callbacks must return normally,
/// use the supplied length and never retain a pointer or modify output.
// SAFETY: this is the only definition of this versioned symbol. The ABI is
// matched in go/native.go. No allocation or borrowed pointer escapes the call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn indicis_batch_v1(
    handle: usize,
    length: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    write: extern "C" fn(usize, *const u8, usize),
) -> i32 {
    if length == 0 || length > v1::MAX_BYTES {
        return 1;
    }
    std::panic::catch_unwind(|| {
        let mut input = Zeroizing::new(vec![0u8; length]);
        read(handle, input.as_mut_ptr(), length);
        let Ok(out) = v1::run(&input) else {
            return 1;
        };
        drop(input);
        write(handle, out.as_ptr(), out.len());
        0
    })
    .unwrap_or(1)
}

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(1);
static INDEXES: Mutex<BTreeMap<u64, Arc<indicis::Resident>>> = Mutex::new(BTreeMap::new());

/// Open (id zero), close (length zero), or search an immutable resident snapshot.
///
/// A successful call returns its nonzero process-local ID. Callbacks obey the
/// same lifetime and ownership requirements as `indicis_batch_v1`.
// SAFETY: the versioned name is unique. Its signature matches go/native.go.
// Only numeric IDs cross calls. Rust storage never escapes either callback.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn indicis_resident_v1(
    id: u64,
    handle: usize,
    length: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    write: extern "C" fn(usize, *const u8, usize),
) -> u64 {
    if length > v1::MAX_BYTES {
        return 0;
    }
    std::panic::catch_unwind(|| {
        if length == 0 {
            let old = INDEXES.lock().ok()?.remove(&id)?;
            drop(old);
            return Some(id);
        }
        let mut input = Zeroizing::new(vec![0; length]);
        read(handle, input.as_mut_ptr(), length);
        if id == 0 {
            let batch = serde_json::from_slice(&input).ok()?;
            drop(input);
            let index = indicis::Resident::from_batch(batch).ok()?;
            #[allow(deprecated, reason = "Rust 1.89 lacks AtomicU64::try_update")]
            let key = NEXT
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .ok()?;
            INDEXES.lock().ok()?.insert(key, Arc::new(index));
            Some(key)
        } else {
            let index = INDEXES.lock().ok()?.get(&id)?.clone();
            let out = index.run_json(&input).ok()?;
            write(handle, out.as_ptr(), out.len());
            Some(id)
        }
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}
