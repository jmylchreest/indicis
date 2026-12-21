// SPDX-License-Identifier: MIT
package browser_test

import (
	"bytes"
	"os"
	"testing"

	"github.com/jmylchreest/indicis/go/search/browser"
)

func TestModule(t *testing.T) {
	expected, err := os.ReadFile("../../../js/search.js")
	if err != nil {
		t.Fatal(err)
	}
	module := browser.Bytes()
	if len(module) == 0 || !bytes.Equal(module, expected) {
		t.Fatal("reader changed: run go generate ./search/browser from go/")
	}
	module[0] ^= 1
	if !bytes.Equal(browser.Bytes(), expected) {
		t.Fatal("caller modified embedded reader")
	}
}
