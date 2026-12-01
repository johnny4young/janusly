package agentclients

import (
	"errors"
	"net/http"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/store"
)

func TestRequirePersonRefusesServiceAndMissingAuth(t *testing.T) {
	if res := requirePerson(httpkit.Request{}); res == nil || res.Status != http.StatusForbidden {
		t.Fatalf("missing auth must 403, got %+v", res)
	}
	if res := requirePerson(httpkit.Request{Auth: &auth.Context{Mode: auth.ModeServiceToken}}); res == nil || res.Status != http.StatusForbidden {
		t.Fatalf("service token must 403, got %+v", res)
	}
	if res := requirePerson(httpkit.Request{Auth: &auth.Context{Mode: auth.ModeSupabase}}); res != nil {
		t.Fatalf("signed-in person must pass, got %+v", res)
	}
}

func TestViewComputesStatusAndOrigin(t *testing.T) {
	now := time.Date(2026, 11, 30, 12, 0, 0, 0, time.UTC)
	revokedAt := now.Add(-time.Hour)
	base := store.AgentClient{
		ID: "ac_1", Name: "Bot", Capabilities: []string{"read"},
		TokenLast4: "abcd", CreatedBy: "u1", CreatedAt: now.Add(-2 * time.Hour),
		TokenIssuedAt: now.Add(-2 * time.Hour), ExpiresAt: now.Add(24 * time.Hour),
	}
	if got := view(base, now); got["status"] != "active" || got["origin"] != "static" {
		t.Fatalf("active static view: %+v", got)
	}
	expired := base
	expired.ExpiresAt = now
	if got := view(expired, now); got["status"] != "expired" {
		t.Fatalf("expired view: %+v", got)
	}
	revoked := base
	revoked.RevokedAt = &revokedAt
	revoked.OauthClientID = pgtype.Text{String: "oc_1", Valid: true}
	if got := view(revoked, now); got["status"] != "revoked" || got["origin"] != "oauth" {
		t.Fatalf("revoked oauth view: %+v", got)
	}
}

func TestInputFailureMapsAgentClientInputError(t *testing.T) {
	res, failed := inputFailure(&agentclient.InputError{Code: "invalid_name", Field: "name", Message: "bad name"})
	if !failed || res.Status != http.StatusBadRequest {
		t.Fatalf("expected 400 input failure, got %+v %v", res, failed)
	}
	res, failed = inputFailure(errors.New("db down"))
	if !failed || res.Status != http.StatusInternalServerError {
		t.Fatalf("expected 500 internal error, got %+v %v", res, failed)
	}
	if _, failed := inputFailure(nil); failed {
		t.Fatal("nil error must not fail")
	}
}
