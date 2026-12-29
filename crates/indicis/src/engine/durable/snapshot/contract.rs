//! Portable references for a caller-retained plaintext generation.
use super::super::{LIMIT, postings::weighted::PAGE};
use super::{
    Digest, Error, FileStore, Path, Serialize, Sha256, SnapshotReport, Storage, Transfer, codec,
    decode_root, generation,
};
use serde::Deserialize;
use std::{collections::BTreeSet, io::Write};
use tempfile::NamedTempFile;

/// Trusted publication metadata. Authenticate the complete value externally.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotContract {
    /// Reference inventory format.
    pub version: u32,
    /// Stable host-defined identity, independent of location.
    pub collection: String,
    /// Exact retained generation.
    pub generation: u64,
    /// Manifest format and routing version.
    pub manifest: u8,
    /// SHA-256 of the complete resolved commit.
    pub root_digest: String,
    /// Byte length of the resolved commit.
    pub root_bytes: u64,
    /// Sorted format and codec requirements.
    pub required: Vec<String>,
    /// SHA-256 of the canonical JSON Lines inventory.
    pub inventory_digest: String,
    /// Reference count, including the root and repeated visits.
    pub objects: u64,
    /// Checked total length before decompression.
    pub stored_bytes: u64,
    /// Checked total length after decompression.
    pub decoded_bytes: u64,
}

const FORMATS: &[&str] = &[
    "manifest-1",
    "manifest-2",
    "manifest-3",
    "manifest-4",
    "range-1",
    "summaries-1",
    "catalogue-1",
    "json-1",
    "irb2",
    "irb3",
    "irb4",
    "irb5",
    "irb6",
    "irb7",
    "idir-1",
    "idrn-1",
    "ipst-1",
    "ipst-2",
    "imfp-1",
    "imfp-2",
    "imfp-3",
    "plist-1",
    "raw",
];

/// Supported snapshot contract v1 requirements in this build.
#[must_use]
pub fn snapshot_capabilities() -> Vec<String> {
    let mut names: Vec<_> = FORMATS.iter().map(|s| (*s).to_owned()).collect();
    for level in [1, codec::LZ4, codec::ZSTD] {
        if codec::check(level).is_ok() {
            names.push(encoding(level).to_owned());
        }
    }
    names.sort();
    names
}

const fn encoding(level: u32) -> &'static str {
    match level {
        0 => "raw",
        codec::LZ4 => "lz4",
        codec::ZSTD => "zstd",
        _ => "gzip",
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Range,
    Primary(bool, Option<u32>),
    Directory(bool, Option<u32>),
    Catalogue,
    Posting,
    Page,
}

impl Kind {
    pub(super) const fn prefix(self) -> &'static str {
        match self {
            Self::Range => "range-",
            Self::Primary(_, _) | Self::Catalogue => "block-",
            Self::Directory(_, _) => "dir-",
            Self::Posting => "post-",
            Self::Page => "plist-",
        }
    }
    fn format(self, raw: &[u8]) -> Result<&'static str, Error> {
        Ok(match self {
            Self::Range => "range-1",
            Self::Primary(false, _) => "json-1",
            Self::Primary(true, _) => match raw.get(..4) {
                Some(b"IRB2") => "irb2",
                Some(b"IRB3") => "irb3",
                Some(b"IRB4") => "irb4",
                Some(b"IRB5") => "irb5",
                Some(b"IRB6") => "irb6",
                Some(b"IRB7") => "irb7",
                _ => return Err(Error::Invalid),
            },
            Self::Directory(true, _) => "idrn-1",
            Self::Directory(false, _) => "idir-1",
            Self::Catalogue => "catalogue-1",
            Self::Posting => match raw.get(..5) {
                Some(b"IPST\x01") => "ipst-1",
                Some(b"IPST\x02") => "ipst-2",
                Some(b"IMFP\x01") => "imfp-1",
                Some(b"IMFP\x02") => "imfp-2",
                Some(b"IMFP\x03") => "imfp-3",
                _ => return Err(Error::Invalid),
            },
            Self::Page => "plist-1",
        })
    }
}

#[derive(Serialize)]
struct Header<'a> {
    version: u32,
    collection: &'a str,
    generation: u64,
}
#[derive(Serialize)]
struct Reference<'a> {
    name: &'a str,
    format: &'a str,
    codec: &'a str,
    stored: u64,
    decoded: u64,
    digest: &'a str,
}

pub(super) struct Inventory {
    file: Option<NamedTempFile>,
    hash: Sha256,
    required: BTreeSet<String>,
    decoded: u64,
}

impl Inventory {
    fn line(&mut self, value: &impl Serialize) -> Result<(), Error> {
        let mut line = serde_json::to_vec(value).map_err(|_| Error::Invalid)?;
        line.push(b'\n');
        self.hash.update(&line);
        if let Some(file) = &mut self.file {
            file.write_all(&line).map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }
    fn reference(&mut self, r: &Reference<'_>) -> Result<(), Error> {
        self.required.insert(r.format.to_owned());
        self.required.insert(r.codec.to_owned());
        self.decoded = self.decoded.checked_add(r.decoded).ok_or(Error::Limit)?;
        self.line(r)
    }
    pub(super) fn object(
        &mut self,
        name: &str,
        kind: Kind,
        compressed: bool,
        data: &[u8],
    ) -> Result<(), Error> {
        let decoded;
        let (raw, codec) = if compressed {
            let limit = if matches!(kind, Kind::Page) {
                PAGE as u64
            } else {
                LIMIT
            };
            decoded = codec::decode_limited(data, limit)?;
            let codec = if data.starts_with(b"LZ4B") {
                "lz4"
            } else if data.starts_with(b"ZSTB") {
                "zstd"
            } else {
                "gzip"
            };
            (decoded.as_slice(), codec)
        } else {
            (data, "raw")
        };
        if matches!(kind, Kind::Page) && raw.len() > PAGE {
            return Err(Error::Limit);
        }
        if let Kind::Primary(_, Some(level)) | Kind::Directory(_, Some(level)) = kind
            && encoding(level) != codec
        {
            return Err(Error::Invalid);
        }
        self.reference(&Reference {
            name,
            format: kind.format(raw)?,
            codec,
            stored: data.len() as u64,
            decoded: raw.len() as u64,
            digest: &name[kind.prefix().len()..],
        })
    }
}

/// Describe a retained generation and optionally create a new inventory file.
/// Keep the source immutable throughout the walk. Never reuse an output name.
///
/// # Errors
/// Rejects invalid identities, damaged or unsupported objects, cancellation,
/// unavailable paths and existing inventory files.
pub fn describe_snapshot(
    source: impl AsRef<Path>,
    number: u64,
    collection: &str,
    inventory: Option<&Path>,
    cancel: impl Fn() -> bool,
) -> Result<SnapshotContract, Error> {
    walk(
        source.as_ref(),
        number,
        collection,
        inventory,
        None,
        &cancel,
    )
}

/// Check a trusted contract against an immutable, host-pinned snapshot.
/// Keep the same pin through subsequent reads.
///
/// # Errors
/// Rejects unsupported requirements before opening the store. A changed
/// root, inventory mismatch, failed read or cancellation fails verification.
pub fn verify_contract(
    source: impl AsRef<Path>,
    expected: &SnapshotContract,
    cancel: impl Fn() -> bool,
) -> Result<(), Error> {
    let available = snapshot_capabilities();
    if expected.version != 1
        || !(1..=4).contains(&expected.manifest)
        || expected.required.iter().any(|v| !available.contains(v))
    {
        return Err(Error::Unavailable);
    }
    if expected.root_bytes > LIMIT {
        return Err(Error::Limit);
    }
    let actual = walk(
        source.as_ref(),
        expected.generation,
        &expected.collection,
        None,
        Some(expected),
        &cancel,
    )?;
    if &actual != expected {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn walk(
    source: &Path,
    number: u64,
    collection: &str,
    output: Option<&Path>,
    expected: Option<&SnapshotContract>,
    cancel: &dyn Fn() -> bool,
) -> Result<SnapshotContract, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    if number == 0 || collection.is_empty() || collection.len() > 1024 {
        return Err(Error::Invalid);
    }
    let source = FileStore::open_readonly(source)?;
    let name = generation(number);
    let bytes = source.get(&name)?;
    let root_bytes = bytes.len() as u64;
    let root_digest = crate::digest_path("", &Sha256::digest(&bytes), "");
    if expected.is_some_and(|c| c.root_bytes != root_bytes || c.root_digest != root_digest) {
        return Err(Error::Invalid);
    }
    let root = decode_root(&bytes, number)?;
    let manifest = root.version;
    let mut inv = Inventory {
        hash: Sha256::new(),
        file: output.map(temporary).transpose()?,
        required: BTreeSet::new(),
        decoded: 0,
    };
    inv.line(&Header {
        version: 1,
        collection,
        generation: number,
    })?;
    inv.reference(&Reference {
        name: &name,
        format: &format!("manifest-{manifest}"),
        codec: "raw",
        stored: root_bytes,
        decoded: root_bytes,
        digest: &root_digest,
    })?;
    if root.summaries.is_some() {
        inv.required.insert("summaries-1".into());
    }
    if root.catalogue.is_some() {
        inv.required.insert("catalogue-1".into());
    }
    if let Some(level) = root.compression {
        inv.required.insert(encoding(level).into());
    }
    let mut transfer = Transfer {
        pack: None,
        source,
        destination: None,
        report: SnapshotReport::default(),
        budget: 0,
        cancel,
        inventory: Some(&mut inv),
    };
    transfer.record(&name, &bytes, true)?;
    drop(bytes);
    transfer.visit(root)?;
    let report = transfer.report;
    if cancel() {
        return Err(Error::Cancelled);
    }
    if let (Some(file), Some(path)) = (inv.file, output) {
        publish(file, path)?;
    }
    Ok(SnapshotContract {
        version: 1,
        collection: collection.to_owned(),
        generation: number,
        manifest,
        root_bytes,
        root_digest,
        required: inv.required.into_iter().collect(),
        inventory_digest: crate::digest_path("", &inv.hash.finalize(), ""),
        objects: report.verified_objects,
        stored_bytes: report.verified_bytes,
        decoded_bytes: inv.decoded,
    })
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}
fn temporary(path: &Path) -> Result<NamedTempFile, Error> {
    NamedTempFile::new_in(parent(path)).map_err(|_| Error::Unavailable)
}
fn publish(file: NamedTempFile, path: &Path) -> Result<(), Error> {
    file.as_file().sync_all().map_err(|_| Error::Unavailable)?;
    crate::install::new_file(file, path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Error::AlreadyExists
        } else {
            Error::Unavailable
        }
    })?;
    #[cfg(unix)]
    std::fs::File::open(parent(path))
        .and_then(|d| d.sync_all())
        .map_err(|_| Error::Unavailable)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Options, Record, Weights, configure_block_rows};

    #[test]
    fn mixed_blocks_require_both_irb_formats() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("store");
        configure_block_rows(dir.path(), 1)?;
        let mut blob = Record::new("ns", "blob", "two");
        blob.blobs.insert("payload".into(), vec![0, 255]);
        Database::import(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
            vec![Record::new("ns", "text", "one"), blob],
        )?;
        let mut contract = describe_snapshot(dir.path(), 1, "mixed", None, || false)?;
        for tag in ["irb5", "irb6"] {
            assert!(contract.required.iter().any(|r| r == tag));
        }
        verify_contract(dir.path(), &contract, || false)?;
        contract.required.retain(|r| r != "irb6");
        assert_eq!(
            verify_contract(dir.path(), &contract, || false),
            Err(Error::Invalid)
        );
        Ok(())
    }
}
