//! Block codecs are self-describing. The standard build includes legacy gzip support.
use super::{Error, LIMIT, Zeroizing};
#[cfg(feature = "gzip")]
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Deserializer};
#[cfg(feature = "gzip")]
use std::io::{Read, Write};

pub(super) const LZ4: u32 = 10;
pub(super) const ZSTD: u32 = 11;

pub(super) const AUTO: u32 = u32::MAX;
pub(super) const DEFAULT: u32 = if cfg!(feature = "lz4") {
    LZ4
} else if cfg!(feature = "gzip") {
    1
} else if cfg!(feature = "zstd") {
    ZSTD
} else {
    0
};

pub(super) const fn check(level: u32) -> Result<(), Error> {
    match level {
        0 => Ok(()),
        1..=9 if cfg!(feature = "gzip") => Ok(()),
        LZ4 if cfg!(feature = "lz4") => Ok(()),
        ZSTD if cfg!(feature = "zstd") => Ok(()),
        1..=ZSTD => Err(Error::Unavailable),
        _ => Err(Error::Invalid),
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip_serializing_if takes a reference.
pub(super) const fn automatic(level: &u32) -> bool {
    *level == AUTO
}

pub(super) fn setting<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Setting {
        Level(u32),
        Name(String),
    }
    match Setting::deserialize(d)? {
        Setting::Level(n) => Ok(n),
        Setting::Name(name) => match name.as_str() {
            "auto" => Ok(AUTO),
            "raw" => Ok(0),
            "gzip" => Ok(1),
            "lz4" => Ok(LZ4),
            "zstd" => Ok(ZSTD),
            _ => Err(serde::de::Error::custom("unknown compression")),
        },
    }
}

pub(super) const fn check_size(len: usize) -> Result<(), Error> {
    if len as u64 > LIMIT {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}

pub(super) fn encode(raw: Zeroizing<Vec<u8>>, level: u32) -> Result<Zeroizing<Vec<u8>>, Error> {
    check_size(raw.len())?;
    let encoded = match level {
        0 => Ok(raw),
        #[cfg(feature = "gzip")]
        1..=9 => {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::new(level));
            encoder.write_all(&raw).map_err(|_| Error::Unavailable)?;
            Ok(Zeroizing::new(
                encoder.finish().map_err(|_| Error::Unavailable)?,
            ))
        }
        #[cfg(feature = "lz4")]
        LZ4 => {
            let mut data = Zeroizing::new(b"LZ4B".to_vec());
            data.extend(
                u32::try_from(raw.len())
                    .map_err(|_| Error::Limit)?
                    .to_le_bytes(),
            );
            data.resize(8 + lz4_flex::block::get_maximum_output_size(raw.len()), 0);
            let n = lz4_flex::block::compress_into(&raw, &mut data[8..])
                .map_err(|_| Error::Unavailable)?;
            data.truncate(8 + n);
            Ok(data)
        }
        #[cfg(feature = "zstd")]
        ZSTD => {
            let mut data = Zeroizing::new(b"ZSTB".to_vec());
            data.extend(
                u32::try_from(raw.len())
                    .map_err(|_| Error::Limit)?
                    .to_le_bytes(),
            );
            let compressed =
                Zeroizing::new(zstd::bulk::compress(&raw, 1).map_err(|_| Error::Unavailable)?);
            data.extend_from_slice(&compressed);
            Ok(data)
        }
        _ => Err(Error::Invalid),
    }?;
    check_size(encoded.len())?;
    Ok(encoded)
}

pub(super) fn decode(data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
    decode_limited(data, LIMIT)
}

pub(super) fn decode_limited(data: &[u8], limit: u64) -> Result<Zeroizing<Vec<u8>>, Error> {
    check_size(data.len())?;
    let limit = limit.min(LIMIT);
    if data.starts_with(b"LZ4B") || data.starts_with(b"ZSTB") {
        let (header, body) = data.split_at_checked(8).ok_or(Error::Invalid)?;
        let len = u32::from_le_bytes(header[4..].try_into().map_err(|_| Error::Invalid)?) as usize;
        if len == 0 || len as u64 > limit || body.is_empty() {
            return Err(Error::Limit);
        }
        #[cfg(feature = "lz4")]
        if header.starts_with(b"LZ4B") {
            let mut raw = Zeroizing::new(vec![0; len]);
            if lz4_flex::block::decompress_into(body, &mut raw).map_err(|_| Error::Invalid)? != len
            {
                return Err(Error::Invalid);
            }
            return Ok(raw);
        }
        #[cfg(feature = "zstd")]
        if header.starts_with(b"ZSTB") {
            if zstd::zstd_safe::find_frame_compressed_size(body).map_err(|_| Error::Invalid)?
                != body.len()
            {
                return Err(Error::Invalid);
            }
            let mut raw = Zeroizing::new(vec![0; len]);
            if zstd::bulk::decompress_to_buffer(body, &mut raw[..]).map_err(|_| Error::Invalid)?
                != len
            {
                return Err(Error::Invalid);
            }
            return Ok(raw);
        }
        return Err(Error::Unavailable);
    }
    #[cfg(not(feature = "gzip"))]
    return Err(Error::Unavailable);
    #[cfg(feature = "gzip")]
    decode_gzip(data, limit)
}

#[cfg(feature = "gzip")]
fn decode_gzip(data: &[u8], limit: u64) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut decoder = GzDecoder::new(data);
    let mut raw = Zeroizing::new(Vec::new());
    (&mut decoder)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Error::Invalid)?;
    if !decoder.into_inner().is_empty() || raw.len() as u64 > limit {
        return Err(Error::Invalid);
    }
    Ok(raw)
}

#[test]
fn reject_bad_frame_sizes() {
    for (level, enabled) in [(LZ4, cfg!(feature = "lz4")), (ZSTD, cfg!(feature = "zstd"))] {
        let result = encode(Zeroizing::new(vec![42; 256]), level);
        if !enabled {
            assert!(result.is_err());
            continue;
        }
        let mut data = result.expect("compress");
        assert!(decode(&data[..data.len() - 1]).is_err());
        data[4..8].copy_from_slice(&257u32.to_le_bytes());
        assert!(decode(&data).is_err());
        data[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&data).is_err());
    }
}

#[test]
fn object_boundary() {
    assert!(check_size((64 << 20) - 1).is_ok());
    assert!(check_size(64 << 20).is_ok());
    assert_eq!(check_size((64 << 20) + 1), Err(Error::Limit));
}
