package main

import (
	"testing"
	"time"
)

func TestMixed(t *testing.T) {
	for _, n := range []int{1, 5, 20} {
		stats, err := run(config{Rows: 80, Collections: n, Readers: 2, Requests: 10, UpdateEvery: 4, CheckEvery: 2})
		if err != nil {
			t.Fatal(err)
		}
		if stats.Queries != 20 || stats.Stale != 0 || stats.Recoveries != stats.Updates || stats.Updates == 0 || stats.ParityChecks < 10 || stats.Fallbacks == 0 || stats.P99NS < stats.P50NS || stats.ElapsedNS <= 0 {
			t.Fatal(stats)
		}
	}
}
func TestDeadline(t *testing.T) {
	stats, err := run(config{Rows: 100, Collections: 1, Readers: 1, Requests: 1, Duration: 10 * time.Millisecond, CheckEvery: 2})
	if err != nil || stats.Queries == 0 {
		t.Fatal(stats, err)
	}
}
