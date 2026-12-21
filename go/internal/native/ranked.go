package native

import (
	"sync"
)

// Ranked requests share their encoding with the CLI. The caller owns and
// clears the response buffer, including on cancellation.
func Batch(input []byte) ([]byte, error) {
	x := &exchange{Input: input}
	status, err := batch(x)
	if err != nil {
		return nil, err
	}
	if status != 0 {
		clear(x.Output)
		return nil, statusError(status)
	}
	return x.Output, nil
}

type Resident struct {
	mu sync.RWMutex
	id uint64
}

func OpenResident(input []byte) (*Resident, error) {
	x := &exchange{Input: input}
	id, err := resident(0, x)
	if err != nil {
		return nil, err
	}
	if id == 0 {
		return nil, x.failure()
	}
	return &Resident{id: id}, nil
}

func (r *Resident) Close() {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.id != 0 {
		_, _ = resident(r.id, nil)
		r.id = 0
	}
}

func (r *Resident) Search(input []byte) ([]byte, error) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	if r.id == 0 {
		return nil, ErrClosed
	}
	x := &exchange{Input: input}
	status, err := resident(r.id, x)
	if err != nil {
		return nil, err
	}
	// Resident calls return a nonzero handle on success, unlike batch calls.
	if status == 0 {
		return nil, x.failure()
	}
	return x.Output, nil
}

func (x *exchange) failure() error {
	defer clear(x.Output)
	if len(x.Output) == 1 {
		return statusError(int32(x.Output[0]))
	}
	return ErrUnavailable
}
