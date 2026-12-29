// Package native owns the process-wide purego transport and native lifetimes.
package native

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"
)

type exchange struct {
	Input, Output []byte
	host          *host
	pending       []byte
	err           error
	panicValue    any
}
type host struct {
	ctx          context.Context
	requestBytes *int
	timing       *Timing
	sensitive    bool
	Get          func(string) ([]byte, error)
	Put          func(string, []byte) error
	Keys         func(string)
	Allow        func([]byte) bool
	Emit         func([]byte) bool
}
type nativeABI struct {
	batch, call        func(uintptr, uintptr, uintptr, uintptr) int32
	resident           func(uint64, uintptr, uintptr, uintptr, uintptr) uint64
	read, write, event uintptr
}

func Available() error {
	_, err := loadNative()
	return err
}

// Only numeric handles cross the ABI. Rust calls back synchronously, borrowing
// each buffer until the callback returns. No Go pointer is stored in Rust.
// Keep the short-lived callback entries in reusable typed maps. Shard by
// handle so concurrent searches do not serialize behind a single lock.
// Never hold a lock across a callback (which may re-enter the binding).
type callTable struct {
	sync.Mutex
	active map[uintptr]*exchange
}

var calls [32]callTable

func lookup(id uintptr) *exchange {
	t := &calls[id%uintptr(len(calls))]
	t.Lock()
	x := t.active[id]
	t.Unlock()
	return x
}

func unregister(id uintptr) {
	t := &calls[id%uintptr(len(calls))]
	t.Lock()
	delete(t.active, id)
	t.Unlock()
}

var nextCall atomic.Uint64

func register(x *exchange) uintptr {
	id := uintptr(nextCall.Add(1))
	t := &calls[id%uintptr(len(calls))]
	t.Lock()
	if t.active == nil {
		t.active = make(map[uintptr]*exchange)
	}
	t.active[id] = x
	t.Unlock()
	return id
}

func (x *exchange) copyBytes(dst, src []byte) {
	if x.host == nil || x.host.timing == nil {
		copy(dst, src)
		return
	}
	start := time.Now()
	copy(dst, src)
	x.host.timing.CopyNS += time.Since(start).Nanoseconds()
}

func readBytes(id uintptr, p *byte, n uintptr) {
	x := lookup(id)
	if x == nil || p == nil {
		return
	}
	input := x.Input
	if n == uintptr(len(input)) {
		x.copyBytes(unsafe.Slice(p, n), input)
	}
}

func writeBytes(id uintptr, p *byte, n uintptr) {
	x := lookup(id)
	if x == nil || p == nil || n > 64<<20 {
		return
	}
	x.Output = append([]byte(nil), unsafe.Slice(p, n)...)
}

func batch(x *exchange) (int32, error) {
	abi, err := loadNative()
	if err != nil {
		return 0, err
	}
	id := register(x)
	defer unregister(id)
	return abi.batch(id, uintptr(len(x.Input)), abi.read, abi.write), nil
}

func resident(index uint64, x *exchange) (uint64, error) {
	abi, err := loadNative()
	if err != nil {
		return 0, err
	}
	if x == nil {
		return abi.resident(index, 0, 0, abi.read, abi.write), nil
	}
	id := register(x)
	defer unregister(id)
	return abi.resident(index, id, uintptr(len(x.Input)), abi.read, abi.write), nil
}

// Return a failure to Rust first, then propagate a host panic on the Go
// side of the call. Unwinding through a foreign frame is unsafe.
func event(id, op uintptr, key *byte, k uintptr, p *byte, n uintptr) (status int) {
	x := lookup(id)
	if x == nil {
		return -1
	}
	if x.err != nil || x.panicValue != nil {
		return -1
	}
	defer func() {
		if v := recover(); v != nil {
			x.panicValue = v
			status = -1
		}
	}()
	name := string(unsafe.Slice(key, k))
	data := unsafe.Slice(p, n)
	switch op {
	case 0:
		if x.host != nil && x.host.timing != nil {
			start := time.Now()
			x.Output = bytes.Clone(data)
			x.host.timing.CopyNS += time.Since(start).Nanoseconds()
		} else {
			x.Output = bytes.Clone(data)
		}
	case 1:
		x.err = x.host.Put(name, bytes.Clone(data))
	case 2:
		x.pending, x.err = x.host.Get(name)
		if x.err == nil {
			return len(x.pending)
		}
	case 3:
		if len(x.pending) != len(data) {
			return -1
		}
		x.copyBytes(data, x.pending)
		if x.host.sensitive {
			clear(x.pending)
		}
		x.pending = nil
	case 7:
		// Poll only the context of this synchronous exchange.
		x.err = x.host.ctx.Err()
	case 6:
		x.host.Keys(string(data))
	case 4:
		if x.host.Allow(data) {
			return 1
		}
	case 5:
		if x.host.Emit(data) {
			return 1
		}
	default:
		return -1
	}
	if x.err != nil {
		return -1
	}
	return 0
}

var ErrClosed = errors.New("indicis: closed handle")
var ErrInvalid = errors.New("indicis: invalid request or data")
var ErrUnavailable = errors.New("indicis: native operation unavailable")
var ErrLimit = errors.New("indicis: native resource limit exceeded")
var ErrStale = errors.New("indicis: stale segment generation")

// ResponseDecoder consumes a borrowed native response before the exchange wipes it.
type ResponseDecoder func([]byte) error

func call(request any, host *host, out any) error {
	abi, err := loadNative()
	if err != nil {
		return err
	}
	var start time.Time
	if host != nil && host.timing != nil {
		start = time.Now()
	}
	input, err := MarshalRequest(request)
	if !start.IsZero() {
		host.timing.MarshalNS = time.Since(start).Nanoseconds()
	}
	if errors.Is(err, ErrLimit) {
		return ErrLimit
	}
	if err != nil {
		return fmt.Errorf("%w: %w", ErrInvalid, err)
	}
	defer clear(input)
	if host != nil && host.requestBytes != nil {
		*host.requestBytes = len(input)
	}
	x := &exchange{Input: input, host: host}
	id := register(x)
	defer unregister(id)
	if !start.IsZero() {
		start = time.Now()
	}
	status := abi.call(id, uintptr(len(input)), abi.read, abi.event)
	if !start.IsZero() {
		host.timing.CallNS = time.Since(start).Nanoseconds()
	}
	if host != nil && host.sensitive {
		defer clear(x.Output)
		defer clear(x.pending)
	}
	if x.panicValue != nil {
		panic(x.panicValue)
	}
	if x.err != nil {
		return x.err
	}
	if status != 0 {
		return statusError(status)
	}
	if out != nil {
		if !start.IsZero() {
			start = time.Now()
		}
		if decode, ok := out.(ResponseDecoder); ok {
			err = decode(x.Output)
		} else {
			err = json.Unmarshal(x.Output, out)
		}
		if !start.IsZero() {
			host.timing.UnmarshalNS = time.Since(start).Nanoseconds()
		}
		return err
	}
	return nil
}

func statusError(status int32) error {
	switch status {
	case 1:
		return ErrInvalid
	case 2:
		return ErrStale
	case 3:
		return ErrLimit
	default:
		return ErrUnavailable
	}
}

// Close rejects new calls immediately. The last active call drops the object,
// so a synchronous host callback can close its own reader without blocking.
type handle struct {
	mu     sync.Mutex
	id     uint64
	active int
	closed bool
}

func newHandle(id uint64) *handle {
	h := &handle{id: id}
	if id != 0 {
		runtime.SetFinalizer(h, (*handle).close)
	}
	return h
}

func (h *handle) acquire() (uint64, error) {
	if h == nil {
		return 0, nil // zero-value segment
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return 0, ErrClosed
	}
	h.active++
	return h.id, nil
}

func (h *handle) release() {
	if h == nil {
		return
	}
	h.mu.Lock()
	h.active--
	h.dropIfIdle()
}

func (h *handle) close() {
	if h == nil {
		return
	}
	h.mu.Lock()
	h.closed = true
	h.dropIfIdle()
}

// Called with mu held. Never call the transport under the mutex.
func (h *handle) dropIfIdle() {
	if !h.closed || h.active != 0 || h.id == 0 {
		h.mu.Unlock()
		return
	}
	id := h.id
	h.id = 0
	h.mu.Unlock()
	req := struct {
		Op string `json:"op"`
		ID uint64 `json:"id"`
	}{"drop", id}
	_ = call(req, nil, nil)
}

func unpackLibrary(payload []byte) ([]byte, error) {
	zr, err := gzip.NewReader(bytes.NewReader(payload))
	if err != nil {
		return nil, err
	}
	defer zr.Close()
	return io.ReadAll(zr)
}
