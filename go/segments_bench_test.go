package indicis

import (
	"context"
	"fmt"
	"strconv"
	"testing"
)

// Match the data distribution and queries in crates/indicis/benches/candidates.rs.
func BenchmarkCandidates(b *testing.B) {
	for _, history := range []struct{ rows, unique int }{{100_000, 100_000}, {1_000_000, 10_000}} {
		b.Run(strconv.Itoa(history.rows), func(b *testing.B) {
			commands := make([]string, history.unique)
			for i := range commands {
				command := "cargo build"
				if i%10 == 0 {
					command = "git status"
				}
				commands[i] = fmt.Sprintf("%s project-%05d", command, i)
			}
			records := make([]Record, history.rows)
			for i := range records {
				records[i] = Record{Namespace: "shell", ID: strconv.Itoa(i), Text: commands[i%history.unique]}
			}
			seg, err := BuildSegment(records, nil)
			if err != nil {
				b.Fatal(err)
			}
			view, err := FromDisjoint(seg)
			if err != nil {
				b.Fatal(err)
			}
			for _, tc := range []struct {
				name  string
				query CandidateQuery
				want  int
			}{
				{"prefix", Prefix("git "), history.rows / 10},
				{"specific", Prefix("git status project-00000"), history.rows / history.unique},
				{"subsequence", Subsequence("gst"), history.rows / 10},
				{"single", Subsequence("g"), history.rows},
				{"miss", Subsequence("xyz"), 0},
			} {
				b.Run(tc.name, func(b *testing.B) {
					b.ReportAllocs()
					for i := 0; i < b.N; i++ {
						n := 0
						err := view.Candidates(context.Background(), tc.query, func(Key) bool { return true }, func(Key) bool { n++; return true })
						if err != nil || n != tc.want {
							b.Fatalf("got %d, %v, want %d", n, err, tc.want)
						}
					}
				})
			}
		})
	}
}

// BenchmarkHistoryUpdates includes the key projection excluded from warm scans.
// Each append starts with a fresh one-layer history and replaces one key.
func BenchmarkHistoryUpdates(b *testing.B) {
	records := make([]Record, 100000)
	for i := range records {
		records[i] = Record{Namespace: "shell", ID: strconv.Itoa(i), Text: "git status " + strconv.Itoa(i%10000)}
	}
	base, err := BuildSegment(records, nil)
	if err != nil {
		b.Fatal(err)
	}
	delta, err := BuildSegment([]Record{{Namespace: "shell", ID: "0", Text: "git log"}}, nil)
	if err != nil {
		b.Fatal(err)
	}
	for _, step := range []string{"build", "open", "append"} {
		b.Run(step, func(b *testing.B) {
			b.ReportAllocs()
			for i := 0; i < b.N; i++ {
				if step == "build" {
					if _, err := BuildSegment(records, nil); err != nil {
						b.Fatal(err)
					}
					continue
				}
				if step == "append" {
					b.StopTimer()
				}
				view, err := FromDisjoint(base)
				if err != nil {
					b.Fatal(err)
				}
				if step == "append" {
					b.StartTimer()
					if err = view.Append(delta); err != nil {
						b.Fatal(err)
					}
				}
				if view.Count() != len(records) {
					b.Fatal(view.Count())
				}
			}
		})
	}
}
