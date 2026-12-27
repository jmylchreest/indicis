//! Build a disjoint shard or check its immutable pack in a fresh process.
use indicis::{
    CollectionReader, FileStore, OpenOptions, Record, Request, Weights, import_stream,
    pack_snapshot,
};
use std::{env, path::PathBuf, time::Instant};

fn main() -> Result<(), indicis::Error> {
    let mut args = env::args().skip(1);
    let mode = args.next().expect("build, check or audit");
    let pack = PathBuf::from(args.next().expect("output.pack"));
    let start: u64 = args.next().expect("first ID").parse().expect("number");
    let count: u64 = args.next().expect("rows").parse().expect("number");
    assert!(count > 0);
    let end = start.checked_add(count).expect("ID overflow");
    let unique = match args.next().as_deref() {
        None => false,
        Some("unique") => true,
        _ => panic!("unknown payload mode"),
    };
    let text = |i: u64| {
        if i == end - 1 {
            String::from("sample needle")
        } else if unique {
            format!("sample event {i}")
        } else {
            String::from("sample")
        }
    };
    let timer = Instant::now();
    match mode.as_str() {
        "build" => {
            let dir = tempfile::tempdir().expect("store");
            let scratch = tempfile::tempdir().expect("scratch");
            let rows = (start..end).map(|i| Ok(Record::new("events", i.to_string(), text(i))));
            import_stream(dir.path(), Weights::default(), rows, scratch.path(), || {
                false
            })?;
            let imported = timer.elapsed();
            pack_snapshot(dir.path(), &pack, 1, || false)?;
            println!(
                "build {start} {count} {} {} {}",
                imported.as_millis(),
                timer.elapsed().as_millis(),
                pack.metadata().expect("pack").len()
            );
        }
        "audit" => {
            let mut seen = vec![false; usize::try_from(count).expect("row count")];
            let actual = indicis::walk_snapshot(
                FileStore::open_snapshot_with_budget(&pack, 4 << 20)?,
                1,
                || false,
                |row| {
                    let n = row.id.parse::<u64>().map_err(|_| indicis::Error::Invalid)?;
                    assert!((start..end).contains(&n));
                    assert_eq!(row.namespace, "events");
                    assert_eq!(row.text, text(n));
                    assert_eq!(row.id, n.to_string());
                    let slot = &mut seen[usize::try_from(n - start).expect("offset")];
                    assert!(!*slot);
                    *slot = true;
                    Ok(())
                },
            )?;
            assert_eq!(actual, seen.len());
            assert!(seen.iter().all(|&v| v));
            println!("audit {start} {count} {}", timer.elapsed().as_millis());
        }
        "check" => {
            let mut reader = CollectionReader::open_snapshot(
                FileStore::open_snapshot_with_budget(&pack, 4 << 20)?,
                1,
                OpenOptions {
                    workspace: 64 << 20,
                    ..OpenOptions::default()
                },
                |_, _| true,
            )?;
            let hit = reader.search(&Request::literal("needle"))?;
            assert_eq!(hit.total, 1);
            assert_eq!(hit.hits[0].id, (end - 1).to_string());
            let selective = timer.elapsed();
            if unique {
                reader.set_frequency_scratch(Some(&env::temp_dir()))?;
            }
            let all = reader.search(&Request::literal("sample"))?;
            assert_eq!(all.total as u64, count);
            if unique {
                assert_eq!(all.unique as u64, count);
                assert!(all.hits.iter().all(|hit| hit.frequency == 1));
            }
            println!(
                "check {start} {count} {} {}",
                selective.as_millis(),
                timer.elapsed().as_millis()
            );
        }
        _ => panic!("build, check or audit"),
    }
    Ok(())
}
