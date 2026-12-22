use indicis::{Batch, Error, Filter, Metric, Record, Request, Resident, Vector, Weights};
use rand_core::{RngCore, SeedableRng};
use rand_pcg::Pcg64;

const DIM: usize = 32;
type Point = [f32; DIM];

fn point(rng: &mut Pcg64) -> Point {
    std::array::from_fn(|_| rng.next_u32() as f32 / u32::MAX as f32 - 0.5)
}

fn records(n: usize, seed: u64) -> Vec<Record> {
    let mut rng = Pcg64::seed_from_u64(seed);
    (0..n)
        .map(|i| {
            let ns = if i % 2 == 0 {
                "memory"
            } else {
                "documentation"
            };
            let mut row = Record::new(ns, i.to_string(), format!("{ns} topic{:03}", i % 100));
            row.vectors.insert("v".into(), point(&mut rng).to_vec());
            row.fields.insert("bucket".into(), (i % 10).to_string());
            row
        })
        .collect()
}

fn resident(rows: &[Record]) -> Result<Resident, Error> {
    Resident::from_batch(Batch {
        version: 1,
        records: rows.to_vec(),
        weights: Weights::default(),
        queries: vec![],
    })
}

fn query(x: &[f32], k: usize, filtered: bool) -> Request {
    let mut q = Request::literal("");
    q.vector = Some(Vector {
        field: "v".into(),
        values: x.to_vec(),
        metric: Metric::L2,
    });
    q.limit = k;
    if filtered {
        q.filter = Filter::Eq("bucket".into(), "0".into());
    }
    q
}

mod graph;
mod measure;
use graph::Graph;
fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let n = args.next().expect("size").parse().expect("integer");
    let seed = args.next().expect("seed").parse().expect("integer");
    assert!(n >= 1000);
    measure::run(n, seed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use indicis::{Changes, Database, FileStore, Key, Options};

    #[test]
    fn dimensions_and_zero() -> Result<(), Error> {
        let mut rows = records(120, 7);
        rows[0].vectors.insert("v".into(), vec![0.; DIM]);
        let view = resident(&rows)?;
        let q = query(&[0.; DIM], 10, false);
        assert_eq!(view.search(&q)?.hits[0].id, "0");
        assert!(matches!(
            view.search(&query(&[0.; 1], 10, false)),
            Err(Error::Invalid)
        ));
        assert_eq!(view.search(&query(&[0.; DIM], 100, true))?.hits.len(), 12);
        let graph = Graph::build(&rows, 7)?;
        assert_eq!(graph.search(&view, &q, 64)?.0.hits[0].id, "0");
        assert!(matches!(
            graph.search(&view, &query(&[0.; 1], 10, false), 128),
            Err(Error::Invalid)
        ));
        let (got, fallback) = graph.search(&view, &query(&[0.; DIM], 100, true), 128)?;
        assert!(fallback);
        assert_eq!(got.hits.len(), 12);
        rows[0].vectors.insert("v".into(), vec![1.]);
        assert!(matches!(Graph::build(&rows, 7), Err(Error::Invalid)));
        assert!(matches!(resident(&rows)?.search(&q), Err(Error::Invalid)));
        Ok(())
    }

    #[test]
    fn filtered_candidates_have_exact_scores() -> Result<(), Error> {
        let rows = records(1000, 31);
        let view = resident(&rows)?;
        let graph = Graph::build(&rows, 31)?;
        let q = query(&rows[1].vectors["v"], 10, true);
        let all = view.search(&query(&rows[1].vectors["v"], 100, true))?;
        let (got, fallback) = graph.search(&view, &q, 512)?;
        assert!(!fallback);
        assert_eq!(got.hits.len(), 10);
        for hit in got.hits {
            let expected = all
                .hits
                .iter()
                .find(|h| h.id == hit.id && h.namespace == hit.namespace)
                .expect("eligible");
            assert_eq!(hit.score, expected.score);
        }
        Ok(())
    }

    #[test]
    fn revoke_and_delete() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("temporary test database");
        let rows = records(256, 7);
        let q = query(&rows[0].vectors["v"], 100, false);
        let mut db = Database::import(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
            rows,
        )?;
        let mut exact = db.resident(|_, _| true)?;
        let before = exact.search(&q)?;
        assert_eq!(before.hits[0].id, "0");
        let denied = &before.hits[1].id;
        let mut generation = db.commit(
            1,
            Changes {
                records: vec![],
                delete: vec![Key {
                    namespace: "memory".into(),
                    id: "0".into(),
                }],
            },
        )?;
        for compact in [false, true] {
            if compact {
                generation = db.compact(generation)?;
            }
            db.refresh(&mut exact, |_, id| id != denied)?;
            let result = exact.search(&q)?;
            assert_eq!(result.hits.len(), 100);
            assert!(
                result
                    .hits
                    .iter()
                    .all(|hit| hit.id != "0" && hit.id != *denied)
            );
            let mut live = db.export()?.1;
            live.retain(|r| r.id != *denied);
            let graph = Graph::build(&live, 7)?;
            let (got, fallback) = graph.search(&exact, &q, 128)?;
            assert!(!fallback);
            assert_eq!(got.hits.len(), 100);
            assert!(
                got.hits
                    .iter()
                    .all(|hit| hit.id != "0" && hit.id != *denied)
            );
        }
        Ok(())
    }
}
