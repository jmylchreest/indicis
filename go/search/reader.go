// SPDX-License-Identifier: MIT
package search

import (
	"fmt"
	"io/fs"
	"sort"
	"strings"
	"unicode/utf8"
)

// OpenMode controls when a static reader performs I/O.
type OpenMode uint8

const (
	// Eager loads all postings and result cards during open.
	Eager OpenMode = iota
	// Lazy defers reads until a query requires the data.
	Lazy
)

// Reader provides a common search API for eager and lazy publications.
type Reader struct {
	mode    OpenMode
	fsys    fs.FS
	man     *Manifest
	base    *Index
	numbers map[string]int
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
		return nil, fmt.Errorf("search: unknown open mode")
	}
	m, err := loadManifest(fsys, name)
	if err != nil {
		return nil, err
	}
	for _, list := range [][]ShardEntry{m.Shards, m.Trigrams} {
		for i, s := range list {
			overlap := i > 0 && list[i-1].Hi >= s.Lo
			if utf8.RuneCountInString(s.Lo) != 1 || utf8.RuneCountInString(s.Hi) != 1 ||
				s.Lo > s.Hi || overlap || !fs.ValidPath(s.File) || strings.ContainsAny(s.File, "\\:") {
				return nil, fmt.Errorf("search: invalid shard route")
			}
		}
	}
	ix := &Index{manifestName: name, params: m.BM25, avgdl: m.AvgDL, analyser: builtin(m.Analyser), analyserID: m.Analyser, fuzzy: len(m.Trigrams) > 0}
	r := &Reader{mode: mode, fsys: fsys, man: m, base: ix, numbers: make(map[string]int, len(m.Docs))}
	ids := make([]string, 0, len(m.Docs))
	for id := range m.Docs {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	for n, id := range ids {
		doc := m.Docs[id]
		if doc.Len < 0 || !fs.ValidPath(doc.Frag) || strings.ContainsAny(doc.Frag, "\\:") {
			return nil, fmt.Errorf("search: invalid document entry")
		}
		r.numbers[id] = n
		meta := docMeta{id: id}
		if mode == Eager {
			f, err := readFragment(fsys, doc.Frag)
			if err != nil {
				return nil, err
			}
			meta = docMeta{id: id, url: f.URL, title: f.Title, excerpt: f.Excerpt, text: f.Text, meta: f.Meta}
		}
		ix.docs = append(ix.docs, meta)
		ix.docLen = append(ix.docLen, doc.Len)
	}
	if mode == Lazy {
		return r, nil
	}
	ix.post = map[string][]posting{}
	for _, sh := range m.Shards {
		data, err := readShard(fsys, sh.File)
		if err != nil {
			return nil, err
		}
		for term, wire := range data {
			if err := r.addPostings(ix, term, wire); err != nil {
				return nil, err
			}
		}
	}
	ix.prepare()
	r.numbers = nil
	return r, nil
}

func (r *Reader) addPostings(ix *Index, term string, wire []wirePosting) error {
	ps := make([]posting, 0, len(wire))
	for _, w := range wire {
		n, ok := r.numbers[w.ID]
		if !ok || w.TF <= 0 {
			return fmt.Errorf("search: invalid posting")
		}
		ps = append(ps, posting{doc: n, tf: w.TF})
	}
	sort.Slice(ps, func(i, j int) bool { return ps[i].doc < ps[j].doc })
	ix.post[term] = ps
	return nil
}

func route(list []ShardEntry, term string) string {
	key := firstChar(term)
	i := sort.Search(len(list), func(i int) bool { return list[i].Hi >= key })
	if i < len(list) && list[i].Lo <= key {
		return list[i].File
	}
	return ""
}

func (r *Reader) terms(query string) ([]string, error) {
	if len(query) > 4096 {
		return nil, fmt.Errorf("search: query too long")
	}
	terms := r.base.analyser(query)
	if len(terms) > 64 {
		return nil, fmt.Errorf("search: too many terms")
	}
	for _, t := range terms {
		if utf8.RuneCountInString(t) > 128 {
			return nil, fmt.Errorf("search: term too long")
		}
	}
	return terms, nil
}

// PostingFiles lists distinct initial postings in query order for optional
// prefetch by the caller. It performs no reads or speculative fuzzy expansion.
func (r *Reader) PostingFiles(query string) ([]string, error) {
	terms, err := r.terms(query)
	if err != nil {
		return nil, err
	}
	seen := map[string]bool{}
	var files []string
	for _, term := range terms {
		if file := route(r.man.Shards, term); file != "" && !seen[file] {
			files = append(files, file)
			seen[file] = true
		}
	}
	return files, nil
}

type shardCache[T any] map[string]T

func (c shardCache[T]) get(r *Reader, list []ShardEntry, key string, budget *int) (T, error) {
	file := route(list, key)
	value, ok := c[file]
	if ok || file == "" {
		return value, nil
	}
	if err := decodeShard(r.fsys, file, &value, budget); err != nil {
		return value, err
	}
	c[file] = value
	return value, nil
}

// Search returns the same BM25 results as an eager index. Missing objects
// surface as query errors. A non-positive limit returns all matches.
func (r *Reader) Search(query string, limit int) ([]Result, error) {
	if r.mode == Eager {
		return r.base.Search(query, limit), nil
	}
	terms, err := r.terms(query)
	if err != nil {
		return nil, err
	}
	budget := 64 << 20
	post := shardCache[shardData]{}
	tri := shardCache[trigramData]{}
	matched := map[string]struct{}{}
	for _, q := range terms {
		data, err := post.get(r, r.man.Shards, q, &budget)
		if err != nil {
			return nil, err
		}
		hit := false
		for term := range data {
			if strings.HasPrefix(term, q) {
				matched[term] = struct{}{}
				hit = true
			}
		}
		if hit || len(r.man.Trigrams) == 0 {
			continue
		}
		seen := map[string]bool{}
		for _, gram := range trigrams(q) {
			candidates, err := tri.get(r, r.man.Trigrams, gram, &budget)
			if err != nil {
				return nil, err
			}
			for _, term := range candidates[gram] {
				if term == "" || seen[term] {
					continue
				}
				seen[term] = true
				if len(seen) > 10000 {
					return nil, fmt.Errorf("search: too many fuzzy candidates")
				}
				if prefixLevenshtein(q, term) <= maxEditDist(q) {
					matched[term] = struct{}{}
				}
			}
		}
	}
	ix := *r.base
	ix.post = make(map[string][]posting, len(matched))
	for term := range matched {
		data, err := post.get(r, r.man.Shards, term, &budget)
		if err != nil {
			return nil, err
		}
		wire, ok := data[term]
		if !ok {
			return nil, fmt.Errorf("search: missing candidate postings")
		}
		if err := r.addPostings(&ix, term, wire); err != nil {
			return nil, err
		}
	}
	results := ix.score(matched, limit)
	for i, h := range results {
		f, err := readFragment(r.fsys, r.man.Docs[h.ID].Frag)
		if err != nil {
			return nil, err
		}
		results[i] = Result{ID: h.ID, Score: h.Score, URL: f.URL, Title: f.Title, Text: f.Text, Excerpt: f.Excerpt, Meta: f.Meta}
	}
	return results, nil
}
