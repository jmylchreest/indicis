package indicis

import "testing"

func TestStringFrames(t *testing.T) {
	data := []byte("ISTR1\x09\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x00\x01\x02\x03\x00\x00\x00\x00\x03\x03\x00\x00\x00a\x00b")
	for i := range data {
		if _, _, e := decodeStrings(data[:i], 5); e == nil {
			t.Fatalf("accepted truncation at %d", i)
		}
	}
	v, g, e := decodeStrings(data, 5)
	if e != nil || g != 9 || v[0].Found || !v[1].Found || v[1].Present || !v[2].Null || !v[3].Present || v[3].Null || v[3].Value != "" || v[4].Value != "a\x00b" {
		t.Fatal(v, g, e)
	}
	for _, bad := range [][]byte{append([]byte(string(data)), 0), append([]byte(string(data[:len(data)-1])), 0xff)} {
		if _, _, e := decodeStrings(bad, 5); e == nil {
			t.Fatal("accepted malformed frame")
		}
	}
}
