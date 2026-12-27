//! Synchronous ABI. The host owns the handle and copies both buffers during callbacks.
use indicis::{Error, v1};

const fn status(error: Error) -> i32 {
    match error {
        Error::Invalid => 1,
        Error::Cancelled => 2,
        Error::Limit => 3,
        _ => 4,
    }
}
use zeroize::Zeroizing;

/// Run one batch. Zero indicates success. Both callbacks must return normally,
/// use the supplied length and never retain a pointer or modify output.
// SAFETY: this is the only definition of this versioned symbol. The ABI is
// matched by the Go native transports. No allocation or borrowed pointer escapes the call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn indicis_batch_v1(
    handle: usize,
    length: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    write: extern "C" fn(usize, *const u8, usize),
) -> i32 {
    if length > v1::MAX_BYTES {
        return 3;
    }
    if length == 0 {
        return 1;
    }
    std::panic::catch_unwind(|| {
        let mut input = Zeroizing::new(vec![0u8; length]);
        read(handle, input.as_mut_ptr(), length);
        let out = match v1::run(&input) {
            Ok(out) => out,
            Err(e) => return status(e),
        };
        drop(input);
        write(handle, out.as_ptr(), out.len());
        0
    })
    .unwrap_or(4)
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
// SAFETY: the versioned name is unique. Its signature matches the Go native transports.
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
    resident(id, handle, length, read, write).unwrap_or(0)
}

/// As v1, but writes a single status byte on failure before returning zero.
// SAFETY: distinct symbol with v1 pointer lifetimes. The synchronous writer
// copies the status byte before the stack frame expires.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn indicis_resident_v2(
    id: u64,
    handle: usize,
    length: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    write: extern "C" fn(usize, *const u8, usize),
) -> u64 {
    match resident(id, handle, length, read, write) {
        Ok(key) => key,
        Err(e) => {
            let byte = status(e).to_le_bytes();
            write(handle, byte.as_ptr(), 1);
            0
        }
    }
}

fn resident(
    id: u64,
    handle: usize,
    length: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    write: extern "C" fn(usize, *const u8, usize),
) -> Result<u64, Error> {
    if length > v1::MAX_BYTES {
        return Err(Error::Limit);
    }
    std::panic::catch_unwind(|| {
        if length == 0 {
            let old = INDEXES
                .lock()
                .map_err(|_| Error::Unavailable)?
                .remove(&id)
                .ok_or(Error::Invalid)?;
            drop(old);
            return Ok(id);
        }
        let mut input = Zeroizing::new(vec![0; length]);
        read(handle, input.as_mut_ptr(), length);
        if id == 0 {
            let batch = serde_json::from_slice(&input).map_err(|_| Error::Invalid)?;
            drop(input);
            let index = indicis::Resident::from_batch(batch)?;
            register(index)
        } else {
            let index = INDEXES
                .lock()
                .map_err(|_| Error::Unavailable)?
                .get(&id)
                .ok_or(Error::Invalid)?
                .clone();
            let out = index.run_json(&input)?;
            write(handle, out.as_ptr(), out.len());
            Ok(id)
        }
    })
    .unwrap_or(Err(Error::Unavailable))
}
mod bindings;

fn register(index: indicis::Resident) -> Result<u64, Error> {
    #[allow(deprecated, reason = "Rust 1.89 lacks AtomicU64::try_update")]
    let key = NEXT
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| Error::Limit)?;
    INDEXES
        .lock()
        .map_err(|_| Error::Unavailable)?
        .insert(key, Arc::new(index));
    Ok(key)
}

#[cfg(all(test, feature = "ranked-codecs"))]
#[test]
fn ranked_codec_profile_reads_legacy_and_prefers_lz4() {
    use indicis::Options;
    assert_eq!(Options::DEFAULT_COMPRESSION, Options::LZ4);
    for compression in [0, 1, 9, Options::LZ4] {
        assert!(
            Options {
                compression,
                ..Options::default()
            }
            .validate()
            .is_ok()
        );
    }
}
