//! Stable byte-oriented batch API for applications that cannot depend on
//! the layout of the evolving Rust structs.
use crate::{Batch, Error};
use zeroize::Zeroizing;

/// Maximum request and response length in bytes.
pub const MAX_BYTES: usize = 64 << 20;

#[derive(Default)]
struct Buffer(Zeroizing<Vec<u8>>);
impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Search an authorised version 1 JSON batch and return a JSON array.
/// The caller owns and clears the original request.
///
/// ```
/// let request=br#"{"version":1,"records":[],"queries":[]}"#;
/// assert_eq!(indicis::v1::run(request).expect("batch").as_slice(),b"[]");
/// ```
/// # Errors
/// Rejects oversized input or output, invalid batches and unsupported versions.
pub fn run(request: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
    if request.len() > MAX_BYTES {
        return Err(Error::Limit);
    }
    encode(&decode_batch(request)?.execute()?)
}
#[doc(hidden)]
pub fn decode_batch(request: &[u8]) -> Result<Batch, Error> {
    #[cfg(feature = "durable")]
    {
        let (section, metadata) = crate::Record::split_frame(request)?;
        let mut batch: Batch = serde_json::from_slice(metadata).map_err(|_| Error::Invalid)?;
        if !section.is_empty() {
            crate::Record::attach_blobs(section, &mut batch.records)?;
        }
        Ok(batch)
    }
    #[cfg(not(feature = "durable"))]
    serde_json::from_slice(request).map_err(|_| Error::Invalid)
}
fn encode(results: &[crate::Results]) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut output = Buffer::default();
    serde_json::to_writer(&mut output, results).map_err(|e| {
        if e.is_io() {
            Error::Limit
        } else {
            Error::Invalid
        }
    })?;
    Ok(output.0)
}

#[cfg(feature = "durable")]
impl crate::Resident {
    /// Run a JSON array of requests on this snapshot.
    /// # Errors
    /// Rejects invalid queries, excessive input and oversized responses.
    pub fn run_json(&self, request: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        if request.len() > MAX_BYTES {
            return Err(Error::Limit);
        }
        let queries: Vec<crate::Request> =
            serde_json::from_slice(request).map_err(|_| Error::Invalid)?;
        encode(&self.search_batch(&queries)?)
    }
}
