package runmap

import (
	"encoding/json"
	"errors"
	"net/http"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/actornames"
	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/store"
)

const maxActivityEntries = 100

// runActivity lists the MCP calls that named one run and the Ask answers
// about it, newest first; names follow the decision inbox.
func (s *service) runActivity(r *http.Request, rc httpkit.Request) httpkit.Result {
	ctx := r.Context()
	q := store.New(s.pool)
	runID := r.PathValue("runId")
	if _, err := q.GetRunWorkflowForOrg(ctx, store.GetRunWorkflowForOrgParams{OrgID: rc.OrgID, ID: runID}); errors.Is(err, pgx.ErrNoRows) {
		return httpkit.Error(http.StatusNotFound, "run_not_found", "run not found", nil)
	} else if err != nil {
		return httpkit.InternalError()
	}
	// MCP calls name agent clients, so only viewers with agents.read see them.
	permissions, _ := s.grant(r, rc)
	rows, err := q.ListRunActivity(ctx, store.ListRunActivityParams{
		IncludeMcp: permissions["agents.read"], OrgID: rc.OrgID, RunID: runID, PageLimit: maxActivityEntries + 1,
	})
	if err != nil {
		return httpkit.InternalError()
	}
	truncated := len(rows) > maxActivityEntries
	if truncated {
		rows = rows[:maxActivityEntries]
	}
	entries := make([]map[string]any, 0, len(rows))
	if len(rows) == 0 {
		return httpkit.OK(map[string]any{"entries": entries, "truncated": false})
	}
	ids := make([]string, 0, len(rows))
	for _, row := range rows {
		ids = append(ids, row.UserID)
	}
	names, err := actornames.Load(ctx, q, rc.OrgID, permissions, ids)
	if err != nil {
		return httpkit.InternalError()
	}
	for _, row := range rows {
		entries = append(entries, activityEntry(row, names))
	}
	return httpkit.OK(map[string]any{"entries": entries, "truncated": truncated})
}

func activityEntry(row store.ListRunActivityRow, names actornames.Names) map[string]any {
	var metadata struct {
		Write   bool   `json:"write"`
		Allowed bool   `json:"allowed"`
		Mode    string `json:"mode"`
	}
	_ = json.Unmarshal(row.Metadata, &metadata)
	entry := map[string]any{
		"id": row.ID, "at": httpkit.FormatTimeOrNull(row.CreatedAt, time.RFC3339Nano), "kind": domain.RunActivityMCPCall,
		"actor": names.Actor(row.UserID), "tool": nil, "write": nil, "allowed": nil,
		"askedBy": nil, "mode": nil,
	}
	if row.Action == "ai.run.explained" {
		entry["kind"] = domain.RunActivityAskAnswer
		entry["actor"] = names.RunEventActor(domain.JanuslyAIActorID)
		entry["askedBy"] = names.Actor(row.UserID)
		entry["mode"] = optionalString(metadata.Mode)
		return entry
	}
	entry["tool"] = optionalString(row.TargetID)
	entry["write"], entry["allowed"] = metadata.Write, metadata.Allowed
	return entry
}
