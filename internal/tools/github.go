package tools

import (
	"context"
	"encoding/json"
	"fmt"
	"net/url"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	githubResponseMaxBytes = 1 << 20
	// A 100-item pull request page embeds two repository objects per item
	// and runs past 2 MiB on large repositories.
	githubListResponseMaxBytes = 8 << 20
	githubTextPreviewRunes     = 4096
	githubMaxNumber            = 1_000_000_000
	githubDefaultPerPage       = 30
	githubMaxPerPage           = 100
	githubMaxPage              = 1000
	githubBodyMaxRunes         = 65536 // GitHub rejects longer issue and comment bodies
	githubErrorMessageMaxRunes = 200
)

var githubAllowedStates = map[string]bool{"open": true, "closed": true, "all": true}

func githubExtraTools(unavailable func(context.Context, map[string]any) (map[string]any, error)) []Definition {
	return []Definition{
		{
			Name:        "github.list_pull_requests",
			Description: "List pull requests for a GitHub repository using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo"},
			Optional:    []string{"state", "base", "head", "perPage", "page"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "state", Type: "string"},
				{Name: "base", Type: "string"},
				{Name: "head", Type: "string"},
				{Name: "perPage", Type: "number"},
				{Name: "page", Type: "number"},
			},
			InputExample: map[string]any{"credential": "bot-github", "owner": "janusly", "repo": "demo", "state": "open", "perPage": 20},
			Validate:     validateGitHubListPRsInput,
			WriteSide:    false,
			Execute:      unavailable,
		},
		{
			Name:        "github.get_pull_request",
			Description: "Fetch details for a single GitHub pull request using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo", "pullNumber"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "pullNumber", Type: "number", Required: true},
			},
			InputExample: map[string]any{"credential": "bot-github", "owner": "janusly", "repo": "demo", "pullNumber": 42},
			Validate:     validateGitHubGetPRInput,
			WriteSide:    false,
			Execute:      unavailable,
		},
		{
			Name:        "github.list_issues",
			Description: "List issues (excluding pull requests) for a GitHub repository using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo"},
			Optional:    []string{"state", "labels", "since", "perPage", "page"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "state", Type: "string"},
				{Name: "labels", Type: "json", AcceptedTypes: []string{"array", "string"}},
				{Name: "since", Type: "string"},
				{Name: "perPage", Type: "number"},
				{Name: "page", Type: "number"},
			},
			InputExample: map[string]any{"credential": "bot-github", "owner": "janusly", "repo": "demo", "state": "open", "perPage": 20},
			Validate:     validateGitHubListIssuesInput,
			WriteSide:    false,
			Execute:      unavailable,
		},
		{
			Name:        "github.list_commits",
			Description: "List recent commits on a GitHub repository using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo"},
			Optional:    []string{"sha", "since", "until", "perPage", "page"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "sha", Type: "string"},
				{Name: "since", Type: "string"},
				{Name: "until", Type: "string"},
				{Name: "perPage", Type: "number"},
				{Name: "page", Type: "number"},
			},
			InputExample: map[string]any{"credential": "bot-github", "owner": "janusly", "repo": "demo", "perPage": 20},
			Validate:     validateGitHubListCommitsInput,
			WriteSide:    false,
			Execute:      unavailable,
		},
		{
			Name:        "github.create_comment",
			Description: "Post a comment on a GitHub issue or pull request using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo", "issueNumber", "body"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "issueNumber", Type: "number", Required: true},
				{Name: "body", Type: "string", Required: true},
			},
			InputExample: map[string]any{
				"credential": "bot-github", "owner": "janusly", "repo": "demo",
				"issueNumber": 42, "body": "Triage note…",
			},
			Validate:  validateGitHubCreateCommentInput,
			WriteSide: true,
			Execute:   unavailable,
		},
		{
			Name:        "github.add_labels",
			Description: "Add one or more labels to a GitHub issue or pull request using a stored github_token credential.",
			Required:    []string{"credential", "owner", "repo", "issueNumber", "labels"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "owner", Type: "string", Required: true},
				{Name: "repo", Type: "string", Required: true},
				{Name: "issueNumber", Type: "number", Required: true},
				{Name: "labels", Type: "json", AcceptedTypes: []string{"array"}, Required: true},
			},
			InputExample: map[string]any{
				"credential": "bot-github", "owner": "janusly", "repo": "demo",
				"issueNumber": 42, "labels": []string{"triage"},
			},
			Validate:  validateGitHubAddLabelsInput,
			WriteSide: true,
			Execute:   unavailable,
		},
	}
}

func validateGitHubRepoTarget(input map[string]any, options InputValidationOptions) error {
	if err := validateTrimmedIdentifier(input, "credential", 120, options); err != nil {
		return err
	}
	return validateGitHubOwnerRepo(input, options)
}

func validateGitHubOwnerRepo(input map[string]any, options InputValidationOptions) error {
	for _, field := range []string{"owner", "repo"} {
		if err := validateTrimmedIdentifier(input, field, githubOwnerRepoMaxRunes, options); err != nil {
			return err
		}
		if raw, present := input[field]; present && !isDeferredWholeTemplate(raw, options) {
			value, _ := raw.(string)
			if !githubSafeSegment(value) {
				return fmt.Errorf("%s must be a URL-safe GitHub path segment", field)
			}
		}
	}
	return nil
}

func githubSafeSegment(value string) bool {
	return githubPathSegment.MatchString(value) && value != "." && value != ".."
}

func validateGitHubPaging(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubPositiveIntField(input, "perPage", githubMaxPerPage, options); err != nil {
		return err
	}
	return validateGitHubPositiveIntField(input, "page", githubMaxPage, options)
}

// githubPaging resolves the requested page window; inputs are validated
// before execution, so out-of-range values only fall back to defaults.
func githubPaging(input map[string]any) (perPage, page int64) {
	perPage, page = githubDefaultPerPage, 1
	if n, ok := boundedWholeNumber(input["perPage"], 1, githubMaxPerPage); ok {
		perPage = n
	}
	if n, ok := boundedWholeNumber(input["page"], 1, githubMaxPage); ok {
		page = n
	}
	return perPage, page
}

func githubPagingQuery(perPage, page int64) url.Values {
	query := url.Values{}
	query.Set("per_page", strconv.FormatInt(perPage, 10))
	query.Set("page", strconv.FormatInt(page, 10))
	return query
}

func setGitHubQueryString(query url.Values, input map[string]any, field string) {
	if value, ok := input[field].(string); ok && value != "" {
		query.Set(field, value)
	}
}

func validateGitHubPositiveIntField(input map[string]any, field string, maxVal int64, options InputValidationOptions) error {
	raw, present := input[field]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	if _, ok := boundedWholeNumber(raw, 1, maxVal); !ok {
		return fmt.Errorf("%s must be an integer between 1 and %d", field, maxVal)
	}
	return nil
}

func validateGitHubStateField(input map[string]any, options InputValidationOptions) error {
	raw, present := input["state"]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	value, ok := raw.(string)
	if !ok || !githubAllowedStates[value] {
		return fmt.Errorf("state must be one of: open, closed, all")
	}
	return nil
}

func validateGitHubRFC3339Field(input map[string]any, field string, options InputValidationOptions) error {
	raw, present := input[field]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	value, ok := raw.(string)
	if !ok || value == "" || value != strings.TrimSpace(value) || crlfPattern.MatchString(value) {
		return fmt.Errorf("%s must be an RFC3339 timestamp", field)
	}
	if _, err := time.Parse(time.RFC3339, value); err != nil {
		return fmt.Errorf("%s must be an RFC3339 timestamp", field)
	}
	return nil
}

func validateGitHubRefField(input map[string]any, field string, options InputValidationOptions) error {
	raw, present := input[field]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	value, ok := raw.(string)
	if !ok || value == "" || value != strings.TrimSpace(value) || utf8.RuneCountInString(value) > 200 || crlfPattern.MatchString(value) || strings.ContainsAny(value, " \t") {
		return fmt.Errorf("%s must be a trimmed non-empty ref without whitespace", field)
	}
	return nil
}

func validateGitHubListPRsInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	if err := validateGitHubStateField(input, options); err != nil {
		return err
	}
	if err := validateGitHubRefField(input, "base", options); err != nil {
		return err
	}
	if err := validateGitHubRefField(input, "head", options); err != nil {
		return err
	}
	return validateGitHubPaging(input, options)
}

func validateGitHubGetPRInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	return validateGitHubPositiveIntField(input, "pullNumber", githubMaxNumber, options)
}

func validateGitHubListIssuesInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	if err := validateGitHubStateField(input, options); err != nil {
		return err
	}
	if raw, present := input["labels"]; present && !isDeferredWholeTemplate(raw, options) {
		switch value := raw.(type) {
		case string:
			if strings.TrimSpace(value) == "" || utf8.RuneCountInString(value) > 500 || crlfPattern.MatchString(value) {
				return fmt.Errorf("labels must be a non-empty comma-separated string or array of label names")
			}
		default:
			if err := validateGitHubStringList(input, "labels", 50, options); err != nil {
				return err
			}
		}
	}
	if err := validateGitHubRFC3339Field(input, "since", options); err != nil {
		return err
	}
	return validateGitHubPaging(input, options)
}

func validateGitHubListCommitsInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	if err := validateGitHubRefField(input, "sha", options); err != nil {
		return err
	}
	if err := validateGitHubRFC3339Field(input, "since", options); err != nil {
		return err
	}
	if err := validateGitHubRFC3339Field(input, "until", options); err != nil {
		return err
	}
	return validateGitHubPaging(input, options)
}

func validateGitHubCreateCommentInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	if err := validateGitHubPositiveIntField(input, "issueNumber", githubMaxNumber, options); err != nil {
		return err
	}
	if raw, present := input["body"]; present && !isDeferredWholeTemplate(raw, options) {
		body, ok := raw.(string)
		if !ok || strings.TrimSpace(body) == "" || utf8.RuneCountInString(body) > githubBodyMaxRunes {
			return fmt.Errorf("body must be a non-empty string of at most %d characters", githubBodyMaxRunes)
		}
	}
	return nil
}

func validateGitHubAddLabelsInput(input map[string]any, options InputValidationOptions) error {
	if err := validateGitHubRepoTarget(input, options); err != nil {
		return err
	}
	if err := validateGitHubPositiveIntField(input, "issueNumber", githubMaxNumber, options); err != nil {
		return err
	}
	if err := validateGitHubStringList(input, "labels", 50, options); err != nil {
		return err
	}
	if raw, present := input["labels"]; present && !isDeferredWholeTemplate(raw, options) {
		if items, ok := raw.([]any); ok && len(items) == 0 {
			return fmt.Errorf("labels must contain at least one label")
		}
		if items, ok := raw.([]string); ok && len(items) == 0 {
			return fmt.Errorf("labels must contain at least one label")
		}
	}
	return nil
}

func githubHeaders(secret string, hasBody bool) map[string]string {
	headers := map[string]string{
		"accept":               "application/vnd.github+json",
		"authorization":        "Bearer " + secret,
		"user-agent":           "janusly",
		"x-github-api-version": "2022-11-28",
	}
	if hasBody {
		headers["content-type"] = "application/json"
	}
	return headers
}

// githubFailure names a transport error or a bare non-2xx status. An
// oversized body is reported as such so a valid request is not blamed on
// the network.
func githubFailure(maxBytes int) func(int, string) string {
	return func(statusCode int, transportError string) string {
		switch {
		case strings.Contains(transportError, "exceeds maxResponseBytes"):
			return fmt.Sprintf("github response exceeded %d bytes", maxBytes)
		case transportError != "":
			return "network error calling github"
		}
		return fmt.Sprintf("github responded %d", statusCode)
	}
}

// githubRejection surfaces GitHub's own error message, which never echoes
// the request's token.
func githubRejection(statusCode int, body string) string {
	var parsed struct {
		Message string `json:"message"`
	}
	if json.Unmarshal([]byte(body), &parsed) != nil || strings.TrimSpace(parsed.Message) == "" {
		return ""
	}
	return fmt.Sprintf("github responded %d: %s", statusCode, truncateRunes(strings.TrimSpace(parsed.Message), githubErrorMessageMaxRunes))
}

func truncateRunes(text string, limit int) string {
	if utf8.RuneCountInString(text) <= limit {
		return text
	}
	runes := []rune(text)
	return string(runes[:limit]) + "…"
}

func githubRepoURL(owner, repo, suffix string) string {
	return githubAPIBase() + "/repos/" + url.PathEscape(owner) + "/" + url.PathEscape(repo) + suffix
}

func stringListFromAny(raw any) []string {
	switch items := raw.(type) {
	case []string:
		out := make([]string, 0, len(items))
		for _, s := range items {
			if trimmed := strings.TrimSpace(s); trimmed != "" {
				out = append(out, trimmed)
			}
		}
		return out
	case []any:
		out := make([]string, 0, len(items))
		for _, item := range items {
			if s, ok := item.(string); ok {
				if trimmed := strings.TrimSpace(s); trimmed != "" {
					out = append(out, trimmed)
				}
			}
		}
		return out
	default:
		return nil
	}
}

func executeGitHubTool(ctx context.Context, name string, input map[string]any, deps *IntegrationDeps) map[string]any {
	credential, _ := input["credential"].(string)
	owner, _ := input["owner"].(string)
	repo, _ := input["repo"].(string)
	if strings.TrimSpace(credential) == "" || !githubSafeSegment(owner) || !githubSafeSegment(repo) {
		return envelopePreDispatchError(name+" requires valid credential, owner, and repo", 0)
	}
	call := providerCall{
		tool:             name,
		credentialKind:   "github_token",
		credential:       credential,
		rateLimitFamily:  "github",
		rateLimitDefault: 60,
		responseMaxBytes: githubResponseMaxBytes,
		rejected:         githubRejection,
	}
	get := func(suffix string) func(string) (string, string, map[string]string, []byte, string) {
		return func(secret string) (string, string, map[string]string, []byte, string) {
			return "GET", githubRepoURL(owner, repo, suffix), githubHeaders(secret, false), nil, ""
		}
	}
	post := func(suffix string, payload map[string]any) func(string) (string, string, map[string]string, []byte, string) {
		return func(secret string) (string, string, map[string]string, []byte, string) {
			body, err := json.Marshal(payload)
			if err != nil {
				return "", "", nil, nil, "failed to encode " + name + " payload"
			}
			return "POST", githubRepoURL(owner, repo, suffix), githubHeaders(secret, true), body, ""
		}
	}
	perPage, page := githubPaging(input)
	query := githubPagingQuery(perPage, page)

	switch name {
	case "github.list_pull_requests":
		query.Set("state", githubState(input))
		setGitHubQueryString(query, input, "base")
		setGitHubQueryString(query, input, "head")
		call.request = get("/pulls?" + query.Encode())
		call.receipt = githubListReceipt(perPage, page, "pull request", parseGitHubPRItems)
		call.responseMaxBytes = githubListResponseMaxBytes

	case "github.get_pull_request":
		pullNumber, ok := boundedWholeNumber(input["pullNumber"], 1, githubMaxNumber)
		if !ok {
			return envelopePreDispatchError("github.get_pull_request requires a valid positive pullNumber", 0)
		}
		call.request = get("/pulls/" + strconv.FormatInt(pullNumber, 10))
		call.receipt = parseGitHubPRDetailReceipt

	case "github.list_issues":
		query.Set("state", githubState(input))
		switch labels := input["labels"].(type) {
		case string:
			if trimmed := strings.TrimSpace(labels); trimmed != "" {
				query.Set("labels", trimmed)
			}
		default:
			if items := stringListFromAny(labels); len(items) > 0 {
				query.Set("labels", strings.Join(items, ","))
			}
		}
		setGitHubQueryString(query, input, "since")
		call.request = get("/issues?" + query.Encode())
		call.receipt = githubListReceipt(perPage, page, "issue", parseGitHubIssueItems)
		call.responseMaxBytes = githubListResponseMaxBytes

	case "github.list_commits":
		setGitHubQueryString(query, input, "sha")
		setGitHubQueryString(query, input, "since")
		setGitHubQueryString(query, input, "until")
		call.request = get("/commits?" + query.Encode())
		call.receipt = githubListReceipt(perPage, page, "commit", parseGitHubCommitItems)
		call.responseMaxBytes = githubListResponseMaxBytes

	case "github.create_comment":
		issueNumber, ok := boundedWholeNumber(input["issueNumber"], 1, githubMaxNumber)
		bodyText, bodyOK := input["body"].(string)
		if !ok || !bodyOK || strings.TrimSpace(bodyText) == "" {
			return envelopePreDispatchError("github.create_comment requires a valid issueNumber and non-empty body", 0)
		}
		call.request = post("/issues/"+strconv.FormatInt(issueNumber, 10)+"/comments", map[string]any{"body": bodyText})
		call.receipt = parseGitHubCommentReceipt

	case "github.add_labels":
		issueNumber, ok := boundedWholeNumber(input["issueNumber"], 1, githubMaxNumber)
		labels := stringListFromAny(input["labels"])
		if !ok || len(labels) == 0 {
			return envelopePreDispatchError("github.add_labels requires a valid issueNumber and at least one label", 0)
		}
		call.request = post("/issues/"+strconv.FormatInt(issueNumber, 10)+"/labels", map[string]any{"labels": labels})
		call.receipt = parseGitHubLabelsReceipt

	default:
		return envelopePreDispatchError("unsupported github tool: "+name, 0)
	}
	call.failure = githubFailure(call.responseMaxBytes)
	return call.execute(ctx, deps)
}

func githubState(input map[string]any) string {
	if state, ok := input["state"].(string); ok && state != "" {
		return state
	}
	return "open"
}

// githubListReceipt reports the page window with each list. scanned counts
// the raw items GitHub returned, so a page whose items were all filtered out
// still signals hasMore.
func githubListReceipt(perPage, page int64, noun string, project func(string) ([]map[string]any, int, bool)) func(int, string, time.Time) (map[string]any, string) {
	return func(_ int, body string, _ time.Time) (map[string]any, string) {
		items, scanned, ok := project(body)
		if !ok {
			return nil, "github returned invalid " + noun + " list JSON"
		}
		return map[string]any{"result": map[string]any{
			"count": len(items), "items": items, "page": page, "perPage": perPage,
			"scanned": scanned, "hasMore": int64(scanned) == perPage,
		}}, ""
	}
}

type githubUserRef struct {
	Login string `json:"login"`
}

type githubLabelRef struct {
	Name string `json:"name"`
}

func extractLabelNames(labels []githubLabelRef) []string {
	out := make([]string, 0, len(labels))
	for _, label := range labels {
		if label.Name != "" {
			out = append(out, label.Name)
		}
	}
	return out
}

func parseGitHubPRItems(body string) ([]map[string]any, int, bool) {
	var raw []struct {
		Number    int              `json:"number"`
		Title     string           `json:"title"`
		State     string           `json:"state"`
		Draft     bool             `json:"draft"`
		HTMLURL   string           `json:"html_url"`
		User      githubUserRef    `json:"user"`
		Labels    []githubLabelRef `json:"labels"`
		CreatedAt string           `json:"created_at"`
		UpdatedAt string           `json:"updated_at"`
		Head      struct {
			Ref string `json:"ref"`
		} `json:"head"`
		Base struct {
			Ref string `json:"ref"`
		} `json:"base"`
	}
	if err := json.Unmarshal([]byte(body), &raw); err != nil || raw == nil {
		return nil, 0, false
	}
	items := make([]map[string]any, 0, len(raw))
	for _, pr := range raw {
		items = append(items, map[string]any{
			"number": pr.Number, "title": pr.Title, "state": pr.State, "draft": pr.Draft,
			"url": pr.HTMLURL, "author": pr.User.Login, "labels": extractLabelNames(pr.Labels),
			"head": pr.Head.Ref, "base": pr.Base.Ref, "createdAt": pr.CreatedAt, "updatedAt": pr.UpdatedAt,
		})
	}
	return items, len(raw), true
}

func parseGitHubPRDetailReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
	var pr struct {
		Number       int              `json:"number"`
		Title        string           `json:"title"`
		Body         string           `json:"body"`
		State        string           `json:"state"`
		Draft        bool             `json:"draft"`
		Merged       bool             `json:"merged"`
		Mergeable    *bool            `json:"mergeable"`
		HTMLURL      string           `json:"html_url"`
		User         githubUserRef    `json:"user"`
		Labels       []githubLabelRef `json:"labels"`
		Additions    int              `json:"additions"`
		Deletions    int              `json:"deletions"`
		ChangedFiles int              `json:"changed_files"`
		CreatedAt    string           `json:"created_at"`
		UpdatedAt    string           `json:"updated_at"`
		Head         struct {
			Ref string `json:"ref"`
			SHA string `json:"sha"`
		} `json:"head"`
		Base struct {
			Ref string `json:"ref"`
		} `json:"base"`
	}
	if err := json.Unmarshal([]byte(body), &pr); err != nil || pr.Number == 0 {
		return nil, "github returned invalid pull request JSON"
	}
	result := map[string]any{
		"number": pr.Number, "title": pr.Title, "body": truncateRunes(pr.Body, githubTextPreviewRunes),
		"state": pr.State, "draft": pr.Draft, "merged": pr.Merged, "url": pr.HTMLURL,
		"author": pr.User.Login, "labels": extractLabelNames(pr.Labels),
		"additions": pr.Additions, "deletions": pr.Deletions, "changedFiles": pr.ChangedFiles,
		"head": pr.Head.Ref, "headSha": pr.Head.SHA, "base": pr.Base.Ref,
		"createdAt": pr.CreatedAt, "updatedAt": pr.UpdatedAt,
	}
	if pr.Mergeable != nil {
		result["mergeable"] = *pr.Mergeable
	}
	return map[string]any{"result": result}, ""
}

func parseGitHubIssueItems(body string) ([]map[string]any, int, bool) {
	var raw []struct {
		Number      int              `json:"number"`
		Title       string           `json:"title"`
		Body        string           `json:"body"`
		State       string           `json:"state"`
		HTMLURL     string           `json:"html_url"`
		User        githubUserRef    `json:"user"`
		Labels      []githubLabelRef `json:"labels"`
		Comments    int              `json:"comments"`
		CreatedAt   string           `json:"created_at"`
		UpdatedAt   string           `json:"updated_at"`
		PullRequest any              `json:"pull_request"`
	}
	if err := json.Unmarshal([]byte(body), &raw); err != nil || raw == nil {
		return nil, 0, false
	}
	items := make([]map[string]any, 0, len(raw))
	for _, issue := range raw {
		// GitHub's /issues endpoint includes pull requests; filter them out so
		// github.list_issues returns strictly issues.
		if issue.PullRequest != nil {
			continue
		}
		items = append(items, map[string]any{
			"number": issue.Number, "title": issue.Title, "body": truncateRunes(issue.Body, githubTextPreviewRunes),
			"state": issue.State, "url": issue.HTMLURL, "author": issue.User.Login,
			"labels": extractLabelNames(issue.Labels), "comments": issue.Comments,
			"createdAt": issue.CreatedAt, "updatedAt": issue.UpdatedAt,
		})
	}
	return items, len(raw), true
}

func parseGitHubCommitItems(body string) ([]map[string]any, int, bool) {
	var raw []struct {
		SHA     string        `json:"sha"`
		HTMLURL string        `json:"html_url"`
		Author  githubUserRef `json:"author"`
		Commit  struct {
			Message string `json:"message"`
			Author  struct {
				Name string `json:"name"`
				Date string `json:"date"`
			} `json:"author"`
		} `json:"commit"`
	}
	if err := json.Unmarshal([]byte(body), &raw); err != nil || raw == nil {
		return nil, 0, false
	}
	items := make([]map[string]any, 0, len(raw))
	for _, c := range raw {
		author := c.Author.Login
		if author == "" {
			author = c.Commit.Author.Name
		}
		firstLine, _, _ := strings.Cut(c.Commit.Message, "\n")
		firstLine = strings.TrimRight(firstLine, "\r")
		items = append(items, map[string]any{
			"sha": c.SHA, "message": truncateRunes(firstLine, 512), "author": author,
			"date": c.Commit.Author.Date, "url": c.HTMLURL,
		})
	}
	return items, len(raw), true
}

func parseGitHubCommentReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
	var parsed struct {
		ID        int64         `json:"id"`
		HTMLURL   string        `json:"html_url"`
		Body      string        `json:"body"`
		User      githubUserRef `json:"user"`
		CreatedAt string        `json:"created_at"`
	}
	if err := json.Unmarshal([]byte(body), &parsed); err != nil || parsed.ID == 0 {
		return nil, "github returned invalid comment response JSON"
	}
	return map[string]any{"result": map[string]any{
		"id": parsed.ID, "url": parsed.HTMLURL, "author": parsed.User.Login,
		"body": truncateRunes(parsed.Body, githubTextPreviewRunes), "createdAt": parsed.CreatedAt,
	}}, ""
}

func parseGitHubLabelsReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
	var parsed []githubLabelRef
	if err := json.Unmarshal([]byte(body), &parsed); err != nil || parsed == nil {
		return nil, "github returned invalid labels response JSON"
	}
	return map[string]any{"result": map[string]any{"labels": extractLabelNames(parsed)}}, ""
}
