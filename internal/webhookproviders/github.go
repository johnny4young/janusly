package webhookproviders

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"time"
)

type githubProvider struct{}

func (githubProvider) Name() string           { return "github" }
func (githubProvider) CredentialKind() string { return "github_webhook_secret" }

func (githubProvider) Precheck(headers http.Header) error {
	return precheckSHA256Header(headers, "X-Hub-Signature-256")
}

// RoutingEventID hashes the signed body: GitHub signs neither
// X-GitHub-Delivery nor X-GitHub-Event, and a redelivery resends the same body.
func (githubProvider) RoutingEventID(_ http.Header, rawBody []byte) string {
	if len(rawBody) == 0 {
		return ""
	}
	return signedDigestID(string(rawBody))
}

func (githubProvider) Verify(headers http.Header, rawBody []byte, secret string, _ time.Time) error {
	return verifySHA256Header(headers, "X-Hub-Signature-256", rawBody, secret)
}

// githubEventBodyKeys lists the object each event's body must carry, so an
// unsigned X-GitHub-Event cannot relabel a body as another event.
var githubEventBodyKeys = map[string]string{
	"ping":                        "zen",
	"push":                        "ref",
	"pull_request":                "pull_request",
	"pull_request_review":         "review",
	"pull_request_review_comment": "comment",
	"issues":                      "issue",
	"issue_comment":               "comment",
	"release":                     "release",
}

func (githubProvider) IgnoredByDefault(eventType string) bool {
	return strings.EqualFold(strings.TrimSpace(eventType), "ping")
}

func (githubProvider) Parse(headers http.Header, rawBody []byte, now time.Time) (NormalizedEvent, error) {
	deliveryID, present, ok := singleHeader(headers, "X-GitHub-Delivery")
	if !present || !ok || !isSafeToken(deliveryID, 300) {
		return NormalizedEvent{}, fmt.Errorf("%w: missing or invalid X-GitHub-Delivery", ErrInvalidPayload)
	}
	rawEvent, evPresent, evOK := singleHeader(headers, "X-GitHub-Event")
	baseEvent := strings.ToLower(rawEvent)
	if !evPresent || !evOK || !isSafeToken(baseEvent, 100) || strings.Contains(baseEvent, ".") {
		return NormalizedEvent{}, fmt.Errorf("%w: missing or invalid X-GitHub-Event", ErrInvalidPayload)
	}

	var body map[string]any
	if err := json.Unmarshal(rawBody, &body); err != nil || body == nil {
		return NormalizedEvent{}, fmt.Errorf("%w: body must be a JSON object", ErrInvalidPayload)
	}
	if key, known := githubEventBodyKeys[baseEvent]; known && body[key] == nil {
		return NormalizedEvent{}, fmt.Errorf("%w: %s body is missing %q", ErrInvalidPayload, baseEvent, key)
	}
	eventID := signedDigestID(string(rawBody))

	action := ""
	if rawAction, ok := body["action"].(string); ok {
		trimmed := strings.ToLower(strings.TrimSpace(rawAction))
		if trimmed != "" && isSafeToken(trimmed, 64) {
			action = trimmed
		}
	}
	eventType := baseEvent
	if action != "" {
		eventType = baseEvent + "." + action
	}

	receivedAt := now.UTC().Format(time.RFC3339Nano)
	payload := map[string]any{
		"provider":   "github",
		"eventId":    eventID,
		"deliveryId": deliveryID,
		"event":      baseEvent,
		"eventType":  eventType,
		"occurredAt": receivedAt,
		"receivedAt": receivedAt,
	}
	if action != "" {
		payload["action"] = action
	}
	if repo := projectGitHubRepo(asObject(body["repository"])); len(repo) > 0 {
		payload["repository"] = repo
	}
	if sender := projectGitHubUser(asObject(body["sender"])); len(sender) > 0 {
		payload["sender"] = sender
	}
	if pr := projectGitHubIssueOrPR(asObject(body["pull_request"]), true); len(pr) > 0 {
		payload["pullRequest"] = pr
	}
	if issue := projectGitHubIssueOrPR(asObject(body["issue"]), false); len(issue) > 0 {
		payload["issue"] = issue
	}
	if comment := projectGitHubComment(asObject(body["comment"])); len(comment) > 0 {
		payload["comment"] = comment
	}
	if release := projectGitHubRelease(asObject(body["release"])); len(release) > 0 {
		payload["release"] = release
	}
	if baseEvent == "push" {
		if push := projectGitHubPush(body); len(push) > 0 {
			payload["push"] = push
		}
	}

	return NormalizedEvent{
		EventID:    eventID,
		EventType:  eventType,
		OccurredAt: receivedAt,
		Payload:    payload,
	}, nil
}

func asObject(v any) map[string]any {
	m, _ := v.(map[string]any)
	return m
}

func readBoundedString(m map[string]any, key string, maxBytes int) string {
	if m == nil {
		return ""
	}
	s, ok := m[key].(string)
	if !ok {
		return ""
	}
	return truncateUTF8(s, maxBytes)
}

func projectGitHubRepo(repo map[string]any) map[string]any {
	if repo == nil {
		return nil
	}
	out := map[string]any{}
	if v := readBoundedString(repo, "full_name", 256); v != "" {
		out["fullName"] = v
	}
	if v := readBoundedString(repo, "name", 128); v != "" {
		out["name"] = v
	}
	if owner := asObject(repo["owner"]); owner != nil {
		if login := readBoundedString(owner, "login", 128); login != "" {
			out["owner"] = login
		}
	}
	if v := readBoundedString(repo, "default_branch", 128); v != "" {
		out["defaultBranch"] = v
	}
	if v := readBoundedString(repo, "html_url", 512); v != "" {
		out["htmlUrl"] = v
	}
	if priv, ok := repo["private"].(bool); ok {
		out["private"] = priv
	}
	return out
}

func projectGitHubUser(user map[string]any) map[string]any {
	if user == nil {
		return nil
	}
	out := map[string]any{}
	if v := readBoundedString(user, "login", 128); v != "" {
		out["login"] = v
	}
	if v := readBoundedString(user, "type", 64); v != "" {
		out["type"] = v
	}
	return out
}

func projectGitHubIssueOrPR(item map[string]any, isPR bool) map[string]any {
	if item == nil {
		return nil
	}
	out := map[string]any{}
	if id, ok := item["id"].(float64); ok && id > 0 {
		out["id"] = int64(id)
	}
	if n, ok := item["number"].(float64); ok && n > 0 {
		out["number"] = int64(n)
	}
	if v := readBoundedString(item, "title", 500); v != "" {
		out["title"] = v
	}
	if v := readBoundedString(item, "state", 64); v != "" {
		out["state"] = v
	}
	if v := readBoundedString(item, "html_url", 512); v != "" {
		out["htmlUrl"] = v
	}
	if v := readBoundedString(item, "body", 2000); v != "" {
		out["body"] = v
	}
	if u := asObject(item["user"]); u != nil {
		if login := readBoundedString(u, "login", 128); login != "" {
			out["user"] = login
		}
	}
	if rawLabels, ok := item["labels"].([]any); ok && len(rawLabels) > 0 {
		labels := make([]string, 0, min(len(rawLabels), 20))
		for _, raw := range rawLabels {
			if len(labels) >= 20 {
				break
			}
			if name := readBoundedString(asObject(raw), "name", 100); name != "" {
				labels = append(labels, name)
			}
		}
		if len(labels) > 0 {
			out["labels"] = labels
		}
	}
	if isPR {
		if draft, ok := item["draft"].(bool); ok {
			out["draft"] = draft
		}
		if head := asObject(item["head"]); head != nil {
			if ref := readBoundedString(head, "ref", 256); ref != "" {
				out["headRef"] = ref
			}
			if sha := readBoundedString(head, "sha", 64); sha != "" {
				out["headSha"] = sha
			}
		}
		if base := asObject(item["base"]); base != nil {
			if ref := readBoundedString(base, "ref", 256); ref != "" {
				out["baseRef"] = ref
			}
		}
	}
	return out
}

func projectGitHubComment(comment map[string]any) map[string]any {
	if comment == nil {
		return nil
	}
	out := map[string]any{}
	if id, ok := comment["id"].(float64); ok && id > 0 {
		out["id"] = int64(id)
	}
	if v := readBoundedString(comment, "html_url", 512); v != "" {
		out["htmlUrl"] = v
	}
	if v := readBoundedString(comment, "body", 2000); v != "" {
		out["body"] = v
	}
	if u := asObject(comment["user"]); u != nil {
		if login := readBoundedString(u, "login", 128); login != "" {
			out["user"] = login
		}
	}
	return out
}

func projectGitHubRelease(release map[string]any) map[string]any {
	if release == nil {
		return nil
	}
	out := map[string]any{}
	if v := readBoundedString(release, "tag_name", 128); v != "" {
		out["tagName"] = v
	}
	if v := readBoundedString(release, "name", 256); v != "" {
		out["name"] = v
	}
	if v := readBoundedString(release, "html_url", 512); v != "" {
		out["htmlUrl"] = v
	}
	if draft, ok := release["draft"].(bool); ok {
		out["draft"] = draft
	}
	if pre, ok := release["prerelease"].(bool); ok {
		out["prerelease"] = pre
	}
	return out
}

func projectGitHubPush(body map[string]any) map[string]any {
	out := map[string]any{}
	if v := readBoundedString(body, "ref", 256); v != "" {
		out["ref"] = v
	}
	if v := readBoundedString(body, "before", 64); v != "" {
		out["before"] = v
	}
	if v := readBoundedString(body, "after", 64); v != "" {
		out["after"] = v
	}
	if v := readBoundedString(body, "compare", 512); v != "" {
		out["compare"] = v
	}
	if commits, ok := body["commits"].([]any); ok {
		out["commitsCount"] = len(commits)
	}
	if hc := asObject(body["head_commit"]); hc != nil {
		head := map[string]any{}
		if v := readBoundedString(hc, "id", 64); v != "" {
			head["id"] = v
		}
		if v := readBoundedString(hc, "message", 500); v != "" {
			head["message"] = v
		}
		if v := readBoundedString(hc, "url", 512); v != "" {
			head["url"] = v
		}
		if author := asObject(hc["author"]); author != nil {
			if v := readBoundedString(author, "username", 128); v != "" {
				head["author"] = v
			} else if v := readBoundedString(author, "name", 128); v != "" {
				head["author"] = v
			}
		}
		if len(head) > 0 {
			out["headCommit"] = head
		}
	}
	return out
}
