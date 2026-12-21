# Parser fuzzing

Run `cargo +nightly fuzz run inputs -- -runs=20000 -max_len=4096` from the repository root with cargo-fuzz installed. Use synthetic corpus files. The target calls the bounded v1 API, query parser and compact segment decoder. Binary block mutations use `cargo test -p indicis mutations_and_truncations` so valid outer object checksums do not mask inner parser failures.

The separate manifest and lockfile keep the fuzzing runtime out of the library dependency graph.
