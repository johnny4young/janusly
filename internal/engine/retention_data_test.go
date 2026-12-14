package engine

import (
	"slices"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/orgconfig"
)

// Retention catalog keys intentionally handled outside dataRetentionTables.
var externalRetentionKeys = map[string]string{
	"retention.archiveRunEvents":     "controls run_events archival before delete in ProcessDataRetentionSweep",
	"retention.deletedWorkflowsDays": "swept by ProcessRetentionSweep for soft-deleted workflow cascades",
}

func missingRetentionCatalogKeys(tables []dataRetentionTable, external map[string]string) []string {
	wired := make(map[string]bool, len(tables))
	for _, table := range tables {
		wired[table.configKey] = true
	}
	var missing []string
	for _, def := range orgconfig.Definitions {
		if def.Category != "retention" && !strings.HasPrefix(def.Key, "retention.") {
			continue
		}
		if wired[def.Key] || external[def.Key] != "" {
			continue
		}
		missing = append(missing, def.Key)
	}
	return missing
}

func TestRetentionCatalogKeysWiredToSweeps(t *testing.T) {
	wired := make(map[string]bool, len(dataRetentionTables))
	for _, table := range dataRetentionTables {
		if table.name == "" {
			t.Fatalf("dataRetentionTables entry with configKey %q has empty name", table.configKey)
		}
		if table.deleteFn == nil {
			t.Fatalf("dataRetentionTables entry %q has nil deleteFn", table.name)
		}
		def := orgconfig.Get(table.configKey)
		if def == nil {
			t.Fatalf("dataRetentionTables entry %q references unknown catalog key %q", table.name, table.configKey)
		}
		if def.Category != "retention" || def.ValueType != "number" {
			t.Fatalf("dataRetentionTables entry %q key %q must be a numeric retention key", table.name, table.configKey)
		}
		// Only memory entries carry their own deadline, so only they may default
		// to no age window.
		days, ok := resolveRetentionDays(table.configKey, nil)
		if !ok || (days == 0) != (table.name == "memory_entries") {
			t.Fatalf("resolveRetentionDays(%q) = (%d, %v), want a positive default, or 0 for memory_entries", table.configKey, days, ok)
		}
		wired[table.configKey] = true
	}

	if missing := missingRetentionCatalogKeys(dataRetentionTables, externalRetentionKeys); len(missing) > 0 {
		t.Fatalf("retention catalog keys not wired to any sweep: %v", missing)
	}

	for key := range externalRetentionKeys {
		def := orgconfig.Get(key)
		if def == nil {
			t.Fatalf("externalRetentionKeys contains unknown catalog key %q", key)
		}
		if wired[key] {
			t.Fatalf("key %q is in both dataRetentionTables and externalRetentionKeys", key)
		}
	}

	// Prove the check catches regressions if a table is removed from dataRetentionTables.
	withoutFeedback := slices.DeleteFunc(slices.Clone(dataRetentionTables), func(tbl dataRetentionTable) bool {
		return tbl.name == "recovery_feedback"
	})
	if missing := missingRetentionCatalogKeys(withoutFeedback, externalRetentionKeys); !slices.Contains(missing, "retention.recoveryFeedbackDays") {
		t.Fatalf("removing recovery_feedback must report retention.recoveryFeedbackDays missing, got %v", missing)
	}
	withoutMemory := slices.DeleteFunc(slices.Clone(dataRetentionTables), func(tbl dataRetentionTable) bool {
		return tbl.name == "memory_entries"
	})
	if missing := missingRetentionCatalogKeys(withoutMemory, externalRetentionKeys); !slices.Contains(missing, "retention.memoryEntriesDays") {
		t.Fatalf("removing memory_entries must report retention.memoryEntriesDays missing, got %v", missing)
	}
}
