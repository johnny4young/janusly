package mcpinstall

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"github.com/johnny4young/janusly/internal/hookwire"
)

type targetAction int

const (
	actionWriteFile targetAction = iota
	actionPrintCommand
)

type targetPlan struct {
	target   string
	action   targetAction
	path     string
	dirMode  os.FileMode
	fileMode os.FileMode
	content  []byte
	preview  []byte
	command  string
	tokenEnv string
}

// Execute runs the two-phase install pipeline: validate and render all targets
// in memory first, then print (dry-run) or atomically write every target.
func Execute(opts Options, stdout, stderr io.Writer, getenv func(string) string) error {
	if getenv == nil {
		getenv = func(string) string { return "" }
	}
	cwd, err := os.Getwd()
	if err != nil {
		return fmt.Errorf("resolve working directory: %w", err)
	}
	home := strings.TrimSpace(getenv("HOME"))
	if home == "" {
		if h, err := os.UserHomeDir(); err == nil {
			home = h
		}
	}
	codexHome := strings.TrimSpace(getenv("CODEX_HOME"))

	// Phase 1: Validate and render every target in memory before writing anything.
	plans := make([]targetPlan, 0, len(opts.Targets))
	var warnings []string
	targetByFile := map[string]string{}

	for _, target := range opts.Targets {
		tokenEnv := tokenEnvForTarget(opts, target)
		if target == hookwire.RuntimeCursor && !opts.OAuth && hasCursorBuggySuffix(tokenEnv) {
			warnings = append(warnings, fmt.Sprintf(
				"warning: Cursor on macOS/Linux may fail to expand env vars ending in _TOKEN, _KEY, or _SECRET (%s); prefer %s",
				tokenEnv, DefaultCursorTokenEnv,
			))
		}

		// Claude Code --scope user without --config prints the official CLI command
		// instead of mutating ~/.claude.json while Claude Code may be running.
		if target == hookwire.RuntimeClaudeCode && opts.Scope == "user" && opts.ConfigPath == "" {
			plans = append(plans, targetPlan{
				target:   target,
				action:   actionPrintCommand,
				command:  claudeUserAddCommand(opts.Name, opts.URL, tokenEnv, opts.OAuth),
				tokenEnv: tokenEnv,
			})
			continue
		}

		path, err := resolveTargetPath(target, opts.Scope, opts.ConfigPath, cwd, home, codexHome)
		if err != nil {
			return err
		}
		resolvedPath, existing, mode, err := readExistingConfig(path, opts.Scope)
		if err != nil {
			return err
		}
		// Each target renders from the original bytes, so a shared file would keep only the last.
		file := canonicalPath(resolvedPath)
		if other, ok := targetByFile[file]; ok {
			return &usageError{fmt.Errorf("%s and %s resolve to the same file %s; install one of them", other, target, file)}
		}
		targetByFile[file] = target

		rendered, err := renderTarget(target, existing, opts, tokenEnv)
		if err != nil {
			return fmt.Errorf("%s (%s): %w", target, path, err)
		}
		// Dry-run shows only the installer's entry: other entries may hold literal secrets.
		preview, err := renderTarget(target, nil, opts, tokenEnv)
		if err != nil {
			return fmt.Errorf("%s (%s): %w", target, path, err)
		}

		dirMode := os.FileMode(0o755)
		if opts.Scope == "user" {
			dirMode = 0o700
		}
		plans = append(plans, targetPlan{
			target:   target,
			action:   actionWriteFile,
			path:     resolvedPath,
			dirMode:  dirMode,
			fileMode: mode,
			content:  rendered,
			preview:  preview,
			tokenEnv: tokenEnv,
		})
	}

	for _, w := range warnings {
		_, _ = fmt.Fprintln(stderr, w)
	}

	// Phase 2: Dry-run output or atomic write.
	if opts.DryRun {
		for i, plan := range plans {
			if i > 0 {
				_, _ = fmt.Fprintln(stdout)
			}
			if plan.action == actionPrintCommand {
				_, _ = fmt.Fprintf(stdout, "# %s (user scope — run command; ~/.claude.json is not edited directly)\n%s\n", plan.target, plan.command)
				continue
			}
			_, _ = fmt.Fprintf(stdout, "# %s -> %s (Janusly entry; other entries are kept)\n%s", plan.target, plan.path, string(plan.preview))
		}
		return nil
	}

	var written []string
	for _, plan := range plans {
		if plan.action == actionPrintCommand {
			_, _ = fmt.Fprintf(stdout, "claude-code (user scope): run the official CLI command so ~/.claude.json is not modified directly:\n  %s\n", plan.command)
			continue
		}
		if err := atomicWriteFile(plan.path, plan.content, plan.dirMode, plan.fileMode); err != nil {
			if len(written) > 0 {
				_, _ = fmt.Fprintf(stderr, "partial write: already updated %s before %s failed\n", strings.Join(written, ", "), plan.target)
			}
			return fmt.Errorf("write %s (%s): %w", plan.target, plan.path, err)
		}
		written = append(written, fmt.Sprintf("%s (%s)", plan.target, plan.path))
		_, _ = fmt.Fprintf(stdout, "configured %s: %s\n", plan.target, plan.path)
	}

	printNextSteps(stderr, opts, plans, getenv)
	return nil
}

func renderTarget(target string, existing []byte, opts Options, tokenEnv string) ([]byte, error) {
	switch target {
	case hookwire.RuntimeClaudeCode:
		return mergeJSONConfig(existing, jsonClientClaudeCode, opts.Name, opts.URL, tokenEnv, opts.OAuth)
	case hookwire.RuntimeCursor:
		return mergeJSONConfig(existing, jsonClientCursor, opts.Name, opts.URL, tokenEnv, opts.OAuth)
	case hookwire.RuntimeCodex:
		return mergeCodexTOML(existing, opts.Name, opts.URL, tokenEnv, opts.OAuth)
	default:
		return nil, fmt.Errorf("unsupported target %q", target)
	}
}

// claudeUserAddCommand single-quotes every argument so a pasted command never
// expands URL characters, and Claude Code receives ${VAR} to expand itself.
func claudeUserAddCommand(name, mcpURL, tokenEnv string, oauth bool) string {
	base := fmt.Sprintf("claude mcp add --scope user --transport http %s %s", name, shellQuote(mcpURL))
	if oauth {
		return base
	}
	return base + " --header " + shellQuote(fmt.Sprintf("Authorization: Bearer ${%s}", tokenEnv))
}

func shellQuote(s string) string {
	return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'"
}

func resolveTargetPath(target, scope, configPath, cwd, home, codexHome string) (string, error) {
	if configPath != "" {
		return configPath, nil
	}
	if scope == "user" && home == "" {
		return "", errors.New("HOME is not set; pass --config or set HOME for --scope user")
	}
	switch target {
	case hookwire.RuntimeClaudeCode:
		return filepath.Join(cwd, ".mcp.json"), nil
	case hookwire.RuntimeCursor:
		if scope == "user" {
			return filepath.Join(home, ".cursor", "mcp.json"), nil
		}
		return filepath.Join(cwd, ".cursor", "mcp.json"), nil
	case hookwire.RuntimeCodex:
		if scope == "user" && codexHome != "" {
			return filepath.Join(codexHome, "config.toml"), nil
		}
		if scope == "user" {
			return filepath.Join(home, ".codex", "config.toml"), nil
		}
		return filepath.Join(cwd, ".codex", "config.toml"), nil
	default:
		return "", fmt.Errorf("unsupported target %q", target)
	}
}

// canonicalPath resolves symlinks in path, or in its directory when the file is new.
func canonicalPath(path string) string {
	if real, err := filepath.EvalSymlinks(path); err == nil {
		return real
	}
	if dir, err := filepath.EvalSymlinks(filepath.Dir(path)); err == nil {
		return filepath.Join(dir, filepath.Base(path))
	}
	return filepath.Clean(path)
}

func readExistingConfig(path, scope string) (string, []byte, os.FileMode, error) {
	defaultMode := os.FileMode(0o644)
	if scope == "user" {
		defaultMode = 0o600
	}

	resolved := path
	info, err := os.Lstat(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return resolved, nil, defaultMode, nil
		}
		return "", nil, 0, err
	}

	if info.Mode()&os.ModeSymlink != 0 {
		target, err := filepath.EvalSymlinks(path)
		if err != nil {
			if !errors.Is(err, os.ErrNotExist) {
				return "", nil, 0, fmt.Errorf("resolve symlink %s: %w", path, err)
			}
			// Broken symlink: follow the raw link destination so we write the link target.
			linkDest, linkErr := os.Readlink(path)
			if linkErr != nil {
				return "", nil, 0, linkErr
			}
			if !filepath.IsAbs(linkDest) {
				linkDest = filepath.Join(filepath.Dir(path), linkDest)
			}
			return linkDest, nil, defaultMode, nil
		}
		resolved = target
		info, err = os.Stat(resolved)
		if err != nil {
			return "", nil, 0, err
		}
	}

	if info.IsDir() {
		return "", nil, 0, fmt.Errorf("%s is a directory", resolved)
	}
	data, err := os.ReadFile(resolved)
	if err != nil {
		return "", nil, 0, err
	}
	return resolved, data, info.Mode().Perm(), nil
}

func atomicWriteFile(path string, data []byte, dirMode, fileMode os.FileMode) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, dirMode); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, ".janusly-mcp-*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmpPath)
		}
	}()

	if err := tmp.Chmod(fileMode); err != nil {
		_ = tmp.Close()
		return err
	}
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Rename(tmpPath, path); err != nil {
		return err
	}
	cleanup = false
	return nil
}

func printNextSteps(stderr io.Writer, opts Options, plans []targetPlan, getenv func(string) string) {
	seenEnv := map[string]bool{}
	for _, plan := range plans {
		if plan.tokenEnv != "" && !seenEnv[plan.tokenEnv] {
			seenEnv[plan.tokenEnv] = true
			if strings.TrimSpace(getenv(plan.tokenEnv)) == "" {
				_, _ = fmt.Fprintf(stderr, "note: %s is not set in the current shell; export an agent token before starting your client\n", plan.tokenEnv)
			}
		}
	}
	for _, plan := range plans {
		switch plan.target {
		case hookwire.RuntimeClaudeCode:
			if opts.Scope == "project" && opts.ConfigPath == "" {
				_, _ = fmt.Fprintln(stderr, "next (claude-code): approve .mcp.json when Claude Code prompts on project open")
			}
		case hookwire.RuntimeCodex:
			if opts.Scope == "project" && opts.ConfigPath == "" {
				_, _ = fmt.Fprintln(stderr, "next (codex): ensure this repository is marked as a trusted project so .codex/config.toml loads")
			}
			if opts.OAuth {
				_, _ = fmt.Fprintf(stderr, "next (codex): run `codex mcp login %s` to complete OAuth authorization\n", opts.Name)
			}
		case hookwire.RuntimeCursor:
			if !opts.OAuth {
				_, _ = fmt.Fprintf(stderr, "next (cursor): export %s=\"$%s\" (on macOS GUI apps, run `launchctl setenv %s \"$%s\"` or launch Cursor from your shell)\n",
					plan.tokenEnv, DefaultTokenEnv, plan.tokenEnv, DefaultTokenEnv)
			}
		}
	}
}
