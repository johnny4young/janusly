//go:build integration

package main

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"testing"
)

var (
	testBinMu   sync.Mutex
	testBinDir  string
	testBinPath = map[string]string{}
)

func TestMain(m *testing.M) {
	code := m.Run()
	testBinMu.Lock()
	dir := testBinDir
	testBinMu.Unlock()
	if dir != "" {
		_ = os.RemoveAll(dir)
	}
	os.Exit(code)
}

// testBinary compiles target (e.g. "." or "../mcp") at most once per package
// test invocation instead of rebuilding the binary in every integration test.
func testBinary(t *testing.T, ctx context.Context, target string) string {
	t.Helper()
	testBinMu.Lock()
	defer testBinMu.Unlock()
	if path, ok := testBinPath[target]; ok {
		return path
	}
	if testBinDir == "" {
		dir, err := os.MkdirTemp("", "janusly-cmd-test-bin-*")
		if err != nil {
			t.Fatalf("create binary cache dir: %v", err)
		}
		testBinDir = dir
	}
	name := "janusly"
	if target == "../mcp" {
		name = "janusly-mcp"
	}
	outPath := filepath.Join(testBinDir, name)
	if out, err := exec.CommandContext(ctx, "go", "build", "-o", outPath, target).CombinedOutput(); err != nil {
		t.Fatalf("build executable %s: %v\n%s", target, err, out)
	}
	testBinPath[target] = outPath
	return outPath
}
