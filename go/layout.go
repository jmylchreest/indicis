package indicis

import (
	"math/bits"
	"unicode/utf8"
)

// LayoutSample measures one replay of the same workload on a candidate layout.
// Include all reads and mutations in the replay. DecodedBytes excludes locator
// traffic. LocatorBytes includes all locator reads (zero when unused).
type LayoutSample struct {
	BlockRows                                int
	Pages                                    PageLayout
	Candidates, ExaminedRows                 uint64
	DecodedBytes, LocatorBytes, RewriteBytes uint64
	PeakBytes                                uint64
}

// LayoutAdvice describes a measured configuration. WorkBytes is a proxy for
// total byte processing, not physical device traffic or elapsed time.
type LayoutAdvice struct {
	Sample           LayoutSample
	WorkBytes        uint64
	CandidateDensity float64
}

// RecommendLayout minimises combined read and rewrite bytes within the supplied
// peak memory limit. Ties prefer denser access, then lower peak memory and
// finally input order. No settings are changed.
func RecommendLayout(samples []LayoutSample, budget uint64) (LayoutAdvice, error) {
	if len(samples) == 0 || budget == 0 {
		return LayoutAdvice{}, ErrInvalid
	}
	var best LayoutAdvice
	for _, s := range samples {
		p := s.Pages
		if s.BlockRows < 1 || s.BlockRows > 4096 || !p.validLayout() || s.PeakBytes == 0 || s.Candidates != samples[0].Candidates || s.Candidates > s.ExaminedRows {
			return LayoutAdvice{}, ErrInvalid
		}
		reads, a := bits.Add64(s.DecodedBytes, s.LocatorBytes, 0)
		work, b := bits.Add64(reads, s.RewriteBytes, 0)
		if a|b != 0 {
			return LayoutAdvice{}, ErrInvalid
		}
		if s.PeakBytes > budget {
			continue
		}
		if best.Sample.BlockRows != 0 {
			if work > best.WorkBytes {
				continue
			}
			if work == best.WorkBytes {
				prev := best.Sample
				if s.ExaminedRows > prev.ExaminedRows || s.ExaminedRows == prev.ExaminedRows && s.PeakBytes >= prev.PeakBytes {
					continue
				}
			}
		}
		best = LayoutAdvice{Sample: s, WorkBytes: work}
		if s.ExaminedRows != 0 {
			best.CandidateDensity = float64(s.Candidates) / float64(s.ExaminedRows)
		}
	}
	if best.Sample.BlockRows == 0 {
		return LayoutAdvice{}, ErrLimit
	}
	return best, nil
}

func (p PageLayout) validLayout() bool {
	return p.Bytes >= 0 && p.Bytes <= 1<<20 && len(p.Cluster) <= 256 && len(p.Number) <= 256 && utf8.ValidString(p.Cluster) && utf8.ValidString(p.Number)
}

// LayoutTrial measures a replay including open, queries, locator maintenance and writes.
type LayoutTrial struct {
	Pages                                     PageLayout
	Locator                                   bool
	Keys, ElapsedNS, PeakBytes, TransferBytes uint64
}

// RecommendMeasuredLayout selects by elapsed time under a memory ceiling.
// Verify identical queries and results before comparing. Ties prefer fewer
// transferred bytes, then less memory. No store settings are changed.
func RecommendMeasuredLayout(trials []LayoutTrial, budget uint64) (LayoutTrial, error) {
	var best LayoutTrial
	if len(trials) == 0 || budget == 0 {
		return best, ErrInvalid
	}
	for _, t := range trials {
		if !t.Pages.validLayout() || t.Keys == 0 || t.Keys != trials[0].Keys || t.PeakBytes == 0 || t.ElapsedNS == 0 {
			return LayoutTrial{}, ErrInvalid
		}
		if t.PeakBytes > budget {
			continue
		}
		if best.Keys == 0 || t.ElapsedNS < best.ElapsedNS || t.ElapsedNS == best.ElapsedNS && (t.TransferBytes < best.TransferBytes || t.TransferBytes == best.TransferBytes && t.PeakBytes < best.PeakBytes) {
			best = t
		}
	}
	if best.Keys == 0 {
		return best, ErrLimit
	}
	return best, nil
}
