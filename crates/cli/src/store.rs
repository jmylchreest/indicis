//! Append-only generations in a private, caller-owned directory.
use crate::{decode, emit};
use cap_std::fs::Dir;
use indicis::{Error, Key, Record, Request, Segment, Segments};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
use tempfile::{Builder, NamedTempFile};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    #[serde(default)]
    records: Vec<Record>,
    #[serde(default)]
    delete: Vec<Key>,
    expected_generation: Option<u64>,
}
#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Manifest {
    generation: u64,
    files: Vec<String>,
}
fn unavailable<T>(_: T) -> Error {
    Error::Unavailable
}
fn open(path: &Path) -> Result<Dir, Error> {
    Dir::open_ambient_dir(path, cap_std::ambient_authority()).map_err(unavailable)
}
fn current(dir: &Dir) -> Result<Manifest, Error> {
    let mut latest = 0;
    for entry in dir.entries().map_err(unavailable)? {
        let name = entry.map_err(unavailable)?.file_name();
        let name = name.to_str().ok_or(Error::Invalid)?;
        if let Some(n) = name.strip_prefix("manifest-") {
            let number = n.parse::<u64>().map_err(|_| Error::Invalid)?;
            if number == 0 || number.to_string() != n {
                return Err(Error::Invalid);
            }
            latest = latest.max(number);
        }
    }
    if latest == 0 {
        return Err(Error::Unavailable);
    }
    let mut bytes = Vec::new();
    dir.open(format!("manifest-{latest}"))
        .map_err(unavailable)?
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(unavailable)?;
    if bytes.len() > 65536 || bytes.len() < 12 || !bytes.starts_with(b"INDM\x01") {
        return Err(Error::Invalid);
    }
    let (data, crc) = bytes.split_at(bytes.len() - 4);
    if crc32fast::hash(data).to_le_bytes() != crc {
        return Err(Error::Invalid);
    }
    let manifest: Manifest = serde_json::from_slice(&data[5..]).map_err(|_| Error::Invalid)?;
    if manifest.generation != latest || manifest.files.is_empty() || manifest.files.len() > 256 {
        return Err(Error::Invalid);
    }
    let mut seen = std::collections::HashSet::new();
    for name in &manifest.files {
        if !name.starts_with("segment-")
            || name.len() > 64
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            || !seen.insert(name)
        {
            return Err(Error::Invalid);
        }
    }
    Ok(manifest)
}
fn sync_directory(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(unavailable)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn publish(root: &Path, mut manifest: Manifest, segment: &Segment) -> Result<(), Error> {
    if manifest.files.len() >= 256 {
        return Err(Error::Limit);
    }
    manifest.generation = manifest.generation.checked_add(1).ok_or(Error::Limit)?;
    let mut file = Builder::new()
        .prefix("segment-")
        .rand_bytes(20)
        .tempfile_in(root)
        .map_err(unavailable)?;
    segment.write_to(&mut file)?;
    file.as_file().sync_all().map_err(unavailable)?;
    manifest.files.push(
        file.path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Invalid)?
            .to_owned(),
    );
    let mut head = NamedTempFile::new_in(root).map_err(unavailable)?;
    let mut data = b"INDM\x01".to_vec();
    serde_json::to_writer(&mut data, &manifest).map_err(|_| Error::Invalid)?;
    data.extend(crc32fast::hash(&data).to_le_bytes());
    head.write_all(&data).map_err(unavailable)?;
    head.as_file().sync_all().map_err(unavailable)?;
    file.keep().map_err(unavailable)?;
    sync_directory(root)?;
    // Exactly one writer can claim a given successor. A losing writer leaves an unreferenced object.
    head.persist_noclobber(root.join(format!("manifest-{}", manifest.generation)))
        .map_err(unavailable)?;
    sync_directory(root)?;
    emit(&manifest.generation)
}
fn load(dir: &Dir, manifest: &Manifest) -> Result<Segments, Error> {
    let mut db = Segments::default();
    for name in &manifest.files {
        db.append(Segment::read_from(dir.open(name).map_err(unavailable)?)?)?;
    }
    Ok(db)
}
fn write(mode: &str, path: &Path, stdin: impl Read) -> Result<(), Error> {
    let manifest = if mode == "init" {
        Manifest::default()
    } else {
        current(&open(path)?)?
    };
    let delta: Delta = decode(stdin)?;
    if delta
        .expected_generation
        .is_some_and(|g| g != manifest.generation)
    {
        return Err(Error::Cancelled);
    }
    let seg = Segment::build(delta.records, delta.delete)?;
    if mode == "init" {
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(path).map_err(unavailable)?;
    }
    publish(path, manifest, &seg)
}
pub fn execute(mode: &str, path: &Path, stdin: impl Read) -> Result<(), Error> {
    if matches!(mode, "init" | "append") {
        return write(mode, path, stdin);
    }
    let dir = open(path)?;
    let mut manifest = current(&dir)?;

    match mode {
        "check" => {
            let db = load(&dir, &manifest)?;
            emit(
                &serde_json::json!({"generation":manifest.generation,"segments":manifest.files.len(),"live":db.count()?}),
            )
        }
        "recent" => {
            let req: Request = decode(stdin)?;
            let mut page = Vec::new();
            for name in &manifest.files {
                if Segment::might_match(dir.open(name).map_err(unavailable)?, &req)? {
                    page = load(&dir, &manifest)?.recent(&req, |_, _| true, || false)?;
                    break;
                }
            }
            if current(&dir)?.generation != manifest.generation {
                return Err(Error::Cancelled);
            }
            emit(&page)
        }
        "vacuum" => {
            let mut db = load(&dir, &manifest)?;
            db.compact()?;
            manifest.files.clear();
            publish(path, manifest, db.single().ok_or(Error::Cancelled)?)
        }
        _ => Err(Error::Invalid),
    }
}
