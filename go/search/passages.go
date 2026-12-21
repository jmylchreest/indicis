// SPDX-License-Identifier: MIT
package search

import (
	"slices"
	"strings"
)

type passage struct {
	File  string   `json:"file"`
	Terms []string `json:"terms"`
}

// Store the directory separately so preview hits pay only for its path.
func emitPassages(dst Writer, written map[string]bool, body string, analyse Analyser) (string, error) {
	put := func(value any) (string, error) {
		data, err := canonicalJSON(value)
		if err != nil {
			return "", err
		}
		file := "passage/" + contentHash(data) + ".json"
		if !written[file] {
			if err := dst.Put(file, data); err != nil {
				return "", err
			}
			written[file] = true
		}
		return file, nil
	}
	text := []rune(strings.Join(strings.Fields(body), " "))
	var directory []passage
	for end := snippetTextCap; end < len(text); {
		start := end - 200
		end = min(start+snippetTextCap, len(text))
		chunk := string(text[start:end])
		file, err := put(chunk)
		if err != nil {
			return "", err
		}
		terms := analyse(chunk)
		if terms == nil {
			terms = []string{}
		}
		slices.Sort(terms)
		directory = append(directory, passage{file, slices.Compact(terms)})
	}
	if len(directory) == 0 {
		return "", nil
	}
	return put(directory)
}
