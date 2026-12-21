# Prefix and edit-distance dictionary experiment

**Keep sorted ranges as the baseline.** For AIDE typing, sorted terms reached
the target in 37 µs. Radix took 44 µs with almost 13 times the retained
memory. Reconsider an immutable FST for a memory-constrained, read-mostly
vocabulary whose compressed representation enables an otherwise unaffordable
index. Its fast startup and compact representation came with slower enumeration
and rebuilds here. Defer both dependencies in the shipping module.

## Reproduce

Run from the [isolated Go module](../../benches/dictionary) using a local
AIDE checkout at 15d64a1 for the final command.

```sh
go mod verify
go test -race -count=1 .
MEASURE=1 GOMAXPROCS=1 go test -count=1 -v .
AIDE_GO="$HOME/src/aide/aide" MEASURE=1 GOMAXPROCS=1 go test -count=1 -v .
```

The experiment's Go API exposes `Capabilities()`, `MaxEdits` and
`Normalization`. Use `Build(name, Vocabulary(words))` and call
`Expand(ctx, query, edits, limit)`. The experimental `fold-nfc-1` profile
uses case folding followed by NFC with x/text v0.28.0. It indexes whole
names. Each unique term has one ID in UTF-8 order pointing to shared postings.
Zero edits means literal prefix. One or two edits allow insertion, deletion
or substitution of Unicode scalars against any prefix, including empty.
The test oracle independently checks a full distance matrix. All fuzzy
implementations scan terms with the same rolling row and early rejection.
This measures traversal overhead and leaves automaton pruning for future work.

A zero limit permits exhaustive expansion. An empty prefix can match every
term. A positive limit counts matching terms. Overflow, negative limits and
unsupported edit counts return `ErrLimit` without partial results. Hosts may
explicitly retry broad queries with limit zero or choose a scan. Cancellation
is checked before expansion and between terms. These controls belong to the
experiment only. Production capabilities and normalisation remain unchanged.

## Measurements

Linux amd64, Ryzen AI 5 340, Go 1.27.5, shared machine under variable load.
Times are indicative medians, with 15 samples for construction and 101 for
queries. The synthetic corpus has 20,001 terms with repetitive decimal suffixes.
AIDE contributes 2,268 unique function and method names from non-test Go
files. Both include GetContainingSymbol.

| Corpus | Dictionary | Heap B/term | Startup µs | Build µs | Merge µs |
| --- | --- | ---: | ---: | ---: | ---: |
| AIDE | Sorted | 35.8 | 61 | 56 | 674 |
| AIDE | Vellum FST | 10.9 | 2.2 | 7353 | 6883 |
| AIDE | Immutable radix | 454.3 | 3361 | 6131 | 6850 |
| Synthetic | Sorted | 26.6 | 398 | 85 | 5102 |
| Synthetic | Vellum FST | 0.1 | 0.49 | 2825 | 8721 |
| Synthetic | Immutable radix | 430.6 | 66800 | 58308 | 49142 |

Heap estimates use the retained heap difference across ten independent
loads after GC and exclude shared postings. The unusually compressible
synthetic FST illustrates why realistic names matter. Startup copies an
in-memory FST image or splits newline-separated names and builds the index.
Build starts with sorted normalised terms. Merge adds 1% new names,
sorts, deduplicates and rebuilds immutable IDs. It excludes posting rewrites
and disk I/O. Noise can make a merge look faster than a build.

| Corpus | Dictionary | G µs | Get µs | Full µs | One edit µs | First useful µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| AIDE | Sorted | 9.9 | 12.4 | 0.78 | 509 | 37 |
| AIDE | FST | 172 | 163 | 6.46 | 3032 | 558 |
| AIDE | Radix | 12.5 | 14.2 | 1.01 | 854 | 44 |
| Synthetic | Sorted | 72 | 66 | 0.67 | 4476 | 209 |
| Synthetic | FST | 463 | 577 | 7.29 | 10051 | 1874 |
| Synthetic | Radix | 57 | 74 | 0.64 | 7483 | 281 |

Full uses GetContainingSymbol and one edit removes the first letter a.
Get returned 345 AIDE terms and 2,501 synthetic terms. Typing replays every
prefix. First useful time sums work through the first top-ten appearance
of the definition in `pkg/store/code.go`, excluding human pauses. Postings
break ties by file and declaration order. All three reached it at GetCon
with final rank 7 on AIDE, and GetC with final rank 1 on synthetic names.
This measures lexical expansion and posting order without application scoring.
