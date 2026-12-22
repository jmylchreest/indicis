package indicis

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"sync"
	"testing"
	"time"
)

// Run explicitly because every iteration issues several durable syncs.
func TestMaintenanceSoak(t *testing.T) {
	raw := os.Getenv("INDICIS_SOAK_EDITS")
	if raw == "" {
		t.Skip("set INDICIS_SOAK_EDITS")
	}
	edits, err := strconv.Atoi(raw)
	if err != nil || edits < 1 {
		t.Fatal("positive edit count required")
	}
	ctx := context.Background()
	dir := t.TempDir()
	disk := func() int64 {
		var size int64
		files, e := os.ReadDir(dir)
		if e != nil {
			t.Fatal(e)
		}
		for _, f := range files {
			info, e := os.Stat(filepath.Join(dir, f.Name()))
			if e != nil {
				t.Fatal(e)
			}
			size += info.Size()
		}
		return size
	}
	d, err := (NativeClient{}).CreateDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer d.Close()
	marker := func(i int) Record {
		return Record{Namespace: "edit", ID: strconv.Itoa(i), Text: "marker", Time: int64(i + 1)}
	}
	count := 5000
	if raw := os.Getenv("INDICIS_SOAK_ROWS"); raw != "" {
		count, err = strconv.Atoi(raw)
		if err != nil || count < 1 {
			t.Fatal("positive row count required")
		}
	}
	rows := append(symbolRows(count-1), marker(0))
	s, err := d.Commit(ctx, 1, Changes{Records: rows})
	if err != nil {
		t.Fatal(err)
	}
	base := disk()
	pin, err := d.Pin(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer pin.Close()
	threshold := os.Getenv("INDICIS_SOAK_MIN_RECLAIM")
	var minReclaim uint64
	if threshold != "" {
		minReclaim, err = strconv.ParseUint(threshold, 10, 64)
		if err != nil {
			t.Fatal(err)
		}
	}
	var interval time.Duration
	if raw := os.Getenv("INDICIS_SOAK_INTERVAL"); raw != "" {
		interval, err = time.ParseDuration(raw)
		if err != nil || interval < 0 {
			t.Fatal("invalid edit interval")
		}
	}
	var markers sync.Map
	head := s.Generation
	markers.Store(head, "0")
	q := Query{Text: "marker"}
	check := func(db *Database) error {
		got, st, e := db.Search(ctx, q)
		if e != nil {
			return e
		}
		want, ok := markers.Load(st.Generation)
		if !ok || got.Total != 1 || len(got.Hits) != 1 || got.Hits[0].ID != want {
			return fmt.Errorf("inconsistent result generation %d", st.Generation)
		}
		return nil
	}
	if err = check(d); err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	done := make(chan struct{})
	var stopOnce sync.Once
	stop := func() { stopOnce.Do(func() { close(done); wg.Wait() }) }
	defer stop()
	var samples [2][]time.Duration
	for r := range samples {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for {
				select {
				case <-done:
					return
				default:
				}
				start := time.Now()
				if e := check(d); e != nil {
					t.Error(e)
					return
				}
				samples[r] = append(samples[r], time.Since(start))
			}
		}()
	}
	start := time.Now()
	budget := CompactionBudget{Buckets: 4, Bytes: 8 << 20, Force: true}
	stale, err := d.Prepare(ctx, s.Generation, budget, nil)
	if err != nil {
		t.Fatal(err)
	}
	var commits, publishes []time.Duration
	var rewritten uint64
	var logical int
	retries := 0
	schedule := time.Now()
	for i := 1; i <= edits; i++ {
		time.Sleep(time.Until(schedule))
		schedule = schedule.Add(interval)
		delta := Changes{Records: []Record{marker(i)}, Delete: []Key{{"edit", strconv.Itoa(i - 1)}}}
		bytes, e := json.Marshal(delta)
		if e != nil {
			t.Fatal(e)
		}
		logical += len(bytes)
		markers.Store(head+1, strconv.Itoa(i))
		before := time.Now()
		update, e := d.Commit(ctx, head, delta)
		if e != nil {
			t.Fatal(e)
		}
		commits = append(commits, time.Since(before))
		if i == 1 {
			if _, e = d.PublishCompaction(ctx, stale.Ticket); e != ErrStaleGeneration {
				t.Fatal(e)
			}
			retries++
		}
		head = update.Generation
		markers.Store(head+1, strconv.Itoa(i))
		if threshold != "" {
			budget.Force = false
			before = time.Now()
			job, e := d.CompactIfNeeded(ctx, budget, minReclaim)
			if e != nil {
				t.Fatal(e)
			}
			if job.Completed != 0 {
				rewritten += job.WrittenBytes
				publishes = append(publishes, time.Since(before))
			}
			head = job.Generation
			continue
		}
		prepared, e := d.Prepare(ctx, update.Generation, budget, nil)
		if e != nil {
			t.Fatal(e)
		}
		rewritten += prepared.WrittenBytes
		before = time.Now()
		published, e := d.PublishCompaction(ctx, prepared.Ticket)
		if e != nil {
			t.Fatal(e)
		}
		head = published.Generation
		publishes = append(publishes, time.Since(before))
	}
	stop()
	elapsed := time.Since(start)
	if err = check(pin); err != nil {
		t.Fatal(err)
	}
	peak := disk()

	if _, err = d.Collect(ctx, head, 1, true); err != ErrBusy {
		t.Fatal(err)
	}
	pin.Close()
	if _, err = d.Collect(ctx, head, 1, true); err != nil {
		t.Fatal(err)
	}
	final := disk()
	d.Close()
	next, err := OpenDatabase(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer next.Close()
	if err = check(next); err != nil {
		t.Fatal(err)
	}
	readers := append(samples[0], samples[1]...)
	if len(readers) == 0 {
		t.Fatal("no reader progress")
	}
	quantile := func(a []time.Duration, p int) time.Duration {
		if len(a) == 0 {
			return 0
		}
		slices.Sort(a)
		return a[(len(a)*p-1)/100]
	}
	t.Logf("edits=%d publications=%d elapsed=%v reads=%d p50=%v p95=%v p99=%v commit95=%v publish95=%v retries=%d logical=%d new=%d staged=%d before=%d peak=%d after=%d reclaimed=%d", edits, len(publishes), elapsed, len(readers), quantile(readers, 50), quantile(readers, 95), quantile(readers, 99), quantile(commits, 95), quantile(publishes, 95), retries, logical, peak-base, rewritten, base, peak, final, peak-final)
}
