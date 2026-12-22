package indicis

// Explanation describes how a ranked hit compares with its predecessor.
// For weighted and reciprocal_rank scoring, the three contributions sum
// to Hit.Score up to floating-point rounding. Other orders use a sort key.
type Explanation struct {
	Lexical     float64  `json:"lexical"`
	Vector      float64  `json:"vector"`
	Context     float64  `json:"context"`
	LexicalRank int      `json:"lexical_rank"`
	VectorRank  int      `json:"vector_rank"`
	Transform   string   `json:"transform"`
	DecidedBy   string   `json:"decided_by"`
	Fields      []string `json:"fields"`
	Truncated   bool     `json:"truncated"`
}
