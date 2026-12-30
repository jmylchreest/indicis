package native

import "encoding/json"

// The tagged requests here and in history.go mirror Request in crates/native/src/bindings.rs.
func Analyse(profile, text string) ([]string, error) {
	req := struct {
		Op      string `json:"op"`
		Profile string `json:"profile"`
		Text    string `json:"text"`
	}{"analyse", profile, text}
	var terms []string
	err := call(req, nil, &terms)
	return terms, err
}

type Document struct {
	ID    string            `json:"id"`
	URL   string            `json:"url"`
	Title string            `json:"title"`
	Body  string            `json:"body"`
	Meta  map[string]string `json:"meta,omitempty"`
}

type Publication struct {
	Docs       []Document          `json:"docs"`
	Profile    string              `json:"profile"`
	Manifest   string              `json:"manifest"`
	K1         float64             `json:"k1"`
	B          float64             `json:"b"`
	Fuzzy      bool                `json:"fuzzy"`
	Passages   bool                `json:"passages"`
	AllowLarge bool                `json:"allow_large"`
	Tokens     map[string][]string `json:"tokens"`
}

func Publish(p Publication, put func(string, []byte) error) error {
	req := struct {
		Op string `json:"op"`
		Publication
	}{"publish", p}
	return call(req, &host{Put: put}, nil)
}

type collectionPublication struct {
	Publication Publication     `json:"publication"`
	Collection  json.RawMessage `json:"collection"`
	Compact     json.RawMessage `json:"compact,omitempty"`
}

// PublishCollection requires explicit native support. Older libraries reject this operation.
func PublishCollection(p Publication, collection, compact json.RawMessage, put func(string, []byte) error) error {
	req := struct {
		Op string `json:"op"`
		collectionPublication
	}{"publish_collection", collectionPublication{p, collection, compact}}
	if compact != nil {
		req.Op = "publish_compact"
	}
	return call(req, &host{Put: put}, nil)
}

func QueryCompact[Card any](p Publication, collection, compact json.RawMessage, query string, limit int, plan string) ([]Hit[Card], error) {
	req := struct {
		Op     string                `json:"op"`
		Source collectionPublication `json:"source"`
		Query  string                `json:"query"`
		Limit  int                   `json:"limit"`
		Plan   string                `json:"plan"`
	}{"query_compact", collectionPublication{p, collection, compact}, query, max(0, limit), plan}
	var hits []Hit[Card]
	err := call(req, nil, &hits)
	return hits, err
}

type Reader struct {
	Count    int
	snapshot *handle
	manifest string
	get      func(string) ([]byte, error)
}

func Open(manifest string, eager bool, get func(string) ([]byte, error)) (*Reader, error) {
	req := struct {
		Op       string `json:"op"`
		Manifest string `json:"manifest"`
		Eager    bool   `json:"eager"`
		Metadata bool   `json:"metadata"`
	}{"open", manifest, eager, true}
	var info struct {
		ID    uint64
		Count int
	}
	if err := call(req, &host{Get: get}, &info); err != nil {
		return nil, err
	}
	id := info.ID
	r := &Reader{Count: info.Count, manifest: manifest, snapshot: newHandle(id)}
	if id == 0 {
		r.get = get
	}
	return r, nil
}

func (r *Reader) Close() { r.snapshot.close() }

func (r *Reader) Closed() bool {
	r.snapshot.mu.Lock()
	defer r.snapshot.mu.Unlock()
	return r.snapshot.closed
}

func (r *Reader) PostingFiles(query, plan string, manifest []byte) ([]string, error) {
	if r.Closed() {
		return nil, ErrClosed
	}
	req := struct {
		Op       string `json:"op"`
		Manifest string `json:"manifest"`
		Query    string `json:"query"`
		Plan     string `json:"plan"`
	}{"routes", r.manifest, query, plan}
	var paths []string
	err := call(req, &host{Get: func(string) ([]byte, error) { return manifest, nil }}, &paths)
	return paths, err
}

type Hit[Card any] struct {
	ID    string
	Score float64
	Card  Card
}

// A nil terms slice selects Rust tokenisation. An empty slice is a custom
// analyser's explicit decision that the query has no terms.
func Search[Card any](r *Reader, query string, limit int, terms []string, plan string, equal map[string]string) ([]Hit[Card], error) {
	id, err := r.snapshot.acquire()
	if err != nil {
		return nil, err
	}
	defer r.snapshot.release()
	op := "query"
	if equal != nil {
		op = "query_equal"
	}
	req := struct {
		Op       string            `json:"op"`
		Equality map[string]string `json:"equality,omitempty"`
		ID       uint64            `json:"id"`
		Manifest string            `json:"manifest"`
		Query    string            `json:"query"`
		Limit    int               `json:"limit"`
		Terms    []string          `json:"terms"`
		Plan     string            `json:"plan"`
	}{op, equal, id, r.manifest, query, max(0, limit), terms, plan}
	var hits []Hit[Card]
	err = call(req, &host{Get: r.get}, &hits)
	return hits, err
}

// OpenCached keeps a native snapshot but supplies a fresh callback for each
// query. Rust never keeps a pointer into Go memory after the call returns.
func OpenCached(manifest string, budget uint64, get func(string) ([]byte, error), auto bool, shared *Budget) (*Reader, error) {
	var poolSpec *pool
	op := "open_budgeted"
	if auto {
		op = "open_auto"
	}
	if shared != nil {
		if shared.p.ID == 0 {
			return nil, ErrInvalid
		}
		op = "open_pooled"
		poolSpec = &shared.p
	}
	req := struct {
		Op        string `json:"op"`
		Manifest  string `json:"manifest"`
		Budget    uint64 `json:"budget"`
		Automatic bool   `json:"automatic"`
		Pool      *pool  `json:"pool,omitempty"`
	}{op, manifest, budget, auto, poolSpec}
	var info struct {
		ID    uint64
		Count int
	}
	if err := call(req, &host{Get: get}, &info); err != nil {
		return nil, err
	}
	if info.ID == 0 {
		return nil, ErrInvalid
	}
	return &Reader{Count: info.Count, manifest: manifest, snapshot: newHandle(info.ID), get: get}, nil
}

type StaticCacheStats struct {
	Coalesced uint64 `json:"coalesced"`
	Loading   uint64 `json:"loading"`
	Waiting   uint64 `json:"waiting"`
	PoolUsed  uint64 `json:"pool_used"`
	Mode      string `json:"mode"`
	Pinned    uint64 `json:"pinned"`
	Decoded   uint64 `json:"decoded"`
	Limit     uint64 `json:"limit"`
	Used      uint64 `json:"used"`
	Entries   uint64 `json:"entries"`
	Hits      uint64 `json:"hits"`
	Misses    uint64 `json:"misses"`
	Evictions uint64 `json:"evictions"`
	Bypasses  uint64 `json:"bypasses"`
}

func (r *Reader) StaticCache(trim bool) (StaticCacheStats, error) {
	var stats StaticCacheStats
	id, err := r.snapshot.acquire()
	if err != nil {
		return stats, err
	}
	defer r.snapshot.release()
	req := struct {
		Op   string `json:"op"`
		ID   uint64 `json:"id"`
		Trim bool   `json:"trim"`
	}{"static_cache", id, trim}
	err = call(req, nil, &stats)
	return stats, err
}

// PublishPaged pulls one JSON document at a time until the host returns null.
func PublishPaged(p Publication, scratch string, collection, compact json.RawMessage, get func(string) ([]byte, error), put func(string, []byte) error) error {
	op := "publish_paged"
	if collection != nil {
		// An older library must reject the request instead of silently building v4.
		op = "publish_paged_collection"
	}
	return call(struct {
		Op          string          `json:"op"`
		Publication Publication     `json:"publication"`
		Scratch     string          `json:"scratch"`
		Collection  json.RawMessage `json:"collection,omitempty"`
		Compact     json.RawMessage `json:"compact,omitempty"`
	}{op, p, scratch, collection, compact}, &host{Get: get, Put: put}, nil)
}
