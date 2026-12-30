//! Shared synchronous host callbacks for static publications and history.
mod database;
mod ranked;
use indicis::{
    Analyser, CandidateQuery, Document, Error, Key, LoadedReader, PublicationOptions, Reader,
    Record, Segment, Segments, StaticSettings, publish_configured,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

// The host keeps the request alive until return. Only the file fill and permission operations
// writes to Rust memory. All other slices are borrowed for one callback.
type Event = extern "C" fn(usize, usize, *const u8, usize, *mut u8, usize) -> isize;
struct Host {
    id: usize,
    event: Event,
}
impl Host {
    // Empty Rust slices may use address 1. Go stack scanning requires
    // even zero-length pointer arguments to be null or valid addresses.
    fn send(&self, op: usize, name: &str, data: &[u8]) -> isize {
        (self.event)(
            self.id,
            op,
            if name.is_empty() {
                std::ptr::null()
            } else {
                name.as_ptr()
            },
            name.len(),
            if data.is_empty() {
                std::ptr::null_mut()
            } else {
                data.as_ptr().cast_mut()
            },
            data.len(),
        )
    }
    fn reply(&self, value: &impl Serialize) -> Result<(), Error> {
        let data = serde_json::to_vec(value).map_err(|_| Error::Invalid)?;
        if self.send(0, "", &data) == 0 {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }
    fn put(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        if self.send(1, path, bytes) == 0 {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    fn file(&self, name: &str) -> io::Result<io::Cursor<Vec<u8>>> {
        let len = usize::try_from(self.send(2, name, &[])).map_err(|_| io::ErrorKind::NotFound)?;
        if len == 0 || len > 16 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![0; len];
        if (self.event)(
            self.id,
            3,
            if name.is_empty() {
                std::ptr::null()
            } else {
                name.as_ptr()
            },
            name.len(),
            data.as_mut_ptr(),
            len,
        ) != 0
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(io::Cursor::new(data))
    }
}

enum Object {
    Group(Box<indicis::GroupWriter>),
    Ticket(Mutex<Option<indicis::GroupTicket>>),
    Unified(Box<Mutex<Option<indicis::CollectionReader<indicis::FileStore>>>>),
    Paged(Box<Mutex<Option<indicis::PagedReader<indicis::FileStore>>>>),
    Database(Box<Mutex<database::State>>),
    Index(LoadedReader),
    Budgeted(indicis::StaticSnapshot),
    Batch(Arc<Segment>),
    History(Mutex<Segments>),
}
static OBJECTS: Mutex<BTreeMap<u64, Arc<Object>>> = Mutex::new(BTreeMap::new());
fn object(id: u64) -> Result<Arc<Object>, Error> {
    OBJECTS
        .lock()
        .map_err(|_| Error::Unavailable)?
        .get(&id)
        .cloned()
        .ok_or(Error::Invalid)
}
fn batch(id: u64) -> Result<Arc<Segment>, Error> {
    if id == 0 {
        return Ok(Arc::default());
    }
    match &*object(id)? {
        Object::Batch(seg) => Ok(seg.clone()),
        _ => Err(Error::Invalid),
    }
}
fn store(host: &Host, obj: Object) -> Result<(), Error> {
    host.reply(&register(obj)?)
}
fn register(obj: Object) -> Result<u64, Error> {
    let id = super::NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    OBJECTS
        .lock()
        .map_err(|_| Error::Unavailable)?
        .insert(id, Arc::new(obj));
    Ok(id)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    DatabaseV1(database::Action),
    Ranked(ranked::Action),
    Analyse {
        profile: String,
        text: String,
    },
    Publish(Publication),
    PublishPaged(PagedRequest),
    PublishPagedCollection {
        #[serde(flatten)]
        request: PagedRequest,
        collection: indicis::StaticCollection,
        compact: CompactConfig,
    },
    PublishCompact(CompactRequest),
    QueryCompact {
        source: CompactRequest,
        query: String,
        limit: usize,
        plan: String,
    },
    PublishCollection {
        publication: Publication,
        collection: indicis::StaticCollection,
    },
    OpenAuto {
        manifest: String,
        budget: u64,
    },
    OpenPooled {
        manifest: String,
        budget: u64,
        automatic: bool,
        pool: ranked::Pool,
    },
    OpenBudgeted {
        manifest: String,
        budget: u64,
    },
    StaticCache {
        id: u64,
        trim: bool,
    },
    Open {
        manifest: String,
        eager: bool,
        #[serde(default)]
        metadata: bool,
    },
    QueryEqual(QueryEqual),
    #[serde(alias = "query")]
    Search(SearchRequest),
    Routes {
        plan: Option<String>,
        manifest: String,
        query: String,
    },
    Batch {
        records: Vec<(String, String, String)>,
        deleted: Vec<Key>,
    },
    History {
        ids: Vec<u64>,
    },
    Append {
        id: u64,
        delta: u64,
    },
    Update {
        id: u64,
        delta: Option<u64>,
    },
    Scan {
        generation: u64,
        id: u64,
        text: String,
        subsequence: bool,
    },
    Drop {
        id: u64,
    },
}

#[derive(Deserialize)]
struct CompactConfig {
    #[serde(default)]
    bm25f: std::collections::BTreeSet<String>,
    #[serde(flatten)]
    options: indicis::CompactOptions,
}

#[derive(Deserialize)]
struct CompactRequest {
    publication: Publication,
    collection: indicis::StaticCollection,
    compact: CompactConfig,
}

impl CompactRequest {
    fn publish(self, put: impl FnMut(&str, &[u8]) -> Result<(), Error>) -> Result<(), Error> {
        publish(
            self.publication,
            Some(&self.collection),
            Some(&self.compact),
            put,
        )
    }

    fn query(self, host: &Host, query: &str, limit: usize, plan: &str) -> Result<(), Error> {
        // Keep the publication local to this request. The reader borrows its
        // objects, so no host callbacks or persistent handles are needed.
        let manifest = self.publication.manifest.clone();
        let mut files = BTreeMap::new();
        self.publish(|path, bytes| {
            // The Go result card is self-contained. Browser-only passage
            // objects still undergo publication checks but never need retaining.
            if !path.starts_with("passage/") {
                files.insert(path.to_owned(), bytes.to_vec());
            }
            Ok(())
        })?;
        let reader = Reader::open_manifest(
            |path| {
                files
                    .get(path)
                    .map(Vec::as_slice)
                    .ok_or_else(|| io::ErrorKind::NotFound.into())
            },
            &manifest,
        )?;
        host.reply(&reader.query(query, limit, plan)?)
    }
}

#[derive(Deserialize)]
struct Publication {
    docs: Vec<Document>,
    manifest: String,
    profile: String,
    fuzzy: bool,
    passages: bool,
    allow_large: bool,
    k1: f64,
    b: f64,
    tokens: Option<BTreeMap<String, Vec<String>>>,
}

fn publish(
    settings: Publication,
    collection: Option<&indicis::StaticCollection>,
    compact: Option<&CompactConfig>,
    put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let Publication {
        docs,
        manifest,
        profile: name,
        fuzzy,
        passages,
        allow_large,
        k1,
        b,
        tokens,
    } = settings;
    let options = PublicationOptions {
        manifest: &manifest,
        fuzzy,
    };
    let settings = StaticSettings {
        k1,
        b,
        allow_large,
        tokens: tokens.unwrap_or_default(),
    };
    let analyser = profile(&name)?;
    if let (Some(spec), Some(config)) = (collection, compact) {
        return config.options.publish_with_bm25f(
            &docs,
            options,
            analyser,
            &settings,
            spec,
            &config.bm25f,
            put,
        );
    }
    if let Some(spec) = collection {
        indicis::publish_collection(&docs, options, analyser, passages, &settings, spec, put)
    } else {
        publish_configured(&docs, options, analyser, passages, &settings, put)
    }
}

// Export only execution identifiers. Text and visibility stay in Rust.
// A key has two little-endian u16 lengths. A zero namespace starts a group.
fn export_keys<'a>(
    host: &Host,
    groups: impl Iterator<Item = impl Iterator<Item = (&'a str, &'a str)>>,
) -> Result<(), Error> {
    let mut packed = Vec::new();
    for group in groups {
        packed.extend_from_slice(&[0, 0]);
        for key in group {
            for field in <[&str; 2]>::from(key) {
                let n = u16::try_from(field.len()).map_err(|_| Error::Limit)?;
                packed.extend_from_slice(&n.to_le_bytes());
                packed.extend_from_slice(field.as_bytes());
            }
            if packed.len() >= 65536 {
                if host.send(6, "", &packed) != 0 {
                    return Err(Error::Unavailable);
                }
                packed.clear();
            }
        }
    }
    if !packed.is_empty() && host.send(6, "", &packed) != 0 {
        return Err(Error::Unavailable);
    }
    Ok(())
}

fn scan(host: &Host, id: u64, generation: u64, text: &str, subsequence: bool) -> Result<(), Error> {
    let obj = object(id)?;
    let Object::History(history) = &*obj else {
        return Err(Error::Invalid);
    };
    // Callbacks may append or recursively search. Never hold a lock across them.
    let view = history.lock().map_err(|_| Error::Unavailable)?.clone();
    let query = if subsequence {
        CandidateQuery::Subsequence(text)
    } else {
        CandidateQuery::Prefix(text)
    };
    if view.generation() != generation {
        return Err(Error::Cancelled);
    }
    view.candidate_batches(
        query,
        |flags| {
            (host.event)(
                host.id,
                4,
                std::ptr::null(),
                0,
                flags.as_mut_ptr(),
                flags.len(),
            ) > 0
        },
        |flags| host.send(5, "", flags) > 0,
    )
}

fn profile(name: &str) -> Result<Analyser, Error> {
    Analyser::from_static_id(name).ok_or(Error::Invalid)
}

fn append(host: &Host, id: u64, delta: u64) -> Result<(), Error> {
    #[derive(Serialize)]
    struct Appended {
        generation: u64,
        hidden: Vec<usize>,
    }
    let obj = object(id)?;
    let Object::History(history) = &*obj else {
        return Err(Error::Invalid);
    };
    let segment = batch(delta)?;
    let mut view = history.lock().map_err(|_| Error::Unavailable)?;
    let hidden = view.append_projected(segment)?;
    let snapshot = view.clone();
    drop(view);
    export_keys(host, snapshot.latest_execution_groups())?;
    host.reply(&Appended {
        generation: snapshot.generation(),
        hidden,
    })
}

fn open_static(host: &Host, manifest: &str, eager: bool, metadata: bool) -> Result<(), Error> {
    let reader = Reader::open_manifest(|path| host.file(path), manifest)?;
    let count = reader.document_count();
    let id = if eager {
        register(Object::Index(reader.into_eager()?))?
    } else {
        0
    };
    if metadata {
        host.reply(&serde_json::json!({"id":id,"count":count}))
    } else {
        host.reply(&id)
    }
}

#[derive(Deserialize)]
struct SearchRequest {
    plan: Option<String>,
    id: u64,
    manifest: String,
    query: String,
    limit: usize,
    terms: Option<Vec<String>>,
}

impl SearchRequest {
    fn run(&self, host: &Host) -> Result<(), Error> {
        search_static(
            host,
            self.id,
            &self.manifest,
            &self.query,
            self.limit,
            self.plan.as_deref().unwrap_or("default"),
            SearchInput::Terms(self.terms.as_deref()),
        )
    }
}

#[derive(Deserialize)]
struct QueryEqual {
    id: u64,
    manifest: String,
    query: String,
    limit: usize,
    plan: String,
    equality: BTreeMap<String, String>,
}

impl QueryEqual {
    fn run(&self, host: &Host) -> Result<(), Error> {
        search_static(
            host,
            self.id,
            &self.manifest,
            &self.query,
            self.limit,
            &self.plan,
            SearchInput::Equal(&self.equality),
        )
    }
}

enum SearchInput<'a> {
    Terms(Option<&'a [String]>),
    Equal(&'a BTreeMap<String, String>),
}

fn search_static(
    host: &Host,
    id: u64,
    manifest: &str,
    query: &str,
    limit: usize,
    plan: &str,
    input: SearchInput<'_>,
) -> Result<(), Error> {
    if id == 0 {
        let reader = Reader::open_manifest(|path| host.file(path), manifest)?;
        return host.reply(&match input {
            SearchInput::Equal(equal) => reader.query_equal(query, limit, plan, equal)?,
            SearchInput::Terms(_) => reader.query(query, limit, plan)?,
        });
    }
    let obj = object(id)?;
    let hits = match (&*obj, input) {
        (Object::Budgeted(snapshot), SearchInput::Equal(equal)) => snapshot
            .reader(|path| host.file(path))
            .query_equal(query, limit, plan, equal)?,
        (Object::Budgeted(snapshot), SearchInput::Terms(None)) => snapshot
            .reader(|path| host.file(path))
            .query(query, limit, plan)?,
        (Object::Index(index), SearchInput::Equal(equal)) => {
            index.query_equal(query, limit, plan, equal)?
        }
        (Object::Index(index), SearchInput::Terms(Some(terms))) if plan == "default" => {
            index.search_terms(terms.iter().map(String::as_str), limit, true)?
        }
        (Object::Index(index), SearchInput::Terms(None)) => index.query(query, limit, plan)?,
        _ => return Err(Error::Invalid),
    };
    host.reply(&hits)
}

fn open_cached(
    host: &Host,
    manifest: &str,
    budget: u64,
    automatic: bool,
    pool: Option<ranked::Pool>,
) -> Result<(), Error> {
    let get = |path: &str| host.file(path);
    let shared = pool.map(ranked::Pool::resolve).transpose()?;
    let snapshot = indicis::StaticSnapshot::open_with(
        get,
        manifest,
        indicis::StaticCacheOptions {
            limit: budget,
            automatic,
            shared,
        },
    )?;
    let count = snapshot.reader(get).document_count();
    let id = register(Object::Budgeted(snapshot))?;
    host.reply(&serde_json::json!({"id":id,"count":count}))
}

fn static_cache(host: &Host, id: u64, trim: bool) -> Result<(), Error> {
    let obj = object(id)?;
    let Object::Budgeted(snapshot) = &*obj else {
        return Err(Error::Invalid);
    };
    if trim {
        snapshot.trim();
    }
    host.reply(&snapshot.stats())
}

fn decode_request(input: &[u8]) -> Result<Request, Error> {
    let (blobs, metadata) = Record::split_frame(input)?;
    let mut request = serde_json::from_slice(metadata).map_err(|_| Error::Invalid)?;
    if !blobs.is_empty() {
        let Request::DatabaseV1(action) = &mut request else {
            return Err(Error::Invalid);
        };
        Record::attach_blobs(blobs, action.records_mut()?)?;
    }
    Ok(request)
}

fn run(host: &Host, request: Request) -> Result<(), Error> {
    let put = |path: &str, bytes: &[u8]| host.put(path, bytes);
    let open = |name: &str| Reader::open_manifest(|path| host.file(path), name);
    match request {
        Request::Ranked(action) => ranked::run(host, action),
        Request::DatabaseV1(action) => database::run(host, action),
        Request::Analyse { profile, text } => analyse(host, &profile, &text),
        Request::PublishPaged(p) => p.publish(host, None),
        Request::PublishPagedCollection {
            request,
            collection,
            compact,
        } => request.publish(host, Some((&collection, &compact))),
        Request::Publish(settings) => publish(settings, None, None, put),
        Request::PublishCompact(req) => req.publish(put),
        Request::QueryCompact {
            source,
            query,
            limit,
            plan,
        } => source.query(host, &query, limit, &plan),
        Request::PublishCollection {
            publication,
            collection,
        } => publish(publication, Some(&collection), None, put),
        Request::OpenBudgeted { manifest, budget } => {
            open_cached(host, &manifest, budget, false, None)
        }
        Request::OpenAuto { manifest, budget } => open_cached(host, &manifest, budget, true, None),
        Request::OpenPooled {
            manifest,
            budget,
            automatic,
            pool,
        } => open_cached(host, &manifest, budget, automatic, Some(pool)),
        Request::StaticCache { id, trim } => static_cache(host, id, trim),
        Request::Open {
            manifest,
            eager,
            metadata,
        } => open_static(host, &manifest, eager, metadata),
        Request::Routes {
            manifest,
            query,
            plan,
        } => host.reply(
            &open(&manifest)?
                .posting_files_for_plan(&query, plan.as_deref().unwrap_or("default"))?,
        ),
        Request::Search(req) => req.run(host),
        Request::QueryEqual(req) => req.run(host),
        Request::Batch { records, deleted } => {
            let rows = records
                .into_iter()
                .map(|(ns, id, text)| Record::new(ns, id, text));
            store(
                host,
                Object::Batch(Arc::new(Segment::build(rows, deleted)?)),
            )
        }
        Request::History { ids } => {
            let batches = ids.into_iter().map(batch).collect::<Result<Vec<_>, _>>()?;
            let view = Segments::from_disjoint_shared(batches)?;
            export_keys(host, view.execution_groups())?;
            store(host, Object::History(Mutex::new(view)))
        }
        Request::Append { id, delta } => append(host, id, delta),
        Request::Update { id, delta } => {
            let obj = object(id)?;
            let Object::History(history) = &*obj else {
                return Err(Error::Invalid);
            };
            let mut view = history.lock().map_err(|_| Error::Unavailable)?;
            if let Some(seg) = delta {
                view.append_shared(batch(seg)?)?;
            } else {
                view.compact()?;
            }
            let generation = view.generation();
            let snapshot = view.clone();
            drop(view);
            export_keys(host, snapshot.execution_groups())?;
            host.reply(&generation)
        }
        Request::Scan {
            generation,
            id,
            text,
            subsequence,
        } => scan(host, id, generation, &text, subsequence),
        Request::Drop { id } => {
            let old = OBJECTS.lock().map_err(|_| Error::Unavailable)?.remove(&id);
            drop(old);
            Ok(())
        }
    }
}

/// Invoke a static or history operation. Callbacks must return normally and
/// never retain borrowed buffers. A nonzero status invalidates the response.
// SAFETY: unique versioned symbol, matched by go/internal/native. No host
// pointer is dereferenced by Rust or retained beyond a synchronous call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn indicis_call_v1(
    id: usize,
    len: usize,
    read: extern "C" fn(usize, *mut u8, usize),
    event: Event,
) -> i32 {
    if len > 512 << 20 {
        return 3;
    }
    if len == 0 {
        return 1;
    }
    std::panic::catch_unwind(|| {
        let mut input = Zeroizing::new(vec![0; len]);
        read(id, input.as_mut_ptr(), len);
        let request = match decode_request(&input) {
            Ok(request) => request,
            Err(e) => return super::status(e),
        };
        drop(input);
        match run(&Host { id, event }, request) {
            Ok(()) => 0,
            Err(e) => super::status(e),
        }
    })
    .unwrap_or(4)
}

fn analyse(host: &Host, name: &str, text: &str) -> Result<(), Error> {
    let tokens = profile(name)?.tokens(text);
    host.reply(&tokens.iter().map(|t| &t.term).collect::<Vec<_>>())
}

#[derive(Deserialize)]
struct PagedRequest {
    publication: Publication,
    scratch: String,
}

fn documents<T: serde::de::DeserializeOwned>(
    host: &Host,
) -> impl Iterator<Item = Result<T, Error>> {
    std::iter::from_fn(move || {
        host.file("document")
            .map_err(|_| Error::Unavailable)
            .and_then(|bytes| {
                serde_json::from_slice::<Option<T>>(&bytes.into_inner()).map_err(|_| Error::Invalid)
            })
            .transpose()
    })
}

impl PagedRequest {
    fn publish(
        &self,
        host: &Host,
        collection: Option<(&indicis::StaticCollection, &CompactConfig)>,
    ) -> Result<(), Error> {
        let p = &self.publication;
        let options = PublicationOptions {
            manifest: &p.manifest,
            fuzzy: p.fuzzy,
        };
        let analyser = profile(&p.profile)?;
        let settings = StaticSettings {
            k1: p.k1,
            b: p.b,
            allow_large: p.allow_large,
            ..StaticSettings::default()
        };
        let scratch = std::path::Path::new(&self.scratch);
        let put = |path: &str, bytes: &[u8]| host.put(path, bytes);
        if let Some((spec, config)) = collection {
            return config.options.publish_paged_with_bm25f(
                documents(host),
                options,
                analyser,
                &settings,
                spec,
                scratch,
                &config.bm25f,
                put,
            );
        }
        indicis::publish_paged(
            documents(host),
            options,
            analyser,
            p.passages,
            &settings,
            scratch,
            put,
        )
    }
}
