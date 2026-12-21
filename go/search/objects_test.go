package search

import (
	"bytes"
	"compress/gzip"
	"encoding/json"
	"fmt"
	"io/fs"
)

const snippetTextCap = 1500

type fragment struct {
	Passages string            `json:"passages,omitempty"`
	URL      string            `json:"url"`
	Title    string            `json:"title"`
	Excerpt  string            `json:"excerpt"`
	Text     string            `json:"text,omitempty"` // capped plain body for query-aware snippets
	Meta     map[string]string `json:"meta,omitempty"`
}

func readFragment(fsys fs.FS, name string) (fragment, error) {
	var f fragment
	b, err := readObject(fsys, name)
	if err != nil {
		return f, err
	}
	err = json.Unmarshal(b, &f)
	return f, err
}

func gzipBytes(b []byte) ([]byte, error) {
	var buf bytes.Buffer
	zw, err := gzip.NewWriterLevel(&buf, gzip.BestCompression)
	if err != nil {
		return nil, err
	}
	if _, err := zw.Write(b); err != nil {
		return nil, err
	}
	if err := zw.Close(); err != nil {
		return nil, err
	}
	if buf.Len() > maxObject {
		return nil, fmt.Errorf("search: compressed object exceeds 16 MiB")
	}
	return buf.Bytes(), nil
}
