// Command indicis-bolt publishes an immutable search generation in bbolt.
// This example uses its own disposable database and no network services.
package main

import (
	"bytes"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"

	"github.com/jmylchreest/indicis/go/search"
	bolt "go.etcd.io/bbolt"
)

type writer struct{ bucket *bolt.Bucket }

func (w writer) Put(path string, data []byte) error {
	return w.bucket.Put([]byte(path), data)
}

func publish(db *bolt.DB, generation string, docs []search.Doc) error {
	spec := search.Collection{
		Engines: map[string]search.Engine{"prose": {Type: search.BM25}},
		Plans:   map[string]search.Plan{"default": {Engines: []string{"prose"}}},
	}
	// Atomic for a small collection. For large builds, stage batches in an
	// unpublished generation and update the active pointer in a final transaction.
	return db.Update(func(tx *bolt.Tx) error {
		root, err := tx.CreateBucketIfNotExists([]byte("search"))
		if err != nil {
			return err
		}
		bucket, err := root.CreateBucket([]byte(generation))
		if err != nil {
			return err
		}
		_, err = search.BuildCompact(docs, writer{bucket}, search.BuildOptions{Fuzzy: true}, spec, search.CompactOptions{})
		if err != nil {
			return err
		}
		return root.Put([]byte("active"), []byte(generation))
	})
}

func open(db *bolt.DB, budget uint64) (*search.Reader, error) {
	var generation []byte
	err := db.View(func(tx *bolt.Tx) error {
		root := tx.Bucket([]byte("search"))
		if root == nil {
			return fs.ErrNotExist
		}
		generation = bytes.Clone(root.Get([]byte("active")))
		if len(generation) == 0 {
			return fs.ErrNotExist
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	get := func(path string) ([]byte, error) {
		var data []byte
		err := db.View(func(tx *bolt.Tx) error {
			root := tx.Bucket([]byte("search"))
			if root == nil {
				return fs.ErrNotExist
			}
			bucket := root.Bucket(generation)
			if bucket == nil {
				return fs.ErrNotExist
			}
			value := bucket.Get([]byte(path))
			if value == nil {
				return fs.ErrNotExist
			}
			// Bolt's mapped value is only valid for the transaction's lifetime.
			data = bytes.Clone(value)
			return nil
		})
		return data, err
	}
	return search.OpenBudgetedSource(get, "manifest.json", budget)
}

func run() error {
	dir, err := os.MkdirTemp("", "indicis-bolt-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(dir)
	db, err := bolt.Open(filepath.Join(dir, "objects.db"), 0600, nil)
	if err != nil {
		return err
	}
	defer db.Close()
	if err = publish(db, "gen-1", []search.Doc{{ID: "a", Title: "Search guide", URL: "/a"}}); err != nil {
		return err
	}
	old, err := open(db, 64<<10)
	if err != nil {
		return err
	}
	defer old.Close()
	if err = publish(db, "gen-2", []search.Doc{{ID: "b", Title: "Search manual", URL: "/b"}}); err != nil {
		return err
	}
	current, err := open(db, 64<<10)
	if err != nil {
		return err
	}
	defer current.Close()
	// Both readers perform their first shard reads after the active pointer changed.
	for i, r := range []*search.Reader{old, current} {
		for range 2 {
			hits, err := r.Query("search", 10, "default")
			if err != nil {
				return err
			}
			if len(hits) != 1 || hits[0].ID != []string{"a", "b"}[i] {
				return fmt.Errorf("unexpected hits %v", hits)
			}
		}
		stats, err := r.CacheStats()
		if err != nil {
			return err
		}
		fmt.Printf("generation %d, hits %d, misses %d, charged %d/%d bytes\n", i+1, stats.Hits, stats.Misses, stats.Used, stats.Limit)
	}
	return nil
}

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
