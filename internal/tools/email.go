// email.send delivers transactional mail via Resend, SendGrid, Cloudflare, or
// the local simulator, preferring org vault credentials over env fallbacks.
package tools

import (
	"context"
	"encoding/json"
	"fmt"
	"net/mail"
	"os"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/johnny4young/janusly/internal/orgconfig"
)

// EmailSettings are the tenant-resolved posture knobs (org config
// email.provider / email.from / email.credential / email.cloudflareAccountId
// with env fallbacks — resolved by the engine deps builder).
// CloudflareAccountIDFromEnv marks an operator account id, which a tenant
// vault token never uses.
type EmailSettings struct {
	Provider                   string
	From                       string
	Credential                 string
	CloudflareAccountID        string
	CloudflareAccountIDFromEnv bool
}

const (
	emailSubjectMax    = 998
	emailTextMax       = 200_000
	emailHTMLMax       = 500_000
	emailMetadataMax   = 20
	emailAddressMax    = 320
	emailCredentialMax = 120
)

var emailMetadataKey = regexp.MustCompile(`^[A-Za-z0-9_-]{1,64}$`)

func validEmailMailbox(value string) bool {
	if value == "" || value != strings.TrimSpace(value) || len(value) > emailAddressMax || crlfPattern.MatchString(value) {
		return false
	}
	address, err := mail.ParseAddress(value)
	return err == nil && address.Name == "" && address.Address == value
}

func validateEmailInput(input map[string]any, options InputValidationOptions) error {
	for _, field := range []string{"to", "from"} {
		raw, present := input[field]
		if !present || isDeferredWholeTemplate(raw, options) {
			continue
		}
		if !validEmailMailbox(raw.(string)) {
			return fmt.Errorf("%s must be one valid email address of at most %d bytes", field, emailAddressMax)
		}
	}
	if raw, present := input["credential"]; present && !isDeferredWholeTemplate(raw, options) {
		cred, ok := raw.(string)
		if !ok || cred == "" || cred != strings.TrimSpace(cred) || utf8.RuneCountInString(cred) > emailCredentialMax || crlfPattern.MatchString(cred) {
			return fmt.Errorf("credential must be a trimmed non-empty string of at most %d characters", emailCredentialMax)
		}
	}
	if raw, present := input["subject"]; present && !isDeferredWholeTemplate(raw, options) {
		subject := raw.(string)
		if strings.TrimSpace(subject) == "" || len(subject) > emailSubjectMax || crlfPattern.MatchString(subject) {
			return fmt.Errorf("subject must be non-empty, single-line, and at most %d bytes", emailSubjectMax)
		}
	}

	textRaw, textPresent := input["text"]
	htmlRaw, htmlPresent := input["html"]
	textPotential := textPresent && isDeferredWholeTemplate(textRaw, options)
	htmlPotential := htmlPresent && isDeferredWholeTemplate(htmlRaw, options)
	if textPresent && !textPotential {
		text := textRaw.(string)
		if len(text) > emailTextMax {
			return fmt.Errorf("text exceeds %d bytes", emailTextMax)
		}
		textPotential = strings.TrimSpace(text) != ""
	}
	if htmlPresent && !htmlPotential {
		html := htmlRaw.(string)
		if len(html) > emailHTMLMax {
			return fmt.Errorf("html exceeds %d bytes", emailHTMLMax)
		}
		htmlPotential = strings.TrimSpace(html) != ""
	}
	if !textPotential && !htmlPotential && (options.RequireAll || textPresent || htmlPresent) {
		return fmt.Errorf("text or html is required")
	}

	if raw, present := input["metadata"]; present && !isDeferredWholeTemplate(raw, options) {
		metadata := raw.(map[string]any)
		if len(metadata) > emailMetadataMax {
			return fmt.Errorf("metadata supports at most %d entries", emailMetadataMax)
		}
		for key, rawValue := range metadata {
			value, ok := rawValue.(string)
			if !ok || !emailMetadataKey.MatchString(key) || value == "" || value != strings.TrimSpace(value) ||
				utf8.RuneCountInString(value) > 256 || crlfPattern.MatchString(value) {
				return fmt.Errorf("metadata must use safe 1..64 byte keys and trimmed single-line string values of at most 256 characters")
			}
		}
	}
	return nil
}

func emailTools() []Definition {
	unavailable := func(_ context.Context, _ map[string]any) (map[string]any, error) {
		return map[string]any{"ok": false, "dispatched": false, "provider": "noop", "error": "integration tools require run context"}, nil
	}
	return []Definition{{
		Name:        "email.send",
		Description: "Send a transactional email via the configured mailer (Resend, SendGrid, or Cloudflare Email Service).",
		Required:    []string{"to", "subject"},
		Optional:    []string{"from", "text", "html", "metadata", "credential"},
		Fields: []Field{
			{Name: "to", Type: "string", Required: true},
			{Name: "subject", Type: "string", Required: true},
			{Name: "from", Type: "string"},
			{Name: "text", Type: "string"},
			{Name: "html", Type: "string"},
			{Name: "metadata", Type: "object"},
			{Name: "credential", Type: "string"},
		},
		InputExample: map[string]any{"to": "user@example.com", "subject": "Hello", "text": "Body of the email."},
		Validate:     validateEmailInput,
		WriteSide:    true,
		Execute:      unavailable,
	}}
}

// simulatorEndpoint mirrors the contract's explicit local-stack gate.
func simulatorEndpoint(path string) string {
	if !localIntegrationSimulatorEnabled() {
		return ""
	}
	base := strings.TrimSuffix(os.Getenv("JANUSLY_LOCAL_INTEGRATION_SIMULATOR_URL"), "/")
	if base == "" {
		return ""
	}
	return base + path
}

func requestedMailerProvider(override string) string {
	requested := strings.ToLower(strings.TrimSpace(override))
	if requested == "" {
		requested = strings.ToLower(strings.TrimSpace(os.Getenv("JANUSLY_MAILER_PROVIDER")))
	}
	return requested
}

func emailEnvelope(ok bool, provider, messageID, errMessage string) map[string]any {
	envelope := map[string]any{"ok": ok, "provider": provider}
	if messageID != "" {
		envelope["providerMessageId"] = messageID
	}
	if errMessage != "" {
		envelope["error"] = errMessage
	}
	return envelope
}

func emailPreDispatchError(provider, errMessage string) map[string]any {
	envelope := emailEnvelope(false, provider, "", errMessage)
	envelope["dispatched"] = false
	return envelope
}

// emailMessage is a validated email.send input: bounded subject and bodies,
// at most 20 short metadata entries, optional vault credential name, and the
// resolved sender.
type emailMessage struct {
	to, from, subject, text, html, credential string
	metadata                                  map[string]string
}

// parseEmailMessage validates the tool input; a non-empty second value is
// the noop-envelope error message.
func parseEmailMessage(input map[string]any) (emailMessage, string) {
	msg := emailMessage{metadata: map[string]string{}}
	msg.to, _ = input["to"].(string)
	msg.subject, _ = input["subject"].(string)
	msg.text, _ = input["text"].(string)
	msg.html, _ = input["html"].(string)
	msg.from, _ = input["from"].(string)
	if rawCred, present := input["credential"]; present {
		cred, ok := rawCred.(string)
		if !ok || strings.TrimSpace(cred) == "" || utf8.RuneCountInString(strings.TrimSpace(cred)) > emailCredentialMax || crlfPattern.MatchString(cred) {
			return msg, "email.send credential name is invalid"
		}
		msg.credential = strings.TrimSpace(cred)
	}
	if msg.to == "" || msg.subject == "" || len(msg.subject) > emailSubjectMax {
		return msg, "email.send requires to and subject (subject ≤998 chars)"
	}
	if msg.text == "" && msg.html == "" {
		return msg, "email.send requires `text` or `html` (or both)."
	}
	if len(msg.text) > emailTextMax || len(msg.html) > emailHTMLMax {
		return msg, "email.send body exceeds the size cap"
	}
	if rawMetadata, ok := input["metadata"].(map[string]any); ok {
		if len(rawMetadata) > emailMetadataMax {
			return msg, "email.send metadata supports at most 20 entries"
		}
		for key, value := range rawMetadata {
			text, ok := value.(string)
			if !ok || key == "" || len(key) > 64 || len(text) > 256 {
				return msg, "email.send metadata entries must be short strings"
			}
			msg.metadata[key] = text
		}
	}
	return msg, ""
}

// emailRequest is one provider's wire shape for a message plus how it
// validates the provider response and extracts a message id.
type emailRequest struct {
	label   string
	url     string
	headers map[string]string
	payload map[string]any
	parse   func(body string) (messageID string, errMessage string)
}

func jsonMessageIDParser(label string) func(string) (string, string) {
	return func(body string) (string, string) {
		var parsed struct {
			ID string `json:"id"`
		}
		_ = json.Unmarshal([]byte(body), &parsed)
		if parsed.ID == "" {
			return "", label + " response missing message id"
		}
		return parsed.ID, ""
	}
}

func parseCloudflareEmailResponse(body string) (string, string) {
	var parsed struct {
		Success bool `json:"success"`
		Errors  []struct {
			Message string `json:"message"`
		} `json:"errors"`
		Result struct {
			Delivered        []string `json:"delivered"`
			PermanentBounces []string `json:"permanent_bounces"`
			Queued           []string `json:"queued"`
		} `json:"result"`
	}
	if err := json.Unmarshal([]byte(body), &parsed); err != nil {
		return "", "Cloudflare Email Service returned invalid JSON"
	}
	if !parsed.Success {
		if len(parsed.Errors) > 0 && strings.TrimSpace(parsed.Errors[0].Message) != "" {
			return "", "Cloudflare Email Service error: " + parsed.Errors[0].Message
		}
		return "", "Cloudflare Email Service rejected the message"
	}
	if len(parsed.Result.PermanentBounces) > 0 {
		return "", fmt.Sprintf("Cloudflare Email Service reported permanent bounce for %d recipient(s)", len(parsed.Result.PermanentBounces))
	}
	if len(parsed.Result.Delivered) == 0 && len(parsed.Result.Queued) == 0 {
		return "", "Cloudflare Email Service accepted neither delivered nor queued recipients"
	}
	return fmt.Sprintf("cloudflare-%d", time.Now().UnixMilli()), ""
}

func bearerTokenHeaders(token string) map[string]string {
	return map[string]string{
		"Authorization": "Bearer " + token,
		"Content-Type":  "application/json",
	}
}

// emailProvider describes one mailer: the vault credential kind and env key
// its API token comes from (none for the simulator), and its wire request.
type emailProvider struct {
	credentialKind string
	envKey         string
	build          func(msg emailMessage, secret, accountID string) (emailRequest, string)
}

var emailProviders = map[string]emailProvider{
	"resend":     {credentialKind: "resend_api_key", envKey: "RESEND_API_KEY", build: buildResendRequest},
	"sendgrid":   {credentialKind: "sendgrid_api_key", envKey: "SENDGRID_API_KEY", build: buildSendGridRequest},
	"cloudflare": {credentialKind: "cloudflare_email_token", envKey: "JANUSLY_CLOUDFLARE_EMAIL_API_TOKEN", build: buildCloudflareRequest},
	"simulator":  {build: buildSimulatorRequest},
}

// emailDefaultFrom is Resend's shared test sender; other providers only send
// from a verified domain, so they need an explicit email.from.
const emailDefaultFrom = "onboarding@resend.dev"

const mailerNotConfigured = "Mailer not configured. Set email.provider (resend|sendgrid|cloudflare) and configure a vault credential (email.credential) or matching API key."

const cloudflareAccountIDRequired = "Cloudflare Email Service requires a valid 32-character hexadecimal account id (email.cloudflareAccountId)"

func buildResendRequest(msg emailMessage, secret, _ string) (emailRequest, string) {
	payload := map[string]any{"from": msg.from, "to": []string{msg.to}, "subject": msg.subject}
	addEmailBodies(payload, msg)
	if len(msg.metadata) > 0 {
		tags := make([]map[string]string, 0, len(msg.metadata))
		for name, value := range msg.metadata {
			tags = append(tags, map[string]string{"name": name, "value": value})
		}
		payload["tags"] = tags
	}
	return emailRequest{
		label:   "Resend",
		url:     "https://api.resend.com/emails",
		headers: bearerTokenHeaders(secret),
		payload: payload,
		parse:   jsonMessageIDParser("Resend"),
	}, ""
}

func buildSendGridRequest(msg emailMessage, secret, _ string) (emailRequest, string) {
	content := []map[string]string{}
	if msg.text != "" {
		content = append(content, map[string]string{"type": "text/plain", "value": msg.text})
	}
	if msg.html != "" {
		content = append(content, map[string]string{"type": "text/html", "value": msg.html})
	}
	payload := map[string]any{
		"personalizations": []map[string]any{{"to": []map[string]string{{"email": msg.to}}}},
		"from":             map[string]string{"email": msg.from},
		"subject":          msg.subject,
		"content":          content,
	}
	if len(msg.metadata) > 0 {
		payload["custom_args"] = msg.metadata
	}
	return emailRequest{
		label:   "SendGrid",
		url:     "https://api.sendgrid.com/v3/mail/send",
		headers: bearerTokenHeaders(secret),
		payload: payload,
	}, ""
}

func buildCloudflareRequest(msg emailMessage, secret, accountID string) (emailRequest, string) {
	if !orgconfig.ValidCloudflareAccountID(accountID) {
		return emailRequest{}, cloudflareAccountIDRequired
	}
	return emailRequest{
		label:   "Cloudflare Email Service",
		url:     "https://api.cloudflare.com/client/v4/accounts/" + accountID + "/email/sending/send",
		headers: bearerTokenHeaders(secret),
		payload: plainEmailPayload(msg),
		parse:   parseCloudflareEmailResponse,
	}, ""
}

func buildSimulatorRequest(msg emailMessage, _, _ string) (emailRequest, string) {
	return emailRequest{
		label:   "Simulator",
		url:     simulatorEndpoint("/email/send"),
		headers: map[string]string{"content-type": "application/json"},
		payload: plainEmailPayload(msg),
		parse:   jsonMessageIDParser("Simulator"),
	}, ""
}

func plainEmailPayload(msg emailMessage) map[string]any {
	payload := map[string]any{"to": msg.to, "from": msg.from, "subject": msg.subject}
	addEmailBodies(payload, msg)
	return payload
}

func addEmailBodies(payload map[string]any, msg emailMessage) {
	if msg.text != "" {
		payload["text"] = msg.text
	}
	if msg.html != "" {
		payload["html"] = msg.html
	}
}

// resolveEmailProvider maps the requested provider to a registered one; an
// unknown name, or the simulator without its local-stack gate, is noop.
func resolveEmailProvider(requested string) string {
	if _, ok := emailProviders[requested]; !ok {
		return "noop"
	}
	if requested == "simulator" && simulatorEndpoint("/email/send") == "" {
		return "noop"
	}
	return requested
}

// cloudflareAccountID pairs a tenant vault token only with the tenant's own
// account id; the operator's env account id serves the operator's env token.
func cloudflareAccountID(settings EmailSettings, vaultCredential bool) string {
	if vaultCredential && settings.CloudflareAccountIDFromEnv {
		return ""
	}
	return strings.TrimSpace(settings.CloudflareAccountID)
}

// executeEmailSend runs the email.send tool through the chokepoint deps.
// NEVER throws — every failure mode answers {ok:false, provider, error}.
func executeEmailSend(ctx context.Context, input map[string]any, deps *IntegrationDeps) map[string]any {
	start := time.Now()
	msg, errMessage := parseEmailMessage(input)
	if errMessage != "" {
		return emailPreDispatchError("noop", errMessage)
	}

	settings := EmailSettings{}
	if deps != nil && deps.Email != nil {
		settings = deps.Email()
	}
	provider := resolveEmailProvider(requestedMailerProvider(settings.Provider))
	if msg.from == "" {
		msg.from = settings.From
	}
	if msg.from == "" {
		msg.from = os.Getenv("JANUSLY_MAILER_FROM")
	}
	if msg.from == "" {
		if provider == "sendgrid" || provider == "cloudflare" {
			return emailPreDispatchError(provider, "email.from is required for "+provider+" and must use a verified sender domain")
		}
		msg.from = emailDefaultFrom
	}
	if !validEmailMailbox(msg.from) {
		return emailPreDispatchError("noop", "configured mailer from address is invalid")
	}
	latency := func() int { return int(time.Since(start).Milliseconds()) }
	fail := func(provider, errMessage string) map[string]any {
		if deps != nil && deps.Record != nil {
			deps.Record("email.send", provider, false, 0, errMessage, latency())
		}
		return emailEnvelope(false, provider, "", errMessage)
	}
	failPreDispatch := func(provider, errMessage string) map[string]any {
		if deps != nil && deps.Record != nil {
			deps.Record("email.send", provider, false, 0, errMessage, latency())
		}
		return emailPreDispatchError(provider, errMessage)
	}

	if deps == nil || deps.Post == nil {
		return emailPreDispatchError("noop", "integration tools require run context")
	}

	spec, ok := emailProviders[provider]
	if !ok {
		return failPreDispatch("noop", mailerNotConfigured)
	}
	credentialName := msg.credential
	if credentialName == "" {
		credentialName = strings.TrimSpace(settings.Credential)
	}
	useVault := spec.credentialKind != "" && credentialName != ""

	// Provider prerequisites are checked before charging rate-limit or gate quota.
	accountID := ""
	if provider == "cloudflare" {
		accountID = cloudflareAccountID(settings, useVault)
		if !orgconfig.ValidCloudflareAccountID(accountID) {
			return failPreDispatch(provider, cloudflareAccountIDRequired)
		}
	}
	var secret string
	switch {
	case useVault:
		if deps.Gate == nil {
			return emailPreDispatchError(provider, "integration tools require run context")
		}
	case spec.envKey != "":
		secret = strings.TrimSpace(os.Getenv(spec.envKey))
		if secret == "" {
			return failPreDispatch("noop", mailerNotConfigured)
		}
		if crlfPattern.MatchString(secret) {
			return failPreDispatch(provider, "configured mailer API key is invalid")
		}
	}

	rateLimit := 100
	if deps.RateLimitPerMin != nil {
		rateLimit = deps.RateLimitPerMin("email", 100)
	}
	// The org-wide email.send bucket applies on every path; the Gate adds the
	// per-credential one.
	if deps.RateLimit != nil {
		if errMessage := deps.RateLimit(ctx, "email.send", rateLimit); errMessage != "" {
			return failPreDispatch(provider, errMessage)
		}
	}
	if useVault {
		resolved, gateErr := deps.Gate(ctx, "email.send", spec.credentialKind, credentialName, rateLimit)
		if gateErr != "" {
			return failPreDispatch(provider, gateErr)
		}
		secret = strings.TrimSpace(resolved)
		if secret == "" || crlfPattern.MatchString(secret) {
			return failPreDispatch(provider, "configured mailer credential value is invalid")
		}
	}

	request, reqErr := spec.build(msg, secret, accountID)
	if reqErr != "" {
		return failPreDispatch(provider, reqErr)
	}
	if request.url == "" {
		return failPreDispatch("noop", mailerNotConfigured)
	}

	serialized, err := json.Marshal(request.payload)
	if err != nil {
		return failPreDispatch(provider, "payload serialization failed")
	}
	statusCode, body, errMessage := deps.Post(ctx, request.url, request.headers, serialized)
	if errMessage != "" {
		return fail(provider, errMessage)
	}
	if statusCode < 200 || statusCode >= 300 {
		envelope := fail(provider, fmt.Sprintf("%s returned HTTP %d: %s", request.label, statusCode, truncateBody(body)))
		envelope["statusCode"] = statusCode
		return envelope
	}
	messageID := fmt.Sprintf("%s-%d", provider, time.Now().UnixMilli())
	if request.parse != nil {
		parsedID, parseErr := request.parse(body)
		if parseErr != "" {
			return fail(provider, parseErr)
		}
		messageID = parsedID
	}
	if deps.Record != nil {
		deps.Record("email.send", provider, true, 0, "", latency())
	}
	return emailEnvelope(true, provider, messageID, "")
}
