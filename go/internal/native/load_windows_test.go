package native

import (
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

func TestReadLibraryDuringPublication(t *testing.T) {
	path := filepath.Join(t.TempDir(), "candidate.dll")
	if err := os.WriteFile(path, []byte("complete"), 0600); err != nil {
		t.Fatal(err)
	}
	name, err := syscall.UTF16PtrFromString(path)
	if err != nil {
		t.Fatal(err)
	}
	handle, err := syscall.CreateFile(name, syscall.GENERIC_READ, 0, nil, syscall.OPEN_EXISTING, syscall.FILE_ATTRIBUTE_NORMAL, 0)
	if err != nil {
		t.Fatal(err)
	}
	closed := make(chan error, 1)
	time.AfterFunc(30*time.Millisecond, func() { closed <- syscall.CloseHandle(handle) })
	data, err := readLibrary(path)
	if closeErr := <-closed; closeErr != nil {
		t.Fatal(closeErr)
	}
	if err != nil || string(data) != "complete" {
		t.Fatal(string(data), err)
	}
}
