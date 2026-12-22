# Ambiguous definitions

Run `cd go && CGO_ENABLED=0 go test -count=1 -v -run TestContextJudgements .`.
Eight multilingual names each have five eligible definitions, with rotated
tie-breaking IDs and an excluded namespace. The judge alone sees target IDs.
The same fixed 0.25 boost for implementation, then an additional 0.25 for
the local package, applies regardless of intent. All five candidates have
identical text so changing text field weight cannot separate them.

Each cell gives top-one hits out of eight and MRR@10.

| Target | Default | Role | Role and package |
| --- | --- | --- | --- |
| Local implementation | 1 / .383 | 4 / .750 | 8 / 1.000 |
| Other package implementation | 2 / .498 | 4 / .750 | 0 / .331 |
| Declaration | 2 / .515 | 0 / .285 | 0 / .327 |
| Local substring | 1 / .383 | 4 / .750 | 8 / 1.000 |

All eight absent controls returned zero hits under every policy. The test
compares complete results against scan and denies hidden field projection.
Use host preferences only for known intent. Keep default ties unchanged.
A graded path-distance signal would require host metadata or a new input.
These synthetic results do not establish demand for that change.

## AIDE source replay

The [optional Go test](../../go/testdata/aide_context_test.go) reads a Git
archive at AIDE revision `15d64a1c76fdd99f301a86835cd9254f77e5f625`.
Export `AIDE_ROOT` to a local checkout containing that commit. Run from the
Indicis root with a private temporary directory in `TMPDIR`.

```sh
cd go
overlay=$(mktemp "$TMPDIR/context.XXXXXX")
printf '{"Replace":{"%s/aide_context_test.go":"%s/testdata/aide_context_test.go"}}' "$PWD" "$PWD" > "$overlay"
CGO_ENABLED=0 go test -overlay="$overlay" -count=1 -v -run '^TestAIDEScopes$' .
rm -- "$overlay"
```

This is an offline replay on real source with simulated cursor locations.
It uses 4,233 Go methods and named interface members extracted from syntax
trees, including tests. Methods on simple named or pointer receivers whose
type contains `mock` ignoring case are mocks. Other such methods count as
implementations, including adapters. Named interface members count as
declarations. Only names are searched. Opaque deterministic IDs derived
from source position settle ties.

Each of 12 code-store method names, including `SearchSymbols`, was queried
from all three `Stats` locations on CodeStore, CodeIndexStore and
mockCodeIndexStore. File and package scopes restrict eligibility by the
cursor file or directory. Repository scope is unrestricted. The same three
judges run after every search, using owner, name and target path. Target
paths never select the cursor or enter the ranking preference. The sole
boost adds 0.25 to all implementations regardless of the desired role.

Denominators count eligible target and cursor pairs. The same repository
query repeats for three origins. The store implementation and interface
share a directory and the mock lives elsewhere. Each cell shows top-one
hits and MRR@10. Drops count lower ranks among the complete returned set.

| Scope | Target | Default | Implementation boost | Drops |
| --- | --- | --- | --- | ---: |
| Repository | Implementation | 6/36, .352 | 6/36, .440 | 0 |
| Repository | Declaration | 9/36, .463 | 0/36, .191 | 33 |
| Repository | Mock | 6/36, .390 | 0/36, .182 | 27 |
| Package | Implementation | 8/24, .667 | 24/24, 1.000 | 0 |
| Package | Declaration | 16/24, .833 | 0/24, .500 | 16 |
| Package | Mock | 10/12, .903 | 5/12, .667 | 5 |
| File | Each role | 12/12, 1.000 | 12/12, 1.000 | 0 |

The test checks scoped results against forced scan and compares IDs with
the unboosted selection. A fixed preference helps implementation lookup
within the package but hurts declaration and mock lookup. File scope
already resolves these ambiguities. Keep intent selection in the host.
These measurements concern context only, independently of BM25F and
tokenization experiments.
