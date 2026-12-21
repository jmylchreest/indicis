# Implementation and evaluation

See the [usage guide](usage.md) for working APIs and current limitations. The phases below include outstanding release gates.

See [document extraction](extraction.md) for the agreed performance constraints and proposed host adapters.

## Phase 1 — compatible Rust reader

Use the [Colophon v1 spec](https://github.com/jmylchreest/colophon/blob/main/search/SPEC.md), [analyser vectors](https://github.com/jmylchreest/colophon/blob/main/search/testdata/analyzer.json) and [fixture rankings](https://github.com/jmylchreest/colophon/blob/main/search/testdata/fixture/expected.json). Pin a reference revision and verify redistribution terms before vendoring fixtures. Start with an explicit local fixture path in development.

1. Decode the manifest, reject unknown versions and analysers, and validate paths, counts, lengths and resource bounds. Restrict reads to the configured index root. Reject traversal and escaping symlinks. Test corrupt gzip data and oversized payloads.
2. Reproduce simple-1 Unicode case conversion and letter/number boundaries. Compare Rust and Go on expanding lowercase mappings, combining marks and non-ASCII numbers. Preserve punctuation loss in this profile.
3. Load only needed shards. Enumerate the union of prefix expansions once per term, score in specified order, respect v1 BM25 statistics, resolve ties by ID and fetch only selected fragments. Use the spec's numeric tolerance and identical ranking. Verify optional trigram and bounded prefix edit-distance fallback on missing prefixes.
4. Compare every reference query in Rust, Go and JavaScript. Include empty input, ties, duplicate tokens, missing optional shards, nonpositive limits and invalid manifests. Require a conformance run before performance work. A future Rust builder must produce equivalent results in both existing readers.

## Phase 2 — application profiles

Keep the core usable in memory with caller-owned records. Gate static JSON/gzip, shell analysis and optional fuzzy indexes separately. Avoid a dependency on any specific TUI or persistent store. Provide a simple scan implementation as the correctness oracle.

- **Query planning** produces structured required fragments, exact phrases, excluded terms and optional alternatives. Default Recursh queries require contiguous literal fragments in any order. Initially split on whitespace with case-sensitive matching. Preserve flags, slashes, equals signs, Unicode and original bytes for display. Provide explicit case policy. Never evaluate shell text.
- **Candidate generation** offers reverse scan and sorted prefix dictionaries first. Compare trigram postings for arbitrary substrings with final literal verification. Short fragments need a scan or dedicated path. Use edit distance only on opt-in. Never silently broaden strict results.
- **Eligibility** runs before ranking, top-K and deduplication. The application supplies already authorised data and structured predicates. Commands can be further tokenised into executable, flag, value and path components. Preserve an exact representation alongside these optional fields.
- **Ordering** exposes a lazy ordered cursor with stable IDs and deterministic tie-breaks. Strict recency never takes a relevance shortlist. Merge ordered cursors with backfill for duplicates. Keep relevance, frequency and context scoring separate. For multiple BM25 corpora offer shared statistics or rank fusion with explicitly different semantics.
- **Updates** use immutable snapshots plus a small mutable delta. Specify replacement, deletion and cancellation for interactive queries. A query sees one generation. Suppression, trust changes and lock events invalidate visible results immediately, including stale asynchronous responses.

## Deferred example — optional metadata picker

Start with a small, in-memory picker operating on labels of unlocked items a caller can already list. Opt into provider names, usernames or domains only after a metadata privacy review. Never pass passwords, TOTP seeds, private keys, notes or arbitrary attributes to the matcher. Return opaque identifiers and highlights. Disambiguate similar labels by provider. Require explicit choice before retrieval. Disable query logging, persistent indexes and result caches across locks.

Preserve [existing glob and exact matching](https://github.com/jmylchreest/rosec/blob/main/rosec-secret-service/src/state.rs#L1993). Test duplicate labels, provider removal, lock during typing, revoked access and a deliberately misspelled label. Compare top-five recall, keystrokes and latency with current glob search. If a plain filtered scan performs equally well, use it.

## Benchmark and upstream gate

Use the adjacent [acceptance corpus](../history-cases.json) first. Generate 100k and 1M event sets with distinct and repeated commands. Include rare tokens, paths, flags, typos, empty queries, misses, mixed case, out-of-order fragments and very common one-character inputs. Test across 1, 10 and 100 writers. Verify output against the oracle before timing.

Compare Go Colophon, Rust v1, literal scan, indexed fragments and Atuin. For Atuin test default fuzzy, quoted exact terms and interactive daemon-fuzzy separately. Normalise display direction and compare actual selected results. Report cold load, per-keystroke p50/p95/p99, allocations, RSS, index bytes, ingest, deletion and rebuild times. Measure relevance using labelled queries, false positives, recall at 5 and first correct rank. Do not treat different semantics as equivalent speed tests.

Prior local trials measured 1.25–4.45 ms for a minimal Rust scan and 12.71–48.23 ms for the Atuin CLI over 100k synthetic entries. Those trials omitted metadata, encryption, deduplication and interactive daemon operation from the scan. They motivate an experiment and establish no product advantage.

Only propose an Atuin PR if the trial demonstrates a reproducible user-visible gap, acceptable dependency cost and compatible existing syntax. Start with a small behaviour proposal and comparative tests. Defer publishing crates or opening issues until the names, licence and scope are agreed.

## Optional scale experiment

Only after normal workloads are measured, use a reproducible generator and explicit disk and RAM budgets for 10M, 100M and optionally 1B records. Measure latency against selectivity, index size and partition count. Report misses and cold starts separately. This is performance research, never a shell-history release requirement.
