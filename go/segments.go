package indicis

import (
	"context"
	"errors"
	"maps"
	"slices"
	"strings"
	"sync/atomic"
	"unicode/utf8"
)

const (
	maxRows   = 4_000_000
	maxLayers = 256
)

// ErrStaleGeneration means a concurrent update invalidated the operation.
var ErrStaleGeneration = errors.New("indicis: stale segment generation")

// Key identifies one execution within an authorised namespace.
type Key struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

func (k Key) valid() bool {
	return len(k.Namespace) > 0 && len(k.Namespace) <= 256 && len(k.ID) > 0 && len(k.ID) <= 1024 &&
		utf8.ValidString(k.Namespace) && utf8.ValidString(k.ID)
}

// Segment is an immutable batch of primary texts, execution keys and deletions.
type Segment struct {
	groups  map[string][]Key
	count   int
	deleted []Key
}

// BuildSegment indexes only Namespace, ID and Text. The last write to a key
// wins, and deletions override every write in this batch.
func BuildSegment(records []Record, deleted []Key) (Segment, error) {
	if len(records) > maxRows || len(deleted) > maxRows-len(records) {
		return Segment{}, errors.New("indicis: too many segment rows")
	}
	last := make(map[Key]int, len(records))
	for i := range records {
		r := &records[i]
		k := Key{r.Namespace, r.ID}
		if !k.valid() || !utf8.ValidString(r.Text) {
			return Segment{}, errors.New("indicis: invalid history record")
		}
		last[k] = i
	}
	seg := Segment{groups: make(map[string][]Key)}
	for _, k := range deleted {
		if !k.valid() {
			return Segment{}, errors.New("indicis: invalid deletion key")
		}
		if last[k] != -1 {
			seg.deleted = append(seg.deleted, k)
		}
		last[k] = -1
	}
	for k, i := range last {
		if i >= 0 {
			text := records[i].Text
			seg.groups[text] = append(seg.groups[text], k)
		}
	}
	seg.count = len(last) - len(seg.deleted)
	return seg, nil
}

func (seg Segment) addKeys(seen map[Key]struct{}) error {
	before := len(seen)
	for _, keys := range seg.groups {
		for _, k := range keys {
			seen[k] = struct{}{}
		}
	}
	for _, k := range seg.deleted {
		seen[k] = struct{}{}
	}
	if len(seen)-before != seg.count+len(seg.deleted) {
		return errors.New("indicis: overlapping segments")
	}
	return nil
}

// A published view is immutable. Writers copy changed groups so callbacks
// can append or start another search without holding a reader lock.
type segmentView struct {
	generation uint64
	layers     []Segment
}

// Segments is a concurrent, in-memory history reader. Its zero value is empty.
// Do not copy it after first use.
type Segments struct{ view atomic.Pointer[segmentView] }

// FromDisjoint opens independent batches, rejecting overlapping keys including deletions.
func FromDisjoint(segments ...Segment) (*Segments, error) {
	if len(segments) > maxLayers {
		return nil, errors.New("indicis: too many segments")
	}
	if len(segments) > 1 {
		seen := make(map[Key]struct{})
		for _, seg := range segments {
			if err := seg.addKeys(seen); err != nil {
				return nil, err
			}
		}
	}
	s := new(Segments)
	s.view.Store(&segmentView{uint64(len(segments)), slices.Clone(segments)})
	return s, nil
}

// Generation returns a token for checking asynchronous results on this reader.
func (s *Segments) Generation() uint64 {
	if v := s.view.Load(); v != nil {
		return v.generation
	}
	return 0
}

// Current reports whether generation is still current on this reader.
func (s *Segments) Current(generation uint64) bool { return generation == s.Generation() }

// Append publishes a batch, hiding older executions with the same keys.
// A racing writer may receive ErrStaleGeneration and retry.
func (s *Segments) Append(delta Segment) error {
	old := s.view.Load()
	next := &segmentView{generation: 1}
	if old != nil {
		if len(old.layers) >= maxLayers {
			return errors.New("indicis: too many segments")
		}
		next.generation = old.generation + 1
		replaced := make(map[Key]struct{})
		if err := delta.addKeys(replaced); err != nil {
			return err
		}
		for _, layer := range old.layers {
			next.layers = append(next.layers, layer.without(replaced))
		}
	}
	next.layers = append(next.layers, delta)
	if !s.view.CompareAndSwap(old, next) {
		return ErrStaleGeneration
	}
	return nil
}

func (seg Segment) without(replaced map[Key]struct{}) Segment {
	if len(replaced) == 0 {
		return seg
	}
	hidden := func(k Key) bool { _, ok := replaced[k]; return ok }
	var updated map[string][]Key
	for text, keys := range seg.groups {
		if !slices.ContainsFunc(keys, hidden) {
			continue
		}
		if updated == nil {
			updated = maps.Clone(seg.groups)
		}
		kept := slices.DeleteFunc(slices.Clone(keys), hidden)
		seg.count -= len(keys) - len(kept)
		if len(kept) == 0 {
			delete(updated, text)
		} else {
			updated[text] = kept
		}
	}
	if updated != nil {
		seg.groups = updated
	}
	return seg
}

// Count returns the number of visible executions before query filtering.
func (s *Segments) Count() int {
	total := 0
	if v := s.view.Load(); v != nil {
		for _, layer := range v.layers {
			total += layer.count
		}
	}
	return total
}

// Compact combines visible executions into one layer and invalidates active scans.
func (s *Segments) Compact() error {
	old := s.view.Load()
	merged := Segment{groups: make(map[string][]Key)}
	next := &segmentView{generation: 1}
	if old != nil {
		next.generation = old.generation + 1
		for _, seg := range old.layers {
			merged.count += seg.count
			if merged.count > maxRows {
				return errors.New("indicis: too many segment rows")
			}
			for text, keys := range seg.groups {
				merged.groups[text] = append(merged.groups[text], keys...)
			}
		}
	}
	next.layers = []Segment{merged}
	if !s.view.CompareAndSwap(old, next) {
		return ErrStaleGeneration
	}
	return nil
}

// CandidateQuery selects a primary-text match. The zero value matches all keys.
type CandidateQuery struct {
	text        string
	subsequence bool
}

// Prefix matches a literal case-sensitive prefix including whitespace.
func Prefix(text string) CandidateQuery { return CandidateQuery{text: text} }

// Subsequence narrows ordered ASCII matches ignoring case. Non-ASCII inputs
// pass through so callers can apply their own Unicode and smart-case rules.
func Subsequence(text string) CandidateQuery { return CandidateQuery{text: text, subsequence: true} }

func ascii(text string) bool {
	for i := 0; i < len(text); i++ {
		if text[i] >= utf8.RuneSelf {
			return false
		}
	}
	return true
}

func lower(b byte) byte {
	if b >= 'A' && b <= 'Z' {
		return b + ('a' - 'A')
	}
	return b
}

func (q CandidateQuery) matches(text string) bool {
	if !q.subsequence {
		return strings.HasPrefix(text, q.text)
	}
	if !ascii(text) {
		return true
	}
	j := 0
	for i := 0; i < len(text) && j < len(q.text); i++ {
		if lower(text[i]) == lower(q.text[j]) {
			j++
		}
	}
	return j == len(q.text)
}

// Candidates calls yield for every eligible execution in unspecified order.
// Both callbacks are required. Returning false from yield stops successfully.
// Discard partial results on any error. Check Current before publishing results.
func (s *Segments) Candidates(ctx context.Context, q CandidateQuery, allow, yield func(Key) bool) error {
	if allow == nil || yield == nil || !utf8.ValidString(q.text) {
		return errors.New("indicis: invalid candidate request")
	}
	view := s.view.Load()
	check := func() error {
		if err := ctx.Err(); err != nil {
			return err
		}
		if view != s.view.Load() {
			return ErrStaleGeneration
		}
		return nil
	}
	if view == nil {
		return check()
	}
	// A non-ASCII query must leave all folding decisions to the caller.
	if q.subsequence && !ascii(q.text) {
		q = CandidateQuery{}
	}
	for _, seg := range view.layers {
		for text, keys := range seg.groups {
			verified := false
			for _, k := range keys {
				if err := check(); err != nil {
					return err
				}
				if !allow(k) {
					continue
				}
				if err := check(); err != nil {
					return err
				}
				if !verified {
					if !q.matches(text) {
						break
					}
					verified = true
				}
				if !yield(k) {
					return check()
				}
			}
		}
	}
	return check()
}
