package mcpserver

import (
	"context"
	"fmt"
	"slices"
	"sort"
	"strings"
	"time"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/ratelimit"
	"github.com/johnny4young/janusly/internal/writegate"
)

// permissionlessTools may pass an empty permission list; for any other tool an
// empty list denies.
var permissionlessTools = map[string]bool{"agent.info": true}

func init() {
	audit.RegisterRuntimeAction("mcp.tool.invoked")
}

func PermissionKeys(permissions map[string]bool) []string {
	keys := make([]string, 0, len(permissions))
	for key, allowed := range permissions {
		if allowed {
			keys = append(keys, key)
		}
	}
	sort.Strings(keys)
	return keys
}

// guardTool is the common MCP authority envelope. Every scoped invocation is
// permission checked, rate limited and audited; a business write (listed in
// writegate) additionally needs both write keys. Denied actors use a separate
// per-actor limiter bucket so they cannot consume the tenant's authorized tool
// capacity while still remaining bounded themselves.
func (d Deps) guardTool(ctx context.Context, toolName, permission string) (bool, string) {
	return d.guardToolAny(ctx, toolName, []string{permission})
}

// guardWrite guards a business write with the permission writegate names.
func (d Deps) guardWrite(ctx context.Context, toolName string) (bool, string) {
	return d.guardToolAny(ctx, toolName, []string{writegate.MCPWritePermission(toolName)})
}

// guardToolAny protects composite read models whose rows come from more than
// one independently permissioned source. Possessing any named read permission
// admits the invocation; the projection itself still filters every source by
// the complete permission ceiling. Single-permission tools use guardTool and
// retain their exact denial message.
func (d Deps) guardToolAny(
	ctx context.Context,
	toolName string,
	permissions []string,
) (bool, string) {
	write := writegate.MCPWritePermission(toolName) != ""
	required := append([]string(nil), permissions...)
	sort.Strings(required)
	allowed := true
	reason := ""
	// refusedBy names the write key behind a refusal; a read refusal or a rate
	// limit names none.
	var refusedBy map[string]any
	ceiling := func(key string) {
		if write {
			refusedBy = writegate.MCP.RefusedBy(writegate.BlockedByCeiling, key)
		}
	}
	if d.OrgID == "" || d.UserID == "" {
		allowed = false
		reason = "MCP actor scope is unavailable."
	}
	if principal := d.agent(); allowed && principal != nil && !principal.Tools[toolName] {
		allowed = false
		reason = "agent client lacks a capability that includes " + toolName + "; agent.info lists the tools it can call."
		ceiling(writegate.CeilingCapabilities)
	}
	if allowed {
		hasPermission := permissionlessTools[toolName] && len(required) == 0
		for _, permission := range required {
			if permission != "" && d.Permissions != nil && d.Permissions[permission] {
				hasPermission = true
				break
			}
		}
		if !hasPermission {
			allowed = false
			if !slices.ContainsFunc(required, func(permission string) bool { return permission != "" }) {
				reason = "MCP tool " + toolName + " names no permission."
			} else if len(required) == 1 {
				reason = "MCP actor lacks permission " + required[0] + "."
			} else {
				reason = "MCP actor lacks any required permission: " + strings.Join(required, ", ") + "."
			}
			ceiling(strings.Join(required, ","))
		}
	}
	if allowed && write {
		result := writegate.MCP.Check(func(key string) bool {
			return d.Pool != nil && orgconfig.LoadBool(ctx, d.Pool, d.OrgID, key)
		})
		refusedBy = writegate.MCP.RefusedBy(result, "")
		switch result {
		case writegate.BlockedByServer:
			allowed = false
			reason = "MCP writes are disabled at the process level (" + writegate.MCP.Setting + " is not 'true')."
		case writegate.BlockedByConsent:
			allowed = false
			if d.Pool == nil {
				reason = "MCP write consent cannot be verified because the tenant store is unavailable."
			} else {
				reason = "MCP writes are not consented for this organization (" + writegate.MCP.Consent + " is false)."
			}
		}
	}
	maxCalls := 120
	if write {
		maxCalls = 60
	}
	phase := "guard"
	if principal := d.agent(); principal != nil && d.Limiter != nil {
		if err := d.Limiter.Enforce(ctx, principal.ClientID, ratelimit.Options{
			Name: "mcp.agent", Max: principal.RateLimitPerMinute, Window: time.Minute,
		}); err != nil {
			allowed, reason, refusedBy, phase = false, err.Error(), nil, "rate_limit"
		}
	}
	if d.Limiter != nil && d.OrgID != "" && d.UserID != "" {
		bucket := "mcp." + toolName
		key := d.OrgID
		if !allowed {
			bucket = "mcp.denied." + toolName
			key = fmt.Sprintf("%d:%s%s", len(d.OrgID), d.OrgID, d.UserID)
		}
		if err := d.Limiter.Enforce(ctx, key, ratelimit.Options{
			Name: bucket, Max: maxCalls, Window: time.Minute,
		}); err != nil {
			allowed, reason, refusedBy, phase = false, err.Error(), nil, "rate_limit"
		}
	}
	d.recordToolDecision(ctx, toolInvocationDecision{
		toolName: toolName, permissions: required, write: write, allowed: allowed,
		reason: reason, refusedBy: refusedBy, phase: phase,
	})
	return allowed, reason
}

// requireAdditionalPermissions enforces immutable-candidate authority after
// the primary recovery.write guard has already established tenant scope and
// consent. This is deliberately separate: the required set is content-bound
// and cannot be known until the candidate artifact is read.
func (d Deps) requireAdditionalPermissions(
	ctx context.Context,
	toolName string,
	permissions []string,
) (bool, string) {
	missing := make([]string, 0, len(permissions))
	seen := map[string]bool{}
	for _, permission := range permissions {
		if permission == "" || seen[permission] {
			continue
		}
		seen[permission] = true
		if d.Permissions == nil || !d.Permissions[permission] {
			missing = append(missing, permission)
		}
	}
	if len(missing) == 0 {
		return true, ""
	}
	sort.Strings(missing)
	reason := "MCP actor lacks candidate permission " + strings.Join(missing, ", ") + "."
	d.recordToolDecision(ctx, toolInvocationDecision{
		toolName: toolName, permissions: missing, write: true, reason: reason, phase: "candidate_permissions",
		refusedBy: writegate.MCP.RefusedBy(writegate.BlockedByCeiling, strings.Join(missing, ",")),
	})
	return false, reason
}

// toolInvocationDecision is installed by the tools/call middleware. Guards
// update it in memory and the middleware writes exactly one final audit row
// after dispatch, including a later candidate-specific permission denial.
// Direct guard unit tests do not carry this value and retain immediate audit.
type toolInvocationDecision struct {
	toolName    string
	permissions []string
	write       bool
	allowed     bool
	reason      string
	refusedBy   map[string]any
	phase       string
	subject     map[string]string
	decided     bool
}

type toolInvocationDecisionKey struct{}

func (d Deps) recordToolDecision(ctx context.Context, decision toolInvocationDecision) {
	if pending, ok := ctx.Value(toolInvocationDecisionKey{}).(*toolInvocationDecision); ok && pending != nil {
		decision.permissions = append([]string(nil), decision.permissions...)
		decision.decided = true
		*pending = decision
		return
	}
	d.auditToolDecision(ctx, decision)
}

func (d Deps) auditToolDecision(ctx context.Context, decision toolInvocationDecision) {
	// A nil pool is possible in schema-only unit tests. Never turn optional
	// telemetry into a panic; production always supplies the runtime pool.
	if d.Pool == nil {
		return
	}
	permissions := decision.permissions
	if permissions == nil {
		permissions = []string{}
	}
	metadata := map[string]any{
		"permissions": permissions, "write": decision.write, "allowed": decision.allowed,
		"denial": decision.reason, "phase": decision.phase,
	}
	if decision.refusedBy != nil {
		metadata["refusedBy"] = decision.refusedBy
	}
	if len(decision.subject) > 0 {
		metadata["subject"] = decision.subject
	}
	if d.Transport != "" {
		metadata["transport"] = d.Transport
	}
	if principal := d.agent(); principal != nil {
		metadata["agentClient"] = map[string]any{"id": principal.ClientID, "name": principal.Name}
		metadata["onBehalfOf"] = principal.CreatedBy
	}
	d.Audit.Write(ctx, d.Pool, d.auditContext(), "mcp.tool.invoked", audit.Options{
		TargetType: "mcp_tool", TargetID: decision.toolName, Metadata: metadata,
	})
}
