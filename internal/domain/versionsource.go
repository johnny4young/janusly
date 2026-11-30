package domain

// Which write path appended a workflow version.
const (
	VersionSourceEditor   = "editor"
	VersionSourceMCP      = "mcp"
	VersionSourceAIApply  = "ai_apply"
	VersionSourceRollback = "rollback"
	VersionSourceRecovery = "recovery"
)

// VersionSources is the stored vocabulary; the baseline check constraint matches it.
var VersionSources = []string{
	VersionSourceEditor, VersionSourceMCP, VersionSourceAIApply, VersionSourceRollback, VersionSourceRecovery,
}

// VersionSaveSources are the sources a save request may name. MCP saves,
// agent publications and rollbacks set their own.
var VersionSaveSources = []string{VersionSourceEditor, VersionSourceAIApply, VersionSourceRecovery}
