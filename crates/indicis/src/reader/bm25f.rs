//! Each distinct query token supplies one contribution. Combine all accepted
//! spellings and fields before computing document frequency and saturation.
use super::{
    Cache, Candidate, Error, Manifest, Map, Postings, Set, pages, plans::Input, shard, streaming,
};
use std::{
    collections::HashMap,
    io::{self, Read},
    sync::Arc,
};

enum Matches {
    Compact {
        groups: Map<String, Set<String>>,
        lengths: Option<Arc<Vec<u32>>>,
    },
    Paged(Arc<pages::Input>),
}

impl Matches {
    fn spellings(&self, token: &str) -> Vec<&String> {
        match self {
            Self::Compact { groups, .. } => groups.get(token).into_iter().flatten().collect(),
            Self::Paged(input) => input.fuzzy.get(token).map_or_else(
                || {
                    input
                        .lists
                        .range::<str, _>((
                            std::ops::Bound::Included(token),
                            std::ops::Bound::Unbounded,
                        ))
                        .map(|(word, _)| word)
                        .take_while(|word| word.starts_with(token))
                        .collect()
                },
                |words| words.iter().collect(),
            ),
        }
    }

    fn postings<'a>(
        &'a self,
        term: &str,
        index: &Manifest,
        lex: &'a Map<String, Arc<Postings>>,
    ) -> Result<&'a [(String, u32)], Error> {
        let lists = match self {
            Self::Paged(input) => &input.lists,
            Self::Compact { .. } => {
                let path = shard(&index.shards, term.chars().next().ok_or(Error::Invalid)?)
                    .ok_or(Error::Invalid)?;
                lex.get(path).ok_or(Error::Invalid)?
            }
        };
        lists.get(term).map(Vec::as_slice).ok_or(Error::Invalid)
    }
}

impl<F, R> Cache<'_, F>
where
    F: Fn(&str) -> io::Result<R>,
    R: Read,
{
    fn field_matches(
        &mut self,
        slot: usize,
        query: &[&str],
        typos: bool,
    ) -> Result<Matches, Error> {
        if self.reader.publication.pages.is_some() {
            return self.page_input(slot, query, typos).map(Matches::Paged);
        }
        let index = &self.reader.publication.indexes[slot];
        let mut groups = Map::new();
        for &q in query {
            let mut words = Set::new();
            self.expand(index, q, typos, &mut words)?;
            if words.is_empty() {
                continue;
            }
            // A typo can resolve to another shard. Resolve all object reads
            // before borrowing posting lists to avoid copying the rows.
            for term in &words {
                self.terms(index, term)?;
            }
            groups.insert(q.to_owned(), words);
        }
        let lengths = if groups.is_empty() {
            None
        } else {
            self.reader
                .lengths(slot, &mut self.lengths, &mut self.budget)?
        };
        Ok(Matches::Compact { groups, lengths })
    }

    #[allow(clippy::suboptimal_flops)] // Keep the same evaluation order as the browser reader.
    pub(super) fn rank_bm25f(
        &mut self,
        fields: &[Input],
        engine: usize,
        query: &[&str],
        typos: bool,
        predicates: &[(&Map<String, String>, &str)],
    ) -> Result<Vec<Candidate>, Error> {
        let reader = self.reader;
        let params = reader
            .publication
            .scoring
            .get(engine)
            .ok_or(Error::Invalid)?;
        let mut tokens = query.to_vec();
        tokens.sort_unstable();
        tokens.dedup();
        let projections = fields
            .iter()
            .map(|field| self.field_matches(field.slot, &tokens, typos))
            .collect::<Result<Vec<_>, _>>()?;
        let lex = reader.eager.as_ref().map_or(&self.lex, |eager| &eager.lex);
        let mut scores = HashMap::new();
        for token in tokens {
            let mut frequencies = HashMap::new();
            let mut source = None;
            for (pos, (field, projection)) in fields.iter().zip(&projections).enumerate() {
                let index = &reader.publication.indexes[field.slot];
                for word in projection.spellings(token) {
                    let rows = projection.postings(word, index, lex)?;
                    if index.avgdl <= 0. {
                        return Err(Error::Invalid);
                    }
                    source = Some(index);
                    for (id, tf) in rows {
                        let length = match projection {
                            Matches::Compact { lengths, .. } => {
                                reader.length(index, id, lengths.as_deref())?
                            }
                            Matches::Paged(input) => {
                                *input.lengths.get(id).ok_or(Error::Invalid)?
                            }
                        };
                        let (sum, last) = frequencies.entry(id.as_str()).or_insert((0., None));
                        if *tf == 0 || *tf > length || *last == Some((pos, word)) {
                            return Err(Error::Invalid);
                        }
                        *last = Some((pos, word));
                        let norm = 1. - params.b + params.b * f64::from(length) / index.avgdl;
                        *sum += field.weight * f64::from(*tf) / norm;
                    }
                }
            }
            let Some(index) = source else { continue };
            // The document union determines IDF even for a filtered query.
            let idf = index.idf(frequencies.len())?;
            for (id, (tf, _)) in frequencies {
                if predicates
                    .iter()
                    .any(|(column, value)| column.get(id).map(String::as_str) != Some(*value))
                {
                    continue;
                }
                let score = scores.entry(id).or_insert(0.);
                *score += idf * tf * (params.k1 + 1.) / (tf + params.k1);
                if !score.is_finite() {
                    return Err(Error::Invalid);
                }
            }
        }
        let mut rows = scores
            .into_iter()
            .map(|(id, score)| Candidate {
                id: id.into(),
                score,
            })
            .collect::<Vec<_>>();
        rows.sort_unstable_by(streaming::compare);
        Ok(rows)
    }
}
