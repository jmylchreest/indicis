package native

import (
	"encoding/binary"
	"testing"
)

func TestProjectionCounters(t *testing.T) {
	prefix := []byte("IBYD1")
	for n := uint64(1); n <= 8; n++ {
		prefix = binary.LittleEndian.AppendUint64(prefix, n)
	}
	for n := range prefix {
		if _, _, err := ProjectionCounters(prefix[:n]); err != ErrInvalid {
			t.Fatal(n, err)
		}
	}
	d, frame, err := ProjectionCounters(append(prefix, "IBYT1"...))
	if err != nil || string(frame) != "IBYT1" || d != (PagedDiagnostics{DirectoryReads: 1, DirectoryHits: 2, RowsExamined: 3, Hits: 4, Misses: 5, Decoded: 6, PrimaryBytes: 7, AuxiliaryBytes: 8, BlocksVisited: 9}) {
		t.Fatal(d, frame, err)
	}
	binary.LittleEndian.PutUint64(prefix[5+3*8:], ^uint64(0))
	if _, _, err := ProjectionCounters(prefix); err != ErrInvalid {
		t.Fatal("overflow accepted")
	}
	binary.LittleEndian.PutUint64(prefix[5+3*8:], 4)
	prefix[4] = '2'
	for n := uint64(9); n <= 13; n++ {
		prefix = binary.LittleEndian.AppendUint64(prefix, n)
	}
	d, frame, err = ProjectionCounters(append(prefix, "IBYT1"...))
	if err != nil || d.EncodedBytes != 9 || d.LocatorBytes != 13 || string(frame) != "IBYT1" {
		t.Fatal(d, err)
	}
	prefix[4] = '3'
	if _, _, err := ProjectionCounters(prefix); err != ErrInvalid {
		t.Fatal("unknown wire version accepted")
	}
}
