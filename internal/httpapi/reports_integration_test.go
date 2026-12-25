//go:build integration

package httpapi

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/signature"
	"github.com/johnny4young/janusly/internal/store"
)

type rawHTTPResponse struct {
	StatusCode int
	Header     http.Header
}

func (h *apiHarness) rawGet(t *testing.T, path string) (rawHTTPResponse, []byte) {
	t.Helper()
	req, _ := http.NewRequest("GET", h.server.URL+path, nil)
	req.Header.Set("x-org-id", h.org)
	req.Header.Set("x-user-id", "api-tester")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("raw get %s: %v", path, err)
	}
	body, readErr := io.ReadAll(res.Body)
	closeErr := res.Body.Close()
	if readErr != nil || closeErr != nil {
		t.Fatalf("raw get %s: read: %v, close: %v", path, readErr, closeErr)
	}
	return rawHTTPResponse{StatusCode: res.StatusCode, Header: res.Header.Clone()}, body
}

// Run-explain + evidence exports: the failed run renders root cause /
// failed node / capped timeline / next action with secrets scrubbed,
// downloads carry a filename, cross-org ids 404 uniformly, and the
// incident evidence bundle stitches run + DLQ + validation + audit trail.
func TestRunExplainAndEvidenceExports(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	suffix := fmt.Sprint(time.Now().UnixNano())

	broken := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer broken.Close()
	workflow := map[string]any{
		"id": "wf-explain-" + suffix, "name": "Explain", "dslVersion": "1.0",
		"nodes": []any{map[string]any{"id": "call", "type": "http", "config": map[string]any{
			"url": broken.URL, "timeoutMs": 500,
		}}},
		"edges": []any{},
	}
	res := h.call("POST", "/v1/start", map[string]any{"workflow": workflow}, "")
	runID := extractRunID(t, res)
	h.waitRun(runID, "failed")

	// Markdown download (default format): headline sections + disposition.
	rawRes, body := h.rawGet(t, "/reports/run-explain?runId="+runID)
	if rawRes.StatusCode != 200 ||
		!strings.Contains(rawRes.Header.Get("Content-Disposition"), "run-explain-") {
		t.Fatalf("markdown export: %d %q", rawRes.StatusCode, rawRes.Header.Get("Content-Disposition"))
	}
	markdown := string(body)
	for _, section := range []string{"# Run Explain Report", "## Root cause", "## Failed node", "## Timeline", "## Next action"} {
		if !strings.Contains(markdown, section) {
			t.Fatalf("markdown missing %q:\n%s", section, markdown[:min(600, len(markdown))])
		}
	}

	// JSON envelope: failure summary, root cause owner, bounded timeline.
	rawRes, body = h.rawGet(t, "/reports/run-explain?runId="+runID+"&format=json")
	var report map[string]any
	if err := json.Unmarshal(body, &report); err != nil || rawRes.StatusCode != 200 {
		t.Fatalf("json export: %d %v", rawRes.StatusCode, err)
	}
	summary := report["summary"].(map[string]any)
	if summary["isFailure"] != true || summary["status"] != "failed" {
		t.Fatalf("summary: %+v", summary)
	}
	if report["rootCause"] == nil || report["failedNode"] == nil {
		t.Fatalf("root cause + failed node expected: %+v", report)
	}
	if len(report["timeline"].([]any)) == 0 {
		t.Fatalf("timeline expected")
	}
	if !strings.Contains(report["nextAction"].(string), " ") {
		t.Fatalf("next action: %+v", report["nextAction"])
	}

	// Contract errors + tenant isolation.
	if rawRes, _ = h.rawGet(t, "/reports/run-explain"); rawRes.StatusCode != 400 {
		t.Fatalf("missing runId must 400: %d", rawRes.StatusCode)
	}
	if rawRes, _ = h.rawGet(t, "/reports/run-explain?runId="+runID+"&format=pdf"); rawRes.StatusCode != 400 {
		t.Fatalf("unknown format must 400: %d", rawRes.StatusCode)
	}
	foreign := h.call("GET", "/reports/run-explain?runId="+runID, nil, h.org+"-other")
	if foreign.status != 404 {
		t.Fatalf("cross-org must 404: %d", foreign.status)
	}

	// Delivery uses the shared integration chokepoint. Runtime failures are
	// 200 envelopes (never route throws) and audit both the operator-visible
	// credential name and the failed outcome without exposing a secret ref.
	delivery := h.call("POST", "/reports/run-explain/deliver", map[string]any{
		"runId": runID,
		"destination": map[string]any{
			"kind": "slack", "credentialName": "missing-smoke-credential",
		},
	}, "")
	if delivery.status != 200 || delivery.body["ok"] != false || delivery.body["destination"] != "slack" ||
		delivery.body["error"] != "credential not found: missing-smoke-credential" {
		t.Fatalf("missing-credential delivery envelope: %d %+v", delivery.status, delivery.body)
	}
	var deliveryAudits int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM audit_logs
		WHERE org_id = $1 AND action = 'report.run_explain.delivered' AND target_id = $2
		  AND metadata @> '{"destination":"slack","format":"markdown","ok":false,"credentialName":"missing-smoke-credential"}'::jsonb`,
		h.org, runID).Scan(&deliveryAudits)
	if deliveryAudits != 1 {
		t.Fatalf("delivery failure must audit itself: %d", deliveryAudits)
	}
	if invalid := h.call("POST", "/reports/run-explain/deliver", map[string]any{
		"runId": runID, "destination": map[string]any{"kind": "github", "credentialName": "bot"},
	}, ""); invalid.status != 400 {
		t.Fatalf("github destination requires owner+repo: %d %+v", invalid.status, invalid.body)
	}
	if foreignDelivery := h.call("POST", "/reports/run-explain/deliver", map[string]any{
		"runId":       runID,
		"destination": map[string]any{"kind": "slack", "credentialName": "missing"},
	}, h.org+"-other"); foreignDelivery.status != 404 {
		t.Fatalf("cross-org delivery must 404: %d %+v", foreignDelivery.status, foreignDelivery.body)
	}

	// Evidence bundle: replay opens the incident + a validation run
	// exists; the export stitches every block and audits itself.
	var dlqID string
	_ = pool.QueryRow(ctx, `SELECT id FROM dead_letters WHERE run_id = $1`, runID).Scan(&dlqID)
	if res = h.call("POST", "/dlq/validate-fix", map[string]any{
		"deadLetterId": dlqID, "suggestedWorkflow": workflow,
	}, ""); res.status != 200 {
		t.Fatalf("validate-fix: %d %+v", res.status, res.body)
	}
	if res = h.call("POST", "/dlq/replay", map[string]any{"deadLetterId": dlqID}, ""); res.status != 200 {
		t.Fatalf("replay: %d", res.status)
	}
	var itemID string
	if err := pool.QueryRow(ctx, `SELECT id FROM recovery_items WHERE org_id = $1 AND dead_letter_id = $2`,
		h.org, dlqID).Scan(&itemID); err != nil {
		t.Fatalf("item: %v", err)
	}
	req, _ := http.NewRequest("POST", h.server.URL+"/recovery/items/"+itemID+"/evidence?format=json", nil)
	req.Header.Set("x-org-id", h.org)
	req.Header.Set("x-user-id", "api-tester")
	evidenceRes, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("evidence: %v", err)
	}
	evidenceBody, _ := io.ReadAll(evidenceRes.Body)
	_ = evidenceRes.Body.Close()
	if evidenceRes.StatusCode != 200 {
		t.Fatalf("evidence export: %d %s", evidenceRes.StatusCode, evidenceBody)
	}
	var evidence map[string]any
	_ = json.Unmarshal(evidenceBody, &evidence)
	if evidence["incident"].(map[string]any)["id"] != itemID {
		t.Fatalf("incident block: %+v", evidence["incident"])
	}
	if evidence["deadLetter"].(map[string]any)["id"] != dlqID {
		t.Fatalf("dead letter block: %+v", evidence["deadLetter"])
	}
	if evidence["originalRun"] == nil || evidence["validationRun"] == nil {
		t.Fatalf("run + validation blocks expected: %+v", evidence)
	}
	if len(evidence["auditTrail"].([]any)) == 0 {
		t.Fatalf("audit trail expected")
	}
	var audited int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM audit_logs
		WHERE org_id = $1 AND action = 'report.evidence.exported' AND target_id = $2`,
		h.org, itemID).Scan(&audited)
	if audited != 1 {
		t.Fatalf("evidence export must audit itself: %d", audited)
	}
}

func TestRecoveryEvidenceAuditTrailChronologyTruncationScrubAndVerify(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()

	suffix := fmt.Sprint(time.Now().UnixNano())
	runID := "run-ev-" + suffix
	dlqID := "dlq-ev-" + suffix
	itemID := "ri-ev-" + suffix
	baseTime := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)

	if _, err := pool.Exec(ctx, `
		INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json)
		VALUES ($1, $2, 'v1', 'wf-ev', 'failed', '{}'::jsonb)`, runID, h.org); err != nil {
		t.Fatalf("seed run: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, workflow_json, node_json, error_json, status)
		VALUES ($1, $2, $3, 'http-1', 1, '{}'::jsonb, '{"id":"http-1","type":"http"}'::jsonb, '{"message":"upstream failed"}'::jsonb, 'open')`,
		dlqID, h.org, runID); err != nil {
		t.Fatalf("seed dlq: %v", err)
	}
	if _, err := pool.Exec(ctx, `
		INSERT INTO recovery_items (id, org_id, dead_letter_id, severity, status, sla_target_at, comments, resolution_reason)
		VALUES ($1, $2, $3, 'high', 'open', now() + interval '1 hour',
			jsonb_build_array(jsonb_build_object('body', 'rotated ' || $4::text, 'author', 'ops')), 'used ' || $4::text)`,
		itemID, h.org, dlqID, "sk-"+"proj-"+strings.Repeat("a", 28)); err != nil {
		t.Fatalf("seed recovery item: %v", err)
	}

	const totalRows = 60
	leakedSecret := "sk-" + "proj-" + strings.Repeat("a", 28)
	leakedBearer := "Bearer " + "eyJ" + "hbGciOiJIUzI1NiJ9." + "eyJzdWIiOiJ1c2VyMSJ9." + "signaturetoken123456"
	for i := range totalRows {
		targetID := itemID
		targetType := "recovery-item"
		switch i % 3 {
		case 1:
			targetID = dlqID
			targetType = "dead-letter"
		case 2:
			targetID = runID
			targetType = "run"
		}
		meta := map[string]any{"seq": i, "stage": fmt.Sprintf("step-%02d", i)}
		if i == 0 {
			meta["token"] = "failed using " + leakedSecret
			meta["headers"] = []string{leakedBearer}
		}
		metaJSON, _ := json.Marshal(meta)
		if _, err := pool.Exec(ctx, `
			INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at)
			VALUES ($1, $2, 'ops-user', $3, $4, $5, $6, $7)`,
			fmt.Sprintf("ev-audit-%s-%03d", suffix, i),
			h.org,
			fmt.Sprintf("incident.event.%02d", i),
			targetType,
			targetID,
			metaJSON,
			baseTime.Add(time.Duration(i)*time.Second),
		); err != nil {
			t.Fatalf("seed audit row %d: %v", i, err)
		}
	}

	// Default cap (1,000): all 60 rows returned in ascending chronological order.
	req, _ := http.NewRequest(http.MethodPost, h.server.URL+"/recovery/items/"+itemID+"/evidence?format=json", nil)
	req.Header.Set("x-org-id", h.org)
	req.Header.Set("x-user-id", "api-tester")
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("evidence export: %v", err)
	}
	rawBody, _ := io.ReadAll(res.Body)
	_ = res.Body.Close()
	if res.StatusCode != http.StatusOK {
		t.Fatalf("evidence export status %d: %s", res.StatusCode, rawBody)
	}

	if strings.Contains(string(rawBody), leakedSecret) || strings.Contains(string(rawBody), leakedBearer) {
		t.Fatalf("secret-shaped metadata leaked into evidence package")
	}

	var evidence map[string]any
	if err := json.Unmarshal(rawBody, &evidence); err != nil {
		t.Fatalf("decode evidence: %v", err)
	}
	trail := evidence["auditTrail"].([]any)
	if len(trail) != totalRows {
		t.Fatalf("auditTrail len = %d, want %d", len(trail), totalRows)
	}
	if evidence["auditTrailTotal"] != float64(totalRows) || evidence["auditTrailTruncated"] != false {
		t.Fatalf("totals mismatch: total=%v truncated=%v", evidence["auditTrailTotal"], evidence["auditTrailTruncated"])
	}
	for i, entry := range trail {
		row := entry.(map[string]any)
		wantAction := fmt.Sprintf("incident.event.%02d", i)
		if row["action"] != wantAction {
			t.Fatalf("row %d out of chronological order: got %v want %s", i, row["action"], wantAction)
		}
		meta := row["metadata"].(map[string]any)
		if meta["stage"] != fmt.Sprintf("step-%02d", i) {
			t.Fatalf("row %d metadata missing safe field: %+v", i, meta)
		}
	}
	firstMeta := trail[0].(map[string]any)["metadata"].(map[string]any)
	if !strings.Contains(firstMeta["token"].(string), "[redacted]") {
		t.Fatalf("row 0 token must be scrubbed: %+v", firstMeta)
	}
	if !strings.Contains(firstMeta["headers"].([]any)[0].(string), "[redacted]") {
		t.Fatalf("row 0 nested header must be scrubbed: %+v", firstMeta)
	}

	integrity := evidence["integrity"].(map[string]any)
	digest := integrity["sha256"].(string)
	if integrity["algorithm"] != "sha256" || len(digest) != 64 || len(integrity["hmacSha256"].(string)) != 64 {
		t.Fatalf("invalid integrity block: %+v", integrity)
	}
	if gotHeader := res.Header.Get("X-Janusly-Evidence-Digest"); gotHeader != "sha256="+digest {
		t.Fatalf("X-Janusly-Evidence-Digest = %q, want %q", gotHeader, "sha256="+digest)
	}
	if !strings.Contains(res.Header.Get("Access-Control-Expose-Headers"), "X-Janusly-Evidence-Digest") {
		t.Fatalf("Access-Control-Expose-Headers missing digest header: %q", res.Header.Get("Access-Control-Expose-Headers"))
	}

	// Export audit metadata records digest, total, and truncated flag.
	var exportedMetaJSON []byte
	if err := pool.QueryRow(ctx, `
		SELECT metadata FROM audit_logs
		WHERE org_id = $1 AND action = 'report.evidence.exported' AND target_id = $2
		ORDER BY created_at DESC LIMIT 1`, h.org, itemID).Scan(&exportedMetaJSON); err != nil {
		t.Fatalf("query exported audit row: %v", err)
	}
	var exportedMeta map[string]any
	_ = json.Unmarshal(exportedMetaJSON, &exportedMeta)
	if exportedMeta["digest"] != digest ||
		exportedMeta["auditTrailTotal"] != float64(totalRows) ||
		exportedMeta["auditTrailTruncated"] != false {
		t.Fatalf("exported audit metadata mismatch: %+v", exportedMeta)
	}

	// Verify unmodified package on both /v1 and unversioned routes.
	v1Verify := h.call("POST", "/v1/recovery/evidence/verify", evidence, "")
	if v1Verify.status != http.StatusOK {
		t.Fatalf("v1 verify status %d: %+v", v1Verify.status, v1Verify.body)
	}
	v1Data := v1Verify.body["data"].(map[string]any)
	if v1Data["valid"] != true || v1Data["sha256Match"] != true || v1Data["hmacMatch"] != true ||
		v1Data["expectedSha256"] != digest || v1Data["actualSha256"] != digest {
		t.Fatalf("v1 verify valid package: %+v", v1Data)
	}
	unvVerify := h.call("POST", "/recovery/evidence/verify", evidence, "")
	if unvVerify.status != http.StatusOK || unvVerify.body["valid"] != true {
		t.Fatalf("unversioned verify valid package: %d %+v", unvVerify.status, unvVerify.body)
	}

	// Modifying 1 byte causes verification to return valid: false.
	tamperedBytes := bytes.Replace(rawBody, []byte(`"step-00"`), []byte(`"step-0X"`), 1)
	if bytes.Equal(tamperedBytes, rawBody) {
		t.Fatal("failed to mutate 1 byte of evidence payload")
	}
	var tampered map[string]any
	_ = json.Unmarshal(tamperedBytes, &tampered)
	tamperedVerify := h.call("POST", "/v1/recovery/evidence/verify", tampered, "")
	if tamperedVerify.status != http.StatusOK {
		t.Fatalf("tampered verify status %d: %+v", tamperedVerify.status, tamperedVerify.body)
	}
	tamperedData := tamperedVerify.body["data"].(map[string]any)
	if tamperedData["valid"] != false || tamperedData["sha256Match"] != false || tamperedData["hmacMatch"] != false {
		t.Fatalf("tampered package must fail verify: %+v", tamperedData)
	}

	// Cross-org verification must fail HMAC check.
	crossOrgVerify := h.call("POST", "/v1/recovery/evidence/verify", evidence, h.org+"-other")
	if crossOrgVerify.status != http.StatusOK {
		t.Fatalf("cross-org verify status %d: %+v", crossOrgVerify.status, crossOrgVerify.body)
	}
	crossOrgData := crossOrgVerify.body["data"].(map[string]any)
	if crossOrgData["valid"] != false || crossOrgData["sha256Match"] != true || crossOrgData["hmacMatch"] != false {
		t.Fatalf("cross-org verify must reject HMAC: %+v", crossOrgData)
	}

	// Smaller cap (25): verifies truncation flags on JSON and truncation notice + digest on Markdown.
	cappedServer := &V1Server{
		pool:               pool,
		engine:             engine.New(pool),
		evidenceAuditLimit: 25,
	}
	rc := v1Request{
		orgID:  h.org,
		userID: "api-tester",
		authContext: &auth.Context{
			OrgID:          h.org,
			UserID:         "api-tester",
			MembershipRole: string(auth.RoleEditor),
		},
	}

	jsonRec := httptest.NewRecorder()
	jsonReq := httptest.NewRequest(http.MethodPost, "/recovery/items/"+itemID+"/evidence?format=json", nil)
	jsonReq.SetPathValue("id", itemID)
	cappedServer.recoveryEvidenceHandler(jsonRec, jsonReq, rc)
	if jsonRec.Code != http.StatusOK {
		t.Fatalf("capped json status %d: %s", jsonRec.Code, jsonRec.Body.String())
	}
	var cappedEvidence map[string]any
	_ = json.Unmarshal(jsonRec.Body.Bytes(), &cappedEvidence)
	cappedTrail := cappedEvidence["auditTrail"].([]any)
	// Includes the 60 seeded rows + the 1 report.evidence.exported row written above.
	wantTotal := totalRows + 1
	if len(cappedTrail) != 25 ||
		cappedEvidence["auditTrailTotal"] != float64(wantTotal) ||
		cappedEvidence["auditTrailTruncated"] != true {
		t.Fatalf("capped json truncation mismatch: len=%d total=%v truncated=%v",
			len(cappedTrail), cappedEvidence["auditTrailTotal"], cappedEvidence["auditTrailTruncated"])
	}
	if cappedTrail[0].(map[string]any)["action"] != "incident.event.00" {
		t.Fatalf("capped json must retain earliest origin row first: %+v", cappedTrail[0])
	}
	if cappedEvidence["auditTrailGapAfter"] != float64(13) ||
		cappedTrail[12].(map[string]any)["action"] != "incident.event.12" ||
		cappedTrail[13].(map[string]any)["action"] != "incident.event.49" ||
		cappedTrail[24].(map[string]any)["action"] != "report.evidence.exported" {
		t.Fatalf("capped json must keep both ends and mark the gap after %v", cappedEvidence["auditTrailGapAfter"])
	}

	mdRec := httptest.NewRecorder()
	mdReq := httptest.NewRequest(http.MethodPost, "/recovery/items/"+itemID+"/evidence?format=markdown", nil)
	mdReq.SetPathValue("id", itemID)
	cappedServer.recoveryEvidenceHandler(mdRec, mdReq, rc)
	if mdRec.Code != http.StatusOK {
		t.Fatalf("capped markdown status %d: %s", mdRec.Code, mdRec.Body.String())
	}
	mdDigest := mdRec.Header().Get("X-Janusly-Evidence-Digest")
	if !strings.HasPrefix(mdDigest, "sha256=") || len(mdDigest) != len("sha256=")+64 {
		t.Fatalf("markdown missing X-Janusly-Evidence-Digest: %q", mdDigest)
	}
	mdBody := mdRec.Body.String()
	wantNotice := fmt.Sprintf("Audit trail truncated — showing 25 of %d entries", wantTotal+1)
	if !strings.Contains(mdBody, wantNotice) {
		t.Fatalf("markdown missing truncation notice %q:\n%s", wantNotice, mdBody)
	}
	if !strings.Contains(mdBody, fmt.Sprintf("… %d entries omitted …", wantTotal+1-25)) {
		t.Fatalf("markdown must mark the gap:\n%s", mdBody)
	}
}

func TestRecoveryEvidenceAuditErrorReturns500(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()

	suffix := fmt.Sprint(time.Now().UnixNano())
	dlqID := "dlq-err-" + suffix
	itemID := "ri-err-" + suffix
	if _, err := pool.Exec(ctx, `
		INSERT INTO recovery_items (id, org_id, dead_letter_id, severity, status, sla_target_at)
		VALUES ($1, $2, $3, 'high', 'open', now() + interval '1 hour')`,
		itemID, h.org, dlqID); err != nil {
		t.Fatalf("seed recovery item: %v", err)
	}

	// Handler path: audit query error must return 500 recovery_evidence_audit_unavailable, never 200.
	failingServer := &V1Server{
		pool:   pool,
		engine: engine.New(pool),
		evidenceAuditQuery: func(context.Context, string, []string, int32) ([]store.ListAuditRowsForTargetsRow, int32, error) {
			return nil, 0, errors.New("simulated audit_logs query failure")
		},
	}
	rec := httptest.NewRecorder()
	req := httptest.NewRequest(http.MethodPost, "/recovery/items/"+itemID+"/evidence?format=json", nil)
	req.SetPathValue("id", itemID)
	failingServer.recoveryEvidenceHandler(rec, req, v1Request{orgID: h.org, userID: "api-tester"})
	if rec.Code != http.StatusInternalServerError {
		t.Fatalf("audit failure must return 500, got %d: %s", rec.Code, rec.Body.String())
	}
	var errBody map[string]any
	_ = json.Unmarshal(rec.Body.Bytes(), &errBody)
	if errBody["code"] != "recovery_evidence_audit_unavailable" {
		t.Fatalf("unexpected error code: %+v", errBody)
	}

	// Store loader path: a closed pgx pool returns an error rather than swallowing it.
	closedPool, err := pgxpool.New(ctx, os.Getenv("JANUSLY_DATABASE_URL"))
	if err != nil {
		t.Fatalf("temp pool: %v", err)
	}
	closedPool.Close()
	closedServer := &V1Server{pool: closedPool}
	if _, _, err := closedServer.loadEvidenceAuditTrail(ctx, h.org, []string{itemID}, 1000); err == nil {
		t.Fatal("loadEvidenceAuditTrail must propagate closed-pool DB errors")
	}
}

// failingQueryTracer cancels one named query, so each lookup of the evidence
// handler can be made to fail while the rest keep working.
type failingQueryTracer struct{ name string }

func (f failingQueryTracer) TraceQueryStart(ctx context.Context, _ *pgx.Conn, data pgx.TraceQueryStartData) context.Context {
	if strings.HasPrefix(data.SQL, "-- name: "+f.name+" ") {
		canceled, cancel := context.WithCancel(ctx)
		cancel()
		return canceled
	}
	return ctx
}

func (failingQueryTracer) TraceQueryEnd(context.Context, *pgx.Conn, pgx.TraceQueryEndData) {}

func TestRecoveryEvidenceLookupFailureIsNeverAPartialPackage(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	runID, dlqID, itemID := "run-part-"+suffix, "dlq-part-"+suffix, "ri-part-"+suffix
	for _, seed := range []struct {
		sql  string
		args []any
	}{
		{`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json)
			VALUES ($1, $2, 'v1', 'wf-part', 'failed', '{}'::jsonb)`, []any{runID, h.org}},
		{`INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, workflow_json, node_json, error_json, status)
			VALUES ($1, $2, $3, 'n', 1, '{}'::jsonb, '{}'::jsonb, '{"message":"x"}'::jsonb, 'open')`, []any{dlqID, h.org, runID}},
		{`INSERT INTO recovery_items (id, org_id, dead_letter_id, severity, status, sla_target_at)
			VALUES ($1, $2, $3, 'high', 'open', now() + interval '1 hour')`, []any{itemID, h.org, dlqID}},
	} {
		if _, err := pool.Exec(ctx, seed.sql, seed.args...); err != nil {
			t.Fatalf("seed: %v", err)
		}
	}
	for _, query := range []string{
		"", "GetRecoveryItemByID", "GetDeadLetter", "GetRun", "ListRunNodesByRunForOrg", "FindLatestValidationRunForParent",
	} {
		t.Run("fail "+query, func(t *testing.T) {
			config, err := pgxpool.ParseConfig(os.Getenv("JANUSLY_DATABASE_URL"))
			if err != nil {
				t.Fatal(err)
			}
			want := http.StatusOK
			if query != "" {
				config.ConnConfig.Tracer = failingQueryTracer{query}
				want = http.StatusInternalServerError
			}
			traced, err := pgxpool.NewWithConfig(ctx, config)
			if err != nil {
				t.Fatal(err)
			}
			defer traced.Close()
			rec := httptest.NewRecorder()
			req := httptest.NewRequest(http.MethodPost, "/recovery/items/"+itemID+"/evidence?format=json", nil)
			req.SetPathValue("id", itemID)
			server := &V1Server{pool: traced, engine: engine.New(traced)}
			server.recoveryEvidenceHandler(rec, req, v1Request{orgID: h.org, userID: "api-tester"})
			if rec.Code != want {
				t.Fatalf("status = %d, want %d: %s", rec.Code, want, rec.Body.String())
			}
		})
	}
}

// The canary sits in every place that repeats the error, whole or shortened: the
// evidence package, and the run report that is downloaded or sent to the provider.
func TestRecoveryEvidenceHidesNamedCredentialsEverywhere(t *testing.T) {
	bed := newEvalBed(t)
	for name, secret := range map[string]string{
		"named":  "password=hunter2SuperSecretValue",
		"json":   `{"name":"Authorization","value":"ApiKey hunter2SuperSecretValue"}`,
		"url":    "https://svc:hunter2SuperSecretValue@db.example.com/path",
		"google": "ya29.hunter2SuperSecretValuehunter2",
	} {
		// The signature is cut at 80 characters and the run report at 240.
		for _, pad := range []int{2, 11, 38} {
			id := bed.deadLetter(fmt.Sprint(name, pad), bed.h.org, strings.Repeat("alpha ", pad)+secret)
			var raw string
			if err := bed.pool.QueryRow(t.Context(), `INSERT INTO run_nodes (id, org_id, run_id, node_id, status, state_json, error_json)
				SELECT 'node-' || id, org_id, run_id, node_id, 'failed', '{"nodeType":"http"}', error_json FROM dead_letters WHERE id = $1
				RETURNING error_json->>'message'`, id).Scan(&raw); err != nil {
				t.Fatal(err)
			}
			cut := signature.Normalize(raw, signature.Context{}).Signature
			bed.exec(`INSERT INTO recovery_items (id, org_id, dead_letter_id, severity, status, sla_target_at, error_signature)
				VALUES ($1, $2, $3, 'high', 'open', now(), $4)`, "item-"+id, bed.h.org, id, cut)
			bed.exec(`INSERT INTO audit_logs (id, org_id, action, target_type, target_id, metadata)
				VALUES ($1, $2, 'recovery.item.created', 'recovery-item', $3, jsonb_build_object('errorSignature', $4::text)),
				       ($5, $2, 'recovery.cluster_apply', 'dlq', $6, jsonb_build_object('clusterSignature', $4::text, 'failureSignature', $4::text))`,
				"audit-"+id, bed.h.org, "item-"+id, cut, "apply-"+id, id)
			bed.requests = nil
			if res := bed.h.call("POST", "/ai/explain-run", map[string]any{"runId": "run-" + id}, ""); res.status != http.StatusOK || len(bed.requests) != 1 {
				t.Fatalf("explain: %d %+v prompts=%d", res.status, res.body, len(bed.requests))
			}
			texts := map[string]string{"prompt": bed.requests[0]}
			for name, target := range map[string]string{
				"json":            "POST /recovery/items/item-" + id + "/evidence?format=json",
				"markdown":        "POST /recovery/items/item-" + id + "/evidence?format=markdown",
				"report json":     "GET /reports/run-explain?format=json&runId=run-" + id,
				"report markdown": "GET /reports/run-explain?format=markdown&runId=run-" + id,
			} {
				method, path, _ := strings.Cut(target, " ")
				req, _ := http.NewRequest(method, bed.h.server.URL+path, nil)
				req.Header.Set("x-org-id", bed.h.org)
				req.Header.Set("x-user-id", "api-tester")
				res, err := http.DefaultClient.Do(req)
				if err != nil {
					t.Fatal(err)
				}
				body, _ := io.ReadAll(res.Body)
				_ = res.Body.Close()
				texts[name] = string(body)
				if res.StatusCode != http.StatusOK {
					t.Fatalf("%s %s: %d %s", id, name, res.StatusCode, body)
				}
			}
			for name, text := range texts {
				if !strings.Contains(text, "alpha") {
					t.Errorf("%s %s lost the readable text: %s", id, name, text)
				}
				for _, part := range []string{"hunter", "svc:", "ya29"} {
					if strings.Contains(text, part) {
						t.Errorf("%s %s holds %q: %s", id, name, part, text)
					}
				}
			}
			for _, field := range []string{`"errorSignature"`, `"clusterSignature"`, `"failureSignature"`, `"rootCause":{`} {
				if !strings.Contains(texts["json"], field) {
					t.Errorf("%s lost %s: %s", id, field, texts["json"])
				}
			}
		}
	}
}

func TestRecoveryEvidenceKeepsTheCauseOnATokenURL(t *testing.T) {
	bed := newEvalBed(t)
	const message = `Post "https://auth.example.com/oauth/token": dial tcp: lookup auth.example.com: no such host`
	id := bed.deadLetter("dns", bed.h.org, message)
	bed.exec(`INSERT INTO run_nodes (id, org_id, run_id, node_id, status, state_json, error_json)
		SELECT 'node-' || id, org_id, run_id, node_id, 'failed', '{"nodeType":"http"}', error_json FROM dead_letters WHERE id = $1`, id)
	bed.exec(`INSERT INTO recovery_items (id, org_id, dead_letter_id, severity, status, sla_target_at)
		VALUES ($1, $2, $3, 'high', 'open', now())`, "item-"+id, bed.h.org, id)
	body := bed.h.call("POST", "/recovery/items/item-"+id+"/evidence", nil, "").body
	run := body["originalRun"].(map[string]any)
	for _, block := range []any{body["deadLetter"], run["failedNode"]} {
		if got := block.(map[string]any)["errorSummary"]; got != message {
			t.Errorf("errorSummary = %v", got)
		}
	}
	for _, block := range []any{body["deadLetter"], run["rootCause"]} {
		if got := block.(map[string]any)["signature"]; got != "DNS lookup failed on http node" {
			t.Errorf("signature = %v", got)
		}
	}
	if category := run["rootCause"].(map[string]any)["category"]; category != "network_timeout" {
		t.Errorf("category = %v", category)
	}
}
