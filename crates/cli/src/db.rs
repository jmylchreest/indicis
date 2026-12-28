//! Local ranked store commands.
use super::{Batch, Error, Path, decode, emit, open};
use indicis::{Database, FileStore, Options, Request};
use std::{
    ffi::OsString,
    io::{BufRead, Read},
};
use zeroize::{Zeroize, Zeroizing};

pub fn fresh(path: &Path) -> Result<(), Error> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path).map_err(|_| Error::Unavailable)
}
fn number<T: std::str::FromStr>(arg: &OsString) -> Result<T, Error> {
    arg.to_str()
        .and_then(|s| s.parse().ok())
        .ok_or(Error::Invalid)
}
fn shell(
    mut search: impl FnMut(&Request) -> Result<indicis::Results, Error>,
    mut input: impl BufRead,
) -> Result<(), Error> {
    let mut line = Zeroizing::new(Vec::new());
    loop {
        line.zeroize();
        let n = (&mut input)
            .take((1 << 20) + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| Error::Unavailable)?;
        if n == 0 {
            return Ok(());
        }
        if n > 1 << 20 {
            return Err(Error::Limit);
        }
        match decode::<Request>(&line[..]).and_then(|q| search(&q)) {
            Ok(results) => emit(&results)?,
            Err(e) => emit(&serde_json::json!({"error":format!("{e:?}")}))?,
        }
    }
}

fn help() {
    println!(
        "indicis db OP DIR [ARGS]
Reads JSON from stdin and stores unencrypted data. Use a fresh directory for create or import.

  create DIR                  Read a batch of records
  import DIR [FILE]           Read a snapshot file or a batch from stdin
  import-stream DIR SCRATCH [LEAF_ROWS]   Read weights, rows and null as separate JSON lines
  query-paged DIR WORKSPACE   Read queries by line with a workspace in bytes
  query DIR [GENERATION]      Rank records and return hits
  recent DIR                  Return the newest matching keys
  batch DIR                   Read an array of queries
  explain DIR                 Show the query plan
  shell DIR                   Read one query per line
  resident DIR                Keep the index in memory until stdin closes
  compression DIR             Show the codec for the next write
  snapshots DIR               List committed generations
  verify DIR                  Check the current generation
  export DIR                  Write the live records to stdout
  create-overlay DIR N DIGEST DEST  Fork a trusted snapshot into an empty private directory
  sync-snapshot DIR N DIGEST DEST  Install an authenticated generation in portable packs
  export-snapshot DIR N DEST  Copy generation N into an existing private directory
  snapshot-capabilities       List supported snapshot requirements
  describe-snapshot DIR N COLLECTION [FILE]  Describe a retained snapshot and optionally create its inventory
  verify-contract DIR         Check a trusted contract from stdin
  verify-snapshot DIR N       Check the stored objects and report the root digest
  commit-ranges DIR EXPECTED  Apply edits and opt into version 4 routing pages
  commit DIR EXPECTED         Apply a batch of changes
  locate DIR                  Resolve the JSON key on stdin to a partition
  stage-replica DIR DEST      Stage primary partitions from a JSON transfer plan
  placed-page MAP             Search with a trusted placement JSON file
  ranked-batch DIR            Read a ranked batch page request on stdin
  partition-page DIR          Read a partition request on stdin
  summaries DIR EXPECTED BOOL Enable or disable root summaries
  routing DIR                 Show current partition IDs and counts
  split DIR EXPECTED LEAF     Split one leaf and enable adaptive routing
  merge DIR EXPECTED PARENT   Merge two leaf siblings
  weighted-pages DIR EXPECTED BUCKETS  Publish IMFP3 weighted postings
  compact DIR EXPECTED        Rewrite live records
  rollback DIR EXPECTED N     Restore generation N
  recover DIR EXPECTED N      Recover from a damaged head using generation N
  gc DIR EXPECTED KEEP [--apply]  Preview or remove retired objects

EXPECTED is the current generation number. See docs/embedded.md for examples."
    );
}

fn stream(
    path: &Path,
    scratch: &Path,
    target: Option<usize>,
    mut input: impl BufRead,
) -> Result<(), Error> {
    let mut line = Zeroizing::new(Vec::new());
    let mut read = || {
        line.zeroize();
        let n = (&mut input)
            .take((16 << 20) + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| Error::Unavailable)?;
        if n > 16 << 20 {
            return Err(Error::Limit);
        }
        Ok(std::mem::take(&mut line))
    };
    let weights = decode(&read()?[..])?;
    let rows = std::iter::from_fn(move || {
        match read().and_then(|data| decode::<Option<indicis::Record>>(&data[..])) {
            Ok(None) => match read() {
                Ok(v) if v.is_empty() => None,
                Err(e) => Some(Err(e)),
                _ => Some(Err(Error::Invalid)),
            },
            Ok(Some(r)) => Some(Ok(r)),
            Err(e) => Some(Err(e)),
        }
    });
    fresh(path)?;
    let generation = match target {
        Some(n) => indicis::import_stream_with_leaf_rows(path, weights, rows, scratch, n, || false),
        None => indicis::import_stream(path, weights, rows, scratch, || false),
    }?;
    emit(&generation)
}

fn paged(path: &Path, workspace: &OsString, input: impl BufRead) -> Result<(), Error> {
    let mut reader = indicis::PagedReader::open(
        FileStore::open_readonly(path)?,
        indicis::PageOptions {
            cache: 0,
            workspace: number(workspace)?,
            shared: None,
        },
    )?;
    shell(|q| reader.search_until(q, |_, _| true, || false), input)
}

fn initialise(
    op: &str,
    path: &Path,
    args: &[OsString],
    options: Options,
    input: impl BufRead,
) -> Result<(), Error> {
    let batch: Batch = match (op, args) {
        ("import", [file]) => open(Path::new(file))?,
        (_, []) => decode(input)?,
        _ => return Err(Error::Invalid),
    };
    if batch.version != 1 || !batch.queries.is_empty() {
        return Err(Error::Invalid);
    }
    fresh(path)?;
    emit(
        &Database::import(
            FileStore::open(path)?,
            batch.weights,
            options,
            batch.records,
        )?
        .generation(),
    )
}

pub fn execute(mut args: impl Iterator<Item = OsString>, input: impl BufRead) -> Result<(), Error> {
    let op = args.next().unwrap_or_default();
    if op.is_empty() || op == "--help" || op == "-h" {
        help();
        return Ok(());
    }
    if op == "snapshot-capabilities" {
        if args.next().is_some() {
            return Err(Error::Invalid);
        }
        return emit(&indicis::snapshot_capabilities());
    }
    let dir = args.next().ok_or(Error::Invalid)?;
    let path = Path::new(&dir);
    let op = op.to_str().ok_or(Error::Invalid)?;
    let args = args.collect::<Vec<_>>();
    if matches!(
        op,
        "stage-replica" | "placed-page" | "partition-page" | "ranked-batch"
    ) {
        return partitions(op, path, &args, input);
    }
    if snapshot_command(op) {
        return snapshot(op, path, &args, input);
    }
    match (op, args.as_slice()) {
        ("import-stream", [scratch]) => return stream(path, Path::new(scratch), None, input),
        ("import-stream", [scratch, n]) => {
            return stream(path, Path::new(scratch), Some(number(n)?), input);
        }
        ("query-paged", [workspace]) => return paged(path, workspace, input),
        _ => (),
    }
    let options = storage_options()?;
    if op == "import" || op == "create" {
        return initialise(op, path, &args, options, input);
    }
    if let ("recover", [head, target]) = (op, args.as_slice()) {
        return emit(
            &Database::recover(
                FileStore::open(path)?,
                options,
                number(head)?,
                number(target)?,
            )?
            .generation(),
        );
    }
    let mut db = Database::open(FileStore::open(path)?, options)?;
    match (op, args.as_slice()) {
        ("recent", []) => emit(&db.recent(&decode(input)?, |_, _| true, || false)?),
        ("query", []) => emit(&db.search_all(&decode(input)?)?),
        ("query", [n]) => emit(&db.search_at(number(n)?, &decode(input)?, |_, _| true)?),
        ("batch", []) => emit(&db.search_batch(&decode::<Vec<Request>>(input)?, |_, _| true)?),
        ("explain", []) => emit(&db.explain(&decode(input)?)?),
        ("shell", []) => shell(|q| db.search_all(q), input),
        ("resident", []) => {
            let index = db.resident(|_, _| true)?;
            shell(|q| index.search(q), input)
        }
        ("compression", []) => compression(db.compression()),
        ("snapshots", []) => emit(&db.snapshots()?),
        ("verify", []) => {
            emit(&serde_json::json!({"generation":db.generation(),"live":db.verify()?}))
        }
        ("commit", [n]) => emit(&db.commit(number(n)?, decode(input)?)?),
        ("locate", []) => emit(&db.locate(&decode(input)?)),
        ("summaries", [head, enabled]) => {
            emit(&db.partition_summaries(number(head)?, number(enabled)?)?)
        }
        ("routing", []) => emit(&db.routing()),
        ("split", [n, id]) => emit(&db.split_partition(number(n)?, number(id)?)?),
        ("merge", [n, id]) => emit(&db.merge_partition(number(n)?, number(id)?)?),
        ("weighted-pages", [n, b]) => emit(&db.publish_weighted_pages(number(n)?, number(b)?)?),
        ("compact", [n]) => emit(&db.compact(number(n)?)?),
        ("rollback", [n, target]) => emit(&db.rollback(number(n)?, number(target)?)?),
        ("gc", [n, keep]) => emit(&db.collect(number(n)?, number(keep)?, false)?),
        ("gc", [n, keep, flag]) if flag == "--apply" => {
            emit(&db.collect(number(n)?, number(keep)?, true)?)
        }
        ("export", []) => {
            let (weights, records) = db.export()?;
            emit(&Batch {
                version: 1,
                weights,
                records,
                queries: Vec::new(),
            })
        }
        _ => Err(Error::Invalid),
    }
}

pub fn publish(
    path: &Path,
    input: impl Read,
    options: indicis::PublicationOptions<'_>,
    analyser: indicis::Analyser,
    passages: bool,
    paged: bool,
) -> Result<(), Error> {
    options.validate()?;
    let mut input = input;
    let docs: Vec<indicis::Document> = if paged {
        Vec::new()
    } else {
        decode(&mut input)?
    };
    fresh(path)?;
    for name in ["index", "fragment", "trigram"] {
        fresh(&path.join(name))?;
    }
    if passages {
        fresh(&path.join("passage"))?;
    }
    let put = |name: &str, data: &[u8]| {
        use std::io::Write;
        let target = path.join(name);
        if paged && name != options.manifest && target.exists() {
            return if std::fs::read(target).map_err(|_| Error::Unavailable)? == data {
                Ok(())
            } else {
                Err(Error::Invalid)
            };
        }
        let mut file = tempfile::NamedTempFile::new_in(path).map_err(|_| Error::Unavailable)?;
        file.write_all(data).map_err(|_| Error::Unavailable)?;
        indicis::install::new_file(file, target).map_err(|_| Error::Unavailable)?;
        Ok(())
    };
    if paged {
        let mut reader = std::io::BufReader::new(input);
        let docs = std::iter::from_fn(|| {
            let mut bytes = Vec::new();
            match (&mut reader)
                .take((16 << 20) + 1)
                .read_until(b'\n', &mut bytes)
            {
                Ok(0) => None,
                Ok(n) if n > 16 << 20 => Some(Err(Error::Limit)),
                Ok(_) => Some(serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)),
                Err(_) => Some(Err(Error::Unavailable)),
            }
        });
        let scratch = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
        return indicis::publish_paged(
            docs,
            options,
            analyser,
            passages,
            &indicis::StaticSettings::default(),
            scratch.path(),
            put,
        );
    }
    indicis::publish_static(&docs, options, analyser, passages, put)
}

fn storage_options() -> Result<Options, Error> {
    let options = std::env::var_os("INDICIS_OPTIONS")
        .map(|s| decode(s.to_str().ok_or(Error::Invalid)?.as_bytes()))
        .transpose()?
        .unwrap_or_else(Options::default);
    options.validate()?;
    Ok(options)
}

fn compression(level: u32) -> Result<(), Error> {
    let codec = match level {
        Options::LZ4 => "lz4",
        Options::ZSTD => "zstd",
        0 => "raw",
        _ => "gzip",
    };
    emit(&serde_json::json!({"codec":codec,"compression":level}))
}

fn snapshot_command(op: &str) -> bool {
    matches!(
        op,
        "commit-ranges"
            | "create-overlay"
            | "sync-snapshot"
            | "export-snapshot"
            | "verify-snapshot"
            | "describe-snapshot"
            | "verify-contract"
    )
}

fn snapshot(op: &str, path: &Path, args: &[OsString], input: impl BufRead) -> Result<(), Error> {
    match (op, args) {
        ("commit-ranges", [n]) => emit(&indicis::commit_ranges(
            path,
            number(n)?,
            decode(input)?,
            || false,
        )?),
        ("describe-snapshot", [n, collection, rest @ ..]) if rest.len() <= 1 => {
            emit(&indicis::describe_snapshot(
                path,
                number(n)?,
                collection.to_str().ok_or(Error::Invalid)?,
                rest.first().map(Path::new),
                || false,
            )?)
        }
        ("verify-contract", []) => {
            let contract = decode(input)?;
            indicis::verify_contract(path, &contract, || false)?;
            emit(&contract)
        }
        ("create-overlay", [n, digest, dest]) => emit(&indicis::create_overlay(
            path,
            dest,
            number(n)?,
            digest.to_str().ok_or(Error::Invalid)?,
            || false,
        )?),
        ("sync-snapshot", [n, digest, dest]) => emit(&indicis::sync_snapshot(
            path,
            dest,
            number(n)?,
            digest.to_str().ok_or(Error::Invalid)?,
            || false,
        )?),
        ("export-snapshot", [n, dest]) => {
            emit(&indicis::export_snapshot(path, dest, number(n)?, || false)?)
        }
        ("verify-snapshot", [n]) => emit(&indicis::verify_snapshot(path, number(n)?, || false)?),
        _ => Err(Error::Invalid),
    }
}

fn partitions(op: &str, path: &Path, args: &[OsString], input: impl BufRead) -> Result<(), Error> {
    if op == "stage-replica"
        && let [dest] = args
    {
        return emit(&indicis::stage_replica(
            path,
            dest,
            &decode(input)?,
            || false,
        )?);
    }
    if op == "placed-page" && args.is_empty() {
        return emit(&indicis::search_placed(
            &decode(std::fs::File::open(path).map_err(|_| Error::Unavailable)?)?,
            &decode(input)?,
            |_, _| true,
            || false,
        )?);
    }
    if op == "ranked-batch" && args.is_empty() {
        return emit(&indicis::search_ranked_batch(
            &FileStore::open_readonly(path)?,
            decode(input)?,
            |_, _| true,
            || false,
        )?);
    }
    if op == "partition-page" && args.is_empty() {
        return emit(&indicis::search_partitions(
            &FileStore::open_readonly(path)?,
            &decode(input)?,
            |_, _| true,
            || false,
        )?);
    }
    Err(Error::Invalid)
}
