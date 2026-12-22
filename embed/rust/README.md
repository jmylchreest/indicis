# indicis-js

Embed the Indicis browser reader in a Rust publisher. Use
`indicis_js::from_manifests(&[manifest])?` with parsed JSON values to select
the needed files. Use `indicis_js::all()` for unknown inputs. Write each
returned name and UTF-8 source to one public directory, including LICENSE.

Default features include all supported engines and analysers. Disable defaults
and enable only `bm25`, `fields` and/or `unicode` as needed to reduce binary size.
The selection function reports a missing feature before deployment.
