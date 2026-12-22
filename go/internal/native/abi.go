//go:build !indicis_no_native && !android && !ios && (((linux || darwin) && (amd64 || arm64)) || (windows && amd64))

package native

import (
	"fmt"
	"runtime"
	"sync"

	"github.com/ebitengine/purego"
)

// Keep the module loaded for the process lifetime. Rust owns resident handles,
// and purego has a finite, non-reclaimable pool of callback trampolines.
var loadNative = sync.OnceValues(func() (*nativeABI, error) {
	return loadRuntime(loadEmbedded)
})

func loadRuntime(load func([]byte) (uintptr, error)) (*nativeABI, error) {
	abi, err := loadABI(load)
	if err != nil {
		return nil, fmt.Errorf("%w: load embedded indicis: %w", ErrUnavailable, err)
	}
	return abi, nil
}

func loadABI(load func([]byte) (uintptr, error)) (*nativeABI, error) {
	data, err := unpackLibrary(library)
	if err != nil {
		return nil, err
	}
	h, err := load(data)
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
	// The v1 call has four pointer-sized integers and an i32 status on
	// every supported target. Avoid reflective argument packing per query.
	abi.call = func(id, size, read, event uintptr) int32 {
		status, _, _ := purego.SyscallN(call, id, size, read, event)
		return int32(status)
	}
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
