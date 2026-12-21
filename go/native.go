//go:build indicis_native && cgo

package indicis

/*
#cgo LDFLAGS: -L${SRCDIR}/../target/release -lindicis_native
#cgo linux LDFLAGS: -ldl -lpthread -lm
#cgo darwin LDFLAGS: -framework Security -framework CoreFoundation -liconv
#include <stdint.h>
#include <stddef.h>
extern void readIndicisV1(uintptr_t, unsigned char*, size_t);
extern void writeIndicisV1(uintptr_t, unsigned char*, size_t);
extern int32_t indicis_batch_v1(uintptr_t, size_t,
    void (*)(uintptr_t, unsigned char*, size_t),
    void (*)(uintptr_t, const unsigned char*, size_t));
static inline void outputIndicis(uintptr_t h, const unsigned char *p, size_t n) {
    writeIndicisV1(h, (unsigned char *)p, n);
}
extern uint64_t indicis_resident_v1(uint64_t,uintptr_t,size_t,
    void (*)(uintptr_t, unsigned char*, size_t),
    void (*)(uintptr_t, const unsigned char*, size_t));
static inline uint64_t residentIndicis(uint64_t id,uintptr_t h,size_t n){
    return indicis_resident_v1(id,h,n,readIndicisV1,outputIndicis);
}
static inline int32_t runIndicis(uintptr_t h,size_t n){
    return indicis_batch_v1(h,n,readIndicisV1,outputIndicis);
}
*/
import "C"

import (
	"context"
	"encoding/json"
	"errors"
	"runtime/cgo"
	"sync"
	"unsafe"
)

// NativeClient executes in-process batches. Build with the indicis_native tag.
type NativeClient struct{ Weights map[string]any }

type exchange struct{ input, output []byte }

//export readIndicisV1
func readIndicisV1(h C.uintptr_t, p *C.uchar, n C.size_t) {
	x := cgo.Handle(h).Value().(*exchange)
	// Rust owns an initialised, writable n-byte allocation until return.
	copy(unsafe.Slice((*byte)(unsafe.Pointer(p)), int(n)), x.input)
}

//export writeIndicisV1
func writeIndicisV1(h C.uintptr_t, p *C.uchar, n C.size_t) {
	x := cgo.Handle(h).Value().(*exchange)
	// Copy the borrowed read-only output while Rust holds it alive.
	x.output = append([]byte(nil), unsafe.Slice((*byte)(unsafe.Pointer(p)), int(n))...)
}

// Search checks cancellation before and after the synchronous native call.
func (c NativeClient) Search(ctx context.Context, records []Record, queries ...Query) ([]Result, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	input, err := encode(c.Weights, records, queries)
	if err != nil {
		return nil, err
	}
	defer clear(input)
	x := &exchange{input: input}
	h := cgo.NewHandle(x)
	defer h.Delete()
	status := C.runIndicis(C.uintptr_t(h), C.size_t(len(input)))
	defer clear(x.output)
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if status != 0 {
		return nil, errors.New("native search failed")
	}
	return decode(x.output, len(queries))
}

// Resident retains pre-authorised data in Rust until Close. All copies share a lifetime.
type Resident struct{ state *residentState }
type residentState struct {
	sync.RWMutex
	id C.uint64_t
}

// Open indexes the supplied records once. Call Close before changing access or data.
func (c NativeClient) Open(ctx context.Context, records []Record) (*Resident, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	input, err := encode(c.Weights, records, nil)
	if err != nil {
		return nil, err
	}
	defer clear(input)
	h := cgo.NewHandle(&exchange{input: input})
	defer h.Delete()
	id := C.residentIndicis(0, C.uintptr_t(h), C.size_t(len(input)))
	if id == 0 {
		return nil, errors.New("resident index creation failed")
	}
	index := &Resident{state: &residentState{id: id}}
	if err := ctx.Err(); err != nil {
		index.Close()
		return nil, err
	}
	return index, nil
}

// Close waits for active calls and releases the snapshot. Repeated calls are safe.
func (r *Resident) Close() {
	if r == nil || r.state == nil {
		return
	}
	s := r.state
	s.Lock()
	defer s.Unlock()
	if s.id != 0 {
		C.residentIndicis(s.id, 0, 0)
		s.id = 0
	}
}

// Search runs queries against the immutable snapshot. Cancellation is checked
// at call boundaries. No records are serialised or reindexed during a search.
func (r *Resident) Search(ctx context.Context, queries ...Query) ([]Result, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if r == nil || r.state == nil || len(queries) > 128 {
		return nil, errors.New("invalid resident request")
	}
	if queries == nil {
		queries = []Query{}
	}
	input, err := json.Marshal(queries)
	if err != nil {
		return nil, errors.New("invalid resident query")
	}
	defer clear(input)
	s := r.state
	s.RLock()
	defer s.RUnlock()
	if s.id == 0 {
		return nil, errors.New("closed resident index")
	}
	x := &exchange{input: input}
	h := cgo.NewHandle(x)
	defer h.Delete()
	status := C.residentIndicis(s.id, C.uintptr_t(h), C.size_t(len(input)))
	defer clear(x.output)
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if status == 0 {
		return nil, errors.New("resident search failed")
	}
	return decode(x.output, len(queries))
}
