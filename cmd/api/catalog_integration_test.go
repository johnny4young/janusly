//go:build integration

package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// Builds the production single binary and runs `janusly catalog sync` with no
// database or server environment variables, proving CI runners can sync
// manifests without server configuration.
func TestExecutableCatalogSyncEndToEnd(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 180*time.Second)
	defer cancel()

	binary := filepath.Join(t.TempDir(), "janusly")
	if out, err := exec.CommandContext(ctx, "go", "build", "-o", binary, ".").CombinedOutput(); err != nil {
		t.Fatalf("build executable: %v\n%s", err, out)
	}

	const secretToken = "tok_exe_catalog_secret_42"
	var seenPaths []string
	var seenAuth []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenPaths = append(seenPaths, r.Method+" "+r.URL.Path)
		seenAuth = append(seenAuth, r.Header.Get("Authorization"))
		_, _ = io.ReadAll(r.Body)
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/v1/catalog/types/team", "/v1/catalog/types/service":
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"type":{}}}`))
		case "/v1/catalog/types/team/entries/sync":
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"typeSlug":"team","upserted":1,"pruned":0,"links":0,"redactedFields":0}}`))
		case "/v1/catalog/types/service/entries/sync":
			_, _ = w.Write([]byte(`{"apiVersion":"v1","requestId":"r","data":{"typeSlug":"service","upserted":1,"pruned":0,"links":1,"redactedFields":0}}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer server.Close()

	runCLI := func(env []string, stdin string, args ...string) (int, string, string) {
		cmd := exec.CommandContext(ctx, binary, args...)
		// Intentionally omit DATABASE_URL, JANUSLY_DATABASE_URL, and all server config.
		cmd.Env = env
		cmd.Stdin = strings.NewReader(stdin)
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
		if strings.Contains(stdout.String()+stderr.String(), secretToken) {
			t.Fatal("catalog CLI leaked bearer token")
		}
		return code, stdout.String(), stderr.String()
	}

	// Help commands exit 0 with empty env.
	if code, out, errOut := runCLI([]string{}, "", "catalog", "--help"); code != 0 || !strings.Contains(out, "sync") {
		t.Fatalf("catalog --help: code=%d out=%q err=%q", code, out, errOut)
	}
	if code, out, errOut := runCLI([]string{}, "", "catalog", "sync", "--help"); code != 0 || !strings.Contains(out, "--file") {
		t.Fatalf("catalog sync --help: code=%d out=%q err=%q", code, out, errOut)
	}

	// Multi-type manifest sync succeeds against in-process server with zero DB env.
	manifestFile := filepath.Join(t.TempDir(), "catalog.yaml")
	manifest := `
source: git-ci
types:
  - slug: team
    name: Teams
    entries:
      - externalKey: checkout
        name: Checkout Engineering
  - slug: service
    name: Services
    entries:
      - externalKey: payments
        name: Payments API
        links:
          - relation: owned_by
            targetType: team
            targetKey: checkout
`
	if err := os.WriteFile(manifestFile, []byte(manifest), 0o600); err != nil {
		t.Fatal(err)
	}

	tokenFile := filepath.Join(t.TempDir(), "token")
	if err := os.WriteFile(tokenFile, []byte(secretToken+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	code, out, errOut := runCLI(
		[]string{"JANUSLY_URL=" + server.URL, "JANUSLY_TOKEN_FILE=" + tokenFile},
		"",
		"catalog", "sync", "-f", manifestFile, "--json",
	)
	if code != 0 {
		t.Fatalf("catalog sync failed: code=%d stderr=%q stdout=%q", code, errOut, out)
	}
	var summary struct {
		DryRun bool `json:"dryRun"`
		Types  []struct {
			Slug         string `json:"slug"`
			TypeUpserted bool   `json:"typeUpserted"`
			Upserted     int    `json:"upserted"`
			Links        int    `json:"links"`
		} `json:"types"`
	}
	if err := json.Unmarshal([]byte(out), &summary); err != nil {
		t.Fatalf("invalid json output: %v\n%s", err, out)
	}
	if summary.DryRun || len(summary.Types) != 2 || summary.Types[0].Slug != "team" || summary.Types[1].Slug != "service" || summary.Types[1].Links != 1 {
		t.Fatalf("unexpected summary: %+v", summary)
	}
	if len(seenPaths) != 4 {
		t.Fatalf("expected 4 HTTP calls, got %v", seenPaths)
	}
	for _, authHeader := range seenAuth {
		if authHeader != "Bearer "+secretToken {
			t.Fatalf("unexpected Authorization header: %q", authHeader)
		}
	}

	// Dry-run from stdin works with zero env vars.
	if code, out, errOut := runCLI([]string{}, `{"type":"service","entries":[{"externalKey":"api","name":"API"}]}`, "catalog", "sync", "-f", "-", "--dry-run"); code != 0 || !strings.Contains(out, "[dry-run] service: upserted=1") {
		t.Fatalf("stdin dry-run: code=%d out=%q err=%q", code, out, errOut)
	}

	// Ctrl-C stops a blocked manifest read. A write larger than any pipe buffer
	// returns only once the command is reading.
	blocked := exec.CommandContext(ctx, binary, "catalog", "sync", "-f", "-", "--dry-run")
	stdin, err := blocked.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := blocked.Start(); err != nil {
		t.Fatal(err)
	}
	if _, err := stdin.Write(bytes.Repeat([]byte("#"), 1<<20)); err != nil {
		t.Fatal(err)
	}
	if err := blocked.Process.Signal(os.Interrupt); err != nil {
		t.Fatal(err)
	}
	exited := make(chan error, 1)
	go func() { exited <- blocked.Wait() }()
	select {
	case err := <-exited:
		if err == nil {
			t.Fatal("interrupted read exited zero")
		}
	case <-time.After(10 * time.Second):
		_ = blocked.Process.Kill()
		t.Fatal("interrupt did not stop a blocked manifest read")
	}

	// Empty manifest fails non-zero.
	emptyFile := filepath.Join(t.TempDir(), "empty.yaml")
	if err := os.WriteFile(emptyFile, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if code, _, errOut := runCLI([]string{}, "", "catalog", "sync", "-f", emptyFile, "--dry-run"); code == 0 || !strings.Contains(errOut, "empty") {
		t.Fatalf("empty file must fail non-zero: code=%d err=%q", code, errOut)
	}
}
