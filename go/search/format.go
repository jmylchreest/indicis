// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
package search

import (
	"encoding/json"
	"fmt"
	"io"
	"io/fs"
	"strings"
)

const maxObject = 16 << 20

func readBounded(r io.Reader) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(r, maxObject+1))
	if len(data) > maxObject {
		return nil, fmt.Errorf("%w: object exceeds 16 MiB", ErrLimit)
	}
	return data, err
}

func readObject(fsys fs.FS, name string) ([]byte, error) {
	if !fs.ValidPath(name) || strings.ContainsAny(name, "\\:") {
		return nil, fs.ErrInvalid
	}
	f, err := fsys.Open(name)
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	return readBounded(f)
}

// Writer is the minimal sink Emit writes static files to: relative path → bytes. A directory
// (DirWriter) implements it for standalone use; colophon adapts its publisher around it. Names
// are relative to wherever the caller places the index (the manifest references its siblings by
// these relative paths).
type Writer interface {
	Put(name string, data []byte) error
}

// Manifest is the mutable root of an emitted index: scoring constants, the per-doc table, and
// the shard map. Everything it points at (shards, fragments) is immutable and content-addressed,
// so only this file changes wholesale on a rebuild. See the static search specification.
type Manifest struct {
	Equality json.RawMessage `json:"equality,omitempty"`
	// Compact v3 shares document identity, fragment routes and physical projections.
	Documents   json.RawMessage `json:"documents,omitempty"`
	Fragments   json.RawMessage `json:"fragments,omitempty"`
	Projections json.RawMessage `json:"projections,omitempty"`
	// Version 2 carries inline projections and plans validated by the Rust reader.
	Engines  json.RawMessage     `json:"engines,omitempty"`
	Plans    json.RawMessage     `json:"plans,omitempty"`
	Version  int                 `json:"v"`
	Analyser string              `json:"analyzer"`
	BM25     Params              `json:"bm25"`
	DocCount int                 `json:"docCount"`
	AvgDL    float64             `json:"avgdl"`
	Docs     map[string]DocEntry `json:"docs"`               // stable doc ID → length + fragment file
	Shards   []ShardEntry        `json:"shards"`             // sorted by Lo
	Trigrams []ShardEntry        `json:"trigrams,omitempty"` // present iff fuzzy: trigram → terms shards
}

// DocEntry is a doc's BM25 length and its content-addressed fragment file.
type DocEntry struct {
	Len  int    `json:"len"`
	Frag string `json:"frag"`
}

// ShardEntry maps a first-character range [Lo,Hi] to a content-addressed postings file. A term is
// served by the shard whose range contains its first character.
type ShardEntry struct {
	Lo   string `json:"lo"`
	Hi   string `json:"hi"`
	File string `json:"file"`
}

// Open reconstructs a queryable Index from an emitted index rooted at fsys (so "manifest.json" is
// at the root). It reads everything eagerly — the server-side/CLI query path; the browser reader
// is lazy. It errors on an unknown analyser or a newer format version, since either means the
// query side can't faithfully reproduce build-side results.
func Open(fsys fs.FS) (*Index, error) {
	return OpenManifest(fsys, "manifest.json")
}

// OpenManifest opens a named v1, v2 or v3 deployment from a trusted filesystem rooted at the index.
func OpenManifest(fsys fs.FS, name string) (*Index, error) {
	r, err := OpenWithMode(fsys, name, Eager)
	if err != nil {
		return nil, err
	}
	return r.base, nil
}
