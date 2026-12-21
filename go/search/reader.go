package search

import (
	"encoding/json"
	"fmt"
	"io/fs"

	"github.com/jmylchreest/indicis/go/internal/native"
)

// OpenMode controls when a static reader performs I/O.
type OpenMode uint8

const (
	// Eager loads all postings and result cards during open.
	Eager OpenMode = iota
	// Lazy defers reads until a query requires the data.
	Lazy
)

// Reader queries either a Rust snapshot or a caller-owned filesystem.
type Reader struct {
	base *Index
}

// OpenLazy opens manifest.json on a trusted filesystem.
func OpenLazy(fsys fs.FS) (*Reader, error) { return OpenLazyManifest(fsys, "manifest.json") }

// OpenLazyManifest opens a named publication without reading any result cards.
func OpenLazyManifest(fsys fs.FS, name string) (*Reader, error) {
	return OpenWithMode(fsys, name, Lazy)
}

// OpenWithMode opens a named publication. Use "manifest.json" for the default.
// Lazy searches use query-local caches. The filesystem may cache immutable
// objects across searches.
func OpenWithMode(fsys fs.FS, name string, mode OpenMode) (*Reader, error) {
	if mode != Eager && mode != Lazy {
		return nil, fmt.Errorf("%w: unknown open mode", ErrInvalid)
	}
	return openReader(name, mode, objects{}, fsys)
}

func openReader(name string, mode OpenMode, files objects, fsys fs.FS) (*Reader, error) {
	ix := &Index{name: name, files: files}
	get := func(path string) ([]byte, error) {
		if data, ok := files[path]; ok {
			return data, nil
		}
		if fsys == nil {
			return nil, fs.ErrNotExist
		}
		data, err := readObject(fsys, path)
		if err == nil && (path == name || mode == Eager) {
			files[path] = data
		}
		return data, err
	}
	reader, err := native.Open(name, mode == Eager, get)
	if err != nil {
		return nil, err
	}
	ix.reader = reader
	r := &Reader{base: ix}
	var header struct {
		Count int `json:"docCount"`
	}
	if err := json.Unmarshal(files[name], &header); err != nil {
		reader.Close()
		return nil, err
	}
	ix.count = header.Count
	return r, nil
}

// Close releases the shared reader. Active native calls retain their snapshot.
func (r *Reader) Close() {
	if r != nil {
		r.base.Close()
	}
}

// PostingFiles resolves posting paths without reading any shards.
func (r *Reader) PostingFiles(query string) ([]string, error) {
	return r.base.reader.PostingFiles(query, r.base.files[r.base.name])
}

// ErrInvalid indicates malformed input or index data.
var ErrInvalid = native.ErrInvalid

// ErrClosed indicates that a shared resource has been closed.
var ErrClosed = native.ErrClosed

// ErrUnavailable indicates a native runtime or data availability failure.
var ErrUnavailable = native.ErrUnavailable

// ErrLimit indicates that a query or its results exceeded a Rust resource budget.
var ErrLimit = native.ErrLimit

// Search queries the snapshot. Lazy readers read only the objects needed for this query.
func (r *Reader) Search(query string, limit int) ([]Result, error) {
	ix := r.base
	if ix.reader.Closed() {
		return nil, ErrClosed
	}
	var terms []string
	if ix.custom != nil {
		terms = append([]string{}, ix.custom(query)...)
	}
	hits, err := native.Search[Result](ix.reader, query, limit, terms)
	if err != nil {
		return nil, err
	}
	out := make([]Result, len(hits))
	for i, hit := range hits {
		out[i] = hit.Card
		out[i].ID = hit.ID
		out[i].Score = hit.Score
	}
	return out, nil
}
