package indicis

import "github.com/jmylchreest/indicis/go/internal/native"

// Fusion specifies how to combine engine rankings within one collection.
type Fusion = native.Fusion

const (
	RRF         = native.RRF
	WeightedRRF = native.WeightedRRF
	WeightedSum = native.Sum
	WeightedMax = native.Max
)

// Candidate identifies an authorised document in one engine's ordered results.
type Candidate = native.Candidate

// Ranking supplies one engine's candidates and a weight in (0,100]. Use 1 for RRF.
type Ranking = native.Ranking

// Collection groups engine rankings with a shared document identity space.
type Collection = native.Collection

// Contribution reports an engine's one-based rank and weighted value.
type Contribution = native.Contribution

// ComposedHit identifies a source-local result with its scoring evidence.
type ComposedHit = native.ComposedHit

// Compose fuses each collection in Rust, then interleaves collections in source
// order. Zero limit returns all hits. Supply only authorised, deduplicated lists.
func Compose(collections []Collection, limit int) ([]ComposedHit, error) {
	return native.Compose(collections, limit)
}
