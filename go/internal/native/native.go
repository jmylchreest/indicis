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

	"github.com/ebitengine/purego"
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

// Keep the module loaded for the process lifetime. Rust owns resident handles,
// and purego has a finite, non-reclaimable pool of callback trampolines.
var loadNative = sync.OnceValues(func() (*nativeABI, error) {
	abi, err := loadABI()
	if err != nil {
		return nil, fmt.Errorf("%w: load embedded indicis: %w", ErrUnavailable, err)
	}
	return abi, nil
})

func loadABI() (*nativeABI, error) {
	zr, err := gzip.NewReader(bytes.NewReader(library))
	if err != nil {
		return nil, err
	}
	data, err := io.ReadAll(zr)
	zr.Close()
	if err != nil {
		return nil, err
	}
	h, err := loadEmbedded(data)
	if err != nil {
		return nil, err
	}
	batch, err := symbol(h, "indicis_batch_v1")
	if err != nil {
		unload(h)
		return nil, err
	}
	resident, err := symbol(h, "indicis_resident_v2")
	if err != nil {
		unload(h)
		return nil, err
	}
	call, err := symbol(h, "indicis_call_v1")
	if err != nil {
		unload(h)
		return nil, err
	}
	abi := new(nativeABI)
	purego.RegisterFunc(&abi.call, call)
	abi.event = purego.NewCallback(event)
	purego.RegisterFunc(&abi.batch, batch)
	purego.RegisterFunc(&abi.resident, resident)
	abi.read = bufferCallback(readBytes)
	abi.write = bufferCallback(writeBytes)
	return abi, nil
}

func bufferCallback(fn func(uintptr, *byte, uintptr)) uintptr {
	if runtime.GOOS == "windows" {
		// Windows requires a pointer-sized callback result. The native void
		// caller ignores the return register on Windows amd64.
		return purego.NewCallback(func(id uintptr, data *byte, size uintptr) uintptr {
			fn(id, data, size)
			return 0
		})
	}
	return purego.NewCallback(fn)
}

// Only numeric handles cross the ABI. Rust calls back synchronously, borrowing
// each buffer until the callback returns. No Go pointer is stored in Rust.
var calls sync.Map
var nextCall atomic.Uint64

func register(x *exchange) uintptr {
	id := uintptr(nextCall.Add(1))
	calls.Store(id, x)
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
	value, ok := calls.Load(id)
	if !ok || p == nil {
		return
	}
	x := value.(*exchange)
	input := x.Input
	if n == uintptr(len(input)) {
		x.copyBytes(unsafe.Slice(p, n), input)
	}
}

func writeBytes(id uintptr, p *byte, n uintptr) {
	value, ok := calls.Load(id)
	if !ok || p == nil || n > 64<<20 {
		return
	}
	value.(*exchange).Output = append([]byte(nil), unsafe.Slice(p, n)...)
}

func batch(x *exchange) (int32, error) {
	abi, err := loadNative()
	if err != nil {
		return 0, err
	}
	id := register(x)
	defer calls.Delete(id)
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
	defer calls.Delete(id)
	return abi.resident(index, id, uintptr(len(x.Input)), abi.read, abi.write), nil
}

// Return a failure to Rust first, then propagate a host panic on the Go
// side of the call. Unwinding through a foreign frame is unsafe.
func event(id, op uintptr, key *byte, k uintptr, p *byte, n uintptr) (status int) {
	value, ok := calls.Load(id)
	if !ok {
		return -1
	}
	x := value.(*exchange)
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

func call(request any, host *host, out any) error {
	abi, err := loadNative()
	if err != nil {
		return err
	}
	var start time.Time
	if host != nil && host.timing != nil {
		start = time.Now()
	}
	input, err := json.Marshal(request)
	if !start.IsZero() {
		host.timing.MarshalNS = time.Since(start).Nanoseconds()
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
	defer calls.Delete(id)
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
		err = json.Unmarshal(x.Output, out)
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
