//! Opt-in adapters for immutable storage. Commit objects always bypass the adapters.
use crate::{Error, Storage};
use zeroize::Zeroizing;

/// Temporary bytes cleared on release.
pub type Buffer = Zeroizing<Vec<u8>>;
const MAX: usize = 64 << 20;

/// Collection-local cache of immutable blocks. Scope each instance to one
/// exclusive store lease. Implementations must evict retired objects.
pub trait Cache {
    /// False allows a completely transparent pass-through.
    const ENABLED: bool = true;
    /// Return a cached copy or a miss.
    fn get(&self, name: &str) -> Option<Buffer>;
    /// Retain a copy if within budget.
    fn put(&self, name: &str, data: &[u8]);
    /// Discard a retired entry.
    fn evict(&self, name: &str);
    /// Discard all retained blocks synchronously, including before verification.
    fn clear(&self);
}
/// Always misses and retains no data.
#[derive(Default)]
pub struct NoCache;
impl Cache for NoCache {
    const ENABLED: bool = false;
    fn get(&self, _: &str) -> Option<Buffer> {
        None
    }
    fn put(&self, _: &str, _: &[u8]) {}
    fn evict(&self, _: &str) {}
    fn clear(&self) {}
}

/// A trusted bounded compressor. Custom identifiers use the high half of u32.
pub trait Codec {
    /// Stable identifier for this exact encoding.
    fn id(&self) -> u32;
    /// # Errors
    /// Fail if encoding cannot complete within 64 MiB.
    fn pack(&self, raw: Buffer) -> Result<Buffer, Error>;
    /// # Errors
    /// Bound allocation by the supplied length and reject trailing bytes.
    fn unpack(&self, packed: &[u8], length: usize) -> Result<Buffer, Error>;
}

/// Adapt a ranked store with an optional cache and optional outer compression.
///
/// Use raw database pages when supplying an outer codec. Keep the same codec
/// for the lifetime of the store. Wrap encrypted storage from the outside.
pub struct Objects<S, C = NoCache, B = crate::RankedCodec> {
    inner: S,
    cache: C,
    codec: Option<B>,
}
impl<S: Storage> Objects<S> {
    /// Pass through existing objects without changing their format.
    pub const fn new(inner: S) -> Self {
        Self {
            inner,
            cache: NoCache,
            codec: None,
        }
    }
}
impl<S: Storage, C: Cache, B: Codec> Objects<S, C, B> {
    /// Attach a lease-local block cache.
    pub fn with_cache<T: Cache>(self, cache: T) -> Objects<S, T, B> {
        Objects {
            inner: self.inner,
            cache,
            codec: self.codec,
        }
    }
    /// Apply the IPK1 envelope to block objects. Use only on a new or matching store.
    pub fn with_codec<T: Codec>(self, codec: T) -> Objects<S, C, T> {
        Objects {
            inner: self.inner,
            cache: self.cache,
            codec: Some(codec),
        }
    }
    /// Release the adapter.
    pub fn into_inner(self) -> S {
        self.inner
    }
}
impl<S: Storage, C: Cache, B: Codec> Storage for Objects<S, C, B> {
    fn compact_columns(&self) -> Result<bool, Error> {
        self.inner.compact_columns()
    }
    fn block_row_limit(&self) -> Result<usize, Error> {
        self.inner.block_row_limit()
    }
    fn clear_cache(&self) {
        self.cache.clear();
        self.inner.clear_cache();
    }
    fn block_id(&self, bytes: &[u8]) -> String {
        self.inner.block_id(bytes)
    }
    fn list(&self) -> Result<Vec<String>, Error> {
        self.inner.list()
    }
    fn get(&self, name: &str) -> Result<Buffer, Error> {
        if (!C::ENABLED && self.codec.is_none()) || !name.starts_with("block-") {
            return self.inner.get(name);
        }
        if let Some(hit) = self.cache.get(name) {
            if hit.len() > MAX || self.block_id(&hit) != name {
                return Err(Error::Invalid);
            }
            return Ok(hit);
        }
        let data = self.inner.get(name)?;
        if data.len() > MAX {
            return Err(Error::Limit);
        }
        let raw = if let Some(codec) = &self.codec {
            let (header, body) = data.split_at_checked(12).ok_or(Error::Invalid)?;
            if &header[..4] != b"IPK1" || header[4..8] != codec.id().to_le_bytes() {
                return Err(Error::Invalid);
            }
            let len =
                u32::from_le_bytes(header[8..].try_into().map_err(|_| Error::Invalid)?) as usize;
            if len > MAX {
                return Err(Error::Limit);
            }
            let raw = codec.unpack(body, len)?;
            if raw.len() != len {
                return Err(Error::Invalid);
            }
            raw
        } else {
            data
        };
        if self.block_id(&raw) != name {
            return Err(Error::Invalid);
        }
        self.cache.put(name, &raw);
        Ok(raw)
    }
    fn create(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > MAX {
            return Err(Error::Limit);
        }
        if let Some(codec) = self.codec.as_ref().filter(|_| name.starts_with("block-")) {
            let packed = codec.pack(Zeroizing::new(bytes.to_vec()))?;
            if packed.len() > MAX - 12 {
                return Err(Error::Limit);
            }
            let mut data = Zeroizing::new(Vec::with_capacity(12 + packed.len()));
            data.extend_from_slice(b"IPK1");
            data.extend(codec.id().to_le_bytes());
            data.extend(
                u32::try_from(bytes.len())
                    .map_err(|_| Error::Limit)?
                    .to_le_bytes(),
            );
            data.extend_from_slice(&packed);
            self.inner.create(name, &data)
        } else {
            self.inner.create(name, bytes)
        }
    }
    fn leased_generations(&self) -> Result<Vec<u64>, Error> {
        self.inner.leased_generations()
    }
    fn retire(&mut self, generations: &[u64], objects: &[String]) -> Result<(), Error> {
        for name in objects {
            self.cache.evict(name);
        }
        self.inner.retire(generations, objects)
    }
    fn remove(&mut self, name: &str) -> Result<(), Error> {
        self.cache.evict(name);
        self.inner.remove(name)
    }
}
