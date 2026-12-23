package native

import "unicode/utf8"

type Fusion string

const (
	RRF         Fusion = "rrf"
	WeightedRRF Fusion = "weighted-rrf"
	Sum         Fusion = "sum"
	Max         Fusion = "max"
)

type Candidate struct {
	ID    string  `json:"id"`
	Score float64 `json:"score"`
}

type Ranking struct {
	Engine string      `json:"engine"`
	Weight float64     `json:"weight"`
	Ranked []Candidate `json:"ranked"`
}

type Collection struct {
	Source string    `json:"source"`
	Fusion Fusion    `json:"fusion"`
	Inputs []Ranking `json:"inputs"`
}

type Contribution struct {
	Engine string  `json:"engine"`
	Rank   uint32  `json:"rank"`
	Value  float64 `json:"value"`
}

type ComposedHit struct {
	Source        string         `json:"source"`
	ID            string         `json:"id"`
	Score         float64        `json:"score"`
	Contributions []Contribution `json:"contributions"`
}

func Compose(collections []Collection, limit int) ([]ComposedHit, error) {
	// encoding/json repairs invalid UTF-8, which could silently merge distinct IDs.
	wire := make([]Collection, len(collections))
	for i, c := range collections {
		if !utf8.ValidString(c.Source) {
			return nil, ErrInvalid
		}
		wire[i] = c
		switch c.Fusion {
		case RRF, WeightedRRF, Sum, Max:
			wire[i].Fusion += "-v1"
		}
		wire[i].Inputs = append([]Ranking{}, c.Inputs...)
		for j, r := range c.Inputs {
			if !utf8.ValidString(r.Engine) {
				return nil, ErrInvalid
			}
			if r.Ranked == nil {
				wire[i].Inputs[j].Ranked = []Candidate{}
			}
			for _, hit := range r.Ranked {
				if !utf8.ValidString(hit.ID) {
					return nil, ErrInvalid
				}
			}
		}
	}
	var hits []ComposedHit
	err := call(struct {
		operation
		Collections []Collection `json:"collections"`
		Limit       int          `json:"limit"`
	}{operation{"ranked", "compose", 0}, wire, limit}, &host{sensitive: true}, &hits)
	return hits, err
}
