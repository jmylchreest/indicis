//go:build indicis_local

package indicis_test

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"reflect"
	"slices"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/jmylchreest/indicis/go"
)

// This example owns its placement policy. Count demand before coalescing
// replacements so the ordered writer can distinguish a key from a range.
type pressure struct {
	leaf             uint64
	streak, cooldown int
}

func (p *pressure) observe(keys []int, leaves []uint64) (string, uint64) {
	if p.cooldown > 0 {
		p.cooldown--
		return "hold", 0
	}
	byKey := map[int]int{}
	byRange := map[uint64]int{}
	var hottest uint64
	peak := 0
	for _, k := range keys {
		byKey[k]++
		peak = max(peak, byKey[k])
		leaf := leaves[k]
		byRange[leaf]++
		if byRange[leaf] > byRange[hottest] {
			hottest = leaf
		}
	}
	if len(keys) < 16 || byRange[hottest]*2 < len(keys) {
		p.streak = 0
		return "hold", 0
	}
	if p.leaf != hottest {
		p.leaf = hottest
		p.streak = 0
	}
	p.streak++
	if p.streak < 3 {
		return "hold", 0
	}
	p.streak, p.cooldown = 0, 4
	if peak*2 >= byRange[hottest] {
		return "coalesce", hottest
	}
	return "replicate", hottest
}

func placementMust[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

func stored(path string) int64 {
	var n int64
	for _, entry := range placementMust(os.ReadDir(path)) {
		if entry.Type().IsRegular() {
			n += placementMust(entry.Info()).Size()
		}
	}
	return n
}

func usage() (int64, int64) {
	var r syscall.Rusage
	if err := syscall.Getrusage(syscall.RUSAGE_SELF, &r); err != nil {
		panic(err)
	}
	return r.Utime.Nano() + r.Stime.Nano(), r.Maxrss
}

func TestPlacementWorkloads(t *testing.T) {
	for _, mode := range []string{"uniform", "range", "key"} {
		t.Run(mode, func(t *testing.T) { workload(t, mode) })
	}
}

func workload(t *testing.T, mode string) {
	ctx := context.Background()
	client := indicis.NativeClient{Weights: map[string]any{"fields": map[string]int{"text": 1}, "policy": map[string]any{
		"text": map[string]any{"kind": "text"}, "team": map[string]any{"kind": "keyword", "filter": true, "project": true}}}}
	source := t.TempDir()
	db := placementMust(client.CreateWriter(ctx, source))
	defer db.Close()
	const n = 1024
	rows := make([]indicis.Record, n)
	leaves := make([]uint64, n)
	var hot []int
	for i := range rows {
		id := fmt.Sprint(i)
		leaf := placementMust(db.Locate(ctx, indicis.Key{Namespace: "docs", ID: id})).Partition
		leaves[i] = leaf
		if leaf == 0 {
			hot = append(hot, i)
		}
		rows[i] = indicis.Record{Namespace: "docs", ID: id, Text: fmt.Sprintf("range%02dx key%04dx", leaf, i), Fields: map[string]string{"team": fmt.Sprint(i % 2)}}
	}
	if len(hot) < 8 {
		t.Fatal("insufficient hot keys")
	}
	placementMust(db.Commit(ctx, 1, indicis.Changes{Records: rows}))
	placementMust(db.PartitionSummaries(ctx, 2, true))
	keys := make([]int, 96)
	for i := range keys {
		switch mode {
		case "uniform":
			keys[i] = i
		case "range":
			keys[i] = hot[i%len(hot)]
		case "key":
			keys[i] = hot[0]
		}
	}
	var policy pressure
	var action string
	var leaf uint64
	for i := 0; i < 3; i++ {
		action, leaf = policy.observe(keys[i*32:(i+1)*32], leaves)
		if i < 2 && action != "hold" {
			t.Fatal("transient move")
		}
	}
	if action != map[string]string{"uniform": "hold", "range": "replicate", "key": "coalesce"}[mode] {
		t.Fatal(action)
	}
	if next, _ := policy.observe(keys, leaves); next != "hold" {
		t.Fatal("cooldown")
	}
	// Only complete replacements within a single unpublished batch can collapse.
	last := map[int]int{}
	for i, k := range keys {
		last[k] = i
	}
	var updates []indicis.Record
	for i, k := range keys {
		if last[k] == i {
			rows[k].Time = int64(i + 1)
			updates = append(updates, rows[k])
		}
	}
	before := stored(source)
	start := time.Now()
	placementMust(db.Commit(ctx, 3, indicis.Changes{Records: updates}))
	writeTime := time.Since(start)
	amplification := float64(stored(source)-before) / float64(len(placementMust(json.Marshal(updates))))
	if _, err := db.Commit(ctx, 3, indicis.Changes{Records: updates}); !errors.Is(err, indicis.ErrStaleGeneration) {
		t.Fatal(err)
	}
	digest := placementMust(indicis.VerifySnapshot(ctx, source, 4)).RootDigest
	nodes := []string{t.TempDir(), t.TempDir(), t.TempDir(), t.TempDir()}
	var groups [3][]uint64
	placement := indicis.Placement{Digest: digest, Roots: nodes[:3], Partitions: map[uint64][]string{}}
	for _, part := range placementMust(db.Routing(ctx)).Partitions {
		if part.Rows == 0 {
			continue
		}
		for j := 0; j < 2; j++ {
			owner := (int(part.ID) + j) % 3
			groups[owner] = append(groups[owner], part.ID)
			placement.Partitions[part.ID] = append(placement.Partitions[part.ID], nodes[owner])
		}
	}
	stage := func(node int, ids []uint64, budget uint64) uint64 {
		return placementMust(indicis.StageReplica(ctx, source, nodes[node], indicis.ReplicaTransfer{Generation: 4, Digest: digest, Partitions: ids, Budget: budget})).CopiedBytes
	}
	var loads [4]uint64
	for i, ids := range groups {
		loads[i] = stage(i, ids, 8<<20)
	}
	// One process models the host's compare-and-swap. Keep old files
	// through every reader and the rollback window.
	var current atomic.Pointer[indicis.Placement]
	current.Store(&placement)
	next := placement
	next.Partitions = map[uint64][]string{}
	for id, paths := range placement.Partitions {
		next.Partitions[id] = paths
	}
	if action == "replicate" {
		loads[3] = stage(3, []uint64{leaf}, 64<<10)
		next.Partitions[leaf] = append([]string{nodes[3]}, next.Partitions[leaf]...)
	}
	if !current.CompareAndSwap(&placement, &next) || current.CompareAndSwap(&placement, &placement) {
		t.Fatal("stale placement")
	}
	queries := make([]indicis.Query, 32)
	for i := range queries {
		k := keys[i]
		term := fmt.Sprintf("range%02dx", leaves[k])
		if mode == "key" {
			term = fmt.Sprintf("key%04dx", k)
		}
		queries[i] = indicis.Query{Text: term, Limit: 16, Filter: map[string]any{"eq": []string{"team", fmt.Sprint(k % 2)}}, Select: []string{"team"}}
	}
	var oracle []indicis.Result
	for _, q := range queries {
		oracle = append(oracle, placementMust(client.Search(ctx, rows, q))[0])
	}
	search := func(p *indicis.Placement, i int) indicis.PlacedPage {
		// Rotate healthy replicas per request, retaining all fallbacks.
		rotate := func(paths []string) []string {
			start := i % len(paths)
			return append(slices.Clone(paths[start:]), paths[:start]...)
		}
		view := indicis.Placement{Digest: p.Digest, Roots: rotate(p.Roots), Partitions: map[uint64][]string{}}
		for id, paths := range p.Partitions {
			view.Partitions[id] = rotate(paths)
		}
		return placementMust(indicis.SearchPlaced(ctx, view, indicis.PartitionRequest{Generation: 4, Query: queries[i], Workers: 2, Scope: "demo", DecodedBytes: 4 << 20, Workspace: 4 << 20}))
	}
	footprint := func() int64 {
		var bytes int64
		for _, node := range nodes {
			bytes += stored(node)
		}
		return bytes
	}
	prepared := footprint()
	start = time.Now()
	first := search(current.Load(), 0)
	cold := time.Since(start)
	if !reflect.DeepEqual(first.Result.Result, oracle[0]) {
		t.Fatal("first read mismatch")
	}
	// Exercise the previous pin while the new placement is serving.
	prior := make(chan indicis.PlacedPage, 1)
	go func() { prior <- search(&placement, 0) }()
	cpu, _ := usage()
	type sample struct {
		index          int
		queue, elapsed time.Duration
		page           indicis.PlacedPage
	}
	samples := make(chan sample, len(queries))
	permits := make(chan struct{}, 4)
	start = time.Now()
	for i := range queries {
		go func() {
			permits <- struct{}{}
			admitted := time.Now()
			page := search(current.Load(), i)
			elapsed := time.Since(admitted)
			<-permits
			samples <- sample{i, admitted.Sub(start), elapsed, page}
		}()
	}
	var times []time.Duration
	var queue time.Duration
	var requests, bytes uint64
	for range queries {
		s := <-samples
		if !reflect.DeepEqual(s.page.Result.Result, oracle[s.index]) {
			t.Fatal("scan mismatch", s.index)
		}
		times = append(times, s.elapsed)
		queue += s.queue
		requests += s.page.Attempts
		bytes += s.page.Bytes
	}
	elapsed := time.Since(start)
	endCPU, rss := usage()
	if !reflect.DeepEqual((<-prior).Result.Result, oracle[0]) {
		t.Fatal("prior pin mismatch")
	}
	slices.Sort(times)
	if footprint() != prepared {
		t.Fatal("search changed replica storage")
	}
	// Remove the first host from service without changing the pinned root.
	if err := os.Rename(nodes[0], nodes[0]+".offline"); err != nil {
		t.Fatal(err)
	}
	failed := search(current.Load(), 0)
	if failed.Failures == 0 || !reflect.DeepEqual(failed.Result.Result, oracle[0]) {
		t.Fatal("failover")
	}
	// A fresh pointer prevents a stale publisher from succeeding after rollback.
	rollback := placement
	if !current.CompareAndSwap(&next, &rollback) || current.CompareAndSwap(&placement, &next) || !reflect.DeepEqual(search(current.Load(), 0).Result.Result, oracle[0]) {
		t.Fatal("rollback")
	}
	t.Logf("%s writes=%d/s replacements=%d amplification=%.2f loads=%v moved=%d first=%v warmMedian=%v meanQueue=%v cpu=%v peakKiB=%d reads=%.0f/s attempts=%d bytes=%d failures=%d", action, int(float64(len(updates))/writeTime.Seconds()), len(updates), amplification, loads, loads[3], cold, times[len(times)/2], queue/time.Duration(len(times)), time.Duration(endCPU-cpu), rss, float64(len(times))/elapsed.Seconds(), requests, bytes, failed.Failures)
}
