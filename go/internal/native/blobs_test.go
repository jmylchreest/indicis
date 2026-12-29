package native

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"testing"
)

func TestBlobFrame(t *testing.T) {
	data := []byte{0xff, 0, 0xfe}
	b := Blobs{"z": data, "a": nil}
	expected := Frame{Metadata: struct{}{}, Rows: []BlobRow{{Index: 1, Fields: b}}}
	wire, err := MarshalRequest(expected)
	if err != nil || len(wire) != 43 || string(wire[:8]) != "IBLB0001" || binary.LittleEndian.Uint32(wire[8:]) != 29 || string(wire[20:21]) != "a" || !bytes.Equal(wire[38:], []byte{0xff, 0, 0xfe, '{', '}'}) {
		t.Fatalf("%x %v", wire, err)
	}
	plain, err := MarshalRequest(Frame{Metadata: struct{}{}})
	if err != nil || string(plain) != "{}" {
		t.Fatal(string(plain), err)
	}
	s, err := json.Marshal(b)
	if err != nil || string(s) != `{"a":[],"z":[255,0,254]}` {
		t.Fatal(string(s), err)
	}
	b["z"] = make([]byte, 1<<20+1)
	if _, err = MarshalRequest(expected); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
}

func TestBlobInterchange(t *testing.T) {
	var fields Blobs
	for _, bad := range []string{`null`, `{"x":null}`, `{"x":"AA=="}`, `{"x":[null]}`, `{"x":[-1]}`, `{"x":[256]}`} {
		if json.Unmarshal([]byte(bad), &fields) == nil {
			t.Fatal(bad)
		}
	}
	if json.Unmarshal([]byte(`{"x":[0,255]}`), &fields) != nil || !bytes.Equal(fields["x"], []byte{0, 255}) {
		t.Fatal(fields)
	}
	if _, err := MarshalRequest(Frame{Metadata: struct{}{}, Rows: []BlobRow{{Fields: fields}}, Limit: 28}); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
}
