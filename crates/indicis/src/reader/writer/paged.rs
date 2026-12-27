//! Streaming single-projection publisher. Sorting globally before splitting
//! makes the same corpus independent of input order and spill boundaries.
use super::super::pages::{Pages, Root, Route, Row, Tree, fence};
use super::{
    Analyser, Document, Error, Map, Params, PublicationOptions, Set, Sink, Source, StaticSettings,
    encode, fragment, gzip_object,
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
    sort: Sort<'_, Row>,
    put: &mut Sink<'_>,
    mut first: impl FnMut(&str) -> Result<(), Error>,
    unique: bool,
) -> Result<Option<Tree>, Error> {
    let mut directory = Directory::default();
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut last = String::new();
    for item in sort.finish()? {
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
    let padded = std::iter::once('$')
        .chain(term.chars())
        .chain(['$'])
        .collect::<Vec<_>>();
    let mut seen = Set::new();
    for g in padded.windows(3) {
        if seen.insert(g) {
            sort.push((g.iter().collect(), term.into(), 0, 0), term.len() + 12)?;
        }
    }
    Ok(())
}

/// Publish a v4 index from a fallible document stream. Supply a private
/// scratch directory and an idempotent sink accepting repeated objects.
/// Only the final manifest makes a generation visible.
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
    let mut ids = Sort::new(scratch);
    let mut postings = Sort::new(scratch);
    let mut count = 0u32;
    let mut total = 0u64;
    for item in docs {
        let doc = item?;
        if doc.id.is_empty() {
            return Err(Error::Invalid);
        }
        if doc.title.len() + doc.body.len() > 1 << 20 || doc.id.len() > 1 << 20 {
            return Err(Error::Limit);
        }
        count = count.checked_add(1).ok_or(Error::Limit)?;
        let path = fragment(&doc, analyser, passages, &mut Set::new(), &mut put)?;
        ids.push((doc.id.clone(), path, 0, 0), doc.id.len() + 96)?;
        let tokens = settings.terms(&doc, analyser);
        let len = u32::try_from(tokens.len()).map_err(|_| Error::Limit)?;
        total = total.checked_add(u64::from(len)).ok_or(Error::Limit)?;
        let mut freq = Map::new();
        for t in tokens {
            *freq.entry(t).or_insert(0u32) += 1;
        }
        for (term, n) in freq {
            let size = term.len() + doc.id.len();
            postings.push((term, doc.id.clone(), n, len), size)?;
        }
    }
    let documents = tree(ids, &mut put, |_| Ok(()), true)?;
    let mut grams = Sort::new(scratch);
    let terms = tree(
        postings,
        &mut put,
        |term| {
            if options.fuzzy {
                trigrams(&mut grams, term)
            } else {
                Ok(())
            }
        },
        false,
    )?;
    let grams = tree(grams, &mut put, |_| Ok(()), false)?;
    #[allow(clippy::cast_precision_loss)]
    let avgdl = total as f64 / f64::from(count.max(1));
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
