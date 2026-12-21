use super::*;
use hnsw::{Hnsw, Params, Searcher};
use indicis::{Index, Results};
use space::Neighbor;
use std::collections::HashMap;

struct L2;

impl space::Metric<Point> for L2 {
    type Unit = u32;
    fn distance(&self, a: &Point, b: &Point) -> u32 {
        // Squared distances for the bounded fixtures are finite and nonnegative,
        // so their IEEE encodings sort in the same order.
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y) * (x - y))
            .sum::<f32>()
            .to_bits()
    }
}

pub struct Graph<'a> {
    rows: &'a [Record],
    positions: HashMap<(&'a str, &'a str), usize>,
    graph: Hnsw<L2, Point, Pcg64, 16, 32>,
}

impl<'a> Graph<'a> {
    pub fn build(rows: &'a [Record], seed: u64) -> Result<Self, Error> {
        let mut graph = Hnsw::new_params_and_prng(
            L2,
            Params::new().ef_construction(128),
            Pcg64::seed_from_u64(seed),
        );
        let mut searcher = Searcher::new();
        let mut positions = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            let p = row.vectors["v"]
                .as_slice()
                .try_into()
                .map_err(|_| Error::Invalid)?;
            assert_eq!(graph.insert(p, &mut searcher), i);
            positions.insert((row.namespace.as_str(), row.id.as_str()), i);
        }
        Ok(Self {
            rows,
            positions,
            graph,
        })
    }

    // Only the L2 fixture requests are supported. All rows in the borrowed
    // snapshot have already passed the same ACL as the resident oracle.
    pub fn search(
        &self,
        exact: &Resident,
        q: &Request,
        ef: usize,
    ) -> Result<(Results, bool), Error> {
        let v = q.vector.as_ref().ok_or(Error::Invalid)?;
        let x = &v.values[..];
        let point: &Point = x.try_into().map_err(|_| Error::Invalid)?;
        // hnsw 0.11 copies into the entire destination even when a small
        // graph returns fewer neighbours. Avoid graph traversal on tiny views.
        if self.rows.len() < ef {
            return Ok((exact.search(q)?, true));
        }
        let mut dest = vec![
            Neighbor {
                index: 0,
                distance: 0
            };
            ef
        ];
        let mut searcher = Searcher::new();
        let neighbors = self.graph.nearest(point, ef, &mut searcher, &mut dest);
        let mut ids = Vec::new();
        for n in neighbors {
            let allowed = match &q.filter {
                Filter::Eq(k, value) => self.rows[n.index].fields.get(k) == Some(value),
                Filter::AnyRecord => true,
                _ => return Err(Error::Invalid),
            };
            if allowed {
                ids.push(n.index);
            }
            if ids.len() == 2 * q.limit {
                break;
            }
        }
        if ids.len() < q.limit {
            return Ok((exact.search(q)?, true));
        }
        if !q.text.is_empty() {
            let mut lexical = Request::literal(&q.text);
            lexical.limit = q.limit;
            lexical.filter = q.filter.clone();
            for hit in exact.search(&lexical)?.hits {
                ids.push(self.positions[&(hit.namespace.as_str(), hit.id.as_str())]);
            }
            ids.sort_unstable();
            ids.dedup();
        }
        let mut rerank = Index::new(Weights::default())?;
        for i in ids {
            rerank.upsert(self.rows[i].clone())?;
        }
        Ok((rerank.search(q, |_, _| true)?, false))
    }
}
