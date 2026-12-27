package indicis

import (
	"errors"
	"testing"
)

func TestRecommendLayout(t *testing.T) {
	large := LayoutSample{BlockRows: 4096, Candidates: 2, ExaminedRows: 4096, DecodedBytes: 1000, PeakBytes: 512}
	small := LayoutSample{BlockRows: 128, Pages: PageLayout{Bytes: 16384}, Candidates: 2, ExaminedRows: 128, DecodedBytes: 100, LocatorBytes: 20, PeakBytes: 128}
	check := func(name string, a, b, want LayoutSample, budget uint64) {
		t.Helper()
		got, e := RecommendLayout([]LayoutSample{a, b}, budget)
		if e != nil || got.Sample != want || got.CandidateDensity != float64(want.Candidates)/float64(want.ExaminedRows) {
			t.Fatal(name, got, e)
		}
	}
	check("sparse", large, small, small, 512)
	small.RewriteBytes = 900
	check("mixed", large, small, large, 512)
	check("constrained", large, small, small, 128)
	small.RewriteBytes = 0
	large.Candidates, small.Candidates, small.ExaminedRows = 4096, 4096, 4096
	small.DecodedBytes = 990
	check("dense with locator", large, small, large, 512)
	clustered := small
	clustered.Pages.Cluster = "source"
	clustered.DecodedBytes = 800
	check("clustered", small, clustered, clustered, 512)
	if _, e := RecommendLayout([]LayoutSample{small}, 127); !errors.Is(e, ErrLimit) {
		t.Fatal(e)
	}
	small.RewriteBytes = ^uint64(0)
	if _, e := RecommendLayout([]LayoutSample{small}, 512); !errors.Is(e, ErrInvalid) {
		t.Fatal(e)
	}
}
