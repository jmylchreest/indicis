package native

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"time"
)

// Windows keeps loaded DLLs locked. Reuse a content-addressed copy in the
// user's cache and verify its bytes before loading it by absolute path.
func loadEmbedded(data []byte) (uintptr, error) {
	base, err := os.UserCacheDir()
	if err != nil {
		return 0, err
	}
	dir := filepath.Join(base, "indicis")
	if err = os.MkdirAll(dir, 0700); err != nil {
		return 0, err
	}
	digest := sha256.Sum256(data)
	path := filepath.Join(dir, fmt.Sprintf("%x.dll", digest))
	if _, err = os.Stat(path); os.IsNotExist(err) {
		f, e := os.CreateTemp(dir, "*.dll")
		if e != nil {
			return 0, e
		}
		defer os.Remove(f.Name())
		_, e = f.Write(data)
		closeErr := f.Close()
		if e != nil {
			return 0, e
		}
		if closeErr != nil {
			return 0, closeErr
		}
		// MoveFile publishes only when the target is absent. Replacing
		// another process's completed copy races verification and loading.
		src, e := syscall.UTF16PtrFromString(f.Name())
		if e != nil {
			return 0, e
		}
		dst, e := syscall.UTF16PtrFromString(path)
		if e != nil {
			return 0, e
		}
		if e = syscall.MoveFile(src, dst); e != nil && !os.IsExist(e) {
			if _, statErr := os.Stat(path); statErr != nil {
				return 0, e
			}
		}
	} else if err != nil {
		return 0, err
	}
	b, err := readLibrary(path)
	if err != nil {
		return 0, err
	}
	if sha256.Sum256(b) != digest {
		return 0, fmt.Errorf("invalid cached indicis library")
	}
	h, err := syscall.LoadLibrary(path)
	return uintptr(h), err
}
func symbol(h uintptr, name string) (uintptr, error) {
	return syscall.GetProcAddress(syscall.Handle(h), name)
}
func unload(h uintptr) { _ = syscall.FreeLibrary(syscall.Handle(h)) }

// A just-published file may still have an exclusive handle for a short time.
// Retry only ERROR_SHARING_VIOLATION, and always verify the returned bytes.
func readLibrary(path string) ([]byte, error) {
	const sharingViolation = syscall.Errno(32)
	for delay := time.Millisecond; ; delay *= 2 {
		data, err := os.ReadFile(path)
		if !errors.Is(err, sharingViolation) || delay > 256*time.Millisecond {
			return data, err
		}
		time.Sleep(delay)
	}
}
