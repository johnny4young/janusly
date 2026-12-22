package mcpinstall

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"net/url"
	"regexp"
	"slices"
	"strings"

	"github.com/johnny4young/janusly/internal/hookbridge"
	"github.com/johnny4young/janusly/internal/hookwire"
)

const (
	DefaultName     = "janusly"
	DefaultScope    = "project"
	DefaultTokenEnv = "JANUSLY_MCP_TOKEN"
	// DefaultCursorTokenEnv avoids _TOKEN: Cursor on macOS/Linux may not expand it.
	DefaultCursorTokenEnv = "JANUSLY_MCP_AUTH"
)

var (
	validNameRe     = regexp.MustCompile(`^[a-zA-Z0-9_-]+$`)
	validTokenEnvRe = regexp.MustCompile(`^[A-Z_][A-Z0-9_]*$`)
)

// Options holds validated inputs for `janusly mcp install`.
type Options struct {
	Targets          []string
	URL              string
	Name             string
	Scope            string
	ConfigPath       string
	TokenEnv         string
	TokenEnvExplicit bool
	OAuth            bool
	DryRun           bool
}

// Main serves `janusly mcp install` without loading server config or opening PostgreSQL.
func Main(args []string, stdout, stderr io.Writer, getenv func(string) string) int {
	if len(args) == 0 || isHelpArg(args[0]) {
		printTopUsage(stdout)
		return 0
	}
	switch args[0] {
	case "install":
		return runInstall(args[1:], stdout, stderr, getenv)
	default:
		_, _ = fmt.Fprintf(stderr, "unknown mcp subcommand %q\n\n", args[0])
		printTopUsage(stderr)
		return 2
	}
}

func isHelpArg(arg string) bool {
	return arg == "-h" || arg == "--help" || arg == "help"
}

func printTopUsage(w io.Writer) {
	_, _ = fmt.Fprintln(w, "usage: janusly mcp <command> [flags]")
	_, _ = fmt.Fprintln(w, "")
	_, _ = fmt.Fprintln(w, "Commands:")
	_, _ = fmt.Fprintln(w, "  install   Configure Claude Code, Codex, or Cursor for Janusly Remote MCP")
}

func printInstallUsage(w io.Writer) {
	_, _ = fmt.Fprintln(w, "usage: janusly mcp install --target <claude-code|codex|cursor>[,...] [flags]")
	_, _ = fmt.Fprintln(w, "")
	_, _ = fmt.Fprintln(w, "Flags:")
	_, _ = fmt.Fprintln(w, "  --target     Comma-separated client targets: claude-code, codex, cursor (required)")
	_, _ = fmt.Fprintln(w, "  --url        Janusly base or /mcp URL (default: $JANUSLY_URL)")
	_, _ = fmt.Fprintln(w, "  --name       MCP server entry name (default: janusly)")
	_, _ = fmt.Fprintln(w, "  --scope      Config scope: project or user (default: project)")
	_, _ = fmt.Fprintln(w, "  --config     Explicit config file path (only allowed with a single target)")
	_, _ = fmt.Fprintln(w, "  --token-env  Environment variable name holding the bearer token")
	_, _ = fmt.Fprintf(w, "               (default: %s for claude-code/codex, %s for cursor)\n", DefaultTokenEnv, DefaultCursorTokenEnv)
	_, _ = fmt.Fprintln(w, "  --oauth      Configure OAuth discovery without a static bearer header (claude-code, codex)")
	_, _ = fmt.Fprintln(w, "  --dry-run    Print target paths and the Janusly entry to stdout without writing files")
}

func runInstall(args []string, stdout, stderr io.Writer, getenv func(string) string) int {
	opts, showHelp, err := parseInstallFlags(args, getenv)
	if showHelp {
		printInstallUsage(stdout)
		return 0
	}
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "error: %v\n", err)
		return 2
	}
	if err := Execute(opts, stdout, stderr, getenv); err != nil {
		if usageErr, ok := errors.AsType[*usageError](err); ok {
			_, _ = fmt.Fprintf(stderr, "error: %v\n", usageErr.err)
			return 2
		}
		_, _ = fmt.Fprintf(stderr, "error: %v\n", err)
		return 1
	}
	return 0
}

type usageError struct{ err error }

func (e *usageError) Error() string { return e.err.Error() }
func (e *usageError) Unwrap() error { return e.err }

func parseInstallFlags(args []string, getenv func(string) string) (Options, bool, error) {
	fs := flag.NewFlagSet("mcp install", flag.ContinueOnError)
	fs.SetOutput(io.Discard)

	var (
		rawTarget  string
		rawURL     string
		name       string
		scope      string
		configPath string
		tokenEnv   string
		oauth      bool
		dryRun     bool
	)
	fs.StringVar(&rawTarget, "target", "", "comma-separated targets")
	fs.StringVar(&rawURL, "url", "", "Janusly URL")
	fs.StringVar(&name, "name", DefaultName, "MCP server name")
	fs.StringVar(&scope, "scope", DefaultScope, "project or user")
	fs.StringVar(&configPath, "config", "", "explicit config path")
	fs.StringVar(&tokenEnv, "token-env", "", "env var name holding bearer token")
	fs.BoolVar(&oauth, "oauth", false, "use OAuth without static bearer header")
	fs.BoolVar(&dryRun, "dry-run", false, "print output without writing")

	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return Options{}, true, nil
		}
		return Options{}, false, err
	}
	if fs.NArg() > 0 {
		return Options{}, false, fmt.Errorf("unexpected positional arguments: %s", strings.Join(fs.Args(), " "))
	}

	tokenEnvExplicit := false
	fs.Visit(func(f *flag.Flag) {
		if f.Name == "token-env" {
			tokenEnvExplicit = true
		}
	})

	targets, err := parseTargets(rawTarget)
	if err != nil {
		return Options{}, false, err
	}
	if scope != "project" && scope != "user" {
		return Options{}, false, fmt.Errorf("invalid --scope %q: must be project or user", scope)
	}
	if !validNameRe.MatchString(name) {
		return Options{}, false, fmt.Errorf("invalid --name %q: must match %s", name, validNameRe.String())
	}
	if configPath != "" && len(targets) > 1 {
		return Options{}, false, errors.New("--config may only be used with a single --target")
	}
	if oauth && tokenEnvExplicit {
		return Options{}, false, errors.New("--oauth and --token-env are mutually exclusive")
	}
	if tokenEnvExplicit && !validTokenEnvRe.MatchString(tokenEnv) {
		return Options{}, false, fmt.Errorf("invalid --token-env %q: must match %s", tokenEnv, validTokenEnvRe.String())
	}
	if oauth && slices.Contains(targets, hookwire.RuntimeCursor) {
		return Options{}, false, errors.New("--oauth is not supported for target cursor (Cursor uses a private redirect scheme; use bearer env auth instead)")
	}

	if rawURL == "" && getenv != nil {
		rawURL = strings.TrimSpace(getenv("JANUSLY_URL"))
	}
	mcpURL, err := NormalizeMCPURL(rawURL)
	if err != nil {
		return Options{}, false, err
	}

	return Options{
		Targets:          targets,
		URL:              mcpURL,
		Name:             name,
		Scope:            scope,
		ConfigPath:       configPath,
		TokenEnv:         tokenEnv,
		TokenEnvExplicit: tokenEnvExplicit,
		OAuth:            oauth,
		DryRun:           dryRun,
	}, false, nil
}

func parseTargets(raw string) ([]string, error) {
	if strings.TrimSpace(raw) == "" {
		return nil, errors.New("--target is required (claude-code, codex, cursor)")
	}
	seen := make(map[string]bool)
	var out []string
	for part := range strings.SplitSeq(raw, ",") {
		target := strings.TrimSpace(part)
		switch target {
		case hookwire.RuntimeClaudeCode, hookwire.RuntimeCodex, hookwire.RuntimeCursor:
			if !seen[target] {
				seen[target] = true
				out = append(out, target)
			}
		case "":
			return nil, errors.New("--target contains an empty entry")
		default:
			return nil, fmt.Errorf("unsupported target %q: must be claude-code, codex, or cursor", target)
		}
	}
	if len(out) == 0 {
		return nil, errors.New("--target is required (claude-code, codex, cursor)")
	}
	return out, nil
}

// NormalizeMCPURL validates raw with hookbridge.BaseURL (https or loopback IP
// literal only) and idempotently appends /mcp once.
func NormalizeMCPURL(raw string) (string, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return "", errors.New("server URL is required: pass --url or set JANUSLY_URL")
	}
	base, err := hookbridge.BaseURL(raw)
	if err != nil {
		return "", err
	}
	parsed, err := url.Parse(base)
	if err != nil {
		return "", err
	}
	trimmedPath := strings.TrimRight(parsed.Path, "/")
	if !strings.HasSuffix(trimmedPath, "/mcp") {
		parsed.Path = trimmedPath + "/mcp"
	} else {
		parsed.Path = trimmedPath
	}
	return parsed.String(), nil
}

func tokenEnvForTarget(opts Options, target string) string {
	if opts.OAuth {
		return ""
	}
	if opts.TokenEnvExplicit {
		return opts.TokenEnv
	}
	if target == hookwire.RuntimeCursor {
		return DefaultCursorTokenEnv
	}
	return DefaultTokenEnv
}

func hasCursorBuggySuffix(envVar string) bool {
	return strings.HasSuffix(envVar, "_TOKEN") ||
		strings.HasSuffix(envVar, "_KEY") ||
		strings.HasSuffix(envVar, "_SECRET")
}
