package runstart

import (
	"context"
	"encoding/json"
	"errors"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/engine"
)

func TestServiceStartRejectsInvalidInput(t *testing.T) {
	if _, err := (Service{}).Start(context.Background(), Request{OrgID: "org-1", Workflow: &domain.Workflow{}}); err == nil {
		t.Fatal("expected error for nil engine/pool")
	}
	// With dependencies present, each missing request field must still refuse
	// before anything touches the engine or the pool.
	svc := Service{Engine: &engine.Engine{}, Pool: &pgxpool.Pool{}}
	for name, request := range map[string]Request{
		"no workflow": {OrgID: "org-1"},
		"no org":      {Workflow: &domain.Workflow{}},
	} {
		if _, err := svc.Start(context.Background(), request); err == nil {
			t.Fatalf("%s: expected an input error", name)
		}
	}
}

func TestRejectionErrorReturnsMessage(t *testing.T) {
	r := &Rejection{Code: CodeWorkflowPaused, Message: "Workflow is paused"}
	if r.Error() != "Workflow is paused" {
		t.Fatalf("unexpected error string: %q", r.Error())
	}
}

func TestRequestHashCanonicalAndSensitive(t *testing.T) {
	wfA := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-a",
		Nodes: []domain.Node{{ID: "a", Type: "noop", Config: map[string]any{"x": 1, "y": 2}}},
		Edges: []domain.Edge{},
	}
	wfAReordered := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-a",
		Nodes: []domain.Node{{ID: "a", Type: "noop", Config: map[string]any{"y": 2, "x": 1}}},
		Edges: []domain.Edge{},
	}
	wfB := &domain.Workflow{
		DSLVersion: "1.0", ID: "wf-b",
		Nodes: []domain.Node{{ID: "a", Type: "noop", Config: map[string]any{}}},
		Edges: []domain.Edge{},
	}

	baseReq := Request{
		OrgID: "org-1", CreatedBy: "alice", Workflow: wfA,
		Input: map[string]any{"b": 2, "a": map[string]any{"d": 4, "c": 3}},
	}
	baseHash, err := requestHash(baseReq, startActor(baseReq))
	if err != nil {
		t.Fatalf("base hash: %v", err)
	}

	reorderedReq := Request{
		OrgID: "org-1", CreatedBy: "alice", Workflow: wfAReordered,
		Input: json.RawMessage(`{ "a": { "c": 3, "d": 4 }, "b": 2 }`),
	}
	reorderedHash, err := requestHash(reorderedReq, startActor(reorderedReq))
	if err != nil {
		t.Fatalf("reordered hash: %v", err)
	}
	if baseHash != reorderedHash {
		t.Fatalf("canonically equal requests must hash identically: %s vs %s", baseHash, reorderedHash)
	}

	variants := map[string]Request{
		"different workflow":     {OrgID: "org-1", CreatedBy: "alice", Workflow: wfB, Input: baseReq.Input},
		"different version":      {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, RequestedVersionID: "v2", Input: baseReq.Input},
		"different input":        {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: map[string]any{"b": 9, "a": map[string]any{"d": 4, "c": 3}}},
		"different actor":        {OrgID: "org-1", CreatedBy: "bob", Workflow: wfA, Input: baseReq.Input},
		"service principal":      {OrgID: "org-1", CreatedBy: "alice", ServicePrincipal: "service-token:abc", Workflow: wfA, Input: baseReq.Input},
		"service acting for bob": {OrgID: "org-1", CreatedBy: "bob", ServicePrincipal: "service-token:abc", Workflow: wfA, Input: baseReq.Input},
		"by workflow id":         {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, ByWorkflowID: true, Input: baseReq.Input},
		"rerun different source": {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: baseReq.Input, Rerun: &engine.RerunSeed{SourceRunID: "run-1"}},
		"rerun other source":     {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: baseReq.Input, Rerun: &engine.RerunSeed{SourceRunID: "run-2"}},
		"draft test step a":      {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: baseReq.Input, DraftTest: &engine.DraftTest{StepNodeID: "a"}},
		"draft test step b":      {OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: baseReq.Input, DraftTest: &engine.DraftTest{StepNodeID: "b"}},
	}
	seen := map[string]string{"base": baseHash}
	for name, req := range variants {
		h, err := requestHash(req, startActor(req))
		if err != nil {
			t.Fatalf("%s hash: %v", name, err)
		}
		if prev, dup := seen[h]; dup {
			t.Fatalf("%s collided with %s (hash %s)", name, prev, h)
		}
		seen[h] = name
	}

	// Integers above 2^53 must not collide through float64 rounding.
	bigA := Request{OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: json.RawMessage(`{"id":9007199254740992}`)}
	bigB := Request{OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: json.RawMessage(`{"id":9007199254740993}`)}
	hBigA, err := requestHash(bigA, startActor(bigA))
	if err != nil {
		t.Fatal(err)
	}
	hBigB, err := requestHash(bigB, startActor(bigB))
	if err != nil {
		t.Fatal(err)
	}
	if hBigA == hBigB {
		t.Fatalf("integers > 2^53 collided: %s", hBigA)
	}

	// Untyped nil, typed nil map, empty RawMessage, and {} all normalize to {}.
	var typedNilMap map[string]any
	var typedNilRaw json.RawMessage
	nilInputs := []any{nil, typedNilMap, typedNilRaw, json.RawMessage(`null`), map[string]any{}}
	var wantEmptyHash string
	for i, in := range nilInputs {
		req := Request{OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, Input: in}
		h, err := requestHash(req, startActor(req))
		if err != nil {
			t.Fatalf("nil input[%d]: %v", i, err)
		}
		if wantEmptyHash == "" {
			wantEmptyHash = h
		} else if h != wantEmptyHash {
			t.Fatalf("nil input[%d] hash %s != empty hash %s", i, h, wantEmptyHash)
		}
	}

	// Current state and token rotation are not part of the caller's request.
	finished := time.Now()
	same := map[string][2]Request{
		"rotated service token": {
			{CreatedBy: "ci", ServicePrincipal: "service-token:aaaa", Workflow: wfA},
			{CreatedBy: "ci", ServicePrincipal: "service-token:bbbb", Workflow: wfA},
		},
		"rerun after the source moved": {
			{CreatedBy: "alice", Workflow: wfA, RequestedVersionID: "v1", Rerun: &engine.RerunSeed{SourceRunID: "run-1", NodeID: "a",
				Nodes: map[string]engine.NodeSeed{"b": {Status: "skipped"}}}},
			{CreatedBy: "alice", Workflow: wfA, Rerun: &engine.RerunSeed{SourceRunID: "run-1", NodeID: "a",
				Nodes: map[string]engine.NodeSeed{"b": {Status: "succeeded"}}, PlannedFinishedAt: &finished}},
		},
		"draft test pin resolved again": {
			{CreatedBy: "alice", Workflow: wfA, DraftTest: &engine.DraftTest{StepNodeID: "a", Pins: map[string]engine.DraftData{"b": {Output: 1}}}},
			{CreatedBy: "alice", Workflow: wfA, DraftTest: &engine.DraftTest{StepNodeID: "a", Pins: map[string]engine.DraftData{"b": {Output: 2}}}},
		},
	}
	for name, pair := range same {
		first, err := requestHash(pair[0], startActor(pair[0]))
		if err != nil {
			t.Fatalf("%s: %v", name, err)
		}
		retry, err := requestHash(pair[1], startActor(pair[1]))
		if err != nil || first != retry || startActor(pair[0]) != startActor(pair[1]) {
			t.Fatalf("%s: an identical retry must match: %s vs %s (%v)", name, first, retry, err)
		}
	}

	// A version the caller named separates requests even when it is not pinned.
	namedV1 := Request{CreatedBy: "alice", Workflow: wfA, RequestedVersionID: "v1", ByWorkflowID: true, VersionRequested: true}
	namedV2 := namedV1
	namedV2.RequestedVersionID = "v2"
	hN1, errN1 := requestHash(namedV1, startActor(namedV1))
	hN2, errN2 := requestHash(namedV2, startActor(namedV2))
	if errN1 != nil || errN2 != nil || hN1 == hN2 {
		t.Fatalf("named versions must not share a fingerprint: %s vs %s (%v, %v)", hN1, hN2, errN1, errN2)
	}

	// Unpinned ByWorkflowID ignores version changes between retries.
	unpinnedV1 := Request{OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, RequestedVersionID: "v1", ByWorkflowID: true}
	unpinnedV2 := Request{OrgID: "org-1", CreatedBy: "alice", Workflow: wfA, RequestedVersionID: "v2", ByWorkflowID: true}
	hU1, err := requestHash(unpinnedV1, startActor(unpinnedV1))
	if err != nil {
		t.Fatal(err)
	}
	hU2, err := requestHash(unpinnedV2, startActor(unpinnedV2))
	if err != nil {
		t.Fatal(err)
	}
	if hU1 != hU2 {
		t.Fatalf("unpinned ByWorkflowID must ignore resolved version changes: %s vs %s", hU1, hU2)
	}
}

func TestIdempotencyMatchesAndSentinel(t *testing.T) {
	if !idempotencyMatches("h1", "alice", "h1", "alice") {
		t.Fatal("exact match must pass")
	}
	if !idempotencyMatches("", "", "h1", "alice") {
		t.Fatal("legacy empty row must remain replayable")
	}
	if idempotencyMatches("h1", "alice", "h2", "alice") {
		t.Fatal("hash mismatch must fail")
	}
	if idempotencyMatches("h1", "alice", "h1", "bob") {
		t.Fatal("actor mismatch must fail")
	}
	err := idempotencyMismatch()
	if !errors.Is(err, ErrIdempotencyMismatch) {
		t.Fatalf("mismatch error must match ErrIdempotencyMismatch: %v", err)
	}
	var rej *Rejection
	if !errors.As(err, &rej) || rej.Code != CodeIdempotencyMismatch {
		t.Fatalf("mismatch error must unwrap to Rejection(%s): %v", CodeIdempotencyMismatch, err)
	}
}
