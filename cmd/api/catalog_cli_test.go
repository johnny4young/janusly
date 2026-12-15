package main

import (
	"bytes"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/catalogcli"
)

func TestCatalogSubcommandDispatchRunsWithoutServerConfig(t *testing.T) {
	var stdout, stderr bytes.Buffer
	code := catalogcli.Main(
		t.Context(),
		[]string{"sync", "-f", "-", "--dry-run"},
		strings.NewReader(`{"type":"service","entries":[{"externalKey":"api","name":"API"}]}`),
		&stdout,
		&stderr,
		func(string) string { return "" },
	)
	if code != 0 || !strings.Contains(stdout.String(), "[dry-run] service: upserted=1") {
		t.Fatalf("catalog dry-run failed: code=%d stdout=%q stderr=%q", code, stdout.String(), stderr.String())
	}
}
