# Indicis

Ranked stores default to LZ4 with gzip compatibility. See [codec features and per-index settings](../../docs/pages.md#compression).

The optional `secrets` feature exposes the [offline provider interface](src/secrets.rs). Its only bundled provider returns `Disabled` for every input. Applications requiring a scan must handle this explicitly.

See the [scanner design](../../docs/secrets.md) and [workspace checks](../../CONTRIBUTING.md).
