//go:build integration

package httpapi

import (
	"bytes"
	"context"
	"encoding/base64"
	"fmt"
	"io/fs"
	"log/slog"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/engine"
)

// storedFiles maps every stored object under root to its content.
func storedFiles(t *testing.T, root string) map[string]string {
	t.Helper()
	files := map[string]string{}
	if err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() || entry.Name() == ".janusly-store-id" {
			return err
		}
		raw, err := os.ReadFile(path)
		files[strings.TrimPrefix(path, root+"/")] = string(raw)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return files
}

// retentionPass runs the production retention loop until done holds.
func retentionPass(t *testing.T, pool *pgxpool.Pool, what string, done func() bool) {
	t.Helper()
	ctx, stop := context.WithCancel(t.Context())
	stopped := make(chan struct{})
	go func() {
		defer close(stopped)
		engine.New(pool).RunRetentionSweep(ctx, 20*time.Millisecond, 30, quietTestLogger())
	}()
	defer func() { stop(); <-stopped }()
	for deadline := time.Now().Add(8 * time.Second); !done(); time.Sleep(20 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatalf("retention never reached: %s", what)
		}
	}
}

func execAll(t *testing.T, pool *pgxpool.Pool, id string, statements ...string) {
	t.Helper()
	for _, statement := range statements {
		if _, err := pool.Exec(t.Context(), statement, id); err != nil {
			t.Fatalf("%s: %v", statement, err)
		}
	}
}

// ageRun moves a run, its event and its stored files past every window.
func ageRun(t *testing.T, pool *pgxpool.Pool, runID string) {
	t.Helper()
	execAll(t, pool, runID,
		`UPDATE run_events SET created_at = now() - interval '400 days' WHERE run_id = $1`,
		`UPDATE stored_objects SET stored_at = now() - interval '400 days' WHERE root_run_id = $1
		   OR trigger_event_id IN (SELECT id FROM trigger_events WHERE run_id = $1)`,
		`UPDATE trigger_events SET created_at = now() - interval '400 days' WHERE run_id = $1`,
		`UPDATE runs SET created_at = now() - interval '400 days' WHERE id = $1`)
}

func countMatching(t *testing.T, pool *pgxpool.Pool, query, arg string) int {
	t.Helper()
	var count int
	if err := pool.QueryRow(t.Context(), query, arg).Scan(&count); err != nil {
		t.Fatal(err)
	}
	return count
}

type emailSeam struct {
	t          *testing.T
	h          *apiHarness
	pool       *pgxpool.Pool
	root       string
	alias      string
	workflowID string
}

func newEmailSeam(t *testing.T) *emailSeam {
	h := newAPIHarness(t)
	root := t.TempDir()
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", root)
	seam := &emailSeam{t: t, h: h, pool: testPool(t), root: root, alias: "files-" + h.org, workflowID: "wf-files-" + h.org}
	if res := h.call("POST", "/v1/workflows/save", emailWorkflow(seam.workflowID, seam.alias, nil), ""); res.status != 200 {
		t.Fatalf("save: %+v", res.body)
	}
	return seam
}

// send delivers one email with a single attachment.
func (s *emailSeam) send(messageID, content string) apiResponse {
	s.t.Helper()
	return s.h.call("POST", "/v1/triggers/email/ingest", map[string]any{
		"aliasKey": s.alias, "from": "billing@partner.example", "subject": "s", "body": "b", "dkimPass": true,
		"messageId":        messageID,
		"attachments":      []any{map[string]any{"filename": "id-card.pdf", "contentType": "application/pdf"}},
		"attachmentBodies": map[string]any{"id-card.pdf": base64.StdEncoding.EncodeToString([]byte(content))},
	}, "")
}

func (s *emailSeam) deliver(messageID, content string) (runID, eventID string) {
	s.t.Helper()
	res := s.send(messageID, content)
	data, _ := res.body["data"].(map[string]any)
	runID, _ = data["runId"].(string)
	eventID, _ = data["triggerEventId"].(string)
	if res.status != 200 || runID == "" || eventID == "" {
		s.t.Fatalf("deliver: %d %+v", res.status, res.body)
	}
	s.h.waitRun(runID, "succeeded")
	return runID, eventID
}

func TestEmailAttachmentsLeaveWithTheirRunOnly(t *testing.T) {
	seam := newEmailSeam(t)
	named, _ := seam.deliver("msg-"+seam.h.org, "AAAA")
	first, _ := seam.deliver("", "BBBB")
	second, _ := seam.deliver("", "CCCC")

	contents := slices.Sorted(maps.Values(storedFiles(t, seam.root)))
	if !slices.Equal(contents, []string{"AAAA", "BBBB", "CCCC"}) {
		t.Fatalf("every email keeps its own attachment, got %v", contents)
	}

	// The row leaves after its file, so a pass stopped in between keeps it.
	left := func(want int) bool {
		return len(storedFiles(t, seam.root)) == want &&
			countMatching(t, seam.pool, `SELECT count(*) FROM stored_objects WHERE org_id = $1`, seam.h.org) == want
	}
	ageRun(t, seam.pool, first)
	retentionPass(t, seam.pool, "the first email's file and row are deleted", func() bool { return left(2) })
	contents = slices.Sorted(maps.Values(storedFiles(t, seam.root)))
	if !slices.Equal(contents, []string{"AAAA", "CCCC"}) {
		t.Fatalf("the other emails must keep their files, got %v", contents)
	}

	ageRun(t, seam.pool, named)
	ageRun(t, seam.pool, second)
	retentionPass(t, seam.pool, "no file or row is left", func() bool { return left(0) })
}

// A redelivery must never write under a key that an earlier delivery used: a
// late delete of the old object would take the new one.
func TestEmailRedeliveryStoresUnderNewKeys(t *testing.T) {
	seam := newEmailSeam(t)
	messageID := "msg-" + seam.h.org
	runID, eventID := seam.deliver(messageID, "first")
	before := storedFiles(t, seam.root)

	// The crash state in which a relay's retry uploads again.
	execAll(t, seam.pool, eventID, `UPDATE trigger_events SET status = 'received', run_id = NULL WHERE id = $1`)
	if retried, sameEvent := seam.deliver(messageID, "second"); retried == runID || sameEvent != eventID {
		t.Fatalf("retry: run %s event %s", retried, sameEvent)
	}
	for key := range before {
		if err := os.Remove(filepath.Join(seam.root, key)); err != nil {
			t.Fatal(err)
		}
	}
	if left := slices.Collect(maps.Values(storedFiles(t, seam.root))); !slices.Equal(left, []string{"second"}) {
		t.Fatalf("the redelivered file must survive a delete of the first one, got %v", left)
	}
	if rows := countMatching(t, seam.pool, `SELECT count(*) FROM stored_objects WHERE trigger_event_id = $1`, eventID); rows != 2 {
		t.Fatalf("both uploads belong to the event, got %d", rows)
	}
}

func TestEmailWithAnUnrecordableAttachmentIsRefused(t *testing.T) {
	seam := newEmailSeam(t)
	constraint := fmt.Sprintf("test_refuse_%d", time.Now().UnixNano())
	if _, err := seam.pool.Exec(t.Context(), fmt.Sprintf(
		`ALTER TABLE stored_objects ADD CONSTRAINT %s CHECK (org_id <> '%s') NOT VALID`, constraint, seam.h.org)); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if _, err := seam.pool.Exec(context.Background(), `ALTER TABLE stored_objects DROP CONSTRAINT `+constraint); err != nil {
			t.Error(err)
		}
	})
	if res := seam.send("msg-"+seam.h.org, "lost"); res.status != 500 {
		t.Fatalf("the relay must be told to retry: %d %+v", res.status, res.body)
	}
	if files := storedFiles(t, seam.root); len(files) != 0 {
		t.Fatalf("an unrecorded file must not be uploaded: %v", files)
	}
	if rows := countMatching(t, seam.pool, `SELECT count(*) FROM trigger_events WHERE org_id = $1`, seam.h.org); rows != 0 {
		t.Fatalf("the delivery must stay retryable, got %d events", rows)
	}
}

func TestEmailIngestWithADamagedStoreIdentity(t *testing.T) {
	seam := newEmailSeam(t)
	identity := filepath.Join(seam.root, ".janusly-store-id")
	if err := os.WriteFile(identity, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	var logs bytes.Buffer
	previous := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&logs, nil)))
	t.Cleanup(func() { slog.SetDefault(previous) })
	messageID := "msg-" + seam.h.org
	for range 2 {
		if res := seam.send(messageID, "AAAA"); res.status != 500 || strings.Contains(fmt.Sprint(res.body), seam.root) {
			t.Fatalf("the relay must be told to retry: %d %+v", res.status, res.body)
		}
	}
	slog.SetDefault(previous)
	if !strings.Contains(logs.String(), ".janusly-store-id is empty or damaged") {
		t.Errorf("the operator cannot tell what to repair: %s", logs.String())
	}
	// Runs, events and files of the refused deliveries.
	left := func() []int {
		return []int{
			countMatching(t, seam.pool, `SELECT count(*) FROM runs WHERE org_id = $1`, seam.h.org),
			countMatching(t, seam.pool, `SELECT count(*) FROM trigger_events WHERE org_id = $1`, seam.h.org),
			len(storedFiles(t, seam.root)),
		}
	}
	if got := left(); !slices.Equal(got, []int{0, 0, 0}) {
		t.Fatalf("a refused delivery left %v", got)
	}

	res := seam.h.call("POST", "/v1/triggers/email/ingest", map[string]any{
		"aliasKey": seam.alias, "from": "billing@partner.example", "subject": "s", "body": "b", "dkimPass": true,
	}, "")
	if res.status != 200 {
		t.Fatalf("an email without attachments needs no store: %d %+v", res.status, res.body)
	}

	if err := os.Remove(identity); err != nil {
		t.Fatal(err)
	}
	runID, _ := seam.deliver(messageID, "AAAA")
	again := seam.send(messageID, "AAAA")
	if data, _ := again.body["data"].(map[string]any); again.status != 200 || data["runId"] != runID {
		t.Fatalf("a repeated delivery must converge: %d %+v", again.status, again.body)
	}
	if got := left(); !slices.Equal(got, []int{2, 2, 1}) {
		t.Fatalf("runs, events and files after the repair: %v", got)
	}
}

func TestEmailIngestWithoutAnObjectStore(t *testing.T) {
	seam := newEmailSeam(t)
	for provider, env := range map[string]string{"noop": "", "s3": "JANUSLY_OBJECT_STORE_BUCKET"} {
		t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", provider)
		t.Setenv("AWS_ACCESS_KEY_ID", "")
		if env != "" {
			t.Setenv(env, "bucket")
		}
		_, eventID := seam.deliver("", "AAAA")
		if dropped := countMatching(t, seam.pool, `SELECT count(*) FROM trigger_events
			WHERE id = $1 AND payload_json #>> '{event,attachments,0,stored}' = 'false'`, eventID); dropped != 1 {
			t.Errorf("%s: the event must say that the attachment was not stored", provider)
		}
	}
}

// A validation replay starts from the stored event without a parent run.
func TestEmailAttachmentStaysWhileAReplayUsesIt(t *testing.T) {
	seam := newEmailSeam(t)
	runID, eventID := seam.deliver("msg-"+seam.h.org, "AAAA")
	res := seam.h.call("POST", "/v1/workflows/"+seam.workflowID+"/replay-event", map[string]any{"triggerEventId": eventID}, "")
	data, _ := res.body["data"].(map[string]any)
	replayID, _ := data["runId"].(string)
	if res.status != 200 || replayID == "" {
		t.Fatalf("replay: %d %+v", res.status, res.body)
	}
	seam.h.waitRun(replayID, "succeeded")

	ageRun(t, seam.pool, runID)
	retentionPass(t, seam.pool, "the file is looked at after its event is purged", func() bool {
		return countMatching(t, seam.pool, `SELECT count(*) FROM stored_objects WHERE org_id = $1
			AND check_after BETWEEN now() + interval '20 hours' AND now() + interval '25 hours'
			AND NOT EXISTS (SELECT 1 FROM trigger_events te WHERE te.id = trigger_event_id)`, seam.h.org) == 1
	})
	if files := storedFiles(t, seam.root); len(files) != 1 {
		t.Fatalf("the replay still shows this file: %v", files)
	}

	ageRun(t, seam.pool, replayID)
	execAll(t, seam.pool, seam.h.org, `UPDATE stored_objects SET check_after = now() WHERE org_id = $1`)
	retentionPass(t, seam.pool, "the file leaves after the replay", func() bool { return len(storedFiles(t, seam.root)) == 0 })
}

func TestGeneratedPDFLeavesWithItsRun(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	root := t.TempDir()
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", root)
	res := h.call("POST", "/v1/start", map[string]any{"workflow": map[string]any{
		"id": "wf-pdf-" + h.org, "name": "PDF", "dslVersion": "1.0",
		"nodes": []any{map[string]any{"id": "make", "type": "tool", "config": map[string]any{
			"tool": "pdf.generate", "input": map[string]any{"template": "# Invoice", "filename": "invoice.pdf"},
		}}},
		"edges": []any{},
	}}, "")
	data, _ := res.body["data"].(map[string]any)
	runID, _ := data["runId"].(string)
	if runID == "" {
		t.Fatalf("start: %d %+v", res.status, res.body)
	}
	h.waitRun(runID, "succeeded")
	if files := storedFiles(t, root); len(files) != 1 {
		t.Fatalf("the run stores one PDF: %d", len(files))
	}
	ageRun(t, pool, runID)
	retentionPass(t, pool, "the PDF is deleted", func() bool { return len(storedFiles(t, root)) == 0 })
}

// waitForLockedSource returns once a start waits for the lock of its source.
func (s *emailSeam) waitForLockedSource(t *testing.T) {
	t.Helper()
	for deadline := time.Now().Add(4 * time.Second); ; time.Sleep(10 * time.Millisecond) {
		if countMatching(t, s.pool, `SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE $1`, "%LockSource%") == 1 {
			return
		}
		if time.Now().After(deadline) {
			t.Fatal("the start never waited for the purge")
		}
	}
}

func TestStartsFromAStoredSource(t *testing.T) {
	seam := newEmailSeam(t)
	for _, test := range []struct {
		name, path, notFound string
		body                 func(runID, eventID string) map[string]any
	}{
		{"rerun", "/runs/rerun", "not_found", func(runID, _ string) map[string]any {
			return map[string]any{"sourceRunId": runID, "nodeId": "shape"}
		}},
		{"replay lab", "/runs/replay-lab", "runs_source_run_not_found", func(runID, _ string) map[string]any {
			return map[string]any{"sourceRunId": runID}
		}},
		{"replay lab fork", "/runs/replay-lab/fork", "not_found", func(runID, _ string) map[string]any {
			return map[string]any{"sourceRunId": runID, "forkNodeId": "shape"}
		}},
		{"validate fix", "/dlq/validate-fix", "dlq_not_found", func(runID, _ string) map[string]any {
			return map[string]any{"deadLetterId": runID, "suggestedWorkflow": emailWorkflow(seam.workflowID, seam.alias, nil)}
		}},
		{"event replay", "/workflows/" + seam.workflowID + "/replay-event", "trigger_event_not_found", func(_, eventID string) map[string]any {
			return map[string]any{"triggerEventId": eventID}
		}},
	} {
		t.Run(test.name, func(t *testing.T) {
			runID, eventID := seam.deliver("", "AAAA")
			if _, err := seam.pool.Exec(t.Context(), `INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json)
				VALUES ($1, $2, $1, 'shape', '{}', '{}', '{}')`, runID, seam.h.org); err != nil {
				t.Fatal(err)
			}
			hold := func(statements ...string) pgx.Tx {
				t.Helper()
				tx, err := seam.pool.Begin(t.Context())
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { _ = tx.Rollback(context.Background()) })
				for _, statement := range statements {
					if _, err := tx.Exec(t.Context(), statement, runID); err != nil {
						t.Fatal(err)
					}
				}
				return tx
			}
			start := func() apiResponse { return seam.h.call("POST", test.path, test.body(runID, eventID), "") }

			// Another start from the same source is still open.
			other := hold(`SELECT 1 FROM runs WHERE id = $1 FOR KEY SHARE`, `SELECT 1 FROM trigger_events WHERE run_id = $1 FOR KEY SHARE`)
			if res := start(); res.status != 200 {
				t.Fatalf("next to another start: %d %+v", res.status, res.body)
			}
			_ = other.Rollback(t.Context())

			purge := hold(`DELETE FROM trigger_events WHERE run_id = $1`, `DELETE FROM runs WHERE id = $1`)
			answer := make(chan apiResponse, 1)
			go func() { answer <- start() }()
			seam.waitForLockedSource(t)
			if err := purge.Commit(t.Context()); err != nil {
				t.Fatal(err)
			}
			if res := <-answer; res.status != 404 || !strings.Contains(fmt.Sprint(res.body), test.notFound) {
				t.Errorf("source purged during the start: %d %+v", res.status, res.body)
			}
		})
	}
}

// The index over this field must not limit what a caller can send in it.
func TestADraftTestAcceptsALongSourceEventID(t *testing.T) {
	seam := newEmailSeam(t)
	var long strings.Builder
	for range 300 {
		long.WriteString(uuid.NewString()) // random text, so it does not compress
	}
	res := seam.h.call("POST", "/runs/draft-test", map[string]any{
		"workflow": emailWorkflow(seam.workflowID, seam.alias, nil),
		"input":    map[string]any{"sourceTriggerEventId": long.String()},
	}, "")
	if res.status != 200 {
		t.Fatalf("draft test: %d %.200v", res.status, res.body)
	}
}
