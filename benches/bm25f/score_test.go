package bm25f

import (
	"bytes"
	"encoding/json"
	"math"
	"os/exec"
	"strings"
	"testing"
)

type Document struct {
	ID, Name, Body, Scope string
	Allowed               bool
}
type Profile struct {
	K1                 float64
	B                  [2]float64
	SharedLength       bool
	PerFieldSaturation bool
	NameBonus          float64
	Literal            bool
}
type Experiment struct {
	Docs    []Document
	Scope   string
	Queries []string
	Profile Profile
}
type Explanation struct {
	DF           int
	IDF          float64
	TF, Length   [2]int
	Adjusted     [2]float64
	Contribution float64
}
type Hit struct {
	ID           string
	Score, Bonus float64
	Terms        []Explanation
}
type Result struct {
	Hits     []Hit
	MedianNS int64
}

func run(t *testing.T, e Experiment) []Result {
	t.Helper()
	data, err := json.Marshal(e)
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command("target/release/indicis-bm25f-evaluation")
	cmd.Stdin = bytes.NewReader(data)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("%v %s", err, out)
	}
	var results []Result
	if err = json.Unmarshal(out, &results); err != nil {
		t.Fatal(err)
	}
	if len(results) != len(e.Queries) {
		t.Fatalf("got %d queries, want %d", len(results), len(e.Queries))
	}
	return results
}

func TestScores(t *testing.T) {
	docs := []Document{
		{"b", "rare", "rare rare", "x", true},
		{"a", "rare", "rare rare", "x", true},
		{"c", "", "common " + strings.Repeat("word ", 9999), "x", true},
		{"d", "", "", "x", true},
		{"e", "rare", "", "x", false},
		{"f", "rare", "", "y", true},
	}
	p := Profile{K1: 1.2, B: [2]float64{0.25, 0.75}, NameBonus: 2}
	got := run(t, Experiment{docs, "x", []string{"rare", "common"}, p})
	if len(got[0].Hits) != 2 || got[0].Hits[0].ID != "a" || got[0].Hits[1].ID != "b" {
		t.Fatal(got)
	}
	// Four visible rows, average lengths 0.5 and 2501, df=2 and df=1.
	tf := 4/1.25 + 2/(0.25+0.75*2/2501)
	long := 1 / (0.25 + 0.75*10000/2501)
	for i, want := range []float64{math.Log(2)*2.2*tf/(1.2+tf) + 2, math.Log(10.0/3) * 2.2 * long / (1.2 + long)} {
		h := got[i].Hits[0]
		if math.Abs(h.Score-want) > 1e-10 || len(h.Terms) != 1 || h.Terms[0].DF != 2-i || math.Abs(h.Terms[0].Contribution+h.Bonus-want) > 1e-10 {
			t.Fatal(h, want)
		}
	}
}
