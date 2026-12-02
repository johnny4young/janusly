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
	githubTextPreviewRunes = 4096
	githubMaxNumber        = 1_000_000_000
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
	for _, field := range []string{"owner", "repo"} {
		if err := validateTrimmedIdentifier(input, field, githubOwnerRepoMaxRunes, options); err != nil {
			return err
		}
		if raw, present := input[field]; present && !isDeferredWholeTemplate(raw, options) {
			value, _ := raw.(string)
			if !githubPathSegment.MatchString(value) || value == "." || value == ".." {
				return fmt.Errorf("%s must be a safe GitHub repository path segment", field)
			}
		}
	}
	return nil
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
	if err := validateGitHubPositiveIntField(input, "perPage", 100, options); err != nil {
		return err
	}
	return validateGitHubPositiveIntField(input, "page", 1000, options)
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
			if err := validateStringList(input, "labels", 50, githubListEntryMaxRunes, options); err != nil {
				return err
			}
		}
	}
	if err := validateGitHubRFC3339Field(input, "since", options); err != nil {
		return err
	}
	if err := validateGitHubPositiveIntField(input, "perPage", 100, options); err != nil {
		return err
	}
	return validateGitHubPositiveIntField(input, "page", 1000, options)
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
	if err := validateGitHubPositiveIntField(input, "perPage", 100, options); err != nil {
		return err
	}
	return validateGitHubPositiveIntField(input, "page", 1000, options)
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
		if !ok || strings.TrimSpace(body) == "" || len(body) > githubBodyMaxBytes {
			return fmt.Errorf("body must be a non-empty string of at most %d bytes", githubBodyMaxBytes)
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
	if err := validateStringList(input, "labels", 50, githubListEntryMaxRunes, options); err != nil {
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

func githubFailureMessage(statusCode int, transportError string) string {
	if transportError != "" {
		return "network error calling github"
	}
	return fmt.Sprintf("github responded %d", statusCode)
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
	if strings.TrimSpace(credential) == "" || !githubPathSegment.MatchString(owner) || owner == "." || owner == ".." ||
		!githubPathSegment.MatchString(repo) || repo == "." || repo == ".." {
		return envelopeError(name+" requires valid credential, owner, and repo", 0)
	}
	call := providerCall{
		tool:             name,
		credentialKind:   "github_token",
		credential:       credential,
		rateLimitFamily:  "github",
		rateLimitDefault: 60,
		responseMaxBytes: githubResponseMaxBytes,
		failure:          githubFailureMessage,
	}

	switch name {
	case "github.list_pull_requests":
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			query := url.Values{}
			state := "open"
			if raw, ok := input["state"].(string); ok && raw != "" {
				state = raw
			}
			query.Set("state", state)
			perPage := int64(30)
			if raw, ok := input["perPage"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 100); valid {
					perPage = n
				}
			}
			query.Set("per_page", strconv.FormatInt(perPage, 10))
			if raw, ok := input["page"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 1000); valid {
					query.Set("page", strconv.FormatInt(n, 10))
				}
			}
			if base, ok := input["base"].(string); ok && base != "" {
				query.Set("base", base)
			}
			if head, ok := input["head"].(string); ok && head != "" {
				query.Set("head", head)
			}
			return "GET", githubRepoURL(owner, repo, "/pulls?"+query.Encode()), githubHeaders(secret, false), nil, ""
		}
		call.receipt = parseGitHubPRListReceipt

	case "github.get_pull_request":
		pullNumber, ok := boundedWholeNumber(input["pullNumber"], 1, githubMaxNumber)
		if !ok {
			return envelopeError("github.get_pull_request requires a valid positive pullNumber", 0)
		}
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			return "GET", githubRepoURL(owner, repo, "/pulls/"+strconv.FormatInt(pullNumber, 10)), githubHeaders(secret, false), nil, ""
		}
		call.receipt = parseGitHubPRDetailReceipt

	case "github.list_issues":
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			query := url.Values{}
			state := "open"
			if raw, ok := input["state"].(string); ok && raw != "" {
				state = raw
			}
			query.Set("state", state)
			perPage := int64(30)
			if raw, ok := input["perPage"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 100); valid {
					perPage = n
				}
			}
			query.Set("per_page", strconv.FormatInt(perPage, 10))
			if raw, ok := input["page"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 1000); valid {
					query.Set("page", strconv.FormatInt(n, 10))
				}
			}
			if rawLabels, ok := input["labels"]; ok {
				switch v := rawLabels.(type) {
				case string:
					if strings.TrimSpace(v) != "" {
						query.Set("labels", strings.TrimSpace(v))
					}
				default:
					if items := stringListFromAny(v); len(items) > 0 {
						query.Set("labels", strings.Join(items, ","))
					}
				}
			}
			if since, ok := input["since"].(string); ok && since != "" {
				query.Set("since", since)
			}
			return "GET", githubRepoURL(owner, repo, "/issues?"+query.Encode()), githubHeaders(secret, false), nil, ""
		}
		call.receipt = parseGitHubIssueListReceipt

	case "github.list_commits":
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			query := url.Values{}
			perPage := int64(30)
			if raw, ok := input["perPage"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 100); valid {
					perPage = n
				}
			}
			query.Set("per_page", strconv.FormatInt(perPage, 10))
			if raw, ok := input["page"]; ok {
				if n, valid := boundedWholeNumber(raw, 1, 1000); valid {
					query.Set("page", strconv.FormatInt(n, 10))
				}
			}
			if sha, ok := input["sha"].(string); ok && sha != "" {
				query.Set("sha", sha)
			}
			if since, ok := input["since"].(string); ok && since != "" {
				query.Set("since", since)
			}
			if until, ok := input["until"].(string); ok && until != "" {
				query.Set("until", until)
			}
			return "GET", githubRepoURL(owner, repo, "/commits?"+query.Encode()), githubHeaders(secret, false), nil, ""
		}
		call.receipt = parseGitHubCommitListReceipt

	case "github.create_comment":
		issueNumber, ok := boundedWholeNumber(input["issueNumber"], 1, githubMaxNumber)
		bodyText, bodyOK := input["body"].(string)
		if !ok || !bodyOK || strings.TrimSpace(bodyText) == "" {
			return envelopeError("github.create_comment requires a valid issueNumber and non-empty body", 0)
		}
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			payload, err := json.Marshal(map[string]any{"body": bodyText})
			if err != nil {
				return "", "", nil, nil, "failed to encode comment payload"
			}
			return "POST", githubRepoURL(owner, repo, "/issues/"+strconv.FormatInt(issueNumber, 10)+"/comments"), githubHeaders(secret, true), payload, ""
		}
		call.receipt = parseGitHubCommentReceipt

	case "github.add_labels":
		issueNumber, ok := boundedWholeNumber(input["issueNumber"], 1, githubMaxNumber)
		labels := stringListFromAny(input["labels"])
		if !ok || len(labels) == 0 {
			return envelopeError("github.add_labels requires a valid issueNumber and at least one label", 0)
		}
		call.request = func(secret string) (string, string, map[string]string, []byte, string) {
			payload, err := json.Marshal(map[string]any{"labels": labels})
			if err != nil {
				return "", "", nil, nil, "failed to encode labels payload"
			}
			return "POST", githubRepoURL(owner, repo, "/issues/"+strconv.FormatInt(issueNumber, 10)+"/labels"), githubHeaders(secret, true), payload, ""
		}
		call.receipt = parseGitHubLabelsReceipt

	default:
		return envelopeError("unsupported github tool: "+name, 0)
	}

	return call.execute(ctx, deps)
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

func parseGitHubPRListReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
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
		return nil, "github returned invalid pull request list JSON"
	}
	items := make([]map[string]any, 0, len(raw))
	for _, pr := range raw {
		items = append(items, map[string]any{
			"number": pr.Number, "title": pr.Title, "state": pr.State, "draft": pr.Draft,
			"url": pr.HTMLURL, "author": pr.User.Login, "labels": extractLabelNames(pr.Labels),
			"head": pr.Head.Ref, "base": pr.Base.Ref, "createdAt": pr.CreatedAt, "updatedAt": pr.UpdatedAt,
		})
	}
	return map[string]any{"result": map[string]any{"count": len(items), "items": items}}, ""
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

func parseGitHubIssueListReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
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
		return nil, "github returned invalid issue list JSON"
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
	return map[string]any{"result": map[string]any{"count": len(items), "items": items}}, ""
}

func parseGitHubCommitListReceipt(_ int, body string, _ time.Time) (map[string]any, string) {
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
		return nil, "github returned invalid commit list JSON"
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
	return map[string]any{"result": map[string]any{"count": len(items), "items": items}}, ""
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
