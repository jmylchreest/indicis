package indicis

import (
	"context"
	"sync"
	"sync/atomic"
	"unicode/utf8"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// ErrStaleGeneration means a concurrent update invalidated the operation.
var ErrStaleGeneration = native.ErrStale

// Key identifies one execution within an authorised namespace.
type Key struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

func (k Key) validText() bool { return utf8.ValidString(k.Namespace) && utf8.ValidString(k.ID) }

// Segment shares an immutable Rust batch across views.
type Segment struct{ batch native.Segment }

// Close releases the batch for all copies. Existing history views retain their own references.
func (s Segment) Close() { s.batch.Close() }

// BuildSegment indexes only the primary text and execution key.
func BuildSegment(records []Record, deleted []Key) (Segment, error) {
	// JSON replaces malformed UTF-8, which could alias two distinct keys.
	rows := make([][3]string, len(records))
	for i, r := range records {
		if !utf8.ValidString(r.Namespace) || !utf8.ValidString(r.ID) || !utf8.ValidString(r.Text) {
			return Segment{}, ErrInvalid
		}
		rows[i] = [3]string{r.Namespace, r.ID, r.Text}
	}
	keys := make([]native.Key, len(deleted))
	for i, k := range deleted {
		if !k.validText() {
			return Segment{}, ErrInvalid
		}
		keys[i] = native.Key(k)
	}
	batch, err := native.BuildSegment(rows, keys)
	return Segment{batch}, err
}

// Segments is a concurrent history reader. Do not copy after first use.
type Segments struct {
	mu         sync.Mutex
	history    *native.History
	generation atomic.Uint64
	table      *native.KeyTable
	closed     atomic.Bool
}

// FromDisjoint rejects overlapping keys, including deletions.
func FromDisjoint(segments ...Segment) (*Segments, error) {
	s := new(Segments)
	if err := s.init(segments); err != nil {
		return nil, err
	}
	return s, nil
}

func (s *Segments) init(segments []Segment) error {
	if s.closed.Load() {
		return ErrClosed
	}
	if s.history != nil {
		return nil
	}
	batches := make([]native.Segment, len(segments))
	for i, seg := range segments {
		batches[i] = seg.batch
	}
	history, table, err := native.NewHistory(batches)
	if err != nil {
		return err
	}
	s.history = history
	s.generation.Store(uint64(len(segments)))
	s.table = table
	return nil
}

// Close invalidates active scans and releases the view after their callbacks return.
func (s *Segments) Close() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed.Swap(true) {
		return
	}
	s.generation.Add(1)
	if s.history != nil {
		s.history.Close()
	}
	s.history = nil
	s.table = nil
}

// Generation returns a token for checking asynchronous results.
func (s *Segments) Generation() uint64 { return s.generation.Load() }

// Current reports whether generation is still current.
func (s *Segments) Current(generation uint64) bool {
	return !s.closed.Load() && generation == s.Generation()
}

// Count returns the number of visible executions.
func (s *Segments) Count() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.table == nil {
		return 0
	}
	return s.table.Count
}

// Append publishes a batch and invalidates active scans.
func (s *Segments) Append(delta Segment) error {
	return s.update(&delta.batch)
}

// Compact merges visible executions into one layer.
func (s *Segments) Compact() error { return s.update(nil) }
func (s *Segments) update(delta *native.Segment) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if err := s.init(nil); err != nil {
		return err
	}
	generation, table, err := s.history.Update(s.table, delta)
	if err != nil {
		return err
	}
	s.generation.Store(generation)
	s.table = table
	return nil
}

// CandidateQuery selects a primary-text match.
type CandidateQuery struct {
	text        string
	subsequence bool
}

// Prefix matches a case-sensitive literal prefix.
func Prefix(text string) CandidateQuery { return CandidateQuery{text: text} }

// Subsequence narrows ordered ASCII matches, passing non-ASCII inputs through.
func Subsequence(text string) CandidateQuery { return CandidateQuery{text, true} }

// Candidates streams eligible keys until yield returns false. Discard partial
// results on error and check Current before publishing asynchronous results.
// Keep eligibility stable during a scan. The host may evaluate allow ahead
// of delivery for up to 1024 groups. Returning false from yield stops delivery.
func (s *Segments) Candidates(ctx context.Context, q CandidateQuery, allow, yield func(Key) bool) error {
	if allow == nil || yield == nil || !utf8.ValidString(q.text) {
		return ErrInvalid
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	s.mu.Lock()
	h, generation, table := s.history, s.generation.Load(), s.table
	s.mu.Unlock()
	if s.closed.Load() {
		return ErrClosed
	}
	if h == nil {
		return nil
	}

	hasHidden := table.HasHidden()
	var first [native.ScanBatchSize]int
	var start, next int
	var block *native.KeyBlock
	done := ctx.Done()
	current := func() bool {
		if done != nil {
			select {
			case <-done:
				return false
			default:
			}
		}
		return s.generation.Load() == generation
	}
	checkAllowed := func(flags []byte) bool {
		block, start = table.Window(next)
		next += len(flags)
		for i := range flags {
			for j, end := block.Offsets[start+i], block.End(start+i); j < end; j++ {
				if !current() {
					return false
				}
				if (!hasHidden || !table.Hidden(block, j)) && allow(Key(block.Keys[j])) {
					flags[i] = 1
					first[i] = j
					break
				}
			}
		}
		return current()
	}
	emit := func(flags []byte) bool {
		for i, ok := range flags {
			if ok == 0 {
				continue
			}
			// The first visible key already passed allow in this batch.
			// Check freshness once before yielding it. Later keys also need
			// a check after allow, which can cancel or update the view.
			j := first[i]
			if !current() || !yield(Key(block.Keys[j])) {
				return false
			}
			for end := block.End(start + i); j+1 < end; {
				j++
				if !current() {
					return false
				}
				if hasHidden && table.Hidden(block, j) {
					continue
				}
				k := Key(block.Keys[j])
				if !allow(k) {
					continue
				}
				if !current() || !yield(k) {
					return false
				}
			}
		}
		return current()
	}
	err := h.Scan(generation, q.text, q.subsequence, checkAllowed, emit)
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if s.closed.Load() {
		return ErrClosed
	}
	if !s.Current(generation) {
		return ErrStaleGeneration
	}
	return err
}

// BuildSegments splits history operations into ordered batches before native
// input or posting frames fill. Append in order and close every returned batch.
func BuildSegments(records []Record, deleted []Key) ([]Segment, error) {
	var out []Segment
	first, del, bytes := 0, 0, 0
	flush := func(i, j int) error {
		part, err := BuildSegment(records[first:i], deleted[del:j])
		if err != nil {
			for _, p := range out {
				p.Close()
			}
			return err
		}
		out = append(out, part)
		first, del, bytes = i, j, 0
		return nil
	}
	for i, r := range records {
		cost := 6*(len(r.Namespace)+len(r.ID)) + 21*len(r.Text) + 64
		if i > first && bytes+cost > 56<<20 {
			if err := flush(i, 0); err != nil {
				return nil, err
			}
		}
		bytes += cost
	}
	for i, k := range deleted {
		cost := 6*(len(k.Namespace)+len(k.ID)) + 64
		if bytes > 0 && bytes+cost > 56<<20 {
			if err := flush(len(records), i); err != nil {
				return nil, err
			}
		}
		bytes += cost
	}
	if err := flush(len(records), len(deleted)); err != nil {
		return nil, err
	}
	return out, nil
}
