//! Host adapters exercised through the public API.
#![cfg(feature = "providers")]
use indicis::{
    Analyser, Database, Error, FileStore, Hit, Index, Metric, Options, RankedCodec, Record,
    Request, Span, Weights, providers::*,
};

struct Lines;
impl Extractor<&str> for Lines {
    fn extract(
        &self,
        input: &str,
        mut emit: impl FnMut(Record) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for (i, line) in input.lines().enumerate() {
            emit(Record::new("docs", i.to_string(), line))?;
        }
        Ok(())
    }
}
struct Model;
impl EmbeddingProvider for Model {
    fn embed(&self, t: &str) -> Result<Vec<f32>, Error> {
        Ok(vec![1., f32::from(t.contains("blue"))])
    }
}
struct PreferSecond;
impl Reranker for PreferSecond {
    fn scores(&self, hits: &[Hit]) -> Result<Vec<f64>, Error> {
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.id != "2"));
        Ok(hits.iter().map(|h| f64::from(h.id == "1")).collect())
    }
}
struct Cards;
impl PayloadResolver for Cards {
    type Payload = serde_json::Value;
    fn resolve(&self, generation: u64, hits: &[Hit]) -> Result<Vec<Option<Self::Payload>>, Error> {
        assert_eq!(generation, 2);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "1");
        Ok(vec![Some(serde_json::json!({"image":"blue.webp"}))])
    }
}
#[test]
fn staged_search_and_late_resolution() -> Result<(), Error> {
    let terms = Terms {
        field: "words-v1".into(),
        analyser: Analyser::Simple,
    };
    let model = Embeddings {
        field: "model-v1".into(),
        dimensions: 2,
        provider: Model,
    };
    let changes = stage(&Lines, "red Fox\nblue fox\nprivate fox\nfoxtrot", 4, |r| {
        terms.index(r)?;
        model.index(r)
    })?;
    let root = tempfile::tempdir().expect("private");
    let mut db = Database::create(
        Objects::new(FileStore::open(root.path())?),
        Weights::default(),
        Options::default(),
    )?;
    db.commit(1, changes)?;
    let mut q = terms.parse("FOX")?;
    q.vector = Some(model.query("blue", Metric::Dot)?);
    let mut results = db.search(&q, |_, id| id != "2")?;
    assert_eq!(results.total, 2);
    results.rerank(&PreferSecond, 1)?;
    let payloads = results.resolve(&Cards)?;
    assert_eq!(payloads[0].as_ref().expect("card")["image"], "blue.webp");
    Ok(())
}
#[test]
fn extraction_limits_and_unicode() -> Result<(), Error> {
    let plain = PlainText {
        namespace: "test",
        id: "1",
    };
    assert!(stage(&plain, &[255][..], 1, |_| Ok(())).is_err());
    assert!(matches!(
        stage(&Lines, "first\nsecond", 1, |_| Ok(())),
        Err(Error::Limit)
    ));
    assert!(matches!(
        stage(&Lines, "first\nsecond", 2, |r| if r.id == "1" {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }),
        Err(Error::Cancelled)
    ));
    let q = Syntax.parse("\"red fox\"")?;
    assert!(q.syntax);
    let mut index = Index::default();
    index.upsert(Record::new("a", "b", "😀βλ文"))?;
    let mut q = Request::literal("λ");
    q.highlight = true;
    let results = index.search(&q, |_, _| true)?;
    let s = snippet(&Window(3), "text", "😀βλ文", &results.hits[0].spans)?.expect("window");
    assert_eq!(s.text, "βλ文");
    assert_eq!(s.start, 4);
    let bad = Span {
        field: "text".into(),
        start: 1,
        end: 2,
    };
    assert!(snippet(&Window(3), "text", "😀", &[bad]).is_err());
    Ok(())
}
struct Reverse;
impl Codec for Reverse {
    fn id(&self) -> u32 {
        0x8000_0001
    }
    fn pack(&self, mut bytes: Buffer) -> Result<Buffer, Error> {
        bytes.reverse();
        Ok(bytes)
    }
    fn unpack(&self, bytes: &[u8], len: usize) -> Result<Buffer, Error> {
        if bytes.len() != len {
            return Err(Error::Invalid);
        }
        Ok(Buffer::new(bytes.iter().copied().rev().collect()))
    }
}
#[test]
fn custom_codec_reopens_and_rejects_mismatch() -> Result<(), Error> {
    let tmp = tempfile::tempdir().expect("private");
    let open = || FileStore::open(tmp.path()).map(Objects::new);
    let options = Options {
        compression: 0,
        cache_blocks: 0,
    };
    let records = vec![Record::new("a", "b", "hello")];
    let db = Database::import(
        open()?.with_codec(Reverse),
        Weights::default(),
        options,
        records,
    )?;
    drop(db);
    let mut db = Database::open(open()?.with_codec(Reverse), options)?;
    assert_eq!(db.verify()?, 1);
    drop(db);
    let mut db = Database::open(open()?.with_codec(RankedCodec::new(0)?), options)?;
    assert!(db.verify().is_err());
    NoCache.put("test", b"data");
    assert!(NoCache.get("test").is_none());
    Ok(())
}
#[cfg(feature = "secrets")]
#[test]
fn disabled_screening_rejects_staging() {
    assert!(matches!(
        stage(&Lines, "first", 1, |r| indicis::secrets::screen(
            r,
            &indicis::secrets::Noop
        )),
        Err(Error::Blocked)
    ));
}

#[test]
fn ranked_codecs_obey_output_budget() -> Result<(), Error> {
    for (id, enabled) in [
        (0, true),
        (1, cfg!(feature = "gzip")),
        (10, cfg!(feature = "lz4")),
        (11, cfg!(feature = "zstd")),
    ] {
        if !enabled {
            assert!(matches!(RankedCodec::new(id), Err(Error::Unavailable)));
            continue;
        }
        let codec = RankedCodec::new(id)?;
        let packed = codec.pack(Buffer::new(vec![7; 1024]))?;
        assert_eq!(codec.unpack(&packed, 1024)?.as_slice(), [7; 1024]);
        assert!(codec.unpack(&packed, 1023).is_err());
        assert!(codec.unpack(&packed, 1025).is_err());
    }
    Ok(())
}

#[test]
fn outer_bytes_and_retirement() -> Result<(), Error> {
    use std::cell::RefCell;
    #[derive(Default)]
    struct One(RefCell<Option<Buffer>>);
    impl Cache for &One {
        fn get(&self, _: &str) -> Option<Buffer> {
            self.0.borrow().clone()
        }
        fn put(&self, _: &str, bytes: &[u8]) {
            self.0.replace(Some(Buffer::new(bytes.to_vec())));
        }
        fn clear(&self) {
            self.0.take();
        }
        fn evict(&self, _: &str) {
            self.0.take();
        }
    }
    let tmp = tempfile::tempdir().expect("private");
    let cache = One::default();
    let mut store = Objects::new(FileStore::open(tmp.path())?)
        .with_codec(Reverse)
        .with_cache(&cache);
    let id = store.block_id(b"abc");
    store.create(&id, b"abc")?;
    assert_eq!(
        std::fs::read(tmp.path().join(&id)).expect("block"),
        b"IPK1\x01\0\0\x80\x03\0\0\0cba"
    );
    assert_eq!(store.get(&id)?.as_slice(), b"abc");
    assert!(cache.0.borrow().is_some());
    cache.0.replace(Some(Buffer::new(vec![42])));
    assert!(matches!(store.get(&id), Err(Error::Invalid)));
    store.clear_cache();
    assert_eq!(store.get(&id)?.as_slice(), b"abc");
    store.remove(&id)?;
    assert!(cache.0.borrow().is_none());
    Ok(())
}

#[test]
fn spelling_keeps_wire_names() -> Result<(), serde_json::Error> {
    for name in ["analyzer", "analyser"] {
        let request: Request = serde_json::from_value(serde_json::json!({(name):"simple-1"}))?;
        assert!(request.analyser == Some(Analyser::Simple));
        let encoded = serde_json::to_value(&request)?;
        assert_eq!(encoded["analyzer"], "simple-1");
        assert!(encoded.get("analyser").is_none());
    }
    Ok(())
}
