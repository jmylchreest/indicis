//! Streaming static publishers. Sorting globally before splitting
//! makes the same corpus independent of input order and spill boundaries.
mod collection;
use super::super::pages::{Pages, Projection, Root, Route, Row, Tree, fence};
use super::{
    Analyser, Document, Error, Map, Params, PublicationOptions, SOURCE_BUDGET, Set, Sink, Source,
    StaticSettings, encode, fragment, gzip_object,
};
use crate::external::Sort;
use std::path::Path;

const FANOUT: usize = 128;
#[derive(Default)]
struct Directory(Vec<Vec<Route>>);
impl Directory {
    fn add(&mut self, level: usize, route: Route, put: &mut Sink<'_>) -> Result<(), Error> {
        if self.0.len() == level {
            self.0.push(Vec::new());
        }
        self.0[level].push(route);
        if self.0[level].len() == FANOUT {
            self.flush(level, put)?;
        }
        Ok(())
    }
    fn flush(&mut self, level: usize, put: &mut Sink<'_>) -> Result<(), Error> {
        let routes = std::mem::take(&mut self.0[level]);
        let lo = routes.first().ok_or(Error::Invalid)?.0.clone();
        let hi = routes.last().ok_or(Error::Invalid)?.1.clone();
        let file = gzip_object("index", &encode(&routes)?, put)?;
        self.add(level + 1, (lo, hi, file), put)
    }
    fn finish(mut self, put: &mut Sink<'_>) -> Result<Option<Tree>, Error> {
        let mut i = 0;
        while i < self.0.len() {
            if i + 1 == self.0.len() && self.0[i].len() == 1 {
                return Ok(Some(Tree {
                    file: self.0[i].pop().ok_or(Error::Invalid)?.2,
                    height: u8::try_from(i).map_err(|_| Error::Limit)?,
                }));
            }
            if !self.0[i].is_empty() {
                self.flush(i, put)?;
            }
            i += 1;
        }
        Ok(None)
    }
}

fn leaf(dir: &mut Directory, rows: &[Row], put: &mut Sink<'_>) -> Result<(), Error> {
    let lo = fence(&rows.first().ok_or(Error::Invalid)?.0);
    let hi = fence(&rows.last().ok_or(Error::Invalid)?.0);
    let file = gzip_object("index", &encode(&rows)?, put)?;
    dir.add(0, (lo, hi, file), put)
}
fn tree(
    input: impl Iterator<Item = Result<Row, Error>>,
    put: &mut Sink<'_>,
    mut first: impl FnMut(&str) -> Result<(), Error>,
    unique: bool,
) -> Result<Option<Tree>, Error> {
    let mut directory = Directory::default();
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut last = String::new();
    for item in input {
        let row = item?;
        if last != row.0 {
            first(&row.0)?;
            last.clone_from(&row.0);
        } else if unique {
            return Err(Error::Invalid);
        }
        let size = encode(&row)?.len() + 1;
        if !rows.is_empty() && bytes + size > 512 << 10 {
            leaf(&mut directory, &rows, put)?;
            rows.clear();
            bytes = 0;
        }
        rows.push(row);
        bytes += size;
    }
    if !rows.is_empty() {
        leaf(&mut directory, &rows, put)?;
    }
    directory.finish(put)
}

fn trigrams(sort: &mut Sort<'_, Row>, term: &str) -> Result<(), Error> {
    let mut chars = term.chars();
    let mut left = '$';
    let mut middle = chars.next().ok_or(Error::Invalid)?;
    let mut seen = Set::new();
    // Every distinct trigram repeats the full term in the scratch run. Check
    // the expansion before copying even one exceptionally long term.
    let charge = term.len() + 12;
    let max = SOURCE_BUDGET / charge;
    for right in chars.chain(['$']) {
        seen.insert([left, middle, right]);
        if seen.len() > max {
            return Err(Error::Limit);
        }
        (left, middle) = (middle, right);
    }
    for g in seen {
        sort.push((g.iter().collect(), term.into(), 0, 0), charge)?;
    }
    Ok(())
}

#[derive(Default)]
struct Frequencies {
    terms: Map<String, u32>,
    length: u32,
}

impl Frequencies {
    fn add(&mut self, analyser: Analyser, text: &str) -> Result<(), Error> {
        let mut length = u64::from(self.length);
        analyser.for_each_token(text, |mut token| {
            length += 1;
            if u32::try_from(length).is_ok() {
                *self
                    .terms
                    .entry(std::mem::take(&mut token.term))
                    .or_default() += 1;
            }
        });
        self.length = u32::try_from(length).map_err(|_| Error::Limit)?;
        Ok(())
    }

    // The ID is repeated once per distinct term, even when very long. Bound
    // this amplification per document without limiting the collection size.
    fn charge(&self, id: &str, remaining: &mut usize) -> Result<(), Error> {
        for term in self.terms.keys() {
            *remaining = remaining
                .checked_sub(id.len() + term.len() + 16)
                .ok_or(Error::Limit)?;
        }
        Ok(())
    }
}

struct Documents<'a> {
    ids: Sort<'a, Row>,
    count: u32,
}

impl<'a> Documents<'a> {
    const fn new(scratch: &'a Path) -> Self {
        Self {
            ids: Sort::new(scratch),
            count: 0,
        }
    }
    fn add(
        &mut self,
        doc: &Document,
        analyser: Analyser,
        passages: bool,
        allow_large: bool,
        put: &mut Sink<'_>,
    ) -> Result<(), Error> {
        if doc.id.is_empty() {
            return Err(Error::Invalid);
        }
        if (!allow_large && doc.title.len() + doc.body.len() > 1 << 20) || doc.id.len() > 1 << 20 {
            return Err(Error::Limit);
        }
        self.count = self.count.checked_add(1).ok_or(Error::Limit)?;
        let path = fragment(
            doc,
            analyser,
            passages && doc.body.len() <= 1 << 20,
            &mut Set::new(),
            put,
        )?;
        self.ids
            .push((doc.id.clone(), path, 0, 0), doc.id.len() + 96)
    }

    fn finish(self, put: &mut Sink<'_>) -> Result<Option<Tree>, Error> {
        tree(self.ids.finish()?, put, |_| Ok(()), true)
    }
}

fn projection(
    postings: impl Iterator<Item = Result<Row, Error>>,
    count: u32,
    total: u64,
    fuzzy: bool,
    scratch: &Path,
    put: &mut Sink<'_>,
) -> Result<Projection, Error> {
    let mut grams = Sort::new(scratch);
    let terms = tree(
        postings,
        put,
        |term| {
            if fuzzy {
                trigrams(&mut grams, term)
            } else {
                Ok(())
            }
        },
        false,
    )?;
    let grams = tree(grams.finish()?, put, |_| Ok(()), false)?;
    #[allow(clippy::cast_precision_loss)]
    let avgdl = total as f64 / f64::from(count.max(1));
    Ok(Projection {
        avgdl,
        terms,
        grams,
    })
}

/// Publish a v4 index from a fallible document stream. Supply a private
/// scratch directory and an idempotent sink accepting repeated objects.
/// Only the final manifest makes a generation visible.
///
/// Limit expansion to 64 MiB per document (ID and term bytes plus 16 per
/// posting) and per term (term bytes plus 12 per distinct trigram when
/// fuzzy is enabled).
///
/// # Errors
/// Rejects incompatible settings, duplicate IDs, oversized records, failed
/// scratch I/O, source failures and sink errors.
pub fn publish_paged(
    docs: impl IntoIterator<Item = Result<Document, Error>>,
    options: PublicationOptions<'_>,
    analyser: Analyser,
    passages: bool,
    settings: &StaticSettings,
    scratch: &Path,
    mut put: impl FnMut(&str, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let profile = Source::prepare(&[], options, analyser, settings)?.profile;
    if !settings.tokens.is_empty() {
        return Err(Error::Invalid);
    }
    let mut docs_tree = Documents::new(scratch);
    let mut postings = Sort::new(scratch);
    let mut total = 0u64;
    for item in docs {
        let doc = item?;
        docs_tree.add(&doc, analyser, passages, false, &mut put)?;
        let mut freq = Frequencies::default();
        freq.add(analyser, &doc.title)?;
        freq.add(analyser, &doc.body)?;
        let mut remaining = SOURCE_BUDGET;
        freq.charge(&doc.id, &mut remaining)?;
        let len = freq.length;
        total = total.checked_add(u64::from(len)).ok_or(Error::Limit)?;
        for (term, n) in freq.terms {
            let size = term.len() + doc.id.len();
            postings.push((term, doc.id.clone(), n, len), size)?;
        }
    }
    let count = docs_tree.count;
    let documents = docs_tree.finish(&mut put)?;
    let Projection {
        avgdl,
        terms,
        grams,
    } = projection(
        postings.finish()?,
        count,
        total,
        options.fuzzy,
        scratch,
        &mut put,
    )?;
    let root = Root {
        v: 4,
        analyzer: profile.into(),
        bm25: Params {
            k1: settings.k1,
            b: settings.b,
        },
        count,
        avgdl,
        pages: Pages {
            documents,
            terms,
            grams,
        },
    };
    put(options.manifest, &encode(&root)?)
}
