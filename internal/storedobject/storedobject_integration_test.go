//go:build integration

package storedobject

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/store"
)

type fixture struct {
	t         *testing.T
	pool      *pgxpool.Pool
	org, root string
}

func newFixture(t *testing.T) *fixture {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(t.Context(), dsn)
	if err != nil {
		t.Fatal(err)
	}
	f := &fixture{t: t, pool: pool, org: fmt.Sprintf("org-stored-%d", time.Now().UnixNano()), root: t.TempDir()}
	t.Cleanup(func() {
		_, _ = pool.Exec(context.Background(), `DELETE FROM stored_objects WHERE org_id LIKE $1 || '%'`, f.org)
		pool.Close()
	})
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", f.root)
	return f
}

func (f *fixture) run(name, org, parent string) string {
	f.t.Helper()
	id := f.org + "-" + name
	if parent != "" {
		parent = f.org + "-" + parent
	}
	if _, err := f.pool.Exec(f.t.Context(), `INSERT INTO runs (id, org_id, status, workflow_version_id, parent_run_id)
		VALUES ($1, $2, 'running', 'wv', NULLIF($3, ''))`, id, org, parent); err != nil {
		f.t.Fatal(err)
	}
	return id
}

func (f *fixture) uploaded(key string) bool {
	_, err := os.Stat(filepath.Join(f.root, key))
	return err == nil
}

func (f *fixture) rows(key string) int {
	f.t.Helper()
	var count int
	if err := f.pool.QueryRow(f.t.Context(), `SELECT count(*) FROM stored_objects WHERE object_key = $1`, key).Scan(&count); err != nil {
		f.t.Fatal(err)
	}
	return count
}

func TestPutTiesARunFileToItsHighestRemainingAncestor(t *testing.T) {
	f := newFixture(t)
	root := f.run("root", f.org, "")
	f.run("child", f.org, "root")
	survivor := f.run("survivor", f.org, "purged-parent")
	f.run("below", f.org, "survivor")
	for run, want := range map[string]string{"root": root, "child": root, "survivor": survivor, "below": survivor} {
		key := "orgs/" + f.org + "/pdf/" + run + "/x.pdf"
		result, err := Put(t.Context(), store.New(f.pool), Owner{OrgID: f.org, RunID: f.org + "-" + run}, key, []byte("x"), "")
		if err != nil || !result.Ok || !f.uploaded(key) {
			t.Fatalf("%s: %+v %v", run, result, err)
		}
		var owner string
		var minutes float64
		if err := f.pool.QueryRow(t.Context(), `SELECT root_run_id, extract(epoch FROM check_after - now())::float8 / 60
			FROM stored_objects WHERE object_key = $1`, key).Scan(&owner, &minutes); err != nil {
			t.Fatal(err)
		}
		if owner != want || minutes < 23*60 {
			t.Errorf("%s: owner %s, first look in %.0f minutes", run, owner, minutes)
		}
	}
}

func TestPutUploadsNothingItCannotRecord(t *testing.T) {
	f := newFixture(t)
	other := f.org + "-other"
	run := f.run("run", f.org, "")
	foreign := f.run("foreign", other, "")
	cycle := f.run("cycle", f.org, "loop")
	f.run("loop", f.org, "cycle")
	mine := "orgs/" + f.org
	for _, test := range []struct {
		name, key string
		owner     Owner
	}{
		{"unknown run", mine + "/pdf/a/x.pdf", Owner{OrgID: f.org, RunID: f.org + "-ghost"}},
		{"another organization's run", mine + "/pdf/b/x.pdf", Owner{OrgID: f.org, RunID: foreign}},
		{"parent cycle", mine + "/pdf/c/x.pdf", Owner{OrgID: f.org, RunID: cycle}},
		{"no owner", mine + "/pdf/d/x.pdf", Owner{OrgID: f.org}},
		{"two owners", mine + "/pdf/e/x.pdf", Owner{OrgID: f.org, RunID: run, TriggerEventID: "event"}},
		{"another organization's folder", "orgs/" + other + "/pdf/f/x.pdf", Owner{OrgID: f.org, RunID: run}},
		{"archive", mine + "/archive/run-events/x.jsonl", Owner{OrgID: f.org, RunID: run}},
		{"sheet", mine + "/sheets/x.csv", Owner{OrgID: f.org, RunID: run}},
		{"event file in the run folder", mine + "/pdf/g/x.pdf", Owner{OrgID: f.org, TriggerEventID: "event"}},
	} {
		result, err := Put(t.Context(), store.New(f.pool), test.owner, test.key, []byte("x"), "")
		if err == nil || result.Ok || result.Provider != "local" || f.uploaded(test.key) || f.rows(test.key) != 0 {
			t.Errorf("%s: %+v %v", test.name, result, err)
		}
	}

	escaping := mine + "/pdf/../../" + other + "/pdf/x.pdf"
	if result, err := Put(t.Context(), store.New(f.pool), Owner{OrgID: f.org, RunID: run}, escaping, []byte("x"), ""); err != nil || result.Ok {
		t.Errorf("a key that normalizes to another tenant: %+v %v", result, err)
	}
	// The table refuses such a key by itself, without the check in Put.
	if _, err := f.pool.Exec(t.Context(), `INSERT INTO stored_objects (id, org_id, root_run_id, provider, location, object_key)
		VALUES ($1, $2, $3, 'local', '/x', $4)`, f.org, f.org, run, escaping); err == nil {
		t.Error("the table accepted a dot segment")
	}

	key := mine + "/pdf/once/x.pdf"
	owner := Owner{OrgID: f.org, RunID: run}
	if result, err := Put(t.Context(), store.New(f.pool), owner, key, []byte("first"), ""); err != nil || !result.Ok {
		t.Fatalf("first upload: %+v %v", result, err)
	}
	if result, err := Put(t.Context(), store.New(f.pool), owner, key, []byte("second"), ""); err == nil || result.Ok {
		t.Errorf("a repeated key must fail: %+v", result)
	}
	if raw, _ := os.ReadFile(filepath.Join(f.root, key)); string(raw) != "first" {
		t.Errorf("a repeated key replaced the file: %q", raw)
	}
}

func TestPutKeepsNoRecordWithoutAnUpload(t *testing.T) {
	f := newFixture(t)
	owner := Owner{OrgID: f.org, RunID: f.run("run", f.org, "")}
	key := "orgs/" + f.org + "/pdf/a/x.pdf"
	if result, err := Put(t.Context(), store.New(f.pool), owner, key, nil, ""); err != nil || result.Ok || f.rows(key) != 0 {
		t.Errorf("empty body: %+v %v", result, err)
	}
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop")
	if result, err := Put(t.Context(), store.New(f.pool), owner, key, []byte("x"), ""); err != nil || result.Ok || result.Provider != "noop" || f.rows(key) != 0 {
		t.Errorf("no store: %+v %v", result, err)
	}
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "s3")
	t.Setenv("JANUSLY_OBJECT_STORE_BUCKET", "bucket")
	t.Setenv("JANUSLY_OBJECT_STORE_ENDPOINT", "host-without-a-scheme")
	t.Setenv("AWS_ACCESS_KEY_ID", "k")
	t.Setenv("AWS_SECRET_ACCESS_KEY", "s")
	if result, err := Put(t.Context(), store.New(f.pool), owner, key, []byte("x"), ""); err == nil || result.Ok || f.rows(key) != 0 {
		t.Errorf("unusable endpoint: %+v %v", result, err)
	}
}
