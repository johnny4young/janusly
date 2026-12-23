// Typed wire views for the three most-consumed surfaces — runs, DLQ, and
// workflows. Structs with JSON tags replace the handler
// map[string]any literals so a typo'd key is a COMPILE error, and the
// pinned key-set tests + the dual comparator guard that the wire did not
// move a byte. Fields deliberately avoid omitempty: the contract says
// unpopulated columns surface as explicit nulls, never as missing keys.
package httpapi

import (
	"encoding/json"
	"time"

	"github.com/johnny4young/janusly/internal/actornames"
	"github.com/johnny4young/janusly/internal/engine"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/recovery"
	"github.com/johnny4young/janusly/internal/store"
)

/* --------------------------------- runs ---------------------------------- */

// RunView is the contract's full run key set (GET /run, GET /status).
type RunView struct {
	ID                                   string          `json:"id"`
	OrgID                                string          `json:"orgId"`
	WorkflowVersionID                    string          `json:"workflowVersionId"`
	WorkflowRolloutID                    *string         `json:"workflowRolloutId"`
	WorkflowRolloutVariant               *string         `json:"workflowRolloutVariant"`
	Status                               string          `json:"status"`
	OutcomeStatus                        *string         `json:"outcomeStatus"`
	SemanticViolationCount               int32           `json:"semanticViolationCount"`
	InputJSON                            json.RawMessage `json:"inputJson"`
	OutputJSON                           json.RawMessage `json:"outputJson"`
	ParentRunID                          *string         `json:"parentRunId"`
	ParentNodeID                         *string         `json:"parentNodeId"`
	ParentLinkKind                       *string         `json:"parentLinkKind"`
	ParentNotificationAfter              *string         `json:"parentNotificationAfter"`
	RecoveryPlaybookAppliedRecordedAt    *string         `json:"recoveryPlaybookAppliedRecordedAt"`
	RecoveryPlaybookValidationRecordedAt *string         `json:"recoveryPlaybookValidationRecordedAt"`
	ReplayMode                           *string         `json:"replayMode"`
	TraceID                              *string         `json:"traceId"`
	ValidationEvidenceLevel              *string         `json:"validationEvidenceLevel"`
	CreatedBy                            *string         `json:"createdBy"`
	CreatedAt                            *string         `json:"createdAt"`
}

func newRunView(run store.GetRunRow) RunView {
	return RunView{
		ID: run.ID, OrgID: run.OrgID,
		WorkflowVersionID: run.WorkflowVersionID,
		Status:            run.Status, OutcomeStatus: nullableTextValue(run.OutcomeStatus),
		SemanticViolationCount: run.SemanticViolationCount,
		InputJSON:              normalizedRaw(run.InputJson), OutputJSON: normalizedRaw(run.OutputJson),
		ParentRunID: nullableTextValue(run.ParentRunID), ParentNodeID: nullableTextValue(run.ParentNodeID),
		ReplayMode: nullableTextValue(run.ReplayMode), TraceID: nullableTextValue(run.TraceID),
		ValidationEvidenceLevel: nullableTextValue(run.ValidationEvidenceLevel),
		CreatedBy:               nullableTextValue(run.CreatedBy), CreatedAt: nullableTimeValue(run.CreatedAt),
	}
}

// RunSummaryView is one GET /runs list row.
type RunSummaryView struct {
	ID                      string          `json:"id"`
	OrgID                   string          `json:"orgId"`
	WorkflowID              string          `json:"workflowId"`
	WorkflowName            *string         `json:"workflowName"`
	WorkflowVersionID       string          `json:"workflowVersionId"`
	Status                  string          `json:"status"`
	HasWaitingNodes         bool            `json:"hasWaitingNodes"`
	OutcomeStatus           *string         `json:"outcomeStatus"`
	SemanticViolationCount  int             `json:"semanticViolationCount"`
	OutputJSON              json.RawMessage `json:"outputJson"`
	ParentRunID             *string         `json:"parentRunId"`
	ParentNodeID            *string         `json:"parentNodeId"`
	ReplayMode              *string         `json:"replayMode"`
	TraceID                 *string         `json:"traceId"`
	ValidationEvidenceLevel *string         `json:"validationEvidenceLevel"`
	CreatedBy               *string         `json:"createdBy"`
	CreatedAt               *string         `json:"createdAt"`
	// Cursor is the keyset `before` value for the next page at full timestamp
	// precision; createdAt is cut to milliseconds, which would skip rows.
	Cursor *string `json:"cursor"`
}

func newRunSummaryView(row store.ListRunSummariesRow) RunSummaryView {
	return RunSummaryView{
		ID: row.ID, OrgID: row.OrgID,
		WorkflowID: row.WorkflowID, WorkflowName: textOrNullString(row.WorkflowName),
		WorkflowVersionID: row.WorkflowVersionID, Status: row.Status,
		HasWaitingNodes:        row.HasWaitingNodes,
		OutcomeStatus:          nullableTextValue(row.OutcomeStatus),
		SemanticViolationCount: int(row.SemanticViolationCount),
		OutputJSON:             normalizedRaw(row.OutputJson),
		ParentRunID:            nullableTextValue(row.ParentRunID), ParentNodeID: nullableTextValue(row.ParentNodeID),
		ReplayMode: nullableTextValue(row.ReplayMode), TraceID: nullableTextValue(row.TraceID),
		ValidationEvidenceLevel: nullableTextValue(row.ValidationEvidenceLevel),
		CreatedBy:               nullableTextValue(row.CreatedBy), CreatedAt: nullableTimeValue(row.CreatedAt),
		Cursor: runListCursor(row.CreatedAt, row.ID),
	}
}

func runListCursor(createdAt *time.Time, id string) *string {
	if createdAt == nil {
		return nil
	}
	cursor := createdAt.UTC().Format(time.RFC3339Nano) + "|" + id
	return &cursor
}

/* ---------------------------------- dlq ----------------------------------- */

// RecoveryOverlayView is the ownership incident riding a DLQ list row.
type RecoveryOverlayView struct {
	ID                 string          `json:"id"`
	Owner              *string         `json:"owner"`
	Severity           string          `json:"severity"`
	Status             string          `json:"status"`
	SlaTargetAt        *string         `json:"slaTargetAt"`
	ResolutionReason   *string         `json:"resolutionReason"`
	Comments           json.RawMessage `json:"comments"`
	WorkflowID         *string         `json:"workflowId"`
	MetadataWorkflowID *string         `json:"metadataWorkflowId"`
	OccurrenceCount    int32           `json:"occurrenceCount"`
	LastOccurredAt     *string         `json:"lastOccurredAt"`
}

// DeadLetterSummaryView is one GET /v1/dlq list row.
type DeadLetterSummaryView struct {
	ID           string               `json:"id"`
	OrgID        string               `json:"orgId"`
	RunID        string               `json:"runId"`
	NodeID       string               `json:"nodeId"`
	Attempt      int32                `json:"attempt"`
	ErrorJSON    json.RawMessage      `json:"errorJson"`
	Status       string               `json:"status"`
	ReplayedAt   *string              `json:"replayedAt"`
	CreatedAt    *string              `json:"createdAt"`
	NodeType     *string              `json:"nodeType"`
	WorkflowName *string              `json:"workflowName"`
	Recovery     *RecoveryOverlayView `json:"recovery"`
}

func newDeadLetterSummaryView(row store.ListDeadLetterSummariesRow) DeadLetterSummaryView {
	var recovery *RecoveryOverlayView
	if row.RecoveryID.Valid {
		recovery = &RecoveryOverlayView{
			ID: row.RecoveryID.String, Owner: nullableTextValue(row.RecoveryOwner),
			Severity: row.RecoverySeverity, Status: row.RecoveryStatus,
			SlaTargetAt:        nullableTimeValue(row.RecoverySlaTargetAt),
			ResolutionReason:   nullableTextValue(row.RecoveryResolutionReason),
			Comments:           normalizedRaw(row.RecoveryComments),
			WorkflowID:         nullableTextValue(row.RecoveryWorkflowID),
			MetadataWorkflowID: nullableTextValue(row.RecoveryMetadataWorkflowID),
			OccurrenceCount:    row.RecoveryOccurrenceCount,
			LastOccurredAt:     nullableTimeValue(row.RecoveryLastOccurredAt),
		}
	}
	return DeadLetterSummaryView{
		ID: row.ID, OrgID: row.OrgID, RunID: row.RunID, NodeID: row.NodeID,
		Attempt: row.Attempt, ErrorJSON: normalizedRaw(row.ErrorJson), Status: row.Status,
		ReplayedAt: nullableTimeValue(row.ReplayedAt), CreatedAt: nullableTimeValue(row.CreatedAt),
		NodeType: textOrNullString(row.NodeType), WorkflowName: textOrNullString(row.WorkflowName),
		Recovery: recovery,
	}
}

// DeadLetterDetailView is the legacy GET /dlq?id= exact-snapshot detail.
type DeadLetterDetailView struct {
	ID              string                      `json:"id"`
	OrgID           string                      `json:"orgId"`
	RunID           string                      `json:"runId"`
	NodeID          string                      `json:"nodeId"`
	Attempt         int32                       `json:"attempt"`
	WorkflowJSON    json.RawMessage             `json:"workflowJson"`
	NodeJSON        json.RawMessage             `json:"nodeJson"`
	ErrorJSON       json.RawMessage             `json:"errorJson"`
	Status          string                      `json:"status"`
	ReplayedAt      *string                     `json:"replayedAt"`
	CreatedAt       *string                     `json:"createdAt"`
	ReplayClaimedAt *string                     `json:"replayClaimedAt"`
	SuspectVersion  json.RawMessage             `json:"suspectVersion"`
	Drill           *recoveryDrillProvenance    `json:"drill"`
	DrillOutcome    *recovery.DrillOutcome      `json:"drillOutcome"`
	LoopProgress    *engine.LoopProgressSummary `json:"loopProgress"`
}

type recoveryDrillProvenance struct {
	Kind         string `json:"kind"`
	PackID       string `json:"packId"`
	FixtureID    string `json:"fixtureId"`
	RecoveryPath string `json:"recoveryPath"`
}

func parseRecoveryDrillProvenance(inputJSON json.RawMessage) *recoveryDrillProvenance {
	var envelope struct {
		Drill map[string]any `json:"drill"`
	}
	if json.Unmarshal(inputJSON, &envelope) != nil || envelope.Drill == nil {
		return nil
	}
	text := func(key string) string {
		value, _ := envelope.Drill[key].(string)
		if value == "" || len(value) > 128 {
			return ""
		}
		return value
	}
	kind := text("kind")
	packID := text("packId")
	fixtureID := text("fixtureId")
	recoveryPath := text("recoveryPath")
	if kind != "solution_pack_drill" || packID == "" || fixtureID == "" ||
		(recoveryPath != "direct_failure" &&
			recoveryPath != "runtime_failure" &&
			recoveryPath != "stalled_node_reaper") {
		return nil
	}
	return &recoveryDrillProvenance{
		Kind: kind, PackID: packID, FixtureID: fixtureID, RecoveryPath: recoveryPath,
	}
}

func newDeadLetterDetailView(row store.GetDeadLetterRow) DeadLetterDetailView {
	return DeadLetterDetailView{
		ID: row.ID, OrgID: row.OrgID, RunID: row.RunID, NodeID: row.NodeID,
		Attempt: row.Attempt, WorkflowJSON: normalizedRaw(row.WorkflowJson),
		NodeJSON: normalizedRaw(row.NodeJson), ErrorJSON: normalizedRaw(row.ErrorJson),
		Status: row.Status, ReplayedAt: nullableTimeValue(row.ReplayedAt),
		CreatedAt: nullableTimeValue(row.CreatedAt), ReplayClaimedAt: nullableTimeValue(row.ReplayClaimedAt),
	}
}

/* ------------------------------- workflows -------------------------------- */

// WorkflowListItemView is one GET /v1/workflows list row.
type WorkflowListItemView struct {
	ID                   string   `json:"id"`
	OrgID                string   `json:"orgId"`
	Name                 string   `json:"name"`
	CreatedBy            *string  `json:"createdBy"`
	CreatedAt            *string  `json:"createdAt"`
	LastRunStatus        *string  `json:"lastRunStatus"`
	LastRunAt            *string  `json:"lastRunAt"`
	RunCount             int32    `json:"runCount"`
	BufferedTriggerCount int      `json:"bufferedTriggerCount"`
	OpenFailureCount     int      `json:"openFailureCount"`
	CurrentVersion       int      `json:"currentVersion"`
	Status               string   `json:"status"`
	PausedReason         *string  `json:"pausedReason"`
	Tags                 []string `json:"tags"`
	Folder               *string  `json:"folder"`
	DeletedAt            *string  `json:"deletedAt"`
	// ProductionVersion is the version that takes production traffic outside a canary share.
	ProductionVersion int                      `json:"productionVersion"`
	Rollout           *WorkflowListRolloutView `json:"rollout"`
}

// WorkflowListRolloutView is the rollout that routes the workflow's traffic; its
// canary is always the latest version and TrafficPercent is the canary's effective share.
type WorkflowListRolloutView struct {
	Status         string `json:"status"`
	TrafficPercent int    `json:"trafficPercent"`
}

// workflowStage mirrors engine.ResolveWorkflowRolloutAssignment: a rollout routes
// traffic only while its canary is the latest version, and only a promoted
// canary replaces the baseline outside the canary share.
func workflowStage(row store.ListWorkflowRowsRow) (int, *WorkflowListRolloutView) {
	if row.RolloutStatus == "" || row.RolloutCanaryVersion != row.CurrentVersion {
		return int(row.CurrentVersion), nil
	}
	production, share := row.RolloutBaselineVersion, 0
	switch row.RolloutStatus {
	case "promoted":
		production, share = row.RolloutCanaryVersion, 100
	case "active":
		share = int(row.RolloutTrafficPercent)
	}
	return int(production), &WorkflowListRolloutView{Status: row.RolloutStatus, TrafficPercent: share}
}

func newWorkflowListItemView(row store.ListWorkflowRowsRow) WorkflowListItemView {
	production, rollout := workflowStage(row)
	return WorkflowListItemView{
		ProductionVersion: production, Rollout: rollout,
		ID: row.ID, OrgID: row.OrgID, Name: row.Name,
		CreatedBy: nullableTextValue(row.CreatedBy), CreatedAt: nullableTimeValue(row.CreatedAt),
		LastRunStatus: textOrNullString(row.LastRunStatus), LastRunAt: nullableTimeValue(row.LastRunAt),
		RunCount: row.RunCount, BufferedTriggerCount: int(row.BufferedTriggerCount),
		OpenFailureCount: int(row.OpenFailureCount), CurrentVersion: int(row.CurrentVersion),
		Status: row.Status, PausedReason: nullableTextValue(row.PausedReason),
		Tags: decodeStringArray(row.Tags), Folder: nullableTextValue(row.Folder),
		DeletedAt: nullableTimeValue(row.DeletedAt),
	}
}

func decodeStringArray(raw json.RawMessage) []string {
	values := make([]string, 0)
	if len(raw) == 0 || json.Unmarshal(raw, &values) != nil {
		return []string{}
	}
	return values
}

// VersionView is the contract's WorkflowVersion key set.
type VersionView struct {
	ID                    string          `json:"id"`
	OrgID                 string          `json:"orgId"`
	WorkflowID            string          `json:"workflowId"`
	Version               int32           `json:"version"`
	DagJSON               json.RawMessage `json:"dagJson"`
	SloJSON               json.RawMessage `json:"sloJson"`
	UpstreamHealthSources json.RawMessage `json:"upstreamHealthSources"`
	CreatedBy             *string         `json:"createdBy"`
	CreatedAt             *string         `json:"createdAt"`
	Source                string          `json:"source"`
	Actor                 map[string]any  `json:"actor"`
}

// versionRow is the column set both version reads select.
type versionRow = store.ListWorkflowVersionsRow

func newVersionView(row versionRow, names actornames.Names) VersionView {
	return VersionView{
		ID: row.ID, OrgID: row.OrgID, WorkflowID: row.WorkflowID, Version: row.Version,
		DagJSON: normalizedRaw(row.DagJson), UpstreamHealthSources: normalizedRaw(row.UpstreamHealthSources),
		CreatedBy: nullableTextValue(row.CreatedBy), CreatedAt: nullableTimeValue(row.CreatedAt),
		Source: row.Source, Actor: names.Actor(row.CreatedBy.String),
	}
}

func normalizedRaw(raw json.RawMessage) json.RawMessage { return httpkit.NormalizedRaw(raw) }
