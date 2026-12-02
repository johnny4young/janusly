package httpapi

import (
	"strings"
	"testing"
)

func TestInvitationLifecycleLockKeyNormalizesAndSeparatesFields(t *testing.T) {
	if invitationLifecycleLockKey("org", " ADA@EXAMPLE.COM ") !=
		invitationLifecycleLockKey("org", "ada@example.com") {
		t.Fatal("email normalization must map one invitation lifecycle to one lock")
	}
	if invitationLifecycleLockKey("a:b", "c@example.com") ==
		invitationLifecycleLockKey("a", "b:c@example.com") {
		t.Fatal("length-prefixed organization ids must prevent delimiter collisions")
	}
}

func TestInvitationEmailInputSkipsWithoutMailerOrValidBaseURL(t *testing.T) {
	for name, tc := range map[string]struct{ baseURL, provider string }{
		"noop provider":    {"https://app.example.com", "noop"},
		"empty provider":   {"https://app.example.com", " "},
		"missing base URL": {"", "resend"},
		"bare host":        {"app.example.com", "resend"},
		"relative path":    {"/app", "resend"},
		"non-http scheme":  {"javascript://app.example.com", "resend"},
		"scheme, no host":  {"https://", "resend"},
		"unparseable":      {"https://app.example.com/%zz", "resend"},
	} {
		t.Run(name, func(t *testing.T) {
			if input, ok := invitationEmailInput(tc.baseURL, tc.provider, "Acme", "inv_1", "ada@example.com", "editor"); ok || input != nil {
				t.Fatalf("expected no email, got %+v", input)
			}
		})
	}
}

func TestInvitationEmailInputNamesOrgAndBuildsLink(t *testing.T) {
	input, ok := invitationEmailInput("https://app.example.com/janusly/", "cloudflare", "  Acme\r\nBcc: x@evil.test  ", "inv 1&x", "ada@example.com", "editor")
	if !ok {
		t.Fatal("expected an email")
	}
	subject, _ := input["subject"].(string)
	text, _ := input["text"].(string)
	if subject != "You're invited to Acme Bcc: x@evil.test on Janusly" || strings.ContainsAny(subject, "\r\n") {
		t.Fatalf("subject must be single-line and name the org: %q", subject)
	}
	if !strings.Contains(text, "join the Acme Bcc: x@evil.test organization in Janusly with the editor role") {
		t.Fatalf("body must name the org and role: %q", text)
	}
	if !strings.Contains(text, "https://app.example.com/janusly/?invite=inv+1%26x\n") {
		t.Fatalf("link must keep the base path and escape the id: %q", text)
	}
	if input["to"] != "ada@example.com" {
		t.Fatalf("recipient: %+v", input)
	}

	unnamed, _ := invitationEmailInput("http://localhost:3001", "resend", "", "inv_2", "ada@example.com", "viewer")
	if unnamed["subject"] != "You're invited to Janusly" ||
		!strings.Contains(unnamed["text"].(string), "join an organization in Janusly") ||
		!strings.Contains(unnamed["text"].(string), "http://localhost:3001/?invite=inv_2") {
		t.Fatalf("unnamed org fallback: %+v", unnamed)
	}
}
