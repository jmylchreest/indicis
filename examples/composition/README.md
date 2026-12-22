# Fusion and federation

These examples take ranked lists from the caller. The docs collection gives
title matches three times the weight of body matches. The blog has its own
document named `install`. With a limit of two, both appear in the output.

| Example | Run from the repository root |
|---|---|
| [Rust](../../crates/indicis/examples/composition.rs) | `cargo run --locked -p indicis --example composition` |
| [Go](../../go/composition_example_test.go) | `(cd go && CGO_ENABLED=0 go test -run '^ExampleCompose$' .)` |
| [JavaScript](reader.mjs) | `bun examples/composition/reader.mjs` |

For a generated site with selectable query plans, see the [static demo](../static/README.md).

Run `bun run bench:fusion` to compare the [same workloads across languages](../../docs/benchmarks/regression.md#fusion-and-federation).
