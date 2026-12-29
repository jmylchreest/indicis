// This program runs as an external consumer with an isolated module cache.
package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"slices"

	i "github.com/jmylchreest/indicis/go"
)

func check(err error) {
	if err != nil {
		panic(err)
	}
}

func verifyBuild(profile, version string) {
	info, ok := debug.ReadBuildInfo()
	if !ok {
		panic("no Go build metadata")
	}
	platform := runtime.GOOS + "_" + runtime.GOARCH
	const origin = "github.com/jmylchreest/indicis-go/"
	var found, sdk bool
	for _, m := range info.Deps {
		if m.Path == "github.com/jmylchreest/indicis/go" {
			sdk = m.Version == version && m.Replace == nil
		}
		if m.Path != origin+"lib/"+platform {
			continue
		}
		if m.Replace != nil {
			m = m.Replace
		}
		if m.Version != version || m.Path != origin+profile+"/"+platform {
			panic(fmt.Sprintf("unexpected module %v", m))
		}
		found = true
	}
	caps, err := i.BuildCapabilities()
	check(err)
	fmt.Println(platform, profile, version, caps)
	if !found || !sdk || !slices.Contains(caps, "durable") ||
		slices.Contains(caps, "lz4") != (profile == "ranked") ||
		slices.Contains(caps, "gzip") != (profile == "ranked") {
		panic("unexpected ranked codecs")
	}
}

func main() {
	profile, version, root := os.Args[1], os.Args[2], os.Args[3]
	verifyBuild(profile, version)
	ctx := context.Background()
	for _, tc := range []struct {
		name       string
		codec      i.RankedCodec
		generation uint64
	}{{"raw", i.CodecRaw, 2}, {"lz4", i.CodecLZ4, 2}, {"gzip", i.CodecGzip, 2}, {"converted", i.CodecLZ4, 3}} {
		dir := filepath.Join(root, tc.name)
		if profile == "ranked" {
			check(os.Mkdir(dir, 0700))
			writer, err := (i.NativeClient{}).CreateWriterWithCodec(ctx, dir, tc.codec)
			check(err)
			_, err = writer.Commit(ctx, 1, i.Changes{Records: []i.Record{{Namespace: "test", ID: "a", Text: "exact match"}}})
			check(err)
			writer.Close()
			if tc.name == "converted" {
				writer, err = i.OpenWriterWithCodec(ctx, dir, i.CodecRaw)
				check(err)
				_, err = writer.Compact(ctx, i.CompactionBudget{Buckets: 32, Bytes: 1 << 20, Force: true})
				check(err)
				writer.Close()
			}
		}
		db, err := i.OpenDatabase(ctx, dir)
		if profile == "lib" && (tc.name == "lz4" || tc.name == "gzip") {
			if db != nil || !errors.Is(err, i.ErrUnavailable) {
				panic(fmt.Sprintf("minimal reader accepted %s or returned %v", tc.codec, err))
			}
			continue
		}
		check(err)
		hits, stats, err := db.Search(ctx, i.Query{Text: "exact"})
		check(err)
		if hits.Total != 1 || stats.Generation != tc.generation {
			panic("readback mismatch")
		}
		db.Close()
	}
}
