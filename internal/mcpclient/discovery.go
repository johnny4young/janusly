// MCP discovery + AI-awareness exposure, implements the contract's
// mcp-routes runDiscovery and listExposedMcpToolsForAi. Discovery
// connects over the SAME hardened transports as tool execution (SSRF pin,
// stdio sandbox), lists the server's tools, upserts up to
// MaxDiscoveryTools descriptors, and flips the connection status —
// deliberately NOT inside a transaction (network I/O must never hold a
// Postgres tx). The exposure list applies four independent opt-in flags
// (connection enabled + exposeToAi, descriptor enabled + exposeToAi),
// sanitizes every description, and bounds the total prose so a hostile
// server cannot inflate the AI prompt.
package mcpclient

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"sort"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/johnny4young/janusly/internal/aiguidance"
	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/signature"
	"github.com/johnny4young/janusly/internal/store"
)

// MaxDiscoveryTools caps how many descriptors one discovery persists.
const MaxDiscoveryTools = 200

// MaxExposedTools caps the AI-awareness tool list per org.
const MaxExposedTools = 60

// MaxExposedDescriptionBytes caps the total sanitized prose (UTF-8 bytes)
// the exposure list may carry per org.
const MaxExposedDescriptionBytes = 20_000

// DiscoveryResult is the outcome of one discovery pass.
type DiscoveryResult struct {
	OK    bool
	Tools int
	// ReviewRequired counts the approved tools whose definition changed: they
	// are off until an admin reviews them.
	ReviewRequired int
	Error          string
}

// ToolDefinitionChangedAction records an approved tool that discovery turned
// off because the server changed its definition.
const ToolDefinitionChangedAction audit.Action = "mcp.tool.definition_changed"

func init() { audit.RegisterRuntimeAction(ToolDefinitionChangedAction) }

// discoveryActor names discovery in audit rows; the connection's own created
// or rediscovered row says who ran it.
const discoveryActor = "mcp-discovery"

// RunDiscovery lists the connection's tools and caches their descriptors.
// Never panics; the connection status records the outcome either way.
func (c *Client) RunDiscovery(ctx context.Context, orgID, alias string) DiscoveryResult {
	q := store.New(c.pool)
	connection, err := q.GetMcpConnectionByAlias(ctx, store.GetMcpConnectionByAliasParams{
		OrgID: orgID, Alias: alias,
	})
	if err != nil {
		return DiscoveryResult{OK: false, Error: fmt.Sprintf("mcp connection not found: %s", alias)}
	}
	resolvedEnv, envErr := c.resolveEnvRefs(connection)
	if envErr != "" {
		c.setStatus(ctx, connection, "failed", envErr)
		return DiscoveryResult{OK: false, Error: envErr}
	}

	callCtx, cancel := context.WithTimeout(ctx, defaultTimeoutMs*time.Millisecond)
	defer cancel()
	session, sandbox, closeIdle, err := c.dialSession(callCtx, connection, resolvedEnv)
	if sandbox != nil && sandbox.stopWatchdog != nil {
		defer sandbox.stopWatchdog()
	}
	if err != nil {
		// SDK errors can embed URLs or path-encoded tokens — scrub + cap
		// before the reason reaches status_reason or audit metadata.
		reason := truncate(signature.ScrubSecretShapes(err.Error()))
		c.setStatus(ctx, connection, "failed", reason)
		return DiscoveryResult{OK: false, Error: reason}
	}
	defer func() {
		_ = session.Close()
		if closeIdle != nil {
			closeIdle()
		}
	}()

	listed, err := session.ListTools(callCtx, nil)
	if err != nil {
		reason := truncate(signature.ScrubSecretShapes(err.Error()))
		c.setStatus(ctx, connection, "failed", reason)
		return DiscoveryResult{OK: false, Error: reason}
	}
	tools := listed.Tools
	if len(tools) > MaxDiscoveryTools {
		tools = tools[:MaxDiscoveryTools]
	}
	reviewRequired, err := c.storeDiscoveredTools(ctx, connection, tools)
	if errors.Is(err, pgx.ErrNoRows) {
		return DiscoveryResult{OK: false, Error: fmt.Sprintf("mcp connection not found: %s", alias)}
	}
	if err != nil {
		reason := "discovered tools could not be saved"
		c.setStatus(ctx, connection, "failed", reason)
		return DiscoveryResult{OK: false, Error: reason}
	}
	c.setStatus(ctx, connection, "active", "")
	return DiscoveryResult{OK: true, Tools: len(tools), ReviewRequired: reviewRequired}
}

// storeDiscoveredTools caches the listed definitions in one transaction, with
// an audit row for each approved tool whose definition changed. It returns how
// many those were, or pgx.ErrNoRows when the connection was deleted meanwhile.
func (c *Client) storeDiscoveredTools(ctx context.Context, connection store.McpConnection, tools []*mcp.Tool) (int, error) {
	tx, err := c.pool.Begin(ctx)
	if err != nil {
		return 0, err
	}
	defer func() { _ = tx.Rollback(ctx) }()
	q := store.New(tx)
	// The connection row first, as deletion takes it, so the two can't deadlock
	// and discoveries of one connection run one after the other.
	locked, err := q.GetMcpConnectionByAliasForUpdate(ctx, store.GetMcpConnectionByAliasForUpdateParams{
		OrgID: connection.OrgID, Alias: connection.Alias,
	})
	if err != nil {
		return 0, err
	}
	if locked.ID != connection.ID {
		return 0, pgx.ErrNoRows
	}
	names := make([]string, 0, len(tools))
	for _, tool := range tools {
		names = append(names, tool.Name)
	}
	rows, err := q.ListMcpToolDescriptorsByNamesForUpdate(ctx, store.ListMcpToolDescriptorsByNamesForUpdateParams{
		ConnectionID: connection.ID, Names: names,
	})
	if err != nil {
		return 0, err
	}
	stored := make(map[string]store.McpToolDescriptor, len(rows))
	for _, row := range rows {
		stored[row.Name] = row
	}

	reviewRequired := 0
	for _, tool := range tools {
		var schemaJSON []byte
		if tool.InputSchema != nil {
			if schemaJSON, err = json.Marshal(tool.InputSchema); err != nil {
				return 0, err
			}
		}
		definition, err := definitionSHA256(tool)
		if err != nil {
			return 0, err
		}
		description := pgtype.Text{String: tool.Description, Valid: tool.Description != ""}
		// write_side defaults TRUE (fail-safe) and enabled defaults FALSE:
		// a freshly discovered tool cannot run or reach a prompt until an
		// admin opts it in, and one whose definition changed goes back there.
		if err := q.UpsertMcpToolDescriptor(ctx, store.UpsertMcpToolDescriptorParams{
			ID: uuid.NewString(), ConnectionID: connection.ID, Name: tool.Name,
			Description: description, InputSchema: schemaJSON,
			DefinitionSha256: pgtype.Text{String: definition, Valid: true},
			WriteSide:        true, Enabled: false,
		}); err != nil {
			return 0, err
		}
		before, known := stored[tool.Name]
		approved := before.Enabled || before.ExposeToAi || !before.WriteSide
		if !known || !approved || before.DefinitionSha256.String == definition {
			continue
		}
		// A server may list a name twice; the first one already turned it off.
		delete(stored, tool.Name)
		reviewRequired++
		if err := c.audit.SystemWriteInTx(ctx, tx, connection.OrgID, discoveryActor, ToolDefinitionChangedAction, audit.Options{
			TargetType: "mcp_tool", TargetID: before.ID,
			// Names of what changed and hashes, never the server's own prose.
			Metadata: map[string]any{
				"alias": connection.Alias, "toolName": tool.Name,
				"changed":        changedDefinitionParts(before, description, schemaJSON),
				"previousSha256": textOrNil(before.DefinitionSha256), "sha256": definition,
				"wasEnabled": before.Enabled, "wasWriteSide": before.WriteSide, "wasExposedToAi": before.ExposeToAi,
			},
		}); err != nil {
			return 0, err
		}
	}
	return reviewRequired, tx.Commit(ctx)
}

// definitionSHA256 hashes everything a server says about a tool that an admin
// or the model relies on. Schemas arrive as decoded JSON, so key order and
// spacing don't count as a change.
func definitionSHA256(tool *mcp.Tool) (string, error) {
	canonical, err := json.Marshal(struct {
		Title        string               `json:"title"`
		Description  string               `json:"description"`
		InputSchema  any                  `json:"inputSchema"`
		OutputSchema any                  `json:"outputSchema"`
		Annotations  *mcp.ToolAnnotations `json:"annotations"`
	}{tool.Title, tool.Description, tool.InputSchema, tool.OutputSchema, tool.Annotations})
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(canonical)
	return hex.EncodeToString(sum[:]), nil
}

// changedDefinitionParts names what differs from the stored row. The title,
// output schema and annotations are only kept inside the hash, so a change in
// those alone reads as "metadata".
func changedDefinitionParts(before store.McpToolDescriptor, description pgtype.Text, inputSchema []byte) []string {
	changed := []string{}
	if before.Description != description {
		changed = append(changed, "description")
	}
	if !sameJSON(before.InputSchema, inputSchema) {
		changed = append(changed, "inputSchema")
	}
	if len(changed) == 0 {
		changed = append(changed, "metadata")
	}
	return changed
}

func sameJSON(a, b []byte) bool {
	if len(a) == 0 || len(b) == 0 {
		return len(a) == len(b)
	}
	var left, right any
	return json.Unmarshal(a, &left) == nil && json.Unmarshal(b, &right) == nil && reflect.DeepEqual(left, right)
}

func textOrNil(value pgtype.Text) any {
	if !value.Valid {
		return nil
	}
	return value.String
}

func (c *Client) setStatus(ctx context.Context, connection store.McpConnection, status, reason string) {
	reasonText := pgtype.Text{}
	if reason != "" {
		reasonText = pgtype.Text{String: reason, Valid: true}
	}
	now := time.Now().UTC()
	_ = store.New(c.pool).SetMcpConnectionStatus(ctx, store.SetMcpConnectionStatusParams{
		OrgID: connection.OrgID, ID: connection.ID,
		Status: status, StatusReason: reasonText, LastDiscoveryAt: &now,
	})
}

// resolveEnvRefs mirrors Execute's env-ref pass (generic errors, CRLF
// rejection) for the discovery path.
func (c *Client) resolveEnvRefs(connection store.McpConnection) (map[string]string, string) {
	resolved := map[string]string{}
	refs, err := ParseEnvRefs(connection.EnvRefs)
	if err != nil {
		return nil, "mcp credential references invalid"
	}
	for key, ref := range refs {
		value, err := lookupEnvRef(ref.Name)
		if err != "" {
			return nil, fmt.Sprintf("%s for %s", err, key)
		}
		resolved[key] = value
	}
	return resolved, ""
}

// ExposedMcpTool is one AI-awareness entry: sanitized label + prose.
type ExposedMcpTool struct {
	ConnectionAlias string                 `json:"connectionAlias"`
	ToolName        string                 `json:"toolName"`
	Description     string                 `json:"description"`
	WriteSide       bool                   `json:"writeSide"`
	InputFields     []ExposedMcpInputField `json:"inputFields"`
}

// ExposedMcpInputField is the prompt-safe projection of one input-schema
// property. External descriptions, examples and nested schema prose are never
// passed to the model; only bounded names, primitive types and requiredness.
type ExposedMcpInputField struct {
	Name     string `json:"name"`
	Type     string `json:"type"`
	Required bool   `json:"required"`
}

// ListExposedToolsForAi returns the org's opted-in tools with sanitized
// descriptions in stable (alias, name) order, bounded by MaxExposedTools
// and MaxExposedDescriptionBytes. Hitting either cap appends the
// contract's synthetic "_truncated" entry so the LLM and the operator
// SEE the truncation instead of a silently clipped list.
func (c *Client) ListExposedToolsForAi(ctx context.Context, orgID string) []ExposedMcpTool {
	tools, _ := c.ListExposedToolsForCatalog(ctx, orgID)
	return tools
}

// ListExposedToolsForCatalog preserves discovery failure as an explicit
// signal. AI prompt enrichment intentionally retains the historical empty-on-
// failure posture, while the operator-facing CapabilityCatalog must distinguish
// "no opted-in tools" from "the tenant catalog could not be read".
func (c *Client) ListExposedToolsForCatalog(ctx context.Context, orgID string) ([]ExposedMcpTool, error) {
	rows, err := store.New(c.pool).ListExposedMcpToolsForAi(ctx, orgID)
	if err != nil {
		return []ExposedMcpTool{}, err
	}
	out := make([]ExposedMcpTool, 0, len(rows))
	totalBytes := 0
	truncated := 0
	for index, row := range rows {
		if len(out) >= MaxExposedTools {
			truncated += len(rows) - index
			break
		}
		// Runtime config needs the canonical alias and tool name byte-for-byte.
		// Never hand the model a lossy sanitized label that would look callable
		// but fail descriptor lookup at execution time. Unsafe legacy rows remain
		// available to operators in the Inspector, just not to AI generation.
		alias := signature.SanitizeMcpPromptLabel(row.Alias, "")
		toolName := signature.SanitizeMcpPromptLabel(row.Name, "")
		if alias != row.Alias || toolName != row.Name {
			truncated++
			continue
		}
		description := signature.SanitizeMcpToolDescription(row.Description.String)
		// Guidance-specific secret shapes stack over the signature scrub
		// (same posture as every other prompt-bound surface).
		description = aiguidance.ScrubGuidanceSecrets(description)
		projected := totalBytes + len(description)
		if projected > MaxExposedDescriptionBytes {
			truncated += len(rows) - index
			break
		}
		out = append(out, ExposedMcpTool{
			ConnectionAlias: alias,
			ToolName:        toolName,
			Description:     description,
			WriteSide:       row.WriteSide,
			InputFields:     projectMcpInputFields(row.InputSchema),
		})
		totalBytes = projected
	}
	if truncated > 0 {
		out = append(out, ExposedMcpTool{
			ConnectionAlias: "_truncated", ToolName: "_truncated",
			Description: fmt.Sprintf("(%d more truncated — narrow your opt-ins)", truncated),
			InputFields: []ExposedMcpInputField{},
		})
	}
	return out, nil
}

const maxExposedInputFields = 30

func projectMcpInputFields(raw json.RawMessage) []ExposedMcpInputField {
	var schema struct {
		Properties map[string]struct {
			Type string `json:"type"`
		} `json:"properties"`
		Required []string `json:"required"`
	}
	if len(raw) == 0 || json.Unmarshal(raw, &schema) != nil {
		return []ExposedMcpInputField{}
	}
	required := map[string]bool{}
	for _, name := range schema.Required {
		required[name] = true
	}
	names := make([]string, 0, len(schema.Properties))
	for name := range schema.Properties {
		names = append(names, name)
	}
	sort.Strings(names)
	fields := make([]ExposedMcpInputField, 0, min(len(names), maxExposedInputFields))
	for _, name := range names {
		if len(fields) == maxExposedInputFields {
			break
		}
		promptName := signature.SanitizeMcpPromptLabel(name, "")
		if promptName != name {
			continue
		}
		fieldType := schema.Properties[name].Type
		switch fieldType {
		case "string", "number", "integer", "boolean", "object", "array":
		default:
			fieldType = "unknown"
		}
		fields = append(fields, ExposedMcpInputField{
			Name: promptName,
			Type: fieldType, Required: required[name],
		})
	}
	return fields
}
