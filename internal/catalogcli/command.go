package catalogcli

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const maxTokenFileBytes = 8 << 10

// Main serves `janusly catalog <subcommand>`.
func Main(ctx context.Context, args []string, stdin io.Reader, stdout, stderr io.Writer, getenv func(string) string) int {
	if getenv == nil {
		getenv = func(string) string { return "" }
	}
	if len(args) == 0 {
		printCatalogUsage(stderr)
		return 2
	}
	switch args[0] {
	case "-h", "--help", "help":
		printCatalogUsage(stdout)
		return 0
	case "sync":
		return runSync(ctx, args[1:], stdin, stdout, stderr, getenv)
	default:
		_, _ = fmt.Fprintf(stderr, "janusly catalog: unknown subcommand %q\n", args[0])
		printCatalogUsage(stderr)
		return 2
	}
}

func runSync(ctx context.Context, args []string, stdin io.Reader, stdout, stderr io.Writer, getenv func(string) string) int {
	var (
		filePath       string
		typeSlug       string
		baseURL        string
		token          string
		tokenFile      string
		orgID          string
		userID         string
		source         string
		prune          bool
		reassignSource bool
		dryRun         bool
		jsonOut        bool
		timeout        time.Duration
	)
	fs := flag.NewFlagSet("janusly catalog sync", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	fs.StringVar(&filePath, "file", "", "path to YAML or JSON manifest ('-' for stdin)")
	fs.StringVar(&filePath, "f", "", "shorthand for --file")
	fs.StringVar(&typeSlug, "type", "", "catalog type slug override (single-type manifests only)")
	fs.StringVar(&baseURL, "url", "", "Janusly base URL (default: JANUSLY_URL)")
	fs.StringVar(&token, "token", "", "bearer token (default: JANUSLY_TOKEN)")
	fs.StringVar(&tokenFile, "token-file", "", "file containing bearer token (default: JANUSLY_TOKEN_FILE)")
	fs.StringVar(&orgID, "org", "", "organization scope header x-org-id (default: JANUSLY_ORG_ID)")
	fs.StringVar(&userID, "user", "", "user scope header x-user-id (default: JANUSLY_USER_ID)")
	fs.StringVar(&source, "source", "", "default provenance label (overrides manifest-level source)")
	fs.BoolVar(&prune, "prune", false, "prune entries owned by this source that are omitted from the manifest, unless the type sets pruneMissing")
	fs.BoolVar(&reassignSource, "reassign-source", false, "take over entries currently owned by another source")
	fs.BoolVar(&dryRun, "dry-run", false, "validate manifest and print planned sync without sending HTTP writes")
	fs.BoolVar(&jsonOut, "json", false, "emit machine-readable JSON summary to stdout")
	fs.DurationVar(&timeout, "timeout", defaultTimeout, "HTTP request timeout")

	if err := fs.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			printSyncUsage(stdout)
			return 0
		}
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
		printSyncUsage(stderr)
		return 2
	}
	if fs.NArg() > 0 {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: unexpected positional arguments: %d (boolean flags take --flag=false)\n", fs.NArg())
		printSyncUsage(stderr)
		return 2
	}

	visited := map[string]bool{}
	fs.Visit(func(f *flag.Flag) { visited[f.Name] = true })

	if strings.TrimSpace(filePath) == "" {
		_, _ = fmt.Fprintln(stderr, "janusly catalog sync: -f/--file is required")
		return 2
	}
	// A blank value usually means an unset CI variable; ignoring it would sync,
	// and prune, under a default source or organization.
	for _, name := range []string{"type", "source", "org", "user"} {
		if visited[name] && strings.TrimSpace(fs.Lookup(name).Value.String()) == "" {
			_, _ = fmt.Fprintf(stderr, "janusly catalog sync: --%s must not be empty\n", name)
			return 2
		}
	}
	if timeout <= 0 {
		_, _ = fmt.Fprintln(stderr, "janusly catalog sync: --timeout must be positive")
		return 2
	}
	if visited["token"] && visited["token-file"] {
		_, _ = fmt.Fprintln(stderr, "janusly catalog sync: --token and --token-file are mutually exclusive")
		return 2
	}

	raw, err := readManifest(filePath, stdin)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
		return 1
	}

	planOpts := PlanOptions{
		TypeOverride:   typeSlug,
		SourceOverride: source,
	}
	if visited["prune"] {
		planOpts.PruneDefault = &prune
	}
	if visited["reassign-source"] {
		planOpts.ReassignOverride = &reassignSource
	}

	plans, err := BuildPlan(raw, planOpts)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
		return 1
	}

	if !visited["url"] {
		baseURL = getenv("JANUSLY_URL")
	}
	if !visited["org"] {
		orgID = getenv("JANUSLY_ORG_ID")
	}
	if !visited["user"] {
		userID = getenv("JANUSLY_USER_ID")
	}
	if strings.TrimSpace(orgID) == "" {
		_, _ = fmt.Fprintln(stderr, "janusly catalog sync: warning: no organization set (--org or JANUSLY_ORG_ID); a service token would target \"default\"")
	}

	if dryRun {
		if strings.TrimSpace(baseURL) != "" {
			if _, err := resolveBaseURL(baseURL); err != nil {
				_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
				return 1
			}
		}
		out := dryRunOutput(plans)
		if err := writeOutput(stdout, out, jsonOut); err != nil {
			_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
			return 1
		}
		return 0
	}

	resolvedToken, err := resolveToken(visited["token"], token, visited["token-file"], tokenFile, getenv)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
		return 1
	}

	// Signals are captured only here, so Ctrl-C still stops a blocked manifest read.
	ctx, stop := signal.NotifyContext(ctx, syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	out, err := ExecutePlan(ctx, ClientConfig{
		BaseURL: baseURL,
		Token:   resolvedToken,
		OrgID:   orgID,
		UserID:  userID,
		Timeout: timeout,
	}, plans)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %s\n", scrubSecret(err.Error(), resolvedToken))
		if out.Partial {
			_ = writeOutput(stdout, out, jsonOut)
		}
		return 1
	}
	if err := writeOutput(stdout, out, jsonOut); err != nil {
		_, _ = fmt.Fprintf(stderr, "janusly catalog sync: %v\n", err)
		return 1
	}
	return 0
}

func readManifest(path string, stdin io.Reader) ([]byte, error) {
	if path == "-" {
		if stdin == nil {
			return nil, errors.New("stdin is not available")
		}
		return readBounded(stdin, maxManifestBytes, "manifest")
	}
	f, err := os.Open(path)
	if err != nil {
		return nil, fmt.Errorf("read manifest %q: %w", path, err)
	}
	defer func() { _ = f.Close() }()
	return readBounded(f, maxManifestBytes, "manifest")
}

func readBounded(r io.Reader, limit int64, label string) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(r, limit+1))
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", label, err)
	}
	if int64(len(data)) > limit {
		return nil, fmt.Errorf("%s exceeds maximum size of %d bytes", label, limit)
	}
	return data, nil
}

func resolveToken(tokenSet bool, tokenFlag string, tokenFileSet bool, tokenFileFlag string, getenv func(string) string) (string, error) {
	switch {
	case tokenFileSet:
		return readTokenFile(tokenFileFlag)
	case tokenSet:
		t := strings.TrimSpace(tokenFlag)
		if t == "" {
			return "", errors.New("--token must not be empty")
		}
		return t, nil
	case strings.TrimSpace(getenv("JANUSLY_TOKEN_FILE")) != "":
		return readTokenFile(strings.TrimSpace(getenv("JANUSLY_TOKEN_FILE")))
	case strings.TrimSpace(getenv("JANUSLY_TOKEN")) != "":
		return strings.TrimSpace(getenv("JANUSLY_TOKEN")), nil
	default:
		return "", errors.New("authentication token is required (set --token-file, --token, JANUSLY_TOKEN_FILE, or JANUSLY_TOKEN)")
	}
}

func readTokenFile(path string) (string, error) {
	if strings.TrimSpace(path) == "" {
		return "", errors.New("token file path must not be empty")
	}
	f, err := os.Open(path)
	if err != nil {
		return "", fmt.Errorf("read token file: %w", err)
	}
	defer func() { _ = f.Close() }()
	raw, err := readBounded(f, maxTokenFileBytes, "token file")
	if err != nil {
		return "", err
	}
	token := strings.TrimSpace(string(raw))
	if token == "" {
		return "", errors.New("token file is empty")
	}
	return token, nil
}

func dryRunOutput(plans []TypePlan) SyncOutput {
	results := make([]TypeResult, 0, len(plans))
	for _, plan := range plans {
		var pruned *int
		if !plan.PruneMissing {
			pruned = new(int)
		}
		results = append(results, TypeResult{
			Slug:           plan.Slug,
			Source:         plan.Source,
			TypeUpserted:   plan.UpsertType,
			Upserted:       len(plan.Entries),
			PruneMissing:   plan.PruneMissing,
			Pruned:         pruned,
			ReassignSource: plan.ReassignSource,
			Links:          plan.PlannedLinks,
			RedactedFields: plan.RedactedFields,
			DryRun:         true,
		})
	}
	return SyncOutput{DryRun: true, Types: results}
}

func writeOutput(w io.Writer, out SyncOutput, jsonOut bool) error {
	if jsonOut {
		enc := json.NewEncoder(w)
		enc.SetIndent("", "  ")
		return enc.Encode(out)
	}
	for _, item := range out.Types {
		prefix := ""
		if item.DryRun {
			prefix = "[dry-run] "
		}
		pruned := "unknown"
		if item.Pruned != nil {
			pruned = strconv.Itoa(*item.Pruned)
		}
		line := fmt.Sprintf("%s%s: upserted=%d pruned=%s links=%d redacted=%d",
			prefix, item.Slug, item.Upserted, pruned, item.Links, item.RedactedFields)
		if item.DryRun && item.ReassignSource {
			line += " reassigned=unknown"
		}
		if item.Reassigned > 0 {
			line += fmt.Sprintf(" reassigned=%d", item.Reassigned)
		}
		if item.PrunedInboundLinks > 0 {
			line += fmt.Sprintf(" pruned_inbound_links=%d", item.PrunedInboundLinks)
		}
		if _, err := fmt.Fprintln(w, line); err != nil {
			return err
		}
	}
	return nil
}

func printCatalogUsage(w io.Writer) {
	_, _ = fmt.Fprintln(w, `Usage: janusly catalog <command> [flags]

Commands:
  sync    Declaratively sync catalog types and entries from a YAML or JSON manifest

Run 'janusly catalog <command> --help' for command options.`)
}

func printSyncUsage(w io.Writer) {
	_, _ = fmt.Fprintln(w, `Usage: janusly catalog sync -f <path|-> [flags]

Flags:
  -f, --file <path>          Path to YAML or JSON manifest ('-' for stdin) (required)
      --type <slug>          Catalog type slug override for single-type manifests
      --url <base-url>       Janusly server URL (default: $JANUSLY_URL; HTTPS required except loopback IPs)
      --token <token>        Bearer token (default: $JANUSLY_TOKEN)
      --token-file <path>    File containing bearer token (default: $JANUSLY_TOKEN_FILE)
      --org <org-id>         Organization scope header x-org-id (default: $JANUSLY_ORG_ID)
      --user <user-id>       User scope header x-user-id (default: $JANUSLY_USER_ID)
      --source <label>       Default provenance label (overrides manifest-level source)
      --prune                Prune omitted entries owned by this source; a type's own pruneMissing wins
      --reassign-source      Take over entries currently owned by another source
      --dry-run              Validate manifest locally and print planned sync without HTTP writes
      --json                 Emit machine-readable JSON summary to stdout
      --timeout <duration>   HTTP request timeout (default: 30s)`)
}
