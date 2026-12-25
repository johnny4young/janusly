package agentclient

import (
	"context"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	DefaultExpiryDays    = 30
	MaxExpiryDays        = 90
	DefaultRatePerMinute = 120
	MaxRatePerMinute     = 600
	maxScopeWorkflowIDs  = 100
	maxScopeTags         = 20
	// An escalation past half of the longest bridge wait would leave the
	// second person less time than the first.
	DefaultEscalateAfterSeconds = 60
	MinEscalateAfterSeconds     = 10
	MaxEscalateAfterSeconds     = 270
)

// InputError names the field a person must change.
type InputError struct {
	Code    string
	Field   string
	Message string
	Params  map[string]any
}

func (e *InputError) Error() string { return e.Message }

// IssueInput is what a person asks for; CreatedBy is the authenticated
// person, never a body field.
type IssueInput struct {
	OrgID              string
	CreatedBy          string
	Name               string
	Capabilities       []string
	ScopeWorkflowIDs   []string
	ScopeTags          []string
	ExpiresInDays      int
	RateLimitPerMinute int
	// GateTools are tool names, or prefixes ending in "*", the hooks bridge
	// holds for a person's decision. They need the report capability.
	GateTools []string
	// CaptureContent keeps the input of gated tool calls for the decider.
	CaptureContent bool
	// GateAssignee and GateEscalateTo are user ids of members who can decide
	// a gate; zero EscalateAfterSeconds takes the default.
	GateAssignee         string
	GateEscalateTo       string
	EscalateAfterSeconds int
}

// Issued carries the only copy of the plaintext token.
type Issued struct {
	Client store.AgentClient
	Token  string
}

// Issue validates the request against the creator's grant and stores the
// client with a fresh token digest.
func Issue(ctx context.Context, q *store.Queries, id string, now time.Time, in IssueInput, held map[string]bool) (Issued, error) {
	name := strings.TrimSpace(in.Name)
	if name == "" || utf8.RuneCountInString(name) > 120 {
		return Issued{}, &InputError{Code: "invalid_name", Field: "name", Message: "name is required and must be at most 120 characters"}
	}
	capabilities, err := ParseCapabilities(in.Capabilities)
	if err != nil {
		return Issued{}, &InputError{Code: "invalid_capabilities", Field: "capabilities",
			Message: "capabilities may contain only read, propose, test, publish, operate and report"}
	}
	if missing := MissingPermissions(capabilities, held); len(missing) > 0 {
		return Issued{}, &InputError{Code: "capability_exceeds_grant", Field: "capabilities",
			Message: "you cannot grant an agent permissions you do not hold",
			Params:  map[string]any{"missingPermissions": missing}}
	}
	workflowIDs, err := scopeValues(in.ScopeWorkflowIDs, maxScopeWorkflowIDs, 256, "scope.workflowIds")
	if err != nil {
		return Issued{}, err
	}
	tags, err := scopeValues(in.ScopeTags, maxScopeTags, 60, "scope.tags")
	if err != nil {
		return Issued{}, err
	}
	expiresAt, err := expiry(now, in.ExpiresInDays)
	if err != nil {
		return Issued{}, err
	}
	rate := in.RateLimitPerMinute
	if rate == 0 {
		rate = DefaultRatePerMinute
	}
	if rate < 1 || rate > MaxRatePerMinute {
		return Issued{}, &InputError{Code: "invalid_rate_limit", Field: "rateLimitPerMinute",
			Message: "rateLimitPerMinute must be between 1 and 600"}
	}
	gateTools, err := gatePatterns(in.GateTools)
	if err != nil {
		return Issued{}, err
	}
	if len(gateTools) > 0 && !slices.Contains(capabilities, CapabilityReport) {
		return Issued{}, &InputError{Code: "gate_requires_report", Field: "gateTools",
			Message: "gateTools need the report capability"}
	}
	if in.CaptureContent && len(gateTools) == 0 {
		return Issued{}, &InputError{Code: "capture_requires_gate", Field: "captureContent",
			Message: "captureContent applies only to gateTools; list at least one"}
	}
	assignment, err := gateAssignment(ctx, q, in, len(gateTools) > 0)
	if err != nil {
		return Issued{}, err
	}
	token, digest, last4, err := NewToken()
	if err != nil {
		return Issued{}, err
	}
	row, err := q.CreateAgentClient(ctx, store.CreateAgentClientParams{
		GateTools: gateTools, CaptureContent: in.CaptureContent,
		GateAssignee: assignment.assignee, GateEscalateTo: assignment.escalateTo, GateEscalateAfterSeconds: assignment.after,
		ID: id, OrgID: in.OrgID, Name: name, Capabilities: Strings(capabilities),
		ScopeWorkflowIds: workflowIDs, ScopeTags: tags,
		TokenDigest: digest, TokenLast4: last4, RateLimitPerMinute: int32(rate),
		CreatedBy: in.CreatedBy, TokenIssuedAt: now, ExpiresAt: expiresAt,
	})
	if err != nil {
		return Issued{}, err
	}
	return Issued{Client: row, Token: token}, nil
}

// Rotate replaces the token at once and restarts its lifetime. A revoked or
// expired client is not rotated: the store answers no row.
func Rotate(ctx context.Context, q *store.Queries, orgID, id string, now time.Time, expiresInDays int) (Issued, error) {
	expiresAt, err := expiry(now, expiresInDays)
	if err != nil {
		return Issued{}, err
	}
	token, digest, last4, err := NewToken()
	if err != nil {
		return Issued{}, err
	}
	row, err := q.RotateAgentClientToken(ctx, store.RotateAgentClientTokenParams{
		OrgID: orgID, ID: id, TokenDigest: digest, TokenLast4: last4,
		TokenIssuedAt: now, ExpiresAt: expiresAt,
	})
	if err != nil {
		return Issued{}, err
	}
	return Issued{Client: row, Token: token}, nil
}

func expiry(now time.Time, days int) (time.Time, error) {
	if days == 0 {
		days = DefaultExpiryDays
	}
	if days < 1 || days > MaxExpiryDays {
		return time.Time{}, &InputError{Code: "invalid_expiry", Field: "expiresInDays",
			Message: "expiresInDays must be between 1 and 90"}
	}
	return now.Add(time.Duration(days) * 24 * time.Hour), nil
}

// scopeValues matches the workflow id and tag rules: non-blank, bounded, no
// control characters.
func scopeValues(values []string, limit, maxLen int, field string) ([]string, error) {
	out := make([]string, 0, len(values))
	for _, value := range values {
		value = strings.TrimSpace(value)
		if value == "" || len(value) > maxLen || strings.ContainsFunc(value, unicode.IsControl) {
			return nil, &InputError{Code: "invalid_scope", Field: field,
				Message: fmt.Sprintf("%s entries must be 1-%d characters without control characters", field, maxLen)}
		}
		if !slices.Contains(out, value) {
			out = append(out, value)
		}
	}
	if len(out) > limit {
		return nil, &InputError{Code: "invalid_scope", Field: field, Message: field + " has too many entries"}
	}
	slices.Sort(out)
	return out, nil
}

const maxGateTools = 20

var gatePattern = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,199}\*?$`)

func gatePatterns(values []string) ([]string, error) {
	out := []string{}
	for _, value := range values {
		value = strings.TrimSpace(value)
		if !gatePattern.MatchString(value) {
			return nil, &InputError{Code: "invalid_gate_tools", Field: "gateTools",
				Message: "each gate tool is a tool name, or a prefix ending in *"}
		}
		if !slices.Contains(out, value) {
			out = append(out, value)
		}
	}
	if len(out) > maxGateTools {
		return nil, &InputError{Code: "invalid_gate_tools", Field: "gateTools", Message: "at most 20 gate tools"}
	}
	return out, nil
}

type assignment struct {
	assignee, escalateTo pgtype.Text
	after                pgtype.Int4
}

// gateAssignment checks who answers this client's gates. Both people must be
// able to decide one today; the assignment itself grants nothing.
func gateAssignment(ctx context.Context, q *store.Queries, in IssueInput, gated bool) (assignment, error) {
	refuse := func(code, field, message string) (assignment, error) {
		return assignment{}, &InputError{Code: code, Field: field, Message: message}
	}
	assignee, escalateTo, after := strings.TrimSpace(in.GateAssignee), strings.TrimSpace(in.GateEscalateTo), in.EscalateAfterSeconds
	if escalateTo != "" && after == 0 {
		after = DefaultEscalateAfterSeconds
	}
	switch {
	case assignee != "" && !gated:
		return refuse("invalid_gate_assignment", "gateAssignee", "gateAssignee applies only to gateTools; list at least one")
	case escalateTo != "" && (assignee == "" || escalateTo == assignee):
		return refuse("invalid_gate_assignment", "gateEscalateTo", "gateEscalateTo needs a different gateAssignee")
	case escalateTo == "" && after != 0:
		return refuse("invalid_gate_assignment", "escalateAfterSeconds", "escalateAfterSeconds needs gateEscalateTo")
	case escalateTo != "" && (after < MinEscalateAfterSeconds || after > MaxEscalateAfterSeconds):
		return refuse("invalid_escalation_delay", "escalateAfterSeconds", "escalateAfterSeconds must be between 10 and 270")
	case assignee == "":
		return assignment{}, nil
	}
	creatorExcluded := orgconfig.AgentCreatorExcluded(ctx, q, in.OrgID)
	for _, person := range []struct{ field, userID string }{{"gateAssignee", assignee}, {"gateEscalateTo", escalateTo}} {
		if person.userID == "" {
			continue
		}
		able, err := CanDecideGates(ctx, q, in.OrgID, person.userID)
		if err != nil {
			return assignment{}, err
		}
		if !able {
			return refuse("gate_person_ineligible", person.field, person.field+" must be a member who can decide gates")
		}
		if creatorExcluded && person.userID == in.CreatedBy {
			return refuse("gate_creator_excluded", person.field,
				"this organization requires someone other than the agent client's creator to decide")
		}
	}
	return assignment{
		assignee:   pgtype.Text{String: assignee, Valid: true},
		escalateTo: pgtype.Text{String: escalateTo, Valid: escalateTo != ""},
		after:      pgtype.Int4{Int32: int32(after), Valid: escalateTo != ""},
	}, nil
}

// GateMatches reports whether tool matches an exact pattern or a "prefix*".
func GateMatches(patterns []string, tool string) bool {
	for _, pattern := range patterns {
		if prefix, ok := strings.CutSuffix(pattern, "*"); ok {
			if strings.HasPrefix(tool, prefix) {
				return true
			}
		} else if pattern == tool {
			return true
		}
	}
	return false
}
