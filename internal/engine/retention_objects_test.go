package engine

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/objectstore"
	"github.com/johnny4young/janusly/internal/store"
)

func TestStoredFileSweepNeverLeavesTheOwnersFolder(t *testing.T) {
	root := t.TempDir()
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", root)
	_, location, err := objectstore.PrepareLocation()
	if err != nil {
		t.Fatal(err)
	}
	run := pgtype.Text{String: "run", Valid: true}
	for key, test := range map[string]struct {
		root    pgtype.Text
		deleted bool
	}{
		"orgs/a/pdf/u/x.pdf":                {run, true},
		"orgs/a/email/e/u/x.pdf":            {pgtype.Text{}, true},
		"orgs/a/email/e/u/of-a-run.pdf":     {run, false},
		"orgs/a/pdf/u/of-an-event.pdf":      {pgtype.Text{}, false},
		"orgs/ab/pdf/u/x.pdf":               {run, false},
		"orgs/a/archive/run-events/x.jsonl": {run, false},
		"orgs/a/sheets/x.csv":               {run, false},
	} {
		path := filepath.Join(root, key)
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
		err := deleteStoredObject(t.Context(), store.ClaimStoredObjectsRow{OrgID: "a", RootRunID: test.root, Location: location, ObjectKey: key})
		_, statErr := os.Stat(path)
		if (err == nil) != test.deleted || os.IsNotExist(statErr) != test.deleted {
			t.Errorf("%s: err=%v stat=%v", key, err, statErr)
		}
	}
}
