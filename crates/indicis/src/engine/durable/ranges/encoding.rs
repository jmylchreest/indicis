//! Shared journal and import envelope. Payload-free values retain their exact JSON
//! representation. Binary values add IBLB0001, a little-endian u32 section size
//! and sorted (row, name length, name, value length, value) entries before JSON.
//! All integers are little-endian u32. WAL digests cover both sections.
use super::{Changes, Error, LogBuffer, Record, Serialize, Zeroizing};
use serde::{Serializer, ser::SerializeMap};
use std::io::Write;

const MAGIC: &[u8; 8] = b"IBLB0001";

// Borrow every field so admission can count bytes without copying the payload.
// Exhaustive destructuring makes a new Record field a compile-time decision.
struct Metadata<'a>(&'a Record);
impl Serialize for Metadata<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Record {
            namespace,
            id,
            text,
            time,
            fields,
            numbers,
            vectors,
            tags,
            metrics,
            nulls,
            blobs: _,
        } = self.0;
        let mut row = serializer.serialize_map(None)?;
        if !tags.is_empty() {
            row.serialize_entry("tags", tags)?;
        }
        if !metrics.is_empty() {
            row.serialize_entry("metrics", metrics)?;
        }
        if !nulls.is_empty() {
            row.serialize_entry("nulls", nulls)?;
        }
        row.serialize_entry("namespace", namespace)?;
        row.serialize_entry("id", id)?;
        row.serialize_entry("text", text)?;
        row.serialize_entry("time", time)?;
        row.serialize_entry("fields", fields)?;
        row.serialize_entry("numbers", numbers)?;
        row.serialize_entry("vectors", vectors)?;
        row.end()
    }
}

#[derive(Serialize)]
struct Batch<'a> {
    #[serde(serialize_with = "metadata")]
    records: &'a [Record],
    delete: &'a [crate::Key],
}
fn metadata<S: Serializer>(rows: &[Record], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(rows.iter().map(Metadata))
}

fn json(out: impl Write, value: &impl Serialize) -> Result<(), Error> {
    serde_json::to_writer(out, value).map_err(|e| {
        if e.is_io() {
            Error::Limit
        } else {
            Error::Invalid
        }
    })
}

fn write_number(out: &mut impl Write, n: usize) -> Result<(), Error> {
    let n = u32::try_from(n).map_err(|_| Error::Limit)?;
    out.write_all(&n.to_le_bytes()).map_err(|_| Error::Limit)
}

fn prefix(out: &mut impl Write, rows: &[Record]) -> Result<(), Error> {
    let mut size = 0usize;
    for row in rows {
        for (name, value) in &row.blobs {
            size = size.saturating_add(12 + name.len() + value.len());
        }
    }
    out.write_all(MAGIC).map_err(|_| Error::Limit)?;
    write_number(out, size)?;
    for (i, row) in rows.iter().enumerate() {
        for (name, value) in &row.blobs {
            write_number(out, i)?;
            for part in [name.as_bytes(), value.as_slice()] {
                write_number(out, part.len())?;
                out.write_all(part).map_err(|_| Error::Limit)?;
            }
        }
    }
    Ok(())
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    let (part, rest) = data.split_at_checked(n).ok_or(Error::Invalid)?;
    *data = rest;
    Ok(part)
}

fn number(data: &mut &[u8]) -> Result<usize, Error> {
    Ok(u32::from_le_bytes(take(data, 4)?.try_into().map_err(|_| Error::Invalid)?) as usize)
}

fn part<'a>(data: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let len = number(data)?;
    take(data, len)
}

impl Record {
    /// Split an internal envelope into raw attachments and JSON metadata.
    /// # Errors
    /// Reject a truncated or empty attachment section.
    #[doc(hidden)]
    pub fn split_frame(bytes: &[u8]) -> Result<(&[u8], &[u8]), Error> {
        let Some(mut data) = bytes.strip_prefix(MAGIC) else {
            return Ok((&[], bytes));
        };
        let blobs = part(&mut data)?;
        if blobs.is_empty() {
            return Err(Error::Invalid);
        }
        Ok((blobs, data))
    }

    /// Attach an ordered binary section to freshly decoded metadata rows.
    /// # Errors
    /// Reject ambiguous, malformed or oversized attachments. Discard the rows on error.
    #[doc(hidden)]
    pub fn attach_blobs(mut data: &[u8], rows: &mut [Self]) -> Result<(), Error> {
        if rows.iter().any(|r| !r.blobs.is_empty()) {
            return Err(Error::Invalid);
        }
        let mut previous = None;
        let mut total = 0;
        while !data.is_empty() {
            let i = number(&mut data)?;
            let row = rows.get_mut(i).ok_or(Error::Invalid)?;
            let name = std::str::from_utf8(part(&mut data)?).map_err(|_| Error::Invalid)?;
            if !(1..=256).contains(&name.len())
                || row.blobs.len() >= 256
                || previous.is_some_and(|key| key >= (i, name))
            {
                return Err(Error::Invalid);
            }
            if row.blobs.is_empty() {
                total = 0;
            }
            previous = Some((i, name));
            let value = part(&mut data)?;
            total += value.len();
            if total > 1 << 20 {
                return Err(Error::Limit);
            }
            row.blobs.insert(name.to_owned(), value.to_vec());
        }
        // A writer can inspect pending edits before applying its schema.
        // Reject collisions with metadata even on that read-only path.
        if previous.is_some() {
            for row in rows.iter().filter(|r| !r.blobs.is_empty()) {
                row.validate_arrays()?;
            }
        }
        Ok(())
    }
}

pub(super) fn write_changes(
    mut out: impl Write,
    changes: &Changes,
    binding: Option<&[u8; 32]>,
) -> Result<(), Error> {
    if !changes.records.iter().any(|r| !r.blobs.is_empty()) {
        return match binding {
            Some(base) => json(out, &(base, changes)),
            None => json(out, changes),
        };
    }
    prefix(&mut out, &changes.records)?;
    let batch = Batch {
        records: &changes.records,
        delete: &changes.delete,
    };
    match binding {
        Some(base) => json(out, &(base, batch)),
        None => json(out, &batch),
    }
}

pub(super) fn read_changes(data: &[u8], binding: Option<&[u8; 32]>) -> Result<Changes, Error> {
    let (blobs, data) = Record::split_frame(data)?;
    let mut changes = if let Some(expected) = binding {
        let (base, changes): ([u8; 32], Changes) =
            serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
        if *expected != base {
            return Err(Error::Expired);
        }
        changes
    } else {
        serde_json::from_slice(data).map_err(|_| Error::Invalid)?
    };
    Record::attach_blobs(blobs, &mut changes.records)?;
    Ok(changes)
}

impl Record {
    fn write_frame(&self, mut out: impl Write) -> Result<(), Error> {
        if self.blobs.is_empty() {
            return json(out, self);
        }
        prefix(&mut out, std::slice::from_ref(self))?;
        json(out, &Metadata(self))
    }

    #[doc(hidden)]
    pub fn encode_frame(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        if self.blobs.is_empty() {
            return serde_json::to_vec(self)
                .map(Zeroizing::new)
                .map_err(|_| Error::Invalid);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        self.write_frame(LogBuffer(&mut bytes))?;
        Ok(bytes)
    }

    /// Decode an internal record frame. The consuming store applies its schema.
    /// # Errors
    /// Reject invalid metadata or binary attachments.
    #[doc(hidden)]
    pub fn decode_frame(bytes: &[u8]) -> Result<Self, Error> {
        let (blobs, data) = Self::split_frame(bytes)?;
        let mut row = serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
        Self::attach_blobs(blobs, std::slice::from_mut(&mut row))?;
        Ok(row)
    }

    pub(in crate::engine::durable) fn frame_size(&self, limit: usize) -> Result<usize, Error> {
        let mut size = Size(0, limit);
        self.write_frame(&mut size)?;
        Ok(size.0)
    }
}

impl Changes {
    /// Canonical host retry identity. The caller bounds the request independently
    /// of the storage journal's per-object cap.
    /// # Errors
    /// Reject invalid metadata or a binary section that exceeds the frame format.
    #[doc(hidden)]
    pub fn encode_frame(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        let mut bytes = Zeroizing::new(Vec::new());
        write_changes(&mut *bytes, self, None)?;
        Ok(bytes)
    }
}

pub(super) fn changes_size(changes: &Changes, limit: usize) -> Result<usize, Error> {
    let mut size = Size(0, limit);
    write_changes(&mut size, changes, None)?;
    Ok(size.0)
}

struct Size(usize, usize);
impl std::io::Write for Size {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.len() > self.1 - self.0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0 += b.len();
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_json_is_unchanged_and_mixed_batches_are_bounded() -> Result<(), Error> {
        let mut row = Record::new("ns", "1", "a \n quote \"");
        row.fields.insert("keyword".into(), "literal".into());
        row.time = 17;
        row.numbers.insert("line".into(), 12);
        row.vectors.insert("features".into(), vec![-1.0, 0.5]);
        row.metrics.insert("m".into(), vec![-10, 4]);
        row.tags
            .insert("tags".into(), vec!["de".into(), "es".into()]);
        row.nulls.insert("null".into());
        let mut batch = Changes {
            records: vec![row.clone()],
            delete: vec![crate::Key {
                namespace: "ns".into(),
                id: "0".into(),
            }],
        };
        let base = [9; 32];
        let mut bytes = Vec::new();
        write_changes(&mut bytes, &batch, None)?;
        assert_eq!(bytes, serde_json::to_vec(&batch).expect("legacy segment"));
        bytes.clear();
        write_changes(&mut bytes, &batch, Some(&base))?;
        assert_eq!(
            bytes,
            serde_json::to_vec(&(base, &batch)).expect("legacy inline log")
        );
        assert_eq!(
            row.encode_frame()?.as_slice(),
            serde_json::to_vec(&row).expect("legacy frame")
        );

        row.id = "2".into();
        row.blobs.insert("empty".into(), vec![]);
        row.blobs.insert("octets".into(), (0..=255).collect());
        batch.records.push(row);
        for binding in [None, Some(&base)] {
            bytes.clear();
            write_changes(&mut bytes, &batch, binding)?;
            let (raw, meta) = Record::split_frame(&bytes)?;
            assert!(raw.ends_with(&batch.records[1].blobs["octets"]));
            assert!(
                !std::str::from_utf8(meta)
                    .expect("metadata")
                    .contains("blobs")
            );
            let restored = read_changes(&bytes, binding)?;
            assert_eq!(
                serde_json::to_vec(&restored).expect("restored"),
                serde_json::to_vec(&batch).expect("original")
            );
            if binding.is_none() {
                assert_eq!(changes_size(&batch, bytes.len())?, bytes.len());
                assert_eq!(batch.encode_frame()?, restored.encode_frame()?);
                let mut changed = restored;
                changed.records[1].blobs.get_mut("octets").expect("blob")[0] ^= 1;
                assert_ne!(changed.encode_frame()?, batch.encode_frame()?);
                assert_eq!(changes_size(&batch, bytes.len() - 1), Err(Error::Limit));
            } else {
                assert!(matches!(
                    read_changes(&bytes, Some(&[0; 32])),
                    Err(Error::Expired)
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn reject_malformed_attachments_before_copying_invalid_lengths() -> Result<(), Error> {
        let mut row = Record::new("n", "1", "value");
        row.blobs.insert("a".into(), vec![0, 255]);
        row.blobs.insert("b".into(), vec![]);
        let bytes = row.encode_frame()?;
        for n in 0..bytes.len() {
            assert!(Record::decode_frame(&bytes[..n]).is_err());
        }
        let (raw, _) = Record::split_frame(&bytes)?;
        assert!(Record::attach_blobs(raw, &mut [row.clone()]).is_err());
        let fresh = || [Record::new("n", "1", "value")];
        let mut collision = fresh();
        collision[0].numbers.insert("a".into(), 1);
        assert_eq!(
            Record::attach_blobs(raw, &mut collision),
            Err(Error::Invalid)
        );
        for offset in [0, 4, 8, 9] {
            let mut broken = raw.to_vec();
            broken[offset] = 255;
            assert!(Record::attach_blobs(&broken, &mut fresh()).is_err());
        }
        let mut dup = raw.to_vec();
        dup.extend(raw);
        assert!(Record::attach_blobs(&dup, &mut fresh()).is_err());
        let mut large = raw[..9].to_vec();
        large.extend_from_slice(&((1_u32 << 20) + 1).to_le_bytes());
        large.resize(13 + (1 << 20) + 1, 0);
        assert_eq!(
            Record::attach_blobs(&large, &mut fresh()),
            Err(Error::Limit)
        );
        Ok(())
    }
}
