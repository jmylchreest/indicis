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
    #[serde(default)]
    paged: bool,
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
    generation(dir, latest)
}
fn generation(dir: &Dir, latest: u64) -> Result<Manifest, Error> {
    if latest == 0 {
        return Err(Error::Invalid);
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
fn write_segment(root: &Path, manifest: &mut Manifest, segment: &Segment) -> Result<(), Error> {
    let mut file = Builder::new()
        .prefix("segment-")
        .rand_bytes(20)
        .tempfile_in(root)
        .map_err(unavailable)?;
    if manifest.files.is_empty() {
        segment.write_paged(&mut file)?;
        manifest.paged = true;
    } else {
        segment.write_to(&mut file)?;
    }
    file.as_file().sync_all().map_err(unavailable)?;
    manifest.files.push(
        file.path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Invalid)?
            .to_owned(),
    );
    file.keep().map_err(unavailable)?;
    Ok(())
}
fn publish(root: &Path, mut manifest: Manifest, segments: &[Segment]) -> Result<(), Error> {
    if manifest.files.len() + segments.len() >= 256 && manifest.files.len() > 1 {
        let packed = load(&open(root)?, &manifest, 1)?.rotated(true)?;
        manifest.files.truncate(1);
        if packed.len() + segments.len() >= 256 {
            return Err(Error::Limit);
        }
        for segment in &packed {
            write_segment(root, &mut manifest, segment)?;
        }
    }
    if manifest.files.len() + segments.len() > 256 {
        return Err(Error::Limit);
    }
    manifest.generation = manifest.generation.checked_add(1).ok_or(Error::Limit)?;
    for segment in segments {
        write_segment(root, &mut manifest, segment)?;
    }
    let mut head = NamedTempFile::new_in(root).map_err(unavailable)?;
    let mut data = b"INDM\x01".to_vec();
    serde_json::to_writer(&mut data, &manifest).map_err(|_| Error::Invalid)?;
    data.extend(crc32fast::hash(&data).to_le_bytes());
    head.write_all(&data).map_err(unavailable)?;
    head.as_file().sync_all().map_err(unavailable)?;
    sync_directory(root)?;
    // Exactly one writer can claim a given successor. A losing writer leaves an unreferenced object.
    indicis::install::new_file(head, root.join(format!("manifest-{}", manifest.generation)))
        .map_err(unavailable)?;
    sync_directory(root)?;
    emit(&manifest.generation)
}
fn load(dir: &Dir, manifest: &Manifest, skip: usize) -> Result<Segments, Error> {
    let mut db = Segments::default();
    for (index, name) in manifest.files.iter().enumerate().skip(skip) {
        let file = dir.open(name).map_err(unavailable)?;
        db.append(if index == 0 && manifest.paged {
            Segment::read_paged(file)?
        } else {
            Segment::read_from(file)?
        })?;
    }
    Ok(db)
}
fn write(mode: &str, path: &Path, delta: Delta) -> Result<(), Error> {
    let manifest = if mode == "init" {
        Manifest::default()
    } else {
        current(&open(path)?)?
    };

    if delta
        .expected_generation
        .is_some_and(|g| g != manifest.generation)
    {
        return Err(Error::Cancelled);
    }
    let seg = Segment::rotate(delta.records, delta.delete)?;
    if mode == "init" {
        create(path)?;
    }
    publish(path, manifest, &seg)
}
pub fn execute(mode: &str, path: &Path, stdin: impl Read) -> Result<(), Error> {
    if matches!(mode, "init" | "append") {
        return write(mode, path, decode(stdin)?);
    }
    let dir = open(path)?;
    let mut manifest = current(&dir)?;

    match mode {
        "check" => {
            let db = load(&dir, &manifest, 0)?;
            emit(
                &serde_json::json!({"generation":manifest.generation,"segments":manifest.files.len(),"live":db.count()?}),
            )
        }
        "recent" => {
            let req: Request = decode(stdin)?;
            let mut page = Vec::new();
            for (index, name) in manifest.files.iter().enumerate() {
                let file = dir.open(name).map_err(unavailable)?;
                if manifest.paged && manifest.files.len() == 1 {
                    page =
                        Segments::default().recent_seekable(file, &req, |_, _| true, || false)?;
                    break;
                }
                let possible = if index == 0 && manifest.paged {
                    Segment::paged_might_match(file, &req)?
                } else {
                    Segment::might_match(file, &req)?
                };
                if possible {
                    page = if manifest.paged {
                        load(&dir, &manifest, 1)?.recent_seekable(
                            dir.open(&manifest.files[0]).map_err(unavailable)?,
                            &req,
                            |_, _| true,
                            || false,
                        )?
                    } else {
                        load(&dir, &manifest, 0)?.recent(&req, |_, _| true, || false)?
                    };
                    break;
                }
            }
            if current(&dir)?.generation != manifest.generation {
                return Err(Error::Cancelled);
            }
            emit(&page)
        }
        "squash" => {
            if manifest.files.len() < 3 {
                return emit(&manifest.generation);
            }
            let merged = load(&dir, &manifest, 1)?.rotated(true)?;
            manifest.files.truncate(1);
            publish(path, manifest, &merged)
        }
        "vacuum" => {
            let parts = load(&dir, &manifest, 0)?.rotated(false)?;
            manifest.files.clear();
            publish(path, manifest, &parts)
        }
        _ => Err(Error::Invalid),
    }
}

pub fn text(mode: &str, path: &Path, id: String, stdin: impl Read) -> Result<(), Error> {
    let bytes = crate::read(stdin.take((1 << 20) + 1))?;
    if bytes.len() > 1 << 20 {
        return Err(Error::Limit);
    }
    if bytes.contains(&0) {
        return Err(Error::Invalid);
    }
    let content = std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?;
    let mut r = Record::new("files", id, content);
    r.time = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(unavailable)?
            .as_secs(),
    )
    .map_err(unavailable)?;
    write(
        mode,
        path,
        Delta {
            records: vec![r],
            delete: vec![],
            expected_generation: None,
        },
    )
}

fn create(path: &Path) -> Result<(), Error> {
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(path).map_err(unavailable)?;
    Ok(())
}

pub fn recover(root: &Path, number: u64, dest: &Path) -> Result<(), Error> {
    let dir = open(root)?;
    let parts = load(&dir, &generation(&dir, number)?, 0)?.rotated(false)?;
    create(dest)?;
    publish(dest, Manifest::default(), &parts)
}

pub fn prune(root: &Path, apply: bool) -> Result<(), Error> {
    let dir = open(root)?;
    let active = current(&dir)?;
    // Refuse reclamation if the current generation cannot be fully read.
    load(&dir, &active, 0)?;
    let mut old = Vec::new();
    let mut files = std::collections::BTreeSet::new();
    for entry in dir.entries().map_err(unavailable)? {
        let name = entry.map_err(unavailable)?.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|s| s.strip_prefix("manifest-"))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if number >= active.generation {
            continue;
        }
        let previous = generation(&dir, number)?;
        for file in previous.files {
            if !active.files.contains(&file) {
                files.insert(file);
            }
        }
        old.push(name);
    }
    if apply {
        if current(&dir)?.generation != active.generation {
            return Err(Error::Cancelled);
        }
        for file in &files {
            if let Err(err) = dir.remove_file(file)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(Error::Unavailable);
            }
        }
        for name in &old {
            dir.remove_file(name).map_err(unavailable)?;
        }
        sync_directory(root)?;
    }
    emit(
        &serde_json::json!({"applied":apply,"segments":files.len(),"manifests":old.len(),"generation":active.generation}),
    )
}

pub fn many(paths: impl Iterator<Item = std::path::PathBuf>, q: &Request) -> Result<(), Error> {
    let mut stores = Vec::new();
    let scratch = std::env::temp_dir();
    let mut merge = indicis::RecentMerge::new(q, &scratch)?;
    let mut seen = std::collections::HashSet::new();
    for path in paths {
        let canonical = fs::canonicalize(&path).map_err(unavailable)?;
        if !seen.insert(canonical.clone()) {
            return Err(Error::Invalid);
        }
        let dir = open(&path)?;
        let manifest = current(&dir)?;
        if !manifest.paged {
            return Err(Error::Invalid);
        }
        merge.add(
            &load(&dir, &manifest, 1)?,
            dir.open(&manifest.files[0]).map_err(unavailable)?,
            |_, _| true,
            || false,
        )?;
        stores.push((path, canonical, manifest.generation));
    }
    if stores.is_empty() {
        return Err(Error::Invalid);
    }
    let hits = merge.finish(|| false)?;
    for (path, canonical, generation) in stores {
        if fs::canonicalize(&path).map_err(unavailable)? != canonical
            || current(&open(&path)?)?.generation != generation
        {
            return Err(Error::Cancelled);
        }
    }
    emit(&hits)
}
