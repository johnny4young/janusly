//go:build integration

package httpapi

import (
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"
)

// An incomplete intent opens a handoff instead of failing; a person's answer
// either opens the next question or finishes the draft, and the first answer wins.
func TestAuthoringHandoffLifecycle(t *testing.T) {
	t.Setenv("JANUSLY_API_SERVICE_TOKEN", "svc-handoff-token")
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	s := fmt.Sprint(time.Now().UnixNano())
	editor, viewer := "handoff-editor-"+s, "handoff-viewer-"+s
	seedMemberRow(t, pool, h.org, editor, "editor-"+s+"@example.test", "editor")
	seedMemberRow(t, pool, h.org, viewer, "viewer-"+s+"@example.test", "viewer")
	as := func(user string) map[string]string { return map[string]string{"x-user-id": user} }
	service := map[string]string{"x-user-id": editor, "Authorization": "Bearer svc-handoff-token"}
	workflowID := "wf-handoff-" + s
	if _, err := pool.Exec(t.Context(), `INSERT INTO workflows (id, org_id, name, created_by) VALUES ($1, $2, 'PagerDuty snooze', $3)`,
		workflowID, h.org, editor); err != nil {
		t.Fatal(err)
	}

	ask := map[string]any{"prompt": "Summarize tickets", "currentWorkflow": map[string]any{"id": workflowID, "nodes": []any{}, "edges": []any{}}}
	asked := h.callWithHeaders("POST", "/v1/ai/workflow-proposals", ask, "", service)
	if asked.status != http.StatusAccepted {
		t.Fatalf("incomplete intent: %d %+v", asked.status, asked.body)
	}
	first := asked.body["data"].(map[string]any)["handoff"].(map[string]any)
	questions, _ := first["questions"].([]any)
	if first["status"] != "open" || first["from"] != "ai:janusly" || first["kind"] != "authoring_question" ||
		first["workflowId"] != workflowID || first["draftName"] != "PagerDuty snooze" || len(questions) != 2 ||
		first["question"] != questions[0] || first["outcome"] != nil || !strings.HasPrefix(first["requestedBy"].(string), "service-token:") {
		t.Fatalf("handoff: %+v", first)
	}
	id := first["id"].(string)
	again := h.callWithHeaders("POST", "/v1/ai/workflow-proposals", ask, "", service)
	if again.status != http.StatusAccepted || again.body["data"].(map[string]any)["handoff"].(map[string]any)["id"] != id {
		t.Fatalf("asking again must return the open handoff: %d %+v", again.status, again.body)
	}

	item := handoffInboxItem(t, h, editor, id)
	if item == nil || item["title"] != first["question"] || item["workflowName"] != "PagerDuty snooze" || item["workflowId"] != workflowID ||
		item["expiresAt"] != nil || item["since"] == nil {
		t.Fatalf("needs-you handoff: %+v", item)
	}
	if from := item["requester"].(map[string]any); from["kind"] != "ai" || from["name"] != "Janusly AI" {
		t.Fatalf("from actor: %+v", from)
	}
	if askedBy := item["askedBy"].(map[string]any); askedBy["kind"] != "system" {
		t.Fatalf("asked by: %+v", askedBy)
	}
	if handoffInboxItem(t, h, viewer, id) != nil {
		t.Fatal("a viewer cannot answer, so the inbox must not offer the handoff")
	}

	path := "/v1/handoffs/" + id + "/answer"
	for name, attempt := range map[string]struct {
		headers map[string]string
		body    map[string]any
		status  int
		code    string
	}{
		"viewer":        {as(viewer), map[string]any{"answer": "x"}, http.StatusForbidden, ""},
		"service token": {service, map[string]any{"answer": "x"}, http.StatusForbidden, "person_required"},
		"blank":         {as(editor), map[string]any{"answer": "  "}, http.StatusBadRequest, "handoff_answer_invalid"},
		"too long":      {as(editor), map[string]any{"answer": strings.Repeat("a", 1001)}, http.StatusBadRequest, "handoff_answer_invalid"},
		"nul":           {as(editor), map[string]any{"answer": "a\x00b"}, http.StatusBadRequest, "handoff_answer_invalid"},
	} {
		res := h.callWithHeaders("POST", path, attempt.body, "", attempt.headers)
		code, _ := res.body["error"].(map[string]any)["code"].(string)
		if res.status != attempt.status || (attempt.code != "" && code != attempt.code) {
			t.Fatalf("%s: %d %+v", name, res.status, res.body)
		}
	}
	if res := h.call("GET", "/v1/handoffs/"+id, nil, "api-org-other-"+s); res.status != http.StatusNotFound {
		t.Fatalf("another organization read the handoff: %d", res.status)
	}

	// A vague answer leaves one question open: it becomes the next handoff.
	followed := h.callWithHeaders("POST", path, map[string]any{"answer": "Not sure yet"}, "", as(editor))
	if followed.status != http.StatusOK {
		t.Fatalf("answer: %d %+v", followed.status, followed.body)
	}
	answered := followed.body["data"].(map[string]any)["handoff"].(map[string]any)
	outcome := answered["outcome"].(map[string]any)
	if answered["status"] != "answered" || answered["answer"] != "Not sure yet" || answered["answeredBy"] != editor || outcome["kind"] != "handoff" {
		t.Fatalf("answered: %+v", answered)
	}
	if res := h.callWithHeaders("POST", path, map[string]any{"answer": "Again"}, "", as(editor)); res.status != http.StatusConflict {
		t.Fatalf("a second answer must conflict: %d %+v", res.status, res.body)
	}
	nextID := outcome["handoffId"].(string)
	next := h.call("GET", "/v1/handoffs/"+nextID, nil, "").body["data"].(map[string]any)["handoff"].(map[string]any)
	if next["status"] != "open" || next["requestedBy"] != first["requestedBy"] || next["workflowId"] != workflowID ||
		fmt.Sprint(next["answers"]) != "[Not sure yet]" || len(next["questions"].([]any)) != 1 {
		t.Fatalf("next handoff: %+v", next)
	}
	if handoffInboxItem(t, h, editor, id) != nil {
		t.Fatal("an answered handoff must leave the inbox")
	}

	// A complete brief resumes the draft without a provider: the deterministic fallback proposal.
	done := h.callWithHeaders("POST", "/handoffs/"+nextID+"/answer", map[string]any{"answer": "It only prepares information"}, "", as(editor))
	if done.status != http.StatusOK {
		t.Fatalf("final answer: %d %+v", done.status, done.body)
	}
	final := done.body["handoff"].(map[string]any)["outcome"].(map[string]any)
	proposal, _ := final["proposal"].(map[string]any)
	if final["kind"] != "proposal" || proposal["mode"] != "fallback" || proposal["proposal"] == nil {
		t.Fatalf("resumed draft: %+v", final)
	}

	var created, answers int
	if err := pool.QueryRow(t.Context(), `SELECT count(*) FILTER (WHERE action = 'handoff.created'), count(*) FILTER (WHERE action = 'handoff.answered')
		FROM audit_logs WHERE org_id = $1`, h.org).Scan(&created, &answers); err != nil || created != 2 || answers != 2 {
		t.Fatalf("audit: created=%d answered=%d err=%v", created, answers, err)
	}
	inbox := h.callWithHeaders("GET", "/v1/needs-you", nil, "", as(editor)).body["data"].(map[string]any)
	if decided := inbox["decidedToday"].(map[string]any); decided["byYou"] != float64(2) {
		t.Fatalf("answers count as decisions: %+v", decided)
	}
}

// PostgreSQL cannot store NUL, so a request carrying one is refused up front.
func TestAuthoringHandoffRefusesNul(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	res := h.call("POST", "/ai/workflow-proposals", map[string]any{"prompt": "Summarize\x00 tickets"}, "")
	if res.status != http.StatusBadRequest || res.body["code"] != "authoring_proposal_invalid" {
		t.Fatalf("nul prompt: %d %+v", res.status, res.body)
	}
}

// One requester cannot keep more than the limit of questions open.
func TestAuthoringHandoffLimit(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	pool := testPool(t)
	for i := range maxOpenHandoffsPerRequester {
		if _, err := pool.Exec(t.Context(), `INSERT INTO handoffs (id, org_id, kind, from_actor, requested_by, question, context, context_digest)
			VALUES ($1, $2, 'authoring_question', 'ai:janusly', 'api-tester', 'Which one?', '{}', $1)`,
			fmt.Sprintf("%s-limit-%d", h.org, i), h.org); err != nil {
			t.Fatal(err)
		}
	}
	res := h.call("POST", "/ai/workflow-proposals", map[string]any{"prompt": "Summarize tickets"}, "")
	if res.status != http.StatusTooManyRequests || res.body["code"] != "handoff_limit" {
		t.Fatalf("limit: %d %+v", res.status, res.body)
	}
}

// An answer may only use the room the prompt has left; the question stays open.
func TestAuthoringHandoffAnswerFitsThePrompt(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	prompt := "When PagerDuty pages us, snooze the incident. " + strings.Repeat("Keep the on-call engineer informed. ", 100)
	asked := h.call("POST", "/ai/workflow-proposals", map[string]any{"prompt": prompt, "brief": map[string]any{
		"objective": "Snooze PagerDuty incidents", "trigger": "pagerduty", "expectedOutcome": "Snoozed incident",
		"externalEffects": []any{}, "language": "en",
	}}, "")
	if asked.status != http.StatusAccepted {
		t.Fatalf("incomplete intent: %d %+v", asked.status, asked.body)
	}
	id := asked.body["handoff"].(map[string]any)["id"].(string)
	res := h.call("POST", "/handoffs/"+id+"/answer", map[string]any{"answer": strings.Repeat("a", 1000)}, "")
	limit, _ := res.body["params"].(map[string]any)["max"].(float64)
	if res.status != http.StatusBadRequest || res.body["code"] != "handoff_answer_invalid" || limit <= 0 || limit >= 1000 {
		t.Fatalf("an answer past the prompt limit: %d %+v", res.status, res.body)
	}
	if handoff := h.call("GET", "/handoffs/"+id, nil, "").body["handoff"].(map[string]any); handoff["status"] != "open" {
		t.Fatalf("the question must stay open: %+v", handoff)
	}
}

func handoffInboxItem(t *testing.T, h *apiHarness, user, id string) map[string]any {
	t.Helper()
	res := h.callWithHeaders("GET", "/v1/needs-you", nil, "", map[string]string{"x-user-id": user})
	if res.status != http.StatusOK {
		t.Fatalf("needs-you: %d %+v", res.status, res.body)
	}
	for _, raw := range res.body["data"].(map[string]any)["items"].([]any) {
		if item := raw.(map[string]any); item["kind"] == "handoff" && item["id"] == id {
			return item
		}
	}
	return nil
}
