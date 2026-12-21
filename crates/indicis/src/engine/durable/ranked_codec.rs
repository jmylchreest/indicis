use super::{Error, LIMIT, Zeroizing, codec};

/// Adapter for a compiled ranked codec, using its existing portable identifier.
pub struct RankedCodec(u32);
impl RankedCodec {
    /// Select a concrete codec, excluding automatic selection.
    /// # Errors
    /// Reject unknown or unavailable codecs.
    pub const fn new(level: u32) -> Result<Self, Error> {
        match codec::check(level) {
            Ok(()) => Ok(Self(level)),
            Err(e) => Err(e),
        }
    }
}
impl crate::providers::Codec for RankedCodec {
    fn id(&self) -> u32 {
        self.0
    }
    fn pack(&self, input: Zeroizing<Vec<u8>>) -> Result<Zeroizing<Vec<u8>>, Error> {
        codec::encode(input, self.0)
    }
    fn unpack(&self, input: &[u8], length: usize) -> Result<Zeroizing<Vec<u8>>, Error> {
        if length as u64 > LIMIT || input.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        let raw = match self.0 {
            0 if length == input.len() => Zeroizing::new(input.to_vec()),
            1..=9 if input.starts_with(&[31, 139]) => codec::decode_limited(input, length as u64)?,
            codec::LZ4 if input.starts_with(b"LZ4B") => {
                codec::decode_limited(input, length as u64)?
            }
            codec::ZSTD if input.starts_with(b"ZSTB") => {
                codec::decode_limited(input, length as u64)?
            }
            _ => return Err(Error::Invalid),
        };
        if raw.len() != length {
            return Err(Error::Invalid);
        }
        Ok(raw)
    }
}
