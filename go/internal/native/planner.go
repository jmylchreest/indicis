package native

import "context"

type Engine string

const (
	Scan     Engine = "scan"
	Trigram  Engine = "trigram"
	Terms    Engine = "terms"
	Equality Engine = "equality"
)

type Capability struct {
	Engine            Engine
	Fields, Operators string
	Exact             bool
	Version           uint8
}

type OffloadOptions struct {
	Dir      string `json:"dir"`
	MaxBytes uint64 `json:"max_bytes"`
}

type ResidentOptions struct {
	TrigramFields []string        `json:"trigram_fields,omitempty"`
	Shared        *Budget         `json:"-"`
	Offload       *OffloadOptions `json:"-"`
	Engines       []Engine        `json:"engines,omitempty"`
	Prepare       bool            `json:"prepare"`
	Budget        uint64          `json:"budget"`
}

type Selection struct {
	Generation *uint64  `json:"generation,omitempty"`
	Engines    []Engine `json:"engines,omitempty"`
	Union      bool     `json:"union"`
}

type Timing struct {
	MarshalNS, CallNS, CopyNS, UnmarshalNS int64
}

type Diagnostics struct {
	FilterRows            int    `json:"filter_rows"`
	FilterFirstChunks     int    `json:"filter_first_chunks"`
	LexicalFirstChunks    int    `json:"lexical_first_chunks"`
	Strategy              string `json:"strategy"`
	EstimatedRows         int    `json:"estimated_rows"`
	MaskPositionsExamined int    `json:"mask_positions_examined"`
	ChunksReused          int    `json:"chunks_reused"`
	Engines               []Engine
	Fallback              []string
	Generation            uint64
	IndexBytes            uint64 `json:"index_bytes"`
	ChunksSkipped         int    `json:"chunks_skipped"`
	RowsVisited           int    `json:"rows_visited"`
	RecordsMaterialised   int    `json:"records_materialised"`
	FieldsTokenised       int    `json:"fields_tokenised"`
	PreparedFields        int    `json:"prepared_fields"`
	PostingsRead          int    `json:"postings_read"`
	CandidatesScored      int    `json:"candidates_scored"`
	HitsReturned          int    `json:"hits_returned"`
	SelectionNS           uint64 `json:"selection_ns"`
	MatchingNS            uint64 `json:"matching_ns"`
	RankingNS             uint64 `json:"ranking_ns"`
	EncodeNS              uint64 `json:"encode_ns"`
	OffloadBytes          uint64 `json:"offload_bytes"`
	Offloads              uint64 `json:"offloads"`
	Reloads               uint64 `json:"reloads"`
	OffloadFallbacks      uint64 `json:"offload_fallbacks"`
	Timing
}

type operation struct {
	Op     string `json:"op"`
	Action string `json:"action"`
	ID     uint64 `json:"id,omitempty"`
}

func Capabilities() ([]Capability, error) {
	var out []Capability
	err := call(operation{"ranked", "capabilities", 0}, nil, &out)
	return out, err
}

func (r *Resident) Configure(ctx context.Context, options ResidentOptions) error {
	r.mu.RLock()
	defer r.mu.RUnlock()
	if r.id == 0 {
		return ErrClosed
	}
	var shared *pool
	if options.Shared != nil {
		if options.Shared.p.ID == 0 {
			return ErrInvalid
		}
		shared = &options.Shared.p
	}
	return call(struct {
		operation
		Pool        *pool           `json:"pool,omitempty"`
		Offload     *OffloadOptions `json:"offload,omitempty"`
		Options     ResidentOptions `json:"options"`
		Cancellable bool            `json:"cancellable,omitempty"`
	}{operation{"ranked", "configure", r.id}, shared, options.Offload, options, ctx.Done() != nil}, &host{ctx: ctx}, nil)
}

func SearchWith[Q, R any](ctx context.Context, r *Resident, query Q, selection Selection, diagnostics bool) (R, *Diagnostics, error) {
	var zero R
	r.mu.RLock()
	defer r.mu.RUnlock()
	if r.id == 0 {
		return zero, nil, ErrClosed
	}
	req := struct {
		operation
		Query       Q         `json:"query"`
		Selection   Selection `json:"selection"`
		Diagnostics bool      `json:"diagnostics"`
		Cancellable bool      `json:"cancellable,omitempty"`
	}{operation{"ranked", "search", r.id}, query, selection, diagnostics, ctx.Done() != nil}
	var out struct {
		Result      R
		Diagnostics *Diagnostics
		EncodeNS    uint64 `json:"encode_ns"`
	}
	h := &host{ctx: ctx, sensitive: true}
	if diagnostics {
		h.timing = new(Timing)
	}
	if err := call(req, h, &out); err != nil {
		return zero, nil, err
	}
	if diagnostics {
		if out.Diagnostics == nil {
			return zero, nil, ErrInvalid
		}
		out.Diagnostics.Timing = *h.timing
		out.Diagnostics.EncodeNS = out.EncodeNS
	}
	return out.Result, out.Diagnostics, nil
}

func Explain[Q any](r *Resident, query Q, selection Selection) (Diagnostics, error) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	var d Diagnostics
	if r.id == 0 {
		return d, ErrClosed
	}
	err := call(struct {
		operation
		Query     Q         `json:"query"`
		Selection Selection `json:"selection"`
	}{operation{"ranked", "explain", r.id}, query, selection}, nil, &d)
	return d, err
}

// BuildCapabilities reports modules in the loaded library.
func BuildCapabilities() ([]string, error) {
	var out []string
	err := call(operation{"ranked", "build_capabilities", 0}, nil, &out)
	return out, err
}
