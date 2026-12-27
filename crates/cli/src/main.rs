//! Local diagnostics. Requests come from stdin to keep queries out of argv.
#![allow(clippy::multiple_crate_versions)] // cap-std platform compatibility dependencies.
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use indicis::{Batch, Error, Index, Reader, Request};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};
use zeroize::{Zeroize, Zeroizing};

mod db;
mod store;
const MAX: u64 = 64 << 20;
fn read(r: impl Read) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut buf = Zeroizing::new(Vec::new());
    r.take(MAX + 1)
        .read_to_end(&mut buf)
        .map_err(|_| Error::Unavailable)?;
    if buf.len() as u64 > MAX {
        return Err(Error::Limit);
    }
    Ok(buf)
}
fn decode<T: DeserializeOwned>(r: impl Read) -> Result<T, Error> {
    serde_json::from_slice(&read(r)?).map_err(|_| Error::Invalid)
}
fn emit(v: &impl Serialize) -> Result<(), Error> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, v).map_err(|_| Error::Unavailable)?;
    writeln!(out).map_err(|_| Error::Unavailable)
}
fn open(path: &Path) -> Result<Batch, Error> {
    open_bounded(path, &mut (64 << 20))
}

fn open_bounded(path: &Path, remaining: &mut usize) -> Result<Batch, Error> {
    let bytes = read(File::open(path).map_err(|_| Error::Unavailable)?)?;
    let mut decoder = GzDecoder::new(bytes.as_slice());
    let raw = read((&mut decoder).take(*remaining as u64 + 1))?;
    *remaining = remaining.checked_sub(raw.len()).ok_or(Error::Limit)?;
    let batch: Batch = serde_json::from_slice(&raw).map_err(|_| Error::Invalid)?;
    if !decoder.into_inner().is_empty() || !batch.queries.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(batch)
}
fn build(path: &Path, batch: &Batch) -> Result<(), Error> {
    if !batch.queries.is_empty() {
        return Err(Error::Invalid);
    }
    let encoded = Zeroizing::new(serde_json::to_vec(batch).map_err(|_| Error::Invalid)?);
    if encoded.len() as u64 > MAX {
        return Err(Error::Limit);
    }
    let _: Index = index(serde_json::from_slice(&encoded).map_err(|_| Error::Invalid)?)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut staging = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::Unavailable)?;
    let mut gzip = GzEncoder::new(&mut staging, Compression::fast());
    gzip.write_all(&encoded).map_err(|_| Error::Unavailable)?;
    gzip.finish().map_err(|_| Error::Unavailable)?;
    staging
        .as_file()
        .sync_all()
        .map_err(|_| Error::Unavailable)?;
    if staging
        .as_file()
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len()
        > MAX
    {
        return Err(Error::Limit);
    }
    staging
        .persist_noclobber(path)
        .map_err(|_| Error::Unavailable)?;
    Ok(())
}
fn index(batch: Batch) -> Result<Index, Error> {
    if batch.version != 1 {
        return Err(Error::Invalid);
    }
    let mut index = Index::new(batch.weights)?;
    for record in batch.records {
        index.upsert(record)?;
    }
    Ok(index)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    plan: Option<String>,
    text: String,
    limit: usize,
    #[serde(default)]
    fuzzy: bool,
}
impl Drop for Lookup {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

fn query_many(paths: impl Iterator<Item = std::ffi::OsString>, q: &Request) -> Result<(), Error> {
    let mut sources = Vec::new();
    let mut remaining = 64 << 20;
    for name in paths {
        sources.push(index(open_bounded(Path::new(&name), &mut remaining)?)?);
    }
    let views: Vec<_> = sources.iter().collect();
    emit(&Index::search_many(&views, q, |_, _| true)?)
}
fn static_index(
    mode: &str,
    path: &Path,
    mut args: impl Iterator<Item = std::ffi::OsString>,
    stdin: impl Read,
) -> Result<(), Error> {
    let mut options = indicis::PublicationOptions::default();
    let mut passages = false;
    let mut paged = false;
    let mut analyser = None;
    let mut name = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--manifest") if name.is_none() => {
                name = Some(args.next().ok_or(Error::Invalid)?);
            }
            Some("--analyser") if mode == "publish" && analyser.is_none() => {
                analyser = Some(
                    args.next()
                        .and_then(|v| indicis::Analyser::from_static_id(v.to_str()?))
                        .ok_or(Error::Invalid)?,
                );
            }
            Some("--paged") if mode == "publish" => paged = true,
            Some("--passages") if mode == "publish" => passages = true,
            Some("--no-fuzzy") if mode == "publish" => options.fuzzy = false,
            _ => return Err(Error::Invalid),
        }
    }
    if let Some(n) = &name {
        options.manifest = n.to_str().ok_or(Error::Invalid)?;
    }
    if mode == "publish" {
        return db::publish(
            path,
            stdin,
            options,
            analyser.unwrap_or_default(),
            passages,
            paged,
        );
    }
    let dir = cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority())
        .map_err(|_| Error::Unavailable)?;
    let reader = Reader::open_manifest(|p| dir.open(p), options.manifest)?;
    let q: Lookup = decode(stdin)?;
    emit(&reader.search_plan(
        &q.text,
        q.limit,
        q.fuzzy,
        q.plan.as_deref().unwrap_or("default"),
    )?)
}

fn execute() -> Result<(), Error> {
    let mut args = env::args_os().skip(1);
    let Some(operation) = args.next() else {
        help();
        return Ok(());
    };
    let mode = operation.to_str().ok_or(Error::Invalid)?;
    if mode == "capabilities" {
        return emit(&indicis::build_capabilities());
    }
    if matches!(mode, "--version" | "-V") {
        println!("indicis {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if matches!(mode, "--help" | "-h" | "help") {
        help();
        return Ok(());
    }
    dispatch(mode, args)
}

fn dispatch(
    mode: &str,
    mut args: impl ExactSizeIterator<Item = std::ffi::OsString>,
) -> Result<(), Error> {
    let stdin = io::stdin().lock();
    if mode == "query-many" {
        return query_many(args, &decode(stdin)?);
    }
    if mode == "recent-many" {
        return store::many(args.map(std::path::PathBuf::from), &decode(stdin)?);
    }
    if mode == "db" {
        return db::execute(args, stdin);
    }
    if mode == "run" && args.len() == 0 {
        return run(stdin);
    }
    let name = args.next().ok_or(Error::Invalid)?;
    let path = Path::new(&name);
    if matches!(mode, "init" | "append")
        && let Some(flag) = args.next()
    {
        if flag != "--text" || args.len() != 1 {
            return Err(Error::Invalid);
        }
        let id = args
            .next()
            .and_then(|v| v.into_string().ok())
            .ok_or(Error::Invalid)?;
        return store::text(mode, path, id, stdin);
    }
    if mode == "prune" {
        let apply = match args.next() {
            None => false,
            Some(arg) if arg == "--apply" => true,
            _ => return Err(Error::Invalid),
        };
        if args.next().is_some() {
            return Err(Error::Invalid);
        }
        return store::prune(path, apply);
    }
    if mode == "recover" {
        let generation = args
            .next()
            .and_then(|s| s.to_str()?.parse().ok())
            .ok_or(Error::Invalid)?;
        let dest = args.next().ok_or(Error::Invalid)?;
        if args.next().is_some() {
            return Err(Error::Invalid);
        }
        return store::recover(path, generation, Path::new(&dest));
    }
    if mode == "compact" {
        let dest = args.next().ok_or(Error::Invalid)?;
        if args.next().is_some() {
            return Err(Error::Invalid);
        }
        let mut batch = open(path)?;
        let mut keys = std::collections::BTreeSet::new();
        batch.records.reverse();
        batch
            .records
            .retain(|r| keys.insert((r.namespace.clone(), r.id.clone())));
        batch.records.reverse();
        return build(Path::new(&dest), &batch);
    }
    if matches!(mode, "publish" | "colophon") {
        return static_index(mode, path, args, stdin);
    }
    if args.next().is_some() {
        return Err(Error::Invalid);
    }
    match mode {
        "init" | "append" | "recent" | "check" | "vacuum" | "squash" => {
            store::execute(mode, path, stdin)
        }
        "build" => build(path, &decode(stdin)?),
        "explain" => emit(&index(open(path)?)?.explain(&decode(stdin)?)?),
        "query" => {
            let db = index(open(path)?)?;
            emit(&db.search(&decode(stdin)?, |_, _| true)?)
        }
        "inspect" | "verify" => {
            let batch = open(path)?;
            let n = batch.records.len();
            let db = index(batch)?;
            let result = db.search(&Request::literal(""), |_, _| true)?;
            emit(&serde_json::json!({"version":1,"records":n,"live":result.total}))
        }
        _ => Err(Error::Invalid),
    }
}
fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("indicis: {e}. Run indicis --help for usage.");
            ExitCode::FAILURE
        }
    }
}

fn help() {
    println!(
        "Indicis {}     local search diagnostics
Supply JSON through stdin. Snapshots store compressed plaintext.
Use already authorised, screened records. No automatic secrets scan.

  init DIR          Publish a compact timeline from records
  append DIR        Publish an immutable delta of records and delete keys
  init/append DIR --text ID    Read one UTF-8 document from stdin (up to 1 MiB)
  squash DIR        Merge only deltas, preserving the base
  recent-many DIR...  Merge independent paged stores with disjoint keys
  recent DIR        Search a timeline with a literal recent request
  prune DIR [--apply]    Preview or remove superseded generations
  recover DIR GENERATION OUT    Restore an explicit generation to a new directory
  check DIR         Validate the active generation and report counts
  vacuum DIR        Publish a compacted base, retaining prior generations
  run               Search a batch of records and queries
  capabilities      List compiled modules
  build FILE        Write a new version 1 snapshot from a batch
  inspect FILE      Print version, input count and live count
  verify FILE       Check decoding and record validity
  query-many FILE...   Rank independent snapshots with disjoint namespaces
  query FILE        Read a request and print hits with scores
  explain FILE      Print a redacted query plan
  db OP DIR [ARGS]  Ranked store. Run indicis db --help for operations
  db compression DIR   Show the effective codec for the next write
  compact IN OUT    Write the last entry for each namespace and ID
  publish DIR [--analyser ID] [--passages] [--no-fuzzy] [--manifest NAME]    Publish public v1 documents
  publish DIR --paged          Stream one JSON document per line into v4
  colophon DIR [--manifest NAME]    Search v1/v2 with text, limit and optional fuzzy and plan

See docs/usage.md for request examples.",
        env!("CARGO_PKG_VERSION")
    );
}
fn run(stdin: impl Read) -> Result<(), Error> {
    emit(&decode::<Batch>(stdin)?.execute()?)
}
