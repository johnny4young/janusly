package storedobject

import (
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// A file stored without a record is never deleted, so a new writer goes
// through Put here or says why its files outlive every run and event.
func TestOnlyKnownWritersSkipTheLedger(t *testing.T) {
	allowed := map[string]string{
		"storedobject/storedobject.go": "records the file first",
		"tools/sheet.go":               "a sheet belongs to the organization",
		"engine/retention_archive.go":  "an archive replaces the purged events",
	}
	var writers []string
	err := filepath.WalkDir("..", func(path string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() || !strings.HasSuffix(path, ".go") || strings.HasSuffix(path, "_test.go") {
			return err
		}
		source, err := os.ReadFile(path)
		if strings.Contains(string(source), "objectstore.Put(") {
			writers = append(writers, strings.TrimPrefix(filepath.ToSlash(path), "../"))
		}
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, writer := range writers {
		if allowed[writer] == "" {
			t.Errorf("%s calls objectstore.Put directly; use storedobject.Put or allow it here with a reason", writer)
		}
	}
	for writer := range allowed {
		if !slices.Contains(writers, writer) {
			t.Errorf("%s no longer writes objects; remove it from the list", writer)
		}
	}
}
