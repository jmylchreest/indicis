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
These synthetic results do not establish demand for that change. Real
current-file, package and repository traces remain downstream validation.
