//go:build integration

package main

import (
	"bytes"
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/mcpinstall"
)

// Builds the production single binary and runs `janusly mcp install` with an
// empty server environment (zero database URL or runtime config) to verify exit
// codes, --dry-run isolation, and byte-identical idempotency.
func TestExecutableMCPInstallEndToEnd(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 180*time.Second)
	defer cancel()

	binary := filepath.Join(t.TempDir(), "janusly")
	if out, err := exec.CommandContext(ctx, "go", "build", "-o", binary, ".").CombinedOutput(); err != nil {
		t.Fatalf("build executable: %v\n%s", err, out)
	}

	workDir := t.TempDir()
	homeDir := t.TempDir()

	runCLI := func(env []string, args ...string) (int, string, string) {
		cmd := exec.CommandContext(ctx, binary, args...)
		cmd.Dir = workDir
		cmd.Env = env
		var stdout, stderr bytes.Buffer
		cmd.Stdout, cmd.Stderr = &stdout, &stderr
		err := cmd.Run()
		code := 0
		var exit *exec.ExitError
		if errors.As(err, &exit) {
			code = exit.ExitCode()
		} else if err != nil {
			t.Fatal(err)
		}
		return code, stdout.String(), stderr.String()
	}

	// Help exits 0 with empty env.
	if code, out, errOut := runCLI([]string{}, "mcp", "--help"); code != 0 || !strings.Contains(out, "install") {
		t.Fatalf("mcp --help: code=%d out=%q err=%q", code, out, errOut)
	}
	if code, out, errOut := runCLI([]string{}, "mcp", "install", "--help"); code != 0 || !strings.Contains(out, "--target") {
		t.Fatalf("mcp install --help: code=%d out=%q err=%q", code, out, errOut)
	}

	// Invalid flags exit 2 without touching disk.
	if code, _, _ := runCLI([]string{"HOME=" + homeDir}, "mcp", "install", "--target", "cursor", "--oauth", "--url", "https://janusly.example.com"); code != 2 {
		t.Fatalf("cursor --oauth exit=%d, want 2", code)
	}

	// --dry-run prints all three targets and writes nothing.
	baseEnv := []string{"HOME=" + homeDir}
	code, out, errOut := runCLI(baseEnv, "mcp", "install", "--target", "claude-code,cursor,codex", "--url", "https://janusly.example.com", "--dry-run")
	if code != 0 || !strings.Contains(out, `"type": "http"`) || !strings.Contains(out, "${env:"+mcpinstall.DefaultCursorTokenEnv+"}") || !strings.Contains(out, `[mcp_servers.janusly]`) {
		t.Fatalf("dry-run: code=%d out=%q err=%q", code, out, errOut)
	}
	for _, rel := range []string{".mcp.json", ".cursor/mcp.json", ".codex/config.toml"} {
		if _, err := os.Stat(filepath.Join(workDir, rel)); !os.IsNotExist(err) {
			t.Fatalf("--dry-run created %s", rel)
		}
	}

	// First real write creates all three files; second run is byte-identical.
	code, _, errOut = runCLI(baseEnv, "mcp", "install", "--target", "claude-code,cursor,codex", "--url", "https://janusly.example.com")
	if code != 0 {
		t.Fatalf("install failed: code=%d err=%q", code, errOut)
	}
	first := map[string][]byte{}
	for _, rel := range []string{".mcp.json", ".cursor/mcp.json", ".codex/config.toml"} {
		b, err := os.ReadFile(filepath.Join(workDir, rel))
		if err != nil {
			t.Fatalf("read %s: %v", rel, err)
		}
		first[rel] = b
	}

	code, _, errOut = runCLI(baseEnv, "mcp", "install", "--target", "claude-code,cursor,codex", "--url", "https://janusly.example.com")
	if code != 0 {
		t.Fatalf("second install failed: code=%d err=%q", code, errOut)
	}
	for rel, prev := range first {
		cur, err := os.ReadFile(filepath.Join(workDir, rel))
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(prev, cur) {
			t.Fatalf("%s changed on second run", rel)
		}
	}
}
