package indicis

import (
	"encoding/json"
	"errors"
	"math"
	"os"
	"testing"
)

func TestCompose(t *testing.T) {
	var f struct {
		Collections []Collection
		Expected    []ComposedHit
	}
	data, err := os.ReadFile("../crates/indicis/tests/composition.json")
	if err != nil {
		t.Fatal(err)
	}
	if err = json.Unmarshal(data, &f); err != nil {
		t.Fatal(err)
	}
	for _, limit := range []int{0, 2} {
		got, err := Compose(f.Collections, limit)
		want := f.Expected
		if limit != 0 {
			want = want[:limit]
		}
		if err != nil || len(got) != len(want) {
			t.Fatalf("compose: %v %v", got, err)
		}
		for i, h := range got {
			w := want[i]
			if h.Source != w.Source || h.ID != w.ID || math.Abs(h.Score-w.Score) > 1e-12 || len(h.Contributions) != 2 {
				t.Fatalf("hit %d: %+v", i, h)
			}
		}
	}
	c := f.Collections[:1]
	for strategy, want := range map[Fusion]float64{WeightedMax: 900, WeightedSum: 900.003} {
		c[0].Fusion = strategy
		got, err := Compose(c, 1)
		if err != nil || len(got) != 1 || got[0].ID != "a" || math.Abs(got[0].Score-want) > 1e-10 {
			t.Fatalf("%s: %v %v", strategy, got, err)
		}
	}
	c[0].Fusion = "unknown"
	if _, err = Compose(c, 1); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unknown rule: %v", err)
	}
	c[0].Fusion = WeightedRRF
	c[0].Inputs[0].Ranked[1].ID = "same"
	if _, err = Compose(c, 1); !errors.Is(err, ErrInvalid) {
		t.Fatalf("duplicate: %v", err)
	}
}
