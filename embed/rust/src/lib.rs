//! Browser modules for static publication. Disable default features to strip unused engines.
use serde_json::Value;
use std::collections::BTreeMap;

/// Relative file names and their UTF-8 contents.
pub type Bundle = BTreeMap<&'static str, &'static str>;

/// All modules linked into this build, including the distribution licence.
#[must_use]
pub fn all() -> Bundle {
    Bundle::from([
        ("LICENSE", include_str!("../LICENSE")),
        ("reader.js", include_str!("../reader.js")),
        ("scorer.js", include_str!("../scorer.js")),
        #[cfg(feature = "bm25")]
        ("bm25.js", include_str!("../bm25.js")),
        #[cfg(feature = "fields")]
        ("fields.js", include_str!("../fields.js")),
        #[cfg(feature = "unicode")]
        ("unicode.js", include_str!("../unicode.js")),
    ])
}

/// Resolve the union of modules needed by the supplied publications.
/// # Errors
/// Rejects unknown formats, engines, analysers and missing compile-time features.
pub fn from_manifests(manifests: &[Value]) -> Result<Bundle, &'static str> {
    if manifests.is_empty() {
        return Err("expected a manifest");
    }
    let available = all();
    let mut files = Bundle::new();
    let mut add = |name| {
        files.insert(name, *available.get(name).ok_or("module not linked")?);
        Ok::<(), &'static str>(())
    };
    for name in ["LICENSE", "reader.js", "scorer.js"] {
        add(name)?;
    }
    for m in manifests {
        let compact = m["v"] == 3 || m["v"] == 5;
        match (compact, m["analyzer"].as_str()) {
            (false, Some("simple-1" | "identifier-1")) | (true, Some("simple" | "identifier")) => {}
            (false, Some("simple-2" | "simple-2-full"))
            | (true, Some("unicode" | "unicode-full")) => add("unicode.js")?,
            _ => return Err("unsupported analyzer"),
        }
        match m["v"].as_u64() {
            Some(1 | 4) if m.get("engine").is_none() || m["engine"] == "bm25-v1" => add("bm25.js")?,
            Some(2 | 3 | 5) => {
                let engines = m["engines"]
                    .as_object()
                    .filter(|e| !e.is_empty())
                    .ok_or("missing engines")?;
                for spec in engines.values() {
                    match (compact, spec["type"].as_str()) {
                        (false, Some("bm25-v1")) | (true, Some("bm25")) => add("bm25.js")?,
                        (false, Some("fields-v1")) | (true, Some("fields")) => add("fields.js")?,
                        _ => return Err("unsupported engine"),
                    }
                }
            }
            _ => return Err("unsupported manifest"),
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selection_respects_features() {
        let v1 = json!({"v":1,"analyzer":"simple-1"});
        let fields = json!({"v":2,"analyzer":"simple-1","engines":{"a":{"type":"fields-v1"}}});
        let unicode = json!({"v":1,"analyzer":"simple-2"});
        for (m, linked, file) in [
            (v1.clone(), cfg!(feature = "bm25"), "bm25.js"),
            (
                json!({"v":4,"analyzer":"simple-1"}),
                cfg!(feature = "bm25"),
                "bm25.js",
            ),
            (fields.clone(), cfg!(feature = "fields"), "fields.js"),
            (
                json!({"v":5,"analyzer":"simple","engines":{"combined":{"type":"fields","ranking":"bm25f"}}}),
                cfg!(feature = "fields"),
                "fields.js",
            ),
            (
                unicode.clone(),
                cfg!(all(feature = "bm25", feature = "unicode")),
                "unicode.js",
            ),
        ] {
            let result = from_manifests(&[m]);
            assert_eq!(result.is_ok(), linked);
            if let Ok(bundle) = result {
                assert!(bundle.contains_key(file));
            }
        }
        if cfg!(all(
            feature = "bm25",
            feature = "fields",
            feature = "unicode"
        )) {
            assert_eq!(from_manifests(&[v1, fields, unicode]), Ok(all()));
        }
        assert!(from_manifests(&[json!({"v":3,"analyzer":"simple-1"})]).is_err());
    }
}
