//go:build integration

package engine

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/prometheus/client_golang/prometheus/testutil"

	"github.com/johnny4young/janusly/internal/objectstore"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/storedobject"
)

type objectFixture struct {
	t         *testing.T
	pool      *pgxpool.Pool
	eng       *Engine
	org, root string
	logs      *captureLogHandler
}

// newObjectFixture owns the whole ledger: the sweep has no tenant scope.
func newObjectFixture(t *testing.T) *objectFixture {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(t.Context(), dsn)
	if err != nil {
		t.Fatal(err)
	}
	f := &objectFixture{t: t, pool: pool, eng: New(pool), root: t.TempDir(), logs: &captureLogHandler{},
		org: fmt.Sprintf("org-objects-%d", time.Now().UnixNano())}
	f.exec(`DELETE FROM stored_objects`)
	t.Cleanup(func() {
		for _, table := range []string{"stored_objects", "trigger_events", "dead_letters", "runs"} {
			_, _ = pool.Exec(context.Background(), `DELETE FROM `+table+` WHERE org_id LIKE $1 || '%'`, f.org)
		}
		pool.Close()
	})
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", f.root)
	return f
}

func (f *objectFixture) exec(sql string, args ...any) {
	f.t.Helper()
	if _, err := f.pool.Exec(f.t.Context(), sql, args...); err != nil {
		f.t.Fatalf("%s: %v", sql, err)
	}
}

func (f *objectFixture) count(sql string, args ...any) (count int) {
	f.t.Helper()
	if err := f.pool.QueryRow(f.t.Context(), sql, args...).Scan(&count); err != nil {
		f.t.Fatalf("%s: %v", sql, err)
	}
	return count
}

// run seeds a terminal run far past every window.
func (f *objectFixture) run(id, parent string) string {
	f.t.Helper()
	f.exec(`INSERT INTO runs (id, org_id, status, workflow_version_id, parent_run_id, created_at)
		VALUES ($1, $2, 'succeeded', 'wv', NULLIF($3, ''), now() - interval '400 days')`, id, f.org, parent)
	return id
}

func (f *objectFixture) event(id, runID string) string {
	f.t.Helper()
	f.exec(`INSERT INTO trigger_events (id, org_id, trigger_type, workflow_version_id, node_id, status, run_id, payload_json, created_at)
		VALUES ($1, $2, 'email_received', 'wv', 'inbox', 'received', NULLIF($3, ''), '{}', now() - interval '400 days')`, id, f.org, runID)
	return id
}

func (f *objectFixture) put(owner storedobject.Owner) string {
	f.t.Helper()
	folder, id := "pdf", owner.RunID
	if id == "" {
		folder, id = "email", owner.TriggerEventID
	}
	owner.OrgID = f.org
	key := fmt.Sprintf("orgs/%s/%s/%s/%d/secret-name.pdf", f.org, folder, id, time.Now().UnixNano())
	result, err := storedobject.Put(f.t.Context(), store.New(f.pool), owner, key, []byte("x"), "application/pdf")
	if err != nil || !result.Ok {
		f.t.Fatalf("put %s: %+v %v", key, result, err)
	}
	return key
}

func (f *objectFixture) runFile(runID string) string {
	return f.put(storedobject.Owner{RunID: runID})
}

func (f *objectFixture) eventFile(eventID string) string {
	return f.put(storedobject.Owner{TriggerEventID: eventID})
}

// ageFiles leaves every file as the weekly look of a live owner does, so only
// a purge or due makes the sweep see it.
func (f *objectFixture) ageFiles() {
	f.t.Helper()
	f.exec(`UPDATE stored_objects SET stored_at = now() - interval '400 days', check_after = now() + interval '3 days'`)
}

func (f *objectFixture) due(keys ...string) {
	f.t.Helper()
	f.exec(`UPDATE stored_objects SET check_after = now() WHERE object_key = ANY($1)`, keys)
}

// orphans records n files whose owner is gone; they are due now.
func (f *objectFixture) orphans(n int) []string {
	f.t.Helper()
	keys := make([]string, n)
	for i := range keys {
		keys[i] = f.eventFile(fmt.Sprintf("%s-gone-%d", f.org, i))
	}
	f.ageFiles()
	f.due(keys...)
	return keys
}

func (f *objectFixture) recorded(key string) bool {
	f.t.Helper()
	return f.count(`SELECT count(*) FROM stored_objects WHERE object_key = $1`, key) == 1
}

func (f *objectFixture) onDisk(key string) bool {
	_, err := os.Stat(filepath.Join(f.root, key))
	return err == nil
}

// sweep runs the production steps of one retention pass.
func (f *objectFixture) sweep() {
	f.t.Helper()
	logger := slog.New(f.logs)
	if err := f.eng.runDataRetention(f.t.Context(), logger); err != nil {
		f.t.Fatalf("data retention: %v", err)
	}
	if err := f.eng.runStoredObjectRetention(f.t.Context(), logger); err != nil {
		f.t.Fatalf("stored file retention: %v", err)
	}
}

func (f *objectFixture) logged(level slog.Level) (messages []string) {
	f.logs.mu.Lock()
	defer f.logs.mu.Unlock()
	for _, record := range f.logs.records {
		if record.Level != level {
			continue
		}
		line := record.Message
		record.Attrs(func(attr slog.Attr) bool { line += " " + attr.String(); return true })
		messages = append(messages, line)
	}
	return messages
}

// lookInDays reports when the sweep looks at the file again.
func (f *objectFixture) lookInDays(key string) (days float64) {
	f.t.Helper()
	if err := f.pool.QueryRow(f.t.Context(), `SELECT extract(epoch FROM check_after - now())::float8 / 86400
		FROM stored_objects WHERE object_key = $1`, key).Scan(&days); err != nil {
		f.t.Fatalf("%s: %v", key, err)
	}
	return days
}

func (f *objectFixture) wantFile(name, key string, kept bool) {
	f.t.Helper()
	if f.onDisk(key) != kept || f.recorded(key) != kept {
		f.t.Errorf("%s: want kept=%v, got file=%v row=%v", name, kept, f.onDisk(key), f.recorded(key))
	}
}

func TestStoredFilesFollowTheirOwner(t *testing.T) {
	f := newObjectFixture(t)
	id := func(name string) string { return f.org + "-" + name }

	expired := f.runFile(f.run(id("expired"), ""))
	expiredEvent := f.eventFile(f.event(id("expired-event"), id("expired")))
	orphanEvent := f.eventFile(f.event(id("orphan-event"), ""))
	neverInserted := f.eventFile(id("never-inserted"))

	held := f.runFile(f.run(id("held"), ""))
	f.exec(`INSERT INTO run_events (id, run_id, org_id, type, payload, created_at, hold_until)
		VALUES ($1, $1, $2, 'run.started', '{}', now() - interval '400 days', now() + interval '30 days')`, id("held"), f.org)
	heldEvent := f.eventFile(f.event(id("held-event"), id("held")))
	deadLetter := f.runFile(f.run(id("dlq"), ""))
	f.exec(`INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json)
		VALUES ($1, $2, $1, 'n', '{}', '{}', '{}')`, id("dlq"), f.org)
	active := f.runFile(f.run(id("active"), ""))
	f.exec(`UPDATE runs SET status = 'waiting' WHERE id = $1`, id("active"))
	buffered := f.eventFile(f.event(id("buffered"), ""))
	f.exec(`UPDATE trigger_events SET status = 'buffered' WHERE id = $1`, id("buffered"))

	f.run(id("parent"), "")
	f.exec(`UPDATE runs SET status = 'waiting' WHERE id = $1`, id("parent"))
	childFile := f.runFile(f.run(id("child"), id("parent")))

	// A child whose parent something other than the purge removed.
	sourceFile := f.runFile(f.run(id("source"), ""))
	f.run(id("rerun"), id("source"))
	f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, id("rerun"))
	f.exec(`DELETE FROM runs WHERE id = $1`, id("source"))

	archive := filepath.Join(f.root, "orgs", f.org, "archive/run-events/2026-01-01/a.jsonl")
	sheet := filepath.Join(f.root, "orgs", f.org, "sheets/a.csv")
	for _, path := range []string{archive, sheet} {
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte("x"), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	f.ageFiles()
	f.due(neverInserted, held, heldEvent, deadLetter, active, buffered, childFile, sourceFile)
	freshUpload := f.eventFile(id("still-uploading"))
	f.sweep()

	if left := f.count(`SELECT count(*) FROM runs WHERE id IN ($1, $2)`, id("expired"), id("child")); left != 0 {
		t.Fatalf("the expired runs were not purged: %d", left)
	}
	for _, check := range []struct {
		name, key string
		kept      bool
	}{
		{"expired run", expired, false},
		{"event of an expired run", expiredEvent, false},
		{"expired event without a run", orphanEvent, false},
		{"old upload whose event was never inserted", neverInserted, false},
		{"legal hold", held, true},
		{"event of a held run", heldEvent, true},
		{"open dead letter", deadLetter, true},
		{"active run", active, true},
		{"buffered event", buffered, true},
		{"purged subworkflow of a retained parent", childFile, true},
		{"removed run with a surviving child", sourceFile, true},
		{"upload whose event is not inserted yet", freshUpload, true},
	} {
		f.wantFile(check.name, check.key, check.kept)
	}
	if days := f.lookInDays(active); days < 6.9 || days > 7.1 {
		t.Errorf("a live owner is looked at weekly, got %.2f days", days)
	}
	if days := f.lookInDays(sourceFile); days < 0.9 || days > 1.1 {
		t.Errorf("a surviving rerun is looked at daily, got %.2f days", days)
	}

	// The surviving rerun can still store its own file.
	f.wantFile("file of the surviving rerun", f.runFile(id("rerun")), true)

	f.exec(`UPDATE runs SET status = 'succeeded' WHERE id = ANY($1)`, []string{id("parent"), id("rerun")})
	f.sweep()
	f.wantFile("subworkflow file after its parent", childFile, false)
	f.due(sourceFile)
	f.sweep()
	f.wantFile("source file after its rerun", sourceFile, false)

	// A deletion path that forgets the ledger delays the file, never leaks it.
	f.exec(`DELETE FROM runs WHERE id = $1`, id("active"))
	f.sweep()
	f.wantFile("before the weekly look", active, true)
	f.exec(`UPDATE stored_objects SET check_after = check_after - interval '7 days 1 minute' WHERE object_key = $1`, active)
	f.sweep()
	f.wantFile("after the weekly look", active, false)

	for _, path := range []string{archive, sheet} {
		if _, err := os.Stat(path); err != nil {
			t.Errorf("archives and sheets outlive every run: %v", err)
		}
	}
	if errorLogs, warnings := f.logged(slog.LevelError), f.logged(slog.LevelWarn); len(errorLogs)+len(warnings) != 0 {
		t.Errorf("unexpected logs: %v %v", errorLogs, warnings)
	}
}

// The purge of an old event can fall between a redelivery's upload and the
// insert of the same event id.
func TestPurgeKeepsTheFileOfARedeliveryInFlight(t *testing.T) {
	f := newObjectFixture(t)
	event := f.event(f.org+"-event", "")
	previous := f.eventFile(event)
	f.ageFiles()
	uploaded := f.eventFile(event)
	f.sweep()
	f.wantFile("previous delivery", previous, false)
	f.wantFile("delivery in flight", uploaded, true)
	f.event(event, f.run(f.org+"-run", ""))
	f.exec(`UPDATE runs SET status = 'running' WHERE org_id = $1`, f.org)
	f.due(uploaded)
	f.sweep()
	f.wantFile("delivery after its event exists", uploaded, true)
}

func TestPurgeSkipsAnEventThatARedeliveryIsStarting(t *testing.T) {
	f := newObjectFixture(t)
	event := f.event(f.org+"-event", "")
	key := f.eventFile(event)
	f.ageFiles()
	tx, err := f.pool.Begin(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }()
	if _, err := tx.Exec(t.Context(), `UPDATE trigger_events SET run_id = $2, status = 'started' WHERE id = $1`, event, f.org+"-run"); err != nil {
		t.Fatal(err)
	}
	purged := make(chan error, 1)
	go func() {
		_, err := f.eng.ProcessDataRetentionSweep(context.Background(), 0, 0)
		purged <- err
	}()
	time.Sleep(200 * time.Millisecond)
	if err := tx.Commit(t.Context()); err != nil {
		t.Fatal(err)
	}
	if err := <-purged; err != nil {
		t.Fatal(err)
	}
	if f.count(`SELECT count(*) FROM trigger_events WHERE id = $1`, event) != 1 {
		t.Error("the purge removed an event that a run had just taken")
	}
	f.wantFile("event taken during the purge", key, true)
}

func TestStoredFileSweepStaysInItsTenant(t *testing.T) {
	f := newObjectFixture(t)
	neighbor := *f
	neighbor.org = f.org + "-2"
	mine, theirs := f.run(f.org+"-a", ""), neighbor.run(neighbor.org+"-a", "")
	mineKey, theirKey := f.runFile(mine), neighbor.runFile(theirs)
	f.exec(`UPDATE runs SET created_at = now() WHERE id = $1`, theirs)
	f.ageFiles()
	f.sweep()
	f.wantFile("purged organization", mineKey, false)
	f.wantFile("other organization", theirKey, true)
}

/* ---------------------------- concurrency ----------------------------- */

// waitForBlockedPurge returns once a purge waits for a row lock.
func (f *objectFixture) waitForBlockedPurge() {
	f.t.Helper()
	for deadline := time.Now().Add(5 * time.Second); ; time.Sleep(10 * time.Millisecond) {
		if f.count(`SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%DeleteLockedRuns%'`) == 1 {
			return
		}
		if time.Now().After(deadline) {
			f.t.Fatal("the purge never waited for the claim")
		}
	}
}

func (f *objectFixture) purgeParams() store.LockExpiredRunsBatchParams {
	return store.LockExpiredRunsBatchParams{TargetOrg: f.org, Cutoff: time.Now().AddDate(0, 0, -180), BatchSize: 100}
}

// A claim that saw the owner alive must not postpone the file past the purge
// that was waiting for it.
func TestPurgeThatWaitsForAClaimStillMarksItsFiles(t *testing.T) {
	f := newObjectFixture(t)
	run := f.run(f.org+"-run", "")
	keys := []string{f.runFile(run), f.eventFile(f.event(f.org+"-event", run))}
	f.ageFiles()
	f.due(keys...)
	purged := make(chan int64, 1)
	f.eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &statementHookTx{DBTX: tx, name: "ClaimStoredObjects", before: func() {
			go func() {
				rows, err := deleteExpiredRuns(context.Background(), store.New(f.pool), f.purgeParams())
				if err != nil {
					t.Error(err)
				}
				purged <- rows
			}()
			f.waitForBlockedPurge()
		}}
	}
	if err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs)); err != nil {
		t.Fatal(err)
	}
	if rows := <-purged; rows != 1 {
		t.Fatalf("purged %d runs", rows)
	}
	for _, key := range keys {
		if days := f.lookInDays(key); days > 0 {
			t.Errorf("%s ends due in %.2f days although its owner is gone", key, days)
		}
	}
	f.eng = New(f.pool)
	f.sweep()
	for _, key := range keys {
		f.wantFile("next pass", key, false)
	}
}

func TestClaimSkipsTheFilesOfAnOpenPurge(t *testing.T) {
	f := newObjectFixture(t)
	key := f.runFile(f.run(f.org+"-run", ""))
	f.ageFiles()
	tx, err := f.pool.Begin(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }()
	if rows, err := deleteExpiredRuns(t.Context(), store.New(tx), f.purgeParams()); err != nil || rows != 1 {
		t.Fatalf("purge: %d %v", rows, err)
	}
	if err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs)); err != nil {
		t.Fatal(err)
	}
	f.wantFile("open purge", key, true)
	if err := tx.Commit(t.Context()); err != nil {
		t.Fatal(err)
	}
	f.sweep()
	f.wantFile("committed purge", key, false)
}

const sourceDoc = `{"id":"wf-source","name":"source","nodes":[
	{"id":"first","type":"noop","config":{}},{"id":"second","type":"noop","config":{}}
],"edges":[{"from":"first","to":"second"}]}`

// sourceStarts lists every way to start a run from a stored run or event.
func (f *objectFixture) sourceStarts(source, event string) map[string]func(*Engine) error {
	f.exec(`INSERT INTO run_nodes (id, run_id, org_id, node_id, status, state_json)
		SELECT $1 || '-' || node, $1, $2, node, 'succeeded', '{"output":{}}' FROM unnest(ARRAY['first', 'second']) node`, source, f.org)
	f.exec(`INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json)
		VALUES ($1, $2, $1, 'second', '{}', '{}', '{}')`, source, f.org)
	wf := mustParse(f.t, sourceDoc)
	return map[string]func(*Engine) error{
		"rerun": func(e *Engine) error {
			rows, err := store.New(f.pool).ListRunNodesByRunForOrg(f.t.Context(), store.ListRunNodesByRunForOrgParams{RunID: source, OrgID: f.org})
			if err != nil {
				return err
			}
			plan, refused := PlanRerun(source, wf, rows, "second")
			if refused != nil {
				return fmt.Errorf("plan: %+v", refused)
			}
			_, err = e.StartRun(f.t.Context(), StartInput{OrgID: f.org, Workflow: wf, Rerun: plan.Seed})
			return err
		},
		"replay lab": func(e *Engine) error {
			_, err := e.ReplayRunAsValidation(f.t.Context(), f.org, source, wf, nil, "user", false)
			return err
		},
		"replay lab fork": func(e *Engine) error {
			_, err := e.ReplayRunAsValidationFork(f.t.Context(), f.org, source, wf, "second", nil, nil, "user")
			return err
		},
		"validate fix": func(e *Engine) error {
			_, err := e.ReplayDeadLetterAsValidation(f.t.Context(), f.org, source, wf, "user")
			return err
		},
		"event replay": func(e *Engine) error {
			_, err := e.StartRun(f.t.Context(), StartInput{OrgID: f.org, Workflow: wf, DraftTest: &DraftTest{},
				ReplayMode: "validation", SourceTriggerEventID: event, Input: map[string]any{"sourceTriggerEventId": event}})
			return err
		},
	}
}

var sourceStartNames = []string{"rerun", "replay lab", "replay lab fork", "validate fix", "event replay"}

// A start that is open during a whole retention pass keeps the files it shows.
func TestAnOpenStartKeepsTheFilesOfItsSource(t *testing.T) {
	for _, name := range sourceStartNames {
		t.Run(name, func(t *testing.T) {
			f := newObjectFixture(t)
			source := f.run(f.org+"-source", "")
			event := f.event(f.org+"-event", source)
			keys := []string{f.runFile(source), f.eventFile(event)}
			start := f.sourceStarts(source, event)[name]
			f.ageFiles()
			purged := make(chan error, 1)
			starter := New(f.pool)
			starter.wrapTx = func(tx store.DBTX) store.DBTX {
				return &statementHookTx{DBTX: tx, name: "InsertRun", before: func() {
					f.exec(`DELETE FROM dead_letters WHERE run_id = $1`, source)
					go func() {
						_, err := f.eng.ProcessDataRetentionSweep(context.Background(), 0, 0)
						purged <- err
					}()
					if name == "event replay" {
						f.waitForBlockedPurge()
						return
					}
					if err := <-purged; err != nil {
						t.Error(err)
					}
					purged <- nil
				}}
			}
			if err := start(starter); err != nil {
				t.Fatal(err)
			}
			if err := <-purged; err != nil {
				t.Fatal(err)
			}
			f.sweep()
			// An event replay copies the event, not the run that it started.
			f.wantFile("source run", keys[0], name != "event replay")
			f.wantFile("source event", keys[1], true)
		})
	}
}

func TestAStartFromAPurgedSourceIsRefused(t *testing.T) {
	for _, name := range sourceStartNames {
		t.Run(name, func(t *testing.T) {
			f := newObjectFixture(t)
			source := f.run(f.org+"-source", "")
			event := f.event(f.org+"-event", source)
			start := f.sourceStarts(source, event)[name]
			statement := "LockSourceRun"
			if name == "event replay" {
				statement = "LockSourceTriggerEvent"
			}
			starter := New(f.pool)
			starter.wrapTx = func(tx store.DBTX) store.DBTX {
				return &statementHookTx{DBTX: tx, name: statement, before: func() {
					f.exec(`DELETE FROM dead_letters WHERE run_id = $1`, source)
					f.sweep()
				}}
			}
			if err := start(starter); !errors.Is(err, ErrStartSourceGone) {
				t.Fatalf("start: %v", err)
			}
			if runs := f.count(`SELECT count(*) FROM runs WHERE org_id = $1`, f.org); runs != 0 {
				t.Errorf("%d runs left", runs)
			}
		})
	}
}

// A start can commit after the purge chose its runs and before it locked them.
func TestPurgeReadsChildrenAfterItsLocks(t *testing.T) {
	f := newObjectFixture(t)
	root := f.run(f.org+"-root", "")
	source := f.run(f.org+"-source", root)
	key := f.runFile(source)
	f.ageFiles()
	f.eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &statementHookTx{DBTX: tx, name: "DeleteLockedRuns", before: func() {
			if f.count(`SELECT count(*) FROM runs WHERE id = $1`, f.org+"-rerun") == 0 {
				f.run(f.org+"-rerun", source)
				f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, f.org+"-rerun")
			}
		}}
	}
	f.sweep()
	f.sweep()
	f.wantFile("file of a source with a new rerun", key, true)
	if left := f.count(`SELECT count(*) FROM runs WHERE org_id = $1`, f.org); left != 3 {
		t.Errorf("%d of 3 runs left", left)
	}
}

// A start can take a run out of a full batch; the rest of the backlog must not
// wait for the next hour.
func TestAPurgeRefillsABatchThatLostRuns(t *testing.T) {
	for _, test := range []struct{ lost, left, locks int }{
		{lost: 1, left: 2, locks: 4},
		// Nothing was deleted, so the pass ends.
		{lost: 2, left: 7, locks: 1},
	} {
		t.Run(fmt.Sprintf("%d lost", test.lost), func(t *testing.T) {
			f := newObjectFixture(t)
			for i := range 5 {
				f.run(fmt.Sprintf("%s-run-%d", f.org, i), "")
				f.exec(`UPDATE runs SET created_at = created_at + $2 * interval '1 hour' WHERE id = $1`, fmt.Sprintf("%s-run-%d", f.org, i), i)
			}
			locks, started := 0, false
			f.eng.wrapTx = func(tx store.DBTX) store.DBTX {
				return &lockCountTx{org: f.org, locks: &locks, DBTX: &statementHookTx{DBTX: tx, name: "DeleteLockedRuns", before: func() {
					for i := 0; !started && i < test.lost; i++ {
						child := f.run(fmt.Sprintf("%s-child-%d", f.org, i), fmt.Sprintf("%s-run-%d", f.org, i))
						f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, child)
					}
					started = true
				}}}
			}
			if _, err := f.eng.ProcessDataRetentionSweep(t.Context(), 2, 10); err != nil {
				t.Fatal(err)
			}
			if left := f.count(`SELECT count(*) FROM runs WHERE org_id = $1`, f.org); left != test.left || locks != test.locks {
				t.Errorf("%d runs left after %d locks, want %d after %d", left, locks, test.left, test.locks)
			}
		})
	}
}

type lockCountTx struct {
	store.DBTX
	org   string
	locks *int
}

func (c *lockCountTx) Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error) {
	if strings.Contains(sql, "-- name: LockExpiredRunsBatch ") && slices.Contains(args, any(c.org)) {
		*c.locks++
	}
	return c.DBTX.Query(ctx, sql, args...)
}

// The held check reads a shortened id; a long one must still find its replay.
func TestAReplayHoldsItsEventWhateverTheLengthOfItsID(t *testing.T) {
	f := newObjectFixture(t)
	replayed := f.org + strings.Repeat("-long", 41)
	held, other := f.eventFile(replayed), f.eventFile(f.org+"-other")
	f.exec(`INSERT INTO runs (id, org_id, status, workflow_version_id, replay_mode, input_json)
		VALUES ($1, $1, 'running', 'wv', 'validation', jsonb_build_object('input', jsonb_build_object('sourceTriggerEventId', $2::text)))`,
		f.org, replayed)
	f.ageFiles()
	f.due(held, other)
	f.sweep()
	f.wantFile("replayed event", held, true)
	f.wantFile("event without a replay", other, false)
}

func TestClaimReadsOwnersAfterItsLocks(t *testing.T) {
	f := newObjectFixture(t)
	run := f.run(f.org+"-run", "")
	f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, run)
	key := f.runFile(run)
	f.ageFiles()
	f.due(key)
	f.eng.wrapTx = func(tx store.DBTX) store.DBTX {
		return &statementHookTx{DBTX: tx, name: "ClaimStoredObjects", before: func() {
			f.exec(`DELETE FROM runs WHERE id = $1`, run)
		}}
	}
	if err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs)); err != nil {
		t.Fatal(err)
	}
	f.wantFile("owner removed after the lock", key, false)
}

func TestAClaimLeasesItsFiles(t *testing.T) {
	f := newObjectFixture(t)
	f.orphans(3)
	provider, location, err := objectstore.Location()
	if err != nil {
		t.Fatal(err)
	}
	claim := func() int {
		t.Helper()
		rows, err := f.eng.claimStoredObjects(t.Context(), provider, location, 100, nil)
		if err != nil {
			t.Fatal(err)
		}
		return len(rows)
	}
	if first, second := claim(), claim(); first != 3 || second != 0 {
		t.Fatalf("claimed %d, then %d", first, second)
	}
	f.exec(`UPDATE stored_objects SET check_after = check_after - interval '29 minutes'`)
	if early := claim(); early != 0 {
		t.Fatalf("the lease ended early: %d", early)
	}
	// A crashed instance: the rows come back when the lease ends.
	f.exec(`UPDATE stored_objects SET check_after = check_after - interval '2 minutes'`)
	if late := claim(); late != 3 {
		t.Fatalf("claimed %d after the lease", late)
	}
}

// fakeObjectStore answers signed requests; respond can refuse a delete.
type fakeObjectStore struct {
	*httptest.Server
	mu      sync.Mutex
	deletes map[string]int
	respond func(w http.ResponseWriter, r *http.Request) (handled bool)
}

func (f *objectFixture) useFakeS3(respond func(http.ResponseWriter, *http.Request) bool) *fakeObjectStore {
	f.t.Helper()
	fake := &fakeObjectStore{deletes: map[string]int{}, respond: respond}
	fake.Server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodDelete {
			return
		}
		fake.mu.Lock()
		fake.deletes[strings.TrimPrefix(r.URL.Path, "/bucket/")]++
		fake.mu.Unlock()
		if fake.respond == nil || !fake.respond(w, r) {
			w.WriteHeader(http.StatusNoContent)
		}
	}))
	f.t.Cleanup(fake.Close)
	f.setS3(fake.URL)
	return fake
}

func (f *objectFixture) setS3(endpoint string) {
	f.t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "s3")
	f.t.Setenv("JANUSLY_OBJECT_STORE_BUCKET", "bucket")
	f.t.Setenv("JANUSLY_OBJECT_STORE_ENDPOINT", endpoint)
	f.t.Setenv("AWS_ACCESS_KEY_ID", "test-access-key")
	f.t.Setenv("AWS_SECRET_ACCESS_KEY", "test-secret-key")
}

func (s *fakeObjectStore) requests() (total int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, count := range s.deletes {
		total += count
	}
	return total
}

func TestTwoInstancesDeleteEveryFileOnce(t *testing.T) {
	f := newObjectFixture(t)
	fake := f.useFakeS3(nil)
	keys := f.orphans(450)
	otherPool, err := pgxpool.New(t.Context(), os.Getenv("JANUSLY_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	defer otherPool.Close()
	var wg sync.WaitGroup
	for _, eng := range []*Engine{f.eng, New(otherPool)} {
		wg.Go(func() {
			if err := eng.runStoredObjectRetention(context.Background(), slog.New(f.logs)); err != nil {
				t.Error(err)
			}
		})
	}
	wg.Wait()
	for _, key := range keys {
		if fake.deletes[key] != 1 {
			t.Fatalf("%s was deleted %d times", key, fake.deletes[key])
		}
	}
	if left := f.count(`SELECT count(*) FROM stored_objects`); left != 0 {
		t.Fatalf("%d rows left", left)
	}
}

func TestNoLockIsHeldWhileTheStoreAnswers(t *testing.T) {
	f := newObjectFixture(t)
	fake := f.useFakeS3(func(_ http.ResponseWriter, r *http.Request) bool {
		key := strings.TrimPrefix(r.URL.Path, "/bucket/")
		if _, err := f.pool.Exec(context.Background(), `SELECT id FROM stored_objects WHERE object_key = $1 FOR UPDATE NOWAIT`, key); err != nil {
			t.Errorf("the row is locked during its delete: %v", err)
		}
		return false
	})
	f.orphans(3)
	f.sweep()
	if fake.requests() != 3 {
		t.Fatalf("%d deletes", fake.requests())
	}
}

/* ------------------------------ failures ------------------------------ */

func TestFailedDeletesKeepTheirRowsAndAreRetried(t *testing.T) {
	f := newObjectFixture(t)
	refuse := true
	fake := f.useFakeS3(nil)
	keys := f.orphans(4)
	fake.respond = func(w http.ResponseWriter, r *http.Request) bool {
		if !refuse || !strings.HasSuffix(r.URL.Path, keys[0]) {
			return false
		}
		w.WriteHeader(http.StatusForbidden)
		_, _ = fmt.Fprintf(w, "<Error><Code>AccessDenied</Code><Key>%s</Key></Error>", keys[0])
		return true
	}
	failures := testutil.ToFloat64(metricRetentionFailures.WithLabelValues(storedObjectsTable))
	err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs))
	if err == nil || !strings.Contains(err.Error(), "AccessDenied") {
		t.Fatalf("a refused delete must fail the pass: %v", err)
	}
	if got := testutil.ToFloat64(metricRetentionFailures.WithLabelValues(storedObjectsTable)); got != failures+1 {
		t.Errorf("failed passes counted: %v", got-failures)
	}
	if errorLogs := f.logged(slog.LevelError); len(errorLogs) != 1 || strings.Contains(errorLogs[0]+err.Error(), "secret-name") {
		t.Errorf("one log line without the key, got %v", errorLogs)
	}
	for i, key := range keys {
		if f.recorded(key) != (i == 0) {
			t.Errorf("file %d recorded=%v", i, f.recorded(key))
		}
	}

	refuse = false
	f.due(keys...)
	f.sweep()
	if f.recorded(keys[0]) {
		t.Error("the next pass must delete the file")
	}
}

func TestAStoreOutageStopsThePassEarly(t *testing.T) {
	answer := func(status int, code string) func(http.ResponseWriter, *http.Request) bool {
		return func(w http.ResponseWriter, r *http.Request) bool {
			w.WriteHeader(status)
			_, _ = fmt.Fprintf(w, "<Error><Code>%s</Code><Key>%s</Key></Error>", code, r.URL.Path)
			return true
		}
	}
	hang := func(_ http.ResponseWriter, r *http.Request) bool { <-r.Context().Done(); return true }
	for _, test := range []struct {
		name    string
		respond func(http.ResponseWriter, *http.Request) bool
		refused bool
	}{
		{name: "unavailable", respond: answer(503, "SlowDown")},
		{name: "missing bucket", respond: answer(404, "NoSuchBucket")},
		{name: "hanging", respond: hang},
		{name: "refused connection", refused: true},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newObjectFixture(t)
			timeout := storedObjectDeleteTimeout
			storedObjectDeleteTimeout = 200 * time.Millisecond
			defer func() { storedObjectDeleteTimeout = timeout }()
			fake := f.useFakeS3(test.respond)
			f.orphans(120)
			if test.refused {
				fake.Close()
			}
			err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs))
			if err == nil || strings.Contains(err.Error()+strings.Join(f.logged(slog.LevelError), ""), "secret-name") {
				t.Fatalf("pass error: %v", err)
			}
			if requests := fake.requests(); requests > 16 {
				t.Errorf("%d requests reached a store that is down", requests)
			}
			if left := f.count(`SELECT count(*) FROM stored_objects`); left != 120 {
				t.Errorf("%d of 120 rows left", left)
			}
			if waiting := f.count(`SELECT count(*) FROM stored_objects WHERE check_after <= now()`); waiting != 20 {
				t.Errorf("only one batch may be claimed, %d rows still wait", waiting)
			}
		})
	}
}

func TestOneBadFileDoesNotBlockTheQueue(t *testing.T) {
	f := newObjectFixture(t)
	run := f.run(f.org+"-run", "")
	f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, run)
	first := []string{f.eventFile(f.org + "-bad")}
	for range 9 {
		first = append(first, f.runFile(run))
	}
	f.ageFiles()
	f.due(first...)
	bad := first[0]
	// A folder in the file's place cannot be deleted.
	if err := os.Remove(filepath.Join(f.root, bad)); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(f.root, bad), 0o755); err != nil {
		t.Fatal(err)
	}
	good := f.eventFile(f.org + "-good")
	f.due(good)
	pass, err := f.eng.sweepStoredObjects(t.Context(), 10, 1000)
	if err != nil || pass.deleted != 1 || pass.failed != 1 {
		t.Fatalf("%+v %v", pass, err)
	}
	f.wantFile("file behind the bad one", good, false)
	if !f.recorded(bad) {
		t.Error("the bad file must keep its row")
	}
}

func TestStoredFileSweepIsBoundedAndSurvivesACrash(t *testing.T) {
	f := newObjectFixture(t)
	keys := f.orphans(7)
	// The process died between this delete and its ledger row.
	if err := os.Remove(filepath.Join(f.root, keys[0])); err != nil {
		t.Fatal(err)
	}
	if pass, err := f.eng.sweepStoredObjects(t.Context(), 2, 2); err != nil || pass.deleted != 4 {
		t.Fatalf("two batches of two: %+v %v", pass, err)
	}
	canceled, cancel := context.WithCancel(t.Context())
	cancel()
	failures := testutil.ToFloat64(metricRetentionFailures.WithLabelValues(storedObjectsTable))
	if err := f.eng.runStoredObjectRetention(canceled, slog.New(f.logs)); !errors.Is(err, context.Canceled) {
		t.Errorf("shutdown: %v", err)
	}
	if got := testutil.ToFloat64(metricRetentionFailures.WithLabelValues(storedObjectsTable)); got != failures || len(f.logged(slog.LevelError)) != 0 {
		t.Error("a shutdown is not a failure")
	}
	f.sweep()
	for _, key := range keys {
		f.wantFile("drained", key, false)
	}
}

/* --------------------------- another store ---------------------------- */

func TestFilesOfAnotherStoreKeepTheirRows(t *testing.T) {
	for _, test := range []struct {
		name           string
		before, change func(f *objectFixture)
	}{
		{name: "storage switched off", change: func(f *objectFixture) { f.t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop") }},
		{name: "another folder", change: func(f *objectFixture) { f.t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", f.t.TempDir()) }},
		{name: "another bucket",
			before: func(f *objectFixture) { f.useFakeS3(nil) },
			change: func(f *objectFixture) { f.t.Setenv("JANUSLY_OBJECT_STORE_BUCKET", "bucket-2") }},
		{name: "same bucket name on another port",
			before: func(f *objectFixture) { f.useFakeS3(nil) },
			change: func(f *objectFixture) { f.useFakeS3(nil) }},
		{name: "credentials removed",
			before: func(f *objectFixture) { f.useFakeS3(nil) },
			change: func(f *objectFixture) { f.t.Setenv("AWS_ACCESS_KEY_ID", "") }},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newObjectFixture(t)
			if test.before != nil {
				test.before(f)
			}
			run := f.run(f.org+"-live", "")
			f.exec(`UPDATE runs SET status = 'running' WHERE id = $1`, run)
			key := f.runFile(run)
			f.ageFiles()
			f.due(key)
			test.change(f)
			f.sweep()
			if warnings := f.logged(slog.LevelWarn); len(warnings) != 0 {
				t.Errorf("a live file elsewhere is nothing to report: %v", warnings)
			}

			f.exec(`DELETE FROM runs WHERE id = $1`, run)
			f.due(key)
			f.sweep()
			if left := f.count(`SELECT count(*) FROM stored_objects WHERE check_after > now() + interval '23 hours'`); left != 1 {
				t.Errorf("the row must wait for its store")
			}
			if warnings := f.logged(slog.LevelWarn); len(warnings) != 1 || strings.Contains(warnings[0], "secret-name") {
				t.Errorf("one warning without the key, got %v", warnings)
			}
		})
	}
}

// The folder is a subdirectory of the mount, as the documentation advises.
func TestAnUnmountedVolumeKeepsItsRowsUntilItReturns(t *testing.T) {
	f := newObjectFixture(t)
	mount := filepath.Join(t.TempDir(), "data")
	f.root = filepath.Join(mount, "files")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", f.root)
	keys := f.orphans(2)
	volume := mount + "-volume"
	if err := os.Rename(mount, volume); err != nil {
		t.Fatal(err)
	}
	stillDue := func(when string) {
		t.Helper()
		if err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs)); err == nil {
			t.Errorf("%s: the pass must fail", when)
		}
		if due := f.count(`SELECT count(*) FROM stored_objects WHERE check_after <= now()`); due != 2 {
			t.Errorf("%s: %d of 2 files still due", when, due)
		}
	}
	stillDue("unmounted")
	// The archive step of the same pass can write first and create the folder.
	if result := objectstore.Put(t.Context(), "", "orgs/"+f.org+"/archive/a.jsonl", []byte("x"), ""); !result.Ok {
		t.Fatal(result)
	}
	stillDue("folder created again")

	written := f.eventFile(f.org + "-while-unmounted")
	f.sweep()
	if !f.recorded(keys[0]) || !f.recorded(keys[1]) || len(f.logged(slog.LevelWarn)) != 1 {
		t.Errorf("another disk at the same path must keep the rows and warn once: %v", f.logged(slog.LevelWarn))
	}

	if err := os.Rename(mount, mount+"-container"); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(volume, mount); err != nil {
		t.Fatal(err)
	}
	f.due(keys...)
	f.due(written)
	f.sweep()
	f.wantFile("mounted again", keys[0], false)
	f.wantFile("mounted again", keys[1], false)
	if !f.recorded(written) {
		t.Error("the file written to the other disk must keep its row")
	}
}

func TestANewLocalStoreHasNothingToReport(t *testing.T) {
	f := newObjectFixture(t)
	f.orphans(1)
	f.root = filepath.Join(t.TempDir(), "never-used")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", f.root)
	f.sweep()
	if warnings := f.logged(slog.LevelWarn); len(warnings) != 1 {
		t.Errorf("only the file of the previous store: %v", warnings)
	}
	if _, err := os.Stat(f.root); !os.IsNotExist(err) {
		t.Errorf("a sweep must not create the folder: %v", err)
	}
}

func TestAnUnusableEndpointFailsThePassWithoutClaiming(t *testing.T) {
	f := newObjectFixture(t)
	f.orphans(1)
	f.setS3("host-without-a-scheme")
	if err := f.eng.runStoredObjectRetention(t.Context(), slog.New(f.logs)); err == nil {
		t.Error("the operator must hear about it")
	}
	if due := f.count(`SELECT count(*) FROM stored_objects WHERE check_after <= now()`); due != 1 {
		t.Error("nothing may be claimed for a store without a location")
	}
}
