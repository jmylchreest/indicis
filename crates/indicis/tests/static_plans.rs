//! V2 compatibility tests using historical v1 objects.
use indicis::{Error, Reader};
use serde_json::{Value, json};
use std::{cell::RefCell, fs, io, path::Path};

fn fixture() -> &'static Path {
    Path::new("tests/colophon/fixture")
}
fn envelope() -> Value {
    let m: Value =
        serde_json::from_slice(&fs::read(fixture().join("manifest.json")).expect("fixture"))
            .expect("manifest");
    json!({"v":2,"analyzer":"simple-1","optional":["future"],
    "engines":{
    "plain":{"type":"bm25-v1","ranking":"bm25-v1","index":m},
    "fields":{"type":"fields-v1","ranking":"best-field-v1","fields":[{"name":"title","weight":3,"index":m},{"name":"body","weight":1,"index":m}]}
    },"plans":{
    "default":{"engines":["plain"]},"boost":{"engines":["fields"]},
    "both":{"engines":["plain","fields"],"fusion":"rrf-v1"},
    "weighted":{"engines":["plain","fields"],"fusion":"weighted-rrf-v1","weights":[1,2]},
    "total":{"engines":["plain","fields"],"fusion":"sum-v1","weights":[1,2]},
    "best":{"engines":["plain","fields"],"fusion":"max-v1","weights":[1,2]}
    }})
}

#[test]
fn named_plans_are_lazy_and_share_objects() -> Result<(), Box<dyn std::error::Error>> {
    let reads = RefCell::new(Vec::new());
    let data = serde_json::to_vec(&envelope())?;
    let r = Reader::open_manifest(
        |path| {
            reads.borrow_mut().push(path.to_owned());
            if path == "site.json" {
                return Ok(io::Cursor::new(data.clone()));
            }
            fs::read(fixture().join(path)).map(io::Cursor::new)
        },
        "site.json",
    )?;
    assert!(matches!(r.query("go", 1, "unknown"), Err(Error::Invalid)));
    assert_eq!(reads.borrow().len(), 1);
    let top = r.query("go", 1, "both")?;
    assert_eq!(top.len(), 1);
    assert!((top[0].score - 2. / 61.).abs() < 1e-12);
    assert_eq!(
        reads
            .borrow()
            .iter()
            .filter(|p| p.starts_with("fragment/"))
            .count(),
        1
    );
    assert_eq!(
        reads
            .borrow()
            .iter()
            .filter(|p| p.starts_with("index/"))
            .count(),
        1
    );
    let base = r.search("go", 0, true)?;
    assert!(base.len() > 1);
    assert_eq!(top[0].id, base[0].id);
    let eager = r.into_eager()?;
    for (plan, expected) in [
        ("boost", 3. * base[0].score),
        ("weighted", 3. / 61.),
        ("total", 7. * base[0].score),
        ("best", 6. * base[0].score),
    ] {
        let rows = eager.query("go", 0, plan)?;
        assert_eq!(rows.len(), base.len());
        assert!((rows[0].score - expected).abs() < 1e-10);
        assert_eq!(rows[0].card.title, base[0].card.title);
    }
    Ok(())
}

#[test]
fn unsafe_or_incompatible_plans_fail_at_open() {
    for (pointer, value) in [
        ("/v", json!(3)),
        ("/analyzer", json!("simple-2")),
        ("/plans/default/engines", json!(["missing"])),
        ("/plans/both/fusion", json!("unknown")),
        ("/plans/both/engines", json!(["plain", "plain"])),
        ("/plans/weighted/weights", json!([0, 1])),
        ("/plans/weighted/weights", json!([1])),
        ("/engines/plain/ranking", json!("other")),
        ("/engines/plain/type", json!("https://bad.example")),
        (
            "/engines/plain/index/docs/~1go~1/frag",
            json!("fragment/other.json"),
        ),
        ("/engines/fields/fields/0/name", json!("body")),
        ("/engines/fields/fields/0/weight", json!(101)),
        (
            "/engines/fields/fields/1/index/shards/0/file",
            json!("../unsafe"),
        ),
        ("", json!({"required":["unknown"]})),
    ] {
        let mut bad = envelope();
        if pointer.is_empty() {
            bad["required"] = value["required"].clone();
        } else {
            *bad.pointer_mut(pointer).expect("fixture path") = value;
        }
        let result = Reader::open(|path| {
            assert_eq!(path, "manifest.json");
            Ok(io::Cursor::new(bad.to_string()))
        });
        assert!(matches!(result, Err(Error::Invalid)), "{pointer}");
    }
}

#[test]
fn invalid_unused_plans_fail_before_fetch() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("invalid_plans.json")).expect("cases");
    for plan in cases {
        let mut data = envelope();
        data["plans"]["unused"] = plan;
        let result = Reader::open(|path| {
            assert_eq!(path, "manifest.json");
            Ok(io::Cursor::new(data.to_string()))
        });
        assert!(matches!(result, Err(Error::Invalid)));
    }
}

#[test]
fn default_can_fuse_and_v1_cannot_select_another_plan() -> Result<(), Box<dyn std::error::Error>> {
    let v1 = Reader::open(|path| fs::File::open(fixture().join(path)))?;
    assert!(matches!(v1.query("go", 1, "both"), Err(Error::Invalid)));
    let mut data = envelope();
    data["plans"]["default"] = data["plans"]["both"].clone();
    let reader = Reader::open(|path| {
        if path == "manifest.json" {
            return Ok(io::Cursor::new(data.to_string().into_bytes()));
        }
        fs::read(fixture().join(path)).map(io::Cursor::new)
    })?;
    let hits = reader.search("go", 1, true)?;
    assert_eq!(hits.len(), 1);
    assert!((hits[0].score - 2. / 61.).abs() < 1e-12);
    Ok(())
}
