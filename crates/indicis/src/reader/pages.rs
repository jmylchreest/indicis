//! Paged directories carry inclusive fences. Equal fences are intentional:
//! one high-frequency key may span many consecutive children.
use super::{
    Deserialize, Error, GzDecoder, Manifest, Map, Params, Postings, Read, Reader, Serialize, Set,
    fuzzy, io, parse,
};
use sha2::{Digest, Sha256};
pub(super) type Row = (String, String, u32, u32);
pub(super) type Route = (String, String, String);
pub(super) fn fence(key: &str) -> String {
    key.chars().take(128).collect()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tree {
    pub file: String,
    pub height: u8,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pages {
    pub documents: Option<Tree>,
    pub terms: Option<Tree>,
    pub grams: Option<Tree>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Root {
    pub v: u8,
    pub analyzer: String,
    pub bm25: Params,
    #[serde(rename = "docCount")]
    pub count: u32,
    pub avgdl: f64,
    pub pages: Pages,
}

fn valid(name: &str) -> bool {
    name.strip_prefix("index/")
        .and_then(|s| s.strip_suffix(".json.gz"))
        .is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
}
impl Root {
    pub(super) fn unpack(self) -> Result<(Manifest, Pages), Error> {
        let p = self.pages;
        if self.bm25.k1 < 0.
            || !(0.0..=1.0).contains(&self.bm25.b)
            || self.avgdl < 0.
            || (self.count > 0) != p.documents.is_some()
            || (self.avgdl > 0.) != p.terms.is_some()
            || (self.count == 0 && p.terms.is_some())
            || (p.terms.is_none() && p.grams.is_some())
            || [&p.terms, &p.documents, &p.grams]
                .into_iter()
                .flatten()
                .any(|t| t.height > 16 || !valid(&t.file))
        {
            return Err(Error::Invalid);
        }
        Ok((
            Manifest {
                v: u32::from(self.v),
                analyser: self.analyzer,
                bm25: self.bm25,
                count: self.count,
                avgdl: self.avgdl,
                docs: Map::new(),
                shards: vec![],
                trigrams: vec![],
            },
            p,
        ))
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Projection {
    pub avgdl: f64,
    pub terms: Option<Tree>,
    pub grams: Option<Tree>,
}

pub(super) fn collection(
    data: &mut serde_json::Value,
    profile: &str,
    indexes: &mut Vec<Manifest>,
) -> Result<Vec<Pages>, Error> {
    if data.get("equality").is_some() {
        return Err(Error::Invalid);
    }
    let count = data["docCount"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(Error::Invalid)?;
    let documents: Option<Tree> =
        serde_json::from_value(data.get_mut("documents").ok_or(Error::Invalid)?.take())
            .map_err(|_| Error::Invalid)?;
    let projections = data["projections"]
        .as_array_mut()
        .filter(|p| (1..=128).contains(&p.len()))
        .ok_or(Error::Invalid)?;
    projections
        .iter_mut()
        .map(|value| {
            if value.get("terms").is_none() || value.get("grams").is_none() {
                return Err(Error::Invalid);
            }
            let Projection {
                avgdl,
                terms,
                grams,
            } = serde_json::from_value(value.take()).map_err(|_| Error::Invalid)?;
            // Each projection reuses the v4 directory invariants. Scoring belongs
            // to the engine and can differ between consumers of these postings.
            let (index, pages) = Root {
                v: 5,
                analyzer: profile.into(),
                count,
                bm25: Params { k1: 0., b: 0. },
                avgdl,
                pages: Pages {
                    documents: documents.clone(),
                    terms,
                    grams,
                },
            }
            .unpack()?;
            indexes.push(index);
            Ok(pages)
        })
        .collect()
}

pub(super) struct Input {
    pub lists: Postings,
    pub lengths: Map<String, u32>,
    pub fuzzy: Map<String, Set<String>>,
}

impl<F, R> Reader<F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    fn walk(
        &self,
        tree: Option<&Tree>,
        keys: &Set<&str>,
        prefix: bool,
        budget: &mut u64,
        mut take: impl FnMut(Row) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let Some(root) = tree else { return Ok(()) };
        if keys.is_empty() {
            return Ok(());
        }
        let bounds: Set<_> = keys.iter().map(|k| fence(k)).collect();
        let mut stack = vec![(root.file.clone(), root.height)];
        while let Some((file, height)) = stack.pop() {
            if !valid(&file) {
                return Err(Error::Invalid);
            }
            let mut data = Vec::new();
            (self.get)(&file)
                .map_err(|_| Error::Unavailable)?
                .take((16 << 20) + 1)
                .read_to_end(&mut data)
                .map_err(|_| Error::Unavailable)?;
            if data.len() > 16 << 20 {
                return Err(Error::Limit);
            }
            if crate::digest_path("index/", &Sha256::digest(&data), ".json.gz") != file {
                return Err(Error::Invalid);
            }
            let decoder = GzDecoder::new(data.as_slice());
            if height == 0 {
                let rows: Vec<Row> = parse(decoder, budget)?;
                if rows.is_empty() {
                    return Err(Error::Invalid);
                }
                for row in rows {
                    let key = row.0.as_str();
                    if keys.contains(key) || (prefix && keys.iter().any(|q| key.starts_with(q))) {
                        take(row)?;
                    }
                }
            } else {
                let routes: Vec<Route> = parse(decoder, budget)?;
                if !(1..=128).contains(&routes.len()) || routes.windows(2).any(|r| r[0].1 > r[1].0)
                {
                    return Err(Error::Invalid);
                }
                for (lo, hi, path) in routes.into_iter().rev() {
                    if lo > hi || !valid(&path) {
                        return Err(Error::Invalid);
                    }
                    if bounds.range::<String, _>(&lo..=&hi).next().is_some()
                        || (prefix && bounds.iter().any(|q| lo.starts_with(q)))
                    {
                        stack.push((path, height - 1));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn page_cards(
        &self,
        pages: &Pages,
        rows: &[super::Candidate],
        budget: &mut u64,
    ) -> Result<Map<String, String>, Error> {
        let keys = rows.iter().map(|c| c.id.as_str()).collect();
        let mut paths = Map::new();
        self.walk(
            pages.documents.as_ref(),
            &keys,
            false,
            budget,
            |(id, path, _, _)| {
                if !super::safe(&path)
                    || !path.starts_with("fragment/")
                    || paths.insert(id, path).is_some()
                {
                    return Err(Error::Invalid);
                }
                Ok(())
            },
        )?;
        Ok(paths)
    }

    pub(super) fn page_matches(
        &self,
        pages: &Pages,
        terms: &[&str],
        typos: bool,
        budget: &mut u64,
    ) -> Result<Input, Error> {
        let mut lists = Postings::new();
        let mut lengths = Map::new();
        let mut load = |lists: &mut Postings,
                        keys: &Set<&str>,
                        prefix,
                        budget: &mut u64|
         -> Result<(), Error> {
            self.walk(
                pages.terms.as_ref(),
                keys,
                prefix,
                budget,
                |(term, id, n, len)| {
                    if id.is_empty()
                        || n == 0
                        || n > len
                        || lengths.insert(id.clone(), len).is_some_and(|l| l != len)
                    {
                        return Err(Error::Invalid);
                    }
                    let list = lists.entry(term).or_default();
                    if list.last().is_some_and(|(prev, _)| *prev >= id) {
                        return Err(Error::Invalid);
                    }
                    list.push((id, n));
                    Ok(())
                },
            )
        };
        let keys = terms.iter().copied().collect::<Set<_>>();
        load(&mut lists, &keys, true, budget)?;
        let mut alternatives = Map::<String, Set<String>>::new();
        if typos && pages.grams.is_some() {
            for q in keys {
                if lists.keys().any(|t| t.starts_with(q)) {
                    continue;
                }
                let padded = std::iter::once('$')
                    .chain(q.chars())
                    .chain(['$'])
                    .collect::<Vec<_>>();
                let grams: Vec<String> = padded.windows(3).map(|g| g.iter().collect()).collect();
                let mut seen = Set::new();
                self.walk(
                    pages.grams.as_ref(),
                    &grams.iter().map(String::as_str).collect(),
                    false,
                    budget,
                    |(_, t, _, _)| {
                        if !seen.insert(t.clone()) {
                            return Ok(());
                        }
                        if seen.len() > 10000 {
                            return Err(Error::Limit);
                        }
                        if fuzzy(q, &t) {
                            alternatives.entry(q.to_owned()).or_default().insert(t);
                        }
                        Ok(())
                    },
                )?;
            }
            let extra = alternatives
                .values()
                .flatten()
                .filter(|t| !lists.contains_key(*t))
                .map(String::as_str)
                .collect::<Set<_>>();
            if !extra.is_empty() {
                load(&mut lists, &extra, false, budget)?;
                if extra.iter().any(|term| !lists.contains_key(*term)) {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(Input {
            lists,
            lengths,
            fuzzy: alternatives,
        })
    }
}

impl Input {
    pub(super) fn rank(
        &self,
        m: &Manifest,
        params: &Params,
        limit: usize,
    ) -> Result<Vec<super::Candidate>, Error> {
        let refs = self.lists.values().map(Vec::as_slice).collect::<Vec<_>>();
        super::streaming::rank(
            &refs,
            m,
            params,
            if limit == 0 { m.count as usize } else { limit },
            |id| Ok((*self.lengths.get(id).ok_or(Error::Invalid)?, true)),
        )
    }
}
