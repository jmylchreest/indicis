package native

import "slices"

type Key struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

type Segment struct{ batch *handle }

func BuildSegment(records [][3]string, deleted []Key) (Segment, error) {
	req := struct {
		Op      string      `json:"op"`
		Records [][3]string `json:"records"`
		Deleted []Key       `json:"deleted"`
	}{"batch", records, deleted}
	var id uint64
	if err := call(req, nil, &id); err != nil {
		return Segment{}, err
	}
	return Segment{newHandle(id)}, nil
}

type History struct{ view *handle }

func NewHistory(segments []Segment) (*History, *KeyTable, error) {

	ids := make([]uint64, len(segments))
	for i, s := range segments {
		id, err := s.batch.acquire()
		if err != nil {
			return nil, nil, err
		}
		defer s.batch.release()
		ids[i] = id
	}
	req := struct {
		Op  string   `json:"op"`
		IDs []uint64 `json:"ids"`
	}{"history", ids}
	table := new(KeyBlock)
	var id uint64
	if err := call(req, &host{Keys: table.add}, &id); err != nil {
		return nil, nil, err
	}
	return &History{newHandle(id)}, newTable(table), nil
}

func (s Segment) Close()  { s.batch.close() }
func (h *History) Close() { h.view.close() }

// A nil delta compacts. A zero-value segment appends an empty batch (ID 0).
func (h *History) Update(old *KeyTable, delta *Segment) (uint64, *KeyTable, error) {
	id, err := h.view.acquire()
	if err != nil {
		return 0, nil, err
	}
	defer h.view.release()
	block := new(KeyBlock)
	callbacks := &host{Keys: block.add}
	if delta == nil {
		req := struct {
			Op string `json:"op"`
			ID uint64 `json:"id"`
		}{"update", id}
		var generation uint64
		if err := call(req, callbacks, &generation); err != nil {
			return 0, nil, err
		}
		return generation, newTable(block), nil
	}
	batch, err := delta.batch.acquire()
	if err != nil {
		return 0, nil, err
	}
	defer delta.batch.release()
	req := struct {
		Op    string `json:"op"`
		ID    uint64 `json:"id"`
		Delta uint64 `json:"delta"`
	}{"append", id, batch}
	var result struct {
		Generation uint64
		Hidden     []int
	}
	if err := call(req, callbacks, &result); err != nil {
		if err != ErrLimit {
			return 0, nil, err
		}
		// Slot renumbering requires a complete projection. The native
		// incremental append rejects this boundary before advancing.
		req.Op = "update"
		block = new(KeyBlock)
		var generation uint64
		if err = call(req, &host{Keys: block.add}, &generation); err != nil {
			return 0, nil, err
		}
		return generation, newTable(block), nil
	}
	return result.Generation, old.appendBlock(block, result.Hidden), nil
}

// ScanBatchSize matches the group limit in Rust's candidate_batches.
const ScanBatchSize = 1024

func (h *History) Scan(generation uint64, text string, subsequence bool, allow, emit func([]byte) bool) error {
	id, err := h.view.acquire()
	if err != nil {
		return err
	}
	defer h.view.release()
	req := struct {
		Op          string `json:"op"`
		Generation  uint64 `json:"generation"`
		ID          uint64 `json:"id"`
		Text        string `json:"text"`
		Subsequence bool   `json:"subsequence"`
	}{"scan", generation, id, text, subsequence}
	return call(req, &host{Allow: allow, Emit: emit}, nil)
}

func unpack(data string) (string, string) {
	n := int(data[0]) | int(data[1])<<8
	return data[2 : 2+n], data[2+n:]
}

// Rust reports hidden slots in the original flattened key order. Share the
// immutable blocks with in-flight scans and copy the bitset only on change.
type KeyTable struct {
	blocks               []*KeyBlock
	hidden               []uint64
	slots, groups, Count int
}

func newTable(b *KeyBlock) *KeyTable {
	return (&KeyTable{}).appendBlock(b, nil)
}

func (t *KeyTable) appendBlock(b *KeyBlock, hidden []int) *KeyTable {
	next := *t
	if len(hidden) > 0 {
		next.hidden = make([]uint64, (t.slots+63)/64)
		copy(next.hidden, t.hidden)
		for _, i := range hidden {
			next.hidden[i/64] |= 1 << uint(i%64)
		}
	}
	if len(b.Offsets) > 0 {
		b.base = t.slots
		b.start = t.groups
		next.blocks = append(slices.Clip(t.blocks), b)
		next.groups += len(b.Offsets)
		next.slots += len(b.Keys)
	}
	next.Count += len(b.Keys) - len(hidden)
	return &next
}

// Windows never span Rust layers. Initial disjoint layers share one block.
func (t *KeyTable) Window(group int) (*KeyBlock, int) {
	for _, b := range t.blocks {
		if group < b.start+len(b.Offsets) {
			return b, group - b.start
		}
	}
	panic("indicis: inconsistent native group cursor")
}

func (t *KeyTable) HasHidden() bool { return len(t.hidden) > 0 }

func (t *KeyTable) Hidden(b *KeyBlock, j int) bool {
	i := b.base + j
	return i/64 < len(t.hidden) && t.hidden[i/64]&(1<<uint(i%64)) != 0
}

type KeyBlock struct {
	base, start int
	Keys        []Key
	Offsets     []int
}

func (t *KeyBlock) add(data string) {
	for len(data) > 0 {
		ns, rest := unpack(data)
		if ns == "" {
			t.Offsets = append(t.Offsets, len(t.Keys))
			data = rest
			continue
		}
		id, tail := unpack(rest)
		t.Keys = append(t.Keys, Key{ns, id})
		data = tail
	}
}

func (t *KeyBlock) End(i int) int {
	if i+1 == len(t.Offsets) {
		return len(t.Keys)
	}
	return t.Offsets[i+1]
}
