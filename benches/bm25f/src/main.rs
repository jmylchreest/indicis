//! Isolated scoring experiment. Never deserialize this input as a production request.
use indicis::{Error, Index, Record, Request, Weights};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Document {
    #[serde(rename = "ID")]
    id: String,
    name: String,
    body: String,
    allowed: bool,
    scope: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Profile {
    k1: f64,
    b: [f64; 2],
    shared_length: bool,
    per_field_saturation: bool,
    name_bonus: f64,
    literal: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Experiment {
    docs: Vec<Document>,
    scope: String,
    profile: Profile,
    queries: Vec<String>,
}

#[derive(Serialize, Debug, PartialEq)]
struct Explanation {
    df: usize,
    idf: f64,
    tf: [usize; 2],
    length: [usize; 2],
    adjusted: [f64; 2],
    contribution: f64,
}

#[derive(Serialize, Debug, PartialEq)]
struct Hit {
    id: String,
    score: f64,
    bonus: f64,
    terms: Vec<Explanation>,
}

#[derive(Serialize)]
struct Report {
    hits: Vec<Hit>,
    #[serde(rename = "MedianNS")]
    median_ns: u128,
}

struct Statistics<'a> {
    raw: &'a Document,
    length: [usize; 2],
    counts: BTreeMap<&'a str, [usize; 2]>,
}

struct Collection<'a> {
    docs: Vec<Statistics<'a>>,
    average: [f64; 2],
    df: BTreeMap<&'a str, usize>,
    literal: Index,
}

impl<'a> Collection<'a> {
    fn new(rows: &'a [Document], scope: &str) -> Result<Self, Error> {
        let mut literal = Index::new(Weights {
            fields: BTreeMap::from([("text".into(), 4.), ("body".into(), 1.)]),
            ..Weights::default()
        })?;
        let mut docs = Vec::new();
        let mut totals = [0usize; 2];
        let mut df = BTreeMap::new();
        let mut seen = BTreeSet::new();
        // Scope before computing ANY statistic, including the denominator
        // for empty fields. The input is a single live snapshot.
        for raw in rows.iter().filter(|r| r.allowed && r.scope == scope) {
            if !seen.insert(&raw.id) {
                return Err(Error::Invalid);
            }
            let mut row = Record::new("public", raw.id.clone(), raw.name.clone());
            row.fields.insert("body".into(), raw.body.clone());
            literal.upsert(row)?;
            let mut stats = Statistics {
                raw,
                length: [0; 2],
                counts: BTreeMap::new(),
            };
            for (i, field) in [&raw.name, &raw.body].into_iter().enumerate() {
                for word in field.split_whitespace() {
                    stats.length[i] += 1;
                    totals[i] += 1;
                    stats.counts.entry(word).or_default()[i] += 1;
                }
            }
            for &word in stats.counts.keys() {
                *df.entry(word).or_default() += 1;
            }
            docs.push(stats);
        }
        let average = totals.map(|x| x as f64 / docs.len().max(1) as f64);
        Ok(Self {
            docs,
            average,
            df,
            literal,
        })
    }

    fn rank(&self, text: &str, p: &Profile) -> Result<Vec<Hit>, Error> {
        let mut hits = Vec::new();
        if !p.name_bonus.is_finite() || p.name_bonus < 0. {
            return Err(Error::Invalid);
        }
        if p.literal {
            let mut q = Request::literal(text);
            q.limit = self.docs.len().max(1);
            let got = self.literal.search(&q, |_, _| true)?;
            let names: BTreeMap<_, _> =
                self.docs.iter().map(|s| (&s.raw.id, &s.raw.name)).collect();
            for h in got.hits {
                let bonus = if names[&h.id] == text {
                    p.name_bonus
                } else {
                    0.
                };
                hits.push(Hit {
                    id: h.id,
                    score: h.score + bonus,
                    bonus,
                    terms: vec![],
                });
            }
            // Stable sorting preserves the engine's tie order.
            hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        } else {
            if !p.k1.is_finite() || p.k1 <= 0. || p.b.iter().any(|b| !(0.0..=1.0).contains(b)) {
                return Err(Error::Invalid);
            }
            let terms: BTreeSet<_> = text.split_whitespace().collect();
            for d in &self.docs {
                if terms.is_empty() || !terms.iter().all(|t| d.counts.contains_key(t)) {
                    continue;
                }
                let bonus = if d.raw.name == text { p.name_bonus } else { 0. };
                let mut hit = Hit {
                    id: d.raw.id.clone(),
                    score: bonus,
                    bonus,
                    terms: Vec::new(),
                };
                for &term in &terms {
                    let df = self.df[term];
                    let idf = ((self.docs.len() as f64 + 1.) / (df as f64 + 0.5)).ln();
                    let tf = d.counts[term];
                    let adjusted = std::array::from_fn(|i| {
                        if tf[i] == 0 {
                            return 0.;
                        }
                        let length_ratio = if p.shared_length {
                            d.length.iter().sum::<usize>() as f64 / self.average.iter().sum::<f64>()
                        } else {
                            d.length[i] as f64 / self.average[i]
                        };
                        [4., 1.][i] * tf[i] as f64 / (1. - p.b[i] + p.b[i] * length_ratio)
                    });
                    let sat = |x: f64| (p.k1 + 1.) * x / (p.k1 + x);
                    let contribution = idf
                        * if p.per_field_saturation {
                            adjusted.into_iter().map(sat).sum()
                        } else {
                            sat(adjusted.into_iter().sum())
                        };
                    hit.score += contribution;
                    hit.terms.push(Explanation {
                        df,
                        idf,
                        tf,
                        length: d.length,
                        adjusted,
                        contribution,
                    });
                }
                hits.push(hit);
            }
            hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
        }
        hits.truncate(100);
        Ok(hits)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let e: Experiment = serde_json::from_reader(std::io::stdin())?;
    let collection = Collection::new(&e.docs, &e.scope)?;
    let mut reports = Vec::new();
    for text in &e.queries {
        let mut samples = [0u128; 21];
        let mut hits = vec![];
        for nanos in &mut samples {
            let start = Instant::now();
            let next = collection.rank(text, &e.profile)?;
            *nanos = start.elapsed().as_nanos();
            hits = next;
        }
        samples.sort_unstable();
        reports.push(Report {
            hits,
            median_ns: samples[10],
        });
    }
    serde_json::to_writer(std::io::stdout(), &reports)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use indicis::{Changes, Database, FileStore, Key, Options};

    fn profile() -> Profile {
        Profile {
            k1: 1.2,
            b: [0.25, 0.75],
            literal: false,
            name_bonus: 0.,
            shared_length: false,
            per_field_saturation: false,
        }
    }

    fn documents(rows: Vec<Record>) -> Vec<Document> {
        rows.into_iter()
            .map(|r| Document {
                id: r.id.clone(),
                name: r.text.clone(),
                body: r.fields.get("body").cloned().unwrap_or_default(),
                allowed: r.namespace == "public",
                scope: "x".into(),
            })
            .collect()
    }

    #[test]
    fn duplicate_fields_and_hidden_rows() -> Result<(), Error> {
        let mut a = Record::new("public", "a", "rare");
        a.fields.insert("body".into(), "rare rare".into());
        let rows = documents(vec![
            a,
            Record::new("public", "b", ""),
            Record::new("private", "c", "rare"),
        ]);
        let data = Collection::new(&rows, "x")?;
        let got = data.rank("rare", &profile())?;
        assert_eq!(got.len(), 1);
        let adjusted = 4. / 1.25 + 2. / 1.75;
        let expected = 2f64.ln() * 2.2 * adjusted / (1.2 + adjusted);
        assert!((got[0].score - expected).abs() < 1e-10);
        assert_eq!(got[0].terms[0].tf, [1, 2]);
        assert_eq!(
            got,
            Collection::new(&rows[..2], "x")?.rank("rare", &profile())?
        );
        Ok(())
    }

    #[test]
    fn refresh_and_compact() -> Result<(), Error> {
        let dir = tempfile::tempdir().expect("temp");
        let a = Record::new("public", "a", "rare");
        let mut db = Database::import(
            FileStore::open(dir.path())?,
            Weights::default(),
            Options::default(),
            vec![
                a.clone(),
                Record::new("public", "gone", "rare rare rare"),
                Record::new("private", "secret", "rare"),
            ],
        )?;
        let mut view = db.resident(|ns, _| ns == "public")?;
        let b = Record::new("public", "b", "other");
        let revision = db.commit(
            1,
            Changes {
                records: vec![b.clone()],
                delete: vec![Key {
                    namespace: "public".into(),
                    id: "gone".into(),
                }],
            },
        )?;
        let fresh = documents(vec![a, b]);
        let oracle = Collection::new(&fresh, "x")?;
        for compact in [false, true] {
            if compact {
                db.compact(revision)?;
            }
            db.refresh(&mut view, |ns, _| ns == "public")?;
            assert_eq!(view.search(&Request::literal("rare"))?.total, 1);
            let updated = documents(db.export()?.1);
            let snapshot = Collection::new(&updated, "x")?;
            assert_eq!(snapshot.average, oracle.average);
            assert_eq!(snapshot.df, oracle.df);
            assert_eq!(
                snapshot.rank("rare", &profile())?,
                oracle.rank("rare", &profile())?
            );
        }
        Ok(())
    }
}
