package httpapi

import (
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestCanonicalEvidenceJSONDeterminism(t *testing.T) {
	first := map[string]any{
		"generatedAt": "2026-12-13T18:00:00.000Z",
		"incident": map[string]any{
			"z":         1,
			"a":         "hello <world> & friends",
			"integrity": "nested-value-must-stay",
			"latency":   json.Number("12.50"),
			"ratio":     json.Number("1.0"),
			"negZero":   json.Number("-0"),
			"bigInt":    json.Number("9007199254740993"),
			"comments":  json.RawMessage(` [ { "b": 2 , "a": 1 } ] `),
		},
		"auditTrail":          []map[string]any{{"action": "a", "metadata": map[string]any{"k2": true, "k1": 42}}},
		"auditTrailTotal":     1,
		"auditTrailTruncated": false,
		"integrity":           map[string]any{"algorithm": "sha256", "sha256": "ignored", "hmacSha256": "ignored"},
	}
	second := map[string]any{
		"auditTrailTruncated": false,
		"auditTrailTotal":     1,
		"auditTrail":          []any{map[string]any{"metadata": map[string]any{"k1": json.Number("42"), "k2": true}, "action": "a"}},
		"incident": map[string]any{
			"comments":  []any{map[string]any{"a": 1, "b": 2}},
			"a":         "hello <world> & friends",
			"integrity": "nested-value-must-stay",
			"latency":   12.5,
			"ratio":     1,
			"negZero":   0,
			"bigInt":    json.Number("9007199254740993"),
			"z":         1,
		},
		"generatedAt": "2026-12-13T18:00:00.000Z",
	}

	c1, err := canonicalEvidenceJSON(first)
	if err != nil {
		t.Fatalf("canonical first: %v", err)
	}
	c2, err := canonicalEvidenceJSON(second)
	if err != nil {
		t.Fatalf("canonical second: %v", err)
	}
	if !bytes.Equal(c1, c2) {
		t.Fatalf("canonical JSON mismatch:\n first:  %s\n second: %s", c1, c2)
	}
	if strings.Contains(string(c1), "ignored") {
		t.Fatalf("canonical JSON must omit top-level integrity: %s", c1)
	}
	if !strings.Contains(string(c1), `"integrity":"nested-value-must-stay"`) {
		t.Fatalf("canonical JSON must retain nested integrity fields: %s", c1)
	}
	if !strings.Contains(string(c1), `"bigInt":9007199254740993`) {
		t.Fatalf("canonical JSON must preserve int64 precision > 2^53: %s", c1)
	}
	if strings.Contains(string(c1), `\u003c`) {
		t.Fatalf("canonical JSON should not HTML-escape literals: %s", c1)
	}
}

func TestSealAndVerifyRecoveryEvidence(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "development")
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "evidence-unit-test-secret-0123456789")

	pkg := map[string]any{
		"generatedAt":         "2026-12-13T18:00:00.000Z",
		"incident":            map[string]any{"id": "ri-1", "orgId": "org-a", "status": "open"},
		"deadLetter":          nil,
		"originalRun":         nil,
		"validationRun":       nil,
		"auditTrail":          []map[string]any{{"action": "dlq.created", "metadata": map[string]any{"attempt": 1}}},
		"auditTrailTotal":     1,
		"auditTrailTruncated": false,
	}
	seal, err := sealRecoveryEvidence("org-a", pkg)
	if err != nil {
		t.Fatalf("seal: %v", err)
	}
	if seal.Algorithm != "sha256" || len(seal.SHA256) != 64 || len(seal.HMACSHA256) != 64 {
		t.Fatalf("unexpected seal: %+v", seal)
	}
	pkg["integrity"] = map[string]any{
		"algorithm":  seal.Algorithm,
		"sha256":     seal.SHA256,
		"hmacSha256": seal.HMACSHA256,
	}

	okRes, err := verifyRecoveryEvidence("org-a", pkg)
	if err != nil {
		t.Fatalf("verify valid: %v", err)
	}
	if okRes["valid"] != true || okRes["sha256Match"] != true || okRes["hmacMatch"] != true ||
		okRes["expectedSha256"] != seal.SHA256 || okRes["actualSha256"] != seal.SHA256 {
		t.Fatalf("valid package rejected: %+v", okRes)
	}

	// Cross-org verification must fail HMAC even with matching content hash.
	crossOrg, err := verifyRecoveryEvidence("org-b", pkg)
	if err != nil {
		t.Fatalf("verify cross-org: %v", err)
	}
	if crossOrg["valid"] != false || crossOrg["sha256Match"] != true || crossOrg["hmacMatch"] != false {
		t.Fatalf("cross-org verification must fail HMAC: %+v", crossOrg)
	}

	// Tampering with 1 byte breaks both SHA-256 and HMAC.
	raw, _ := json.Marshal(pkg)
	tamperedRaw := bytes.Replace(raw, []byte(`"status":"open"`), []byte(`"status":"opem"`), 1)
	var tampered map[string]any
	_ = json.Unmarshal(tamperedRaw, &tampered)
	tamperedRes, err := verifyRecoveryEvidence("org-a", tampered)
	if err != nil {
		t.Fatalf("verify tampered: %v", err)
	}
	if tamperedRes["valid"] != false || tamperedRes["sha256Match"] != false || tamperedRes["hmacMatch"] != false {
		t.Fatalf("tampered package must fail both checks: %+v", tamperedRes)
	}

	// Forging sha256 without the server HMAC secret still fails verification.
	tampered["integrity"].(map[string]any)["sha256"] = tamperedRes["actualSha256"]
	forgedRes, err := verifyRecoveryEvidence("org-a", tampered)
	if err != nil {
		t.Fatalf("verify forged sha256: %v", err)
	}
	if forgedRes["valid"] != false || forgedRes["sha256Match"] != true || forgedRes["hmacMatch"] != false {
		t.Fatalf("forged sha256 must still fail HMAC: %+v", forgedRes)
	}

	// Missing integrity fails cleanly.
	delete(tampered, "integrity")
	missingRes, err := verifyRecoveryEvidence("org-a", tampered)
	if err != nil {
		t.Fatalf("verify missing integrity: %v", err)
	}
	if missingRes["valid"] != false || missingRes["sha256Match"] != false || missingRes["hmacMatch"] != false ||
		missingRes["expectedSha256"] != "" || missingRes["actualSha256"] == "" {
		t.Fatalf("missing integrity: %+v", missingRes)
	}

	// Algorithm downgrade fails cleanly.
	pkg["integrity"].(map[string]any)["algorithm"] = "md5"
	badAlg, err := verifyRecoveryEvidence("org-a", pkg)
	if err != nil {
		t.Fatalf("verify bad algorithm: %v", err)
	}
	if badAlg["valid"] != false || badAlg["sha256Match"] != false || badAlg["hmacMatch"] != false {
		t.Fatalf("bad algorithm must fail: %+v", badAlg)
	}

	// Non-object / wrong-typed integrity and oversized expectedSha256 fail safely without echoing arbitrary input.
	for _, bad := range []any{nil, "not-an-object", []any{1}, map[string]any{"algorithm": "sha256", "sha256": strings.Repeat("x", 1024), "hmacSha256": 123}} {
		pkg["integrity"] = bad
		res, err := verifyRecoveryEvidence("org-a", pkg)
		if err != nil || res["valid"] != false || res["expectedSha256"] != "" {
			t.Fatalf("malformed integrity %#v: got %+v err=%v", bad, res, err)
		}
	}

	// Empty orgID and missing production secret fail closed.
	if _, err := sealRecoveryEvidence("", pkg); err == nil {
		t.Fatal("empty orgID must fail sealing")
	}
	if _, err := verifyRecoveryEvidence("", pkg); err == nil {
		t.Fatal("empty orgID must fail verification")
	}
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "")
	if _, err := sealRecoveryEvidence("org-a", pkg); err == nil {
		t.Fatal("production without secret must fail sealing")
	}
	if _, err := verifyRecoveryEvidence("org-a", pkg); err == nil {
		t.Fatal("production without secret must fail verification")
	}
}

func TestRecoveryEvidenceVerificationSurvivesSigningSecretRotation(t *testing.T) {
	t.Setenv("JANUSLY_ENV", "production")
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "evidence-secret-alpha-0001")
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "")

	pkg := map[string]any{
		"generatedAt": "2026-12-21T18:00:00.000Z",
		"incident":    map[string]any{"id": "inc-rot-1", "orgId": "org-rot", "status": "resolved"},
	}
	seal, err := sealRecoveryEvidence("org-rot", pkg)
	if err != nil {
		t.Fatalf("seal under alpha: %v", err)
	}
	pkg["integrity"] = map[string]any{
		"algorithm":  seal.Algorithm,
		"sha256":     seal.SHA256,
		"hmacSha256": seal.HMACSHA256,
	}

	// Rotate to beta with alpha in PREVIOUS: previously exported evidence stays valid.
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET", "evidence-secret-beta-0002")
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "evidence-secret-alpha-0001")
	res, err := verifyRecoveryEvidence("org-rot", pkg)
	if err != nil {
		t.Fatalf("verify under beta+alpha: %v", err)
	}
	if res["valid"] != true || res["sha256Match"] != true || res["hmacMatch"] != true {
		t.Fatalf("expected valid evidence during rotation, got %+v", res)
	}

	// Retire alpha: SHA-256 still matches, HMAC fails.
	t.Setenv("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "")
	res, err = verifyRecoveryEvidence("org-rot", pkg)
	if err != nil {
		t.Fatalf("verify after retiring alpha: %v", err)
	}
	if res["valid"] != false || res["sha256Match"] != true || res["hmacMatch"] != false {
		t.Fatalf("expected hmacMatch=false after retiring alpha, got %+v", res)
	}
}

func TestVerifyRecoveryEvidenceCoreRejectsBadInputs(t *testing.T) {
	server := &V1Server{}
	rc := v1Request{orgID: "org-1"}

	for name, body := range map[string]string{
		"empty":            "",
		"malformed":        "{not json",
		"trailing":         `{"a":1}{"b":2}`,
		"array":            `[1,2,3]`,
		"null":             `null`,
		"string":           `"hello"`,
		"duplicate_top":    `{"incident":{"status":"forged"},"incident":{"status":"open"}}`,
		"duplicate_nested": `{"incident":{"status":"forged","status":"open"}}`,
	} {
		t.Run(name, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodPost, "/v1/recovery/evidence/verify", strings.NewReader(body))
			res := server.verifyRecoveryEvidenceCore(httptest.NewRecorder(), req, rc)
			if res.status != http.StatusBadRequest || res.code != "recovery_evidence_invalid_body" {
				t.Fatalf("body %q: got %d %s", body, res.status, res.code)
			}
		})
	}

	oversized := `{"pad":"` + strings.Repeat("a", int(recoveryEvidenceVerifyMaxBytes)+32) + `"}`
	req := httptest.NewRequest(http.MethodPost, "/v1/recovery/evidence/verify", strings.NewReader(oversized))
	res := server.verifyRecoveryEvidenceCore(httptest.NewRecorder(), req, rc)
	if res.status != http.StatusRequestEntityTooLarge || res.code != "server_request_failed" {
		t.Fatalf("oversized body: got %d %s", res.status, res.code)
	}
}

func TestScrubEvidenceMetadataRecursive(t *testing.T) {
	if got := scrubEvidenceMetadata(nil); got != nil {
		t.Fatalf("nil metadata must stay nil: %#v", got)
	}
	if got := scrubEvidenceMetadata(json.RawMessage("null")); got != nil {
		t.Fatalf("null JSON metadata must stay nil: %#v", got)
	}
	fakeOpenAI := "sk-" + "proj-" + strings.Repeat("a", 24)
	fakeJWT := "eyJ" + "hbGciOiJIUzI1NiJ9." + "eyJzdWIiOiIxMjM0NTY3ODkwIn0." + "signaturevalue123456"
	fakePAT := "ghp_" + strings.Repeat("A", 28)
	raw, err := json.Marshal(map[string]any{
		"note":          "called with " + fakeOpenAI,
		"password":      "hunter2",
		"apiKey":        "short-opaque-key",
		"webhookSecret": "plain-secret",
		"nested": map[string]any{
			"headers": []string{"Bearer " + fakeJWT},
			"pat":     fakePAT,
			"safe":    "origin-event",
			"count":   42,
		},
	})
	if err != nil {
		t.Fatalf("marshal fixture: %v", err)
	}
	scrubbed := scrubEvidenceMetadata(raw)
	encoded, err := json.Marshal(scrubbed)
	if err != nil {
		t.Fatalf("marshal scrubbed: %v", err)
	}
	text := string(encoded)
	for _, secret := range []string{fakeOpenAI, fakeJWT, fakePAT, "hunter2", "short-opaque-key", "plain-secret"} {
		if strings.Contains(text, secret) {
			t.Fatalf("secret %q survived scrubbing: %s", secret, text)
		}
	}
	if !strings.Contains(text, "[redacted]") || !strings.Contains(text, "origin-event") || !strings.Contains(text, "42") {
		t.Fatalf("expected redacted markers and safe fields: %s", text)
	}
}

func TestScrubEvidenceHidesURLCredentialsAndKeepsCounters(t *testing.T) {
	raw := json.RawMessage(`{
		"callback": "GET https://hooks.example.com/a?api_key=plainvalue1&page=2 failed",
		"signed": "https://cdn.example.com/f?X-Amz-Signature=plainvalue2",
		"proxy": "https://user:plainvalue3@proxy.example.com/x",
		"dsn": "postgres://app:plainvalue4@db/janusly",
		"password": 123456,
		"inputTokens": 1200,
		"tokenRevoked": true,
		"actor": {"serviceTokenSuffix": "9f3a"}
	}`)
	scrubbed := scrubEvidenceMetadata(raw).(map[string]any)
	text, err := json.Marshal(scrubbed)
	if err != nil {
		t.Fatal(err)
	}
	for _, leaked := range []string{"plainvalue", "123456"} {
		if strings.Contains(string(text), leaked) {
			t.Fatalf("%q survived scrubbing: %s", leaked, text)
		}
	}
	if scrubbed["inputTokens"] != json.Number("1200") || scrubbed["tokenRevoked"] != true ||
		scrubbed["actor"].(map[string]any)["serviceTokenSuffix"] != "9f3a" ||
		!strings.Contains(scrubbed["callback"].(string), "page=2 failed") {
		t.Fatalf("audit facts must stay readable: %s", text)
	}
}

func TestScrubEvidenceTextHidesNamedAndURLCredentials(t *testing.T) {
	const secret = "hunter2"
	for _, text := range []string{
		"dial mongodb://svc:hunter2@db.internal/app",
		"dial mongodb+srv://svc:hun/hunter2@db.internal/app",
		"dial amqp://svc:hunter2@mq.internal",
		"dial sftp://svc:hunter2@files.internal/in",
		"GET https://hunter2@api.example.com/v1",
		"GET https://app.example.com/cb#access_token=hunter2&page=2",
		"GET https://app.example.com/cb#sig=hunter2",
		"GET https://api.example.com/v1?access_key=hunter2",
		"GET https://api.example.com/v1?pwd=hunter2&page=2",
		"GET https://api.example.com/v1?jwt=hunter2",
		"GET https://api.example.com/v1?access_token=Bearer hunter2hunter2hunter2",
		"GET https://proxy.example.com/?to=https%3A%2F%2Fapi%3Ftoken%3Dhunter2",
		"GET https://proxy.example.com/?to=https%3A%2F%2Fapi%3Fsig%3Dhunter2",
		"sent Authorization: Basic hunter2== upstream",
		"sent authorization: hunter2",
		"sent X-Api-Key: hunter2",
		"rejected bearer service_account_token: hunter2",
		"grant_type=authorization_code&code=hunter2",
		"code=hunter2&grant_type=authorization_code",
		"code=hunter2&grant_type=a&code=404&sig=hunter2",
		`{"body":"code=hunter2&grant_type=authorization_code"}`,
		"code%3Dhunter2%26grant_type%3Dauthorization_code",
		"sent Cookie: theme=dark; sid=hunter2; csrf=hunter2",
		"login rejected: password=hunter2",
		"login rejected: Password = hunter2;Server=db",
		"login rejected: password: hunter2",
		"login rejected: password: hunter2 for svc",
		"login rejected: DB_PASSWORD='hunter2 hunter2'",
		`rejected {"token":"hunter2","code":"card_declined"}`,
		`rejected {"password":"a\"hunter2","code":"card_declined"}`,
		`rejected {"body":"{\"client_secret\":\"hunter2\"}"}`,
		`rejected {"password": "hunter2 hunt`,
		"charge failed with sk_live_hunter2hunter2",
		"AccountName=a;AccountKey=hunter2==;EndpointSuffix=core",
	} {
		got := scrubEvidenceText(text)
		if strings.Contains(got, secret) || !strings.Contains(got, "[redacted]") {
			t.Errorf("%q must be redacted: %q", text, got)
		}
		if again := scrubEvidenceText(got); again != got {
			t.Errorf("not stable: %q then %q", got, again)
		}
	}
}

// Every name, separator and value form must hide the whole value, also when a
// signature shortens the text at any place near it.
func TestScrubEvidenceTextHidesEveryNamedValue(t *testing.T) {
	const secret = "hunter2"
	names := []string{
		"password", "DB_PASSWORD", "passwd", "pwd", "passphrase", "client_secret", "secret key", "SECRET_KEY_BASE",
		"token", "refreshToken", "tokenvalue", "token_1", "jwt", "credentials", "x-api-key", "API key", "apiKeys", "AccountKey",
		"access_key", "signing-key", "Authorization", "Proxy-Authorization", "Cookie", "Set-Cookie",
	}
	joins := []string{
		"%s=", "%s = ", "%s: ", "%s:\n  ", "%s:\n", "%s => ", "%s := ", "%s == ", "%s -> ", "%s%%3D", "%s%%253A", "map[%s:",
		`{"%s":`, `{"%s" : `, `"%s"=>`, `{\"%s\":`, `{\\\"%s\\\": `, `{'%s': `, `['%s'] = `, "`%s`: ", "**%s**: ", "%s[0]=",
		`{"name":"%s","value":`, `{\"name\": \"%s\", \"value\": `, `<add key="%s" value=`, "- name: '%s', value: ",
		"<%s>", "&quot;%s&quot;:", "%%22%s%%22%%3A", `\u0022%s\u0022:`, "&%s: ", "user=svc&%s=", "sure?%s: ", "(%s)=(",
	}
	values := []string{
		"%s", "%s for svc", "a b %s", "a, %s", "a; %s", "a\n%s", "p&%s", "a&b %s", "invalid %s", "required. %s", "null, %s", "true %s", "404 %s",
		"[redacted] %s", `"%s"`, `"a %s"`, `"a\"%s"`, `"a\\\"%s"`, `"a\\"%s"`, `"a" "%s"`, `"a", "%s"`, `"a"%s`, `"required" %s`, `"%s`, `"a\n%s"`,
		`\"%s\"`, `\"a\\\"%s\"`, `\"a" %s`, `'%s'`, `'a "%s"'`, `'a'' %s'`, `b'%s'`, "`%s`", "“%s”", `["%s"]`, `["a","%s"]`, `{"value":"%s"}`, "[a %s]", "(%s)",
		"Basic %s", "Basic\n %s", "Bearer %s", "ApiKey %s", "SSWS %s", "GenieKey %s", "Splunk %s", "Bot %s", "Token token=%s",
		`Digest username="a", response="%s"`, "AWS4-HMAC-SHA256 Credential=a/b, Signature=%s", `s="%s"`, "a=b; sid=%s", "|\n%s", "- %s",
	}
	for index, name := range names {
		for _, join := range joins {
			for offset, form := range values {
				// The value forms do not depend on the name, so one name covers them all.
				if index > 0 && offset%len(names) != index {
					continue
				}
				text := "call failed " + fmt.Sprintf(join, name) + fmt.Sprintf(form, secret)
				got := scrubEvidenceText(text)
				if strings.Contains(got, secret) || !strings.Contains(got, "[redacted]") {
					t.Errorf("%q must be redacted: %q", text, got)
				}
				if again := scrubEvidenceText(got); again != got {
					t.Errorf("not stable: %q then %q", got, again)
				}
			}
		}
	}
	// A credential can also be the next item of a list.
	for _, name := range names {
		for _, form := range []string{
			`["%s","%s"]`, `["a","%s", "ApiKey %s","b","c"]`, `[\"%s\",\"%s\"]`, "('%s', '%s')", `["%s","a: %s"]`, "[\"%s\",\n  \"%s\"\n]", `["%s","%s`,
		} {
			text := fmt.Sprintf(form, name, secret)
			got := scrubEvidenceText(text)
			if strings.Contains(got, secret) || !strings.Contains(got, "[redacted]") || scrubEvidenceText(got) != got {
				t.Errorf("%q must be redacted and stable: %q", text, got)
			}
		}
	}
	// Short names count only as a parameter of a URL or a form.
	for _, name := range []string{"code", "key", "sig", "auth", "sid", "signature", "X-Amz-Signature"} {
		for _, form := range []string{
			"https://a.example.com/?%s=%s", "https://a.example.com/#%s=%s", "/cb?page=2&%s=%s&x=1", "a=b&%s=%s", "a=b&%s=%s&c=d",
			"%s=%s&a=b", "body: %s=%s&a=b", `{"body":"%s=%s&a=b"}`, "a=b&amp;%s=%s", `a=b\u0026%s=%s`, "a%%3Db%%26%s%%3D%s", "%s%%3D%s%%26a%%3Db",
			"https://a.example.com/?%s=Bearer %s", "a=b&%s=basic %s", "404=404&%s=404%s", "%s=404%s&a=b",
		} {
			text := fmt.Sprintf(form, name, secret)
			got := scrubEvidenceText(text)
			if strings.Contains(got, secret) || !strings.Contains(got, "[redacted]") || scrubEvidenceText(got) != got {
				t.Errorf("%q must be redacted and stable: %q", text, got)
			}
		}
	}
	if t.Failed() {
		return
	}
	for _, form := range values {
		for pad := 40; pad < 80; pad += 4 {
			text := strings.Repeat("x", pad) + " " + fmt.Sprintf(`{"token":%s,"code":1}`, fmt.Sprintf(form, secret))
			if got := signatureOf(t, map[string]any{"message": text}); strings.Contains(got, secret[:2]) {
				t.Errorf("%q at %d: part of the secret remains in %q", form, pad, got)
			}
		}
	}
}

func TestScrubEvidenceTextKeepsNormalFailuresReadable(t *testing.T) {
	for _, text := range []string{
		"HTTP 401 on http node",
		"token expired",
		"password: required field",
		"password: required.",
		`{"password":"required","token":null,"code":"card_declined"}`,
		`{"token":"","code":"card_declined"}`,
		"invalid token: expired",
		"Invalid token: Unexpected end of input",
		"Authorization: header is missing",
		"TokenExpiredError: jwt expired at noon",
		"AuthorizationError: user 7 cannot publish",
		"Missing secret: GITHUB_TOKEN",
		"Unsupported expression token: nodes.fetch.output",
		"JSON.parse: unexpected token: }",
		`Unexpected token '=', "=a" is not valid JSON`,
		"stop_reason=max_tokens after 4096 tokens: raise max_tokens=8192",
		`{"input_tokens": 12, "max_tokens":8192} over the limit`,
		"the api key was revoked",
		`FATAL: password authentication failed for user "app"`,
		"GET https://api.example.com:8080/@scope/pkg?page=2&email=a@example.com failed",
		"GET https://registry.example.com/@scope/pkg failed",
		"GET https://app.example.com/error?code=404&page=2 failed",
		"HTTP request failed with code=404",
		"exit code=137&signal=9",
		"read failed: code=ECONNRESET",
		"tokenizer: unknown model",
		"duplicate key: orders_pkey",
		`{"error":"invalid_token","code":"card_declined"}`,
		`{"path":["password"],"message":"too short"}`,
		`missing "token", try again`,
		`Post "https://auth.example.com:8443/oauth/token": tls: failed to verify certificate: x509: certificate signed by unknown authority`,
		"dial https://[redacted]@db.example.com: connection refused",
		`Get "https://a.example.com/users/42": HTTP target is private and blocked: intranet.example.com`,
		`Get "https://a.example.com:8443/users/42": HTTP target is private and blocked: fd00:ec2::254`,
		`Get "https://a.example.com/": Pinned HTTP target IP is private and blocked: fe80::1%eth0`,
		`Get "https://a.example.com/token/list": HTTP target is private and blocked: intranet.example.com`,
		`Get "https://a.example.com/users/42": HTTP redirect limit exceeded; last hop https://a.example.com/a -> https://b.example.com/b`,
		`Get "https://a.example.com/users/42": http: server closed idle connection (attempt 3)`,
		`Get "https://a.example.com:8443/oauth/token": http: server closed idle connection`,
		`Get "https://a.example.com:8443/oauth/token": http2: clien`,
		`Get "https://[2001:db8::1]:8443/users/42": http: server closed idle connection`,
		`Post "https://a.example.com/oauth/token": http2: client connection lost`,
		`Post "https://a.example.com/oauth/token": http: server closed idle connection`,
		`Post "https://a.example.com/oauth/token": Pinned HTTP target IP is private and blocked: 10.0.0.1`,
		"required properties 'password', 'username' are missing",
		"missing 3 fields; missing required fields: 'token', 'user.name', and 'region'",
		`body: missing required keyword-only arguments: \"api_key\", \"region\"`,
		`auth must be one of "basic", "api_key", "oauth"`,
		`Unsupported auth type, expected "api_key", "oauth" or "basic": field is empty`,
	} {
		if got := scrubEvidenceText(text); got != text {
			t.Errorf("%q must stay readable: %q", text, got)
		}
	}
	for text, want := range map[string]string{
		`rejected {"token":"abc123","code":"card_declined"}`:                  `rejected {"token":"[redacted]","code":"card_declined"}`,
		`rejected {\"token\":\"abc123\",\"code\":\"declined\"}`:               `rejected {\"token\":\"[redacted]\",\"code\":\"declined\"}`,
		`rejected { token: 'abc123', code: 'declined' }`:                      `rejected { token: '[redacted]', code: 'declined' }`,
		`Post "https://a.example.com/oauth/token": tls: bad password: abc123`: `Post "https://a.example.com/oauth/token": tls: bad password: [redacted]`,
		`Post "https://a.example.com/oauth/token": abc123`:                    `Post "https://a.example.com/oauth/token": [redacted]`,
		`Post "https://a.example.com/password=abc123/token": refused`:         `Post "https://a.example.com/password=[redacted]`,
		// A name inside the value still hides as much as it does alone.
		`{"name":"x-api-key","value":"a token: b","code":"abc123"}`:          `{"name":"x-api-key","value":"[redacted]`,
		`{"name":"Authorization","value":"ApiKey abc123","code":"declined"}`: `{"name":"Authorization","value":"[redacted]","code":"declined"}`,
		"GET https://a.example.com/?token=abc123&page=2 returned 502":        "GET https://a.example.com/?token=[redacted]&page=2 returned 502",
		"GET https://a.example.com/?code=404123 returned 502":                "GET https://a.example.com/?code=[redacted] returned 502",

		// A fixed cause stays, never what follows it.
		`Get "https://a.example.com/token": HTTP redirect limit exceeded; last hop https://a.example.com -> https://b.example.com/abc123`: `Get "https://a.example.com/token": HTTP redirect limit exceeded[redacted]`,
		`Get "https://a.example.com/token": HTTP target is private and blocked: abc123.example.com`:                                       `Get "https://a.example.com/token": HTTP target is private and blocked[redacted]`,
		`Get "https://a.example.com/token": HTTP target is private and blocked: fd00:ec2::254`:                                            `Get "https://a.example.com/token": HTTP target is private and blocked[redacted]`,
		`Get "https://a.example.com/token(1)": HTTP target is private and blocked: abc123`:                                                `Get "https://a.example.com/token(1)": [redacted]`,
		`Get "https://a.example.com/users/42": HTTP target is private and blocked: token: abc123`:                                         `Get "https://a.example.com/users/42": HTTP target is private and blocked: token: [redacted]`,
		// Digits after a name in the path are its value, not a port.
		`Get "https://a.example.com/token:91827364/access_token": http: server closed idle connection`:                `Get "https://a.example.com/token:[redacted]`,
		`Get "https://a.example.com/password:91827364/token": http: server closed idle connection`:                    `Get "https://a.example.com/password:[redacted]`,
		`Get "https://a.example.com/token:91827364/access_token": HTTP target is private and blocked: 10.0.0.1`:       `Get "https://a.example.com/token:[redacted]`,
		`Get "https://a.example.com/token:91827364/confirm": http2: clien`:                                            `Get "https://a.example.com/token:[redacted]`,
		`Get "https://a.example.com:8443/token:91827364/confirm": dial tcp 10.0.0.1:443: connect: connection refused`: `Get "https://a.example.com:8443/token:[redacted]`,
		`Get "https://a.example.com/token:91827364/confirm": context canceled`:                                        `Get "https://a.example.com/token:[redacted]`,
		// The end of the text may cut a cause, but nothing else may follow it.
		`Get "https://a.example.com/token": http2: client conn`:                    `Get "https://a.example.com/token": http2: client conn`,
		`Get "https://a.example.com/token": http2: client conn abc123`:             `Get "https://a.example.com/token": [redacted]`,
		`Get "https://a.example.com/token": http2: abc123`:                         `Get "https://a.example.com/token": [redacted]`,
		`token: http2: client conn`:                                                `token: [redacted]`,
		`Get "https://a.example.com/token": http2: client connection lost: abc123`: `Get "https://a.example.com/token": http2: client connection lost[redacted]`,

		// Only the names of an announced list stay, never what follows them.
		`expected "api_key", "oauth" or "basic": got "abc123"`:                                              `expected "api_key", "oauth" or "basic"[redacted]`,
		`required fields 'password', 'username', 'abc123'`:                                                  `required fields 'password', 'username'[redacted]`,
		`required fields 'password', 'username' are invalid: abc123, bob`:                                   `required fields 'password', 'username'[redacted]`,
		`required fields 'user', 'password', 'token': 'abc123', "a"`:                                        `required fields 'user', 'password', 'token': '[redacted]`,
		`required fields 'password', 'abc123'`:                                                              `required fields 'password', '[redacted]'`,
		`required fields ['password', 'swordfish']`:                                                         `required fields ['password', '[redacted]']`,
		`invalid header fields 'x-api-key', 'swordfish'`:                                                    `invalid header fields 'x-api-key', '[redacted]'`,
		`called with arguments 'password', 'swordfish'`:                                                     `called with arguments 'password', '[redacted]'`,
		`expected 'password', 'swordfish'`:                                                                  `expected 'password', '[redacted]'`,
		`rawHeaders: ['Host', 'a', 'X-Api-Key', 'swordfish', 'Accept', 'b']`:                                `rawHeaders: ['Host', 'a', 'X-Api-Key', '[redacted]`,
		`Post "https://a.example.com/token": http: server closed idle connection"token", 'https://a/abc123`: `Post "https://a.example.com/token": http: server closed idle connection"[redacted]`,
		`tried one of 'password', 'swordfish'`:                                                              `tried one of 'password', '[redacted]'`,
		`password: required fields 'password', 'swordfish'`:                                                 `password: [redacted]`,
	} {
		if got := scrubEvidenceText(text); got != want {
			t.Errorf("%q = %q, want %q", text, got, want)
		}
	}
}

func TestScrubStoredSignatureEndsInAnEllipsis(t *testing.T) {
	for text, want := range map[string]string{
		"the ledger was closed by the bill…":  "the ledger was closed by the …",
		"login rejected for https://svc:hun…": "login rejected for …",
		`rejected {"token":"abc 123 a…`:       `rejected {"token":"[redacted]`,
		"rejected password: required abc…":    "rejected password: [redacted]",
		"hunt…":                               "…",
		"the ledger was closed":               "the ledger was closed",
	} {
		if got := scrubStoredSignature(text); got != want {
			t.Errorf("%q = %q, want %q", text, got, want)
		}
	}
}

func TestScrubEvidenceMetadataHidesNamedPairs(t *testing.T) {
	for raw, want := range map[string]string{
		`{"headers":[{"name":"x-api-key","value":"abc123"}]}`: `{"headers":[{"name":"x-api-key","value":"[redacted]"}]}`,
		`{"Value":["abc123"],"Key":"Authorization"}`:          `{"Key":"Authorization","Value":"[redacted]"}`,
		`{"name":"password","value":123456}`:                  `{"name":"password","value":"[redacted]"}`,
		`{"name":"inputTokens","value":1200}`:                 `{"name":"inputTokens","value":1200}`,
		`{"key":"tokenRevoked","value":true}`:                 `{"key":"tokenRevoked","value":true}`,
		`{"key":"ai.anthropic.model","value":"a-model"}`:      `{"key":"ai.anthropic.model","value":"a-model"}`,
		`{"key":"email.credential","value":"smtp-main"}`:      `{"key":"email.credential","value":"smtp-main"}`,
		`{"name":"passwd","value":"abc123"}`:                  `{"name":"passwd","value":"[redacted]"}`,
		`{"name":"pwd","value":123456}`:                       `{"name":"pwd","value":"[redacted]"}`,
		`{"name":"jwt","value":"abc123"}`:                     `{"name":"jwt","value":"[redacted]"}`,
		`{"name":"X-Auth-Key","value":["abc123"]}`:            `{"name":"X-Auth-Key","value":"[redacted]"}`,
		`{"key":"access key","value":"abc123"}`:               `{"key":"access key","value":"[redacted]"}`,
		`{"key":"database_url","value":"abc123"}`:             `{"key":"database_url","value":"[redacted]"}`,
		`{"name":"promptTokenCount","value":12}`:              `{"name":"promptTokenCount","value":12}`,
		`{"name":"jwt","value":null}`:                         `{"name":"jwt","value":null}`,
		`{"label":"token","value":"a-model"}`:                 `{"label":"token","value":"a-model"}`,
	} {
		got, err := json.Marshal(scrubEvidenceMetadata(json.RawMessage(raw)))
		if err != nil || string(got) != want {
			t.Errorf("%s = %s, want %s (%v)", raw, got, want, err)
		}
	}
}

func TestFitEvidenceTrailKeepsBothEnds(t *testing.T) {
	trail := make([]map[string]any, 100)
	for i := range trail {
		trail[i] = map[string]any{"seq": i, "metadata": strings.Repeat("x", 100)}
	}
	if got := fitEvidenceTrail(trail, 1<<20); len(got) != 100 {
		t.Fatalf("a trail that fits must stay whole: %d", len(got))
	}
	got := fitEvidenceTrail(trail, 4000)
	if len(got) != 25 || got[0]["seq"] != 0 || got[12]["seq"] != 12 || got[13]["seq"] != 88 || got[24]["seq"] != 99 {
		t.Fatalf("trimmed trail must keep both ends: %v", got)
	}
}

func TestDecodeStrictJSONValueBoundsValueCount(t *testing.T) {
	budget := 3
	if _, err := decodeStrictJSONValue(json.NewDecoder(strings.NewReader(`[1,2]`)), 0, &budget); err != nil {
		t.Fatalf("three values fit: %v", err)
	}
	budget = 3
	if _, err := decodeStrictJSONValue(json.NewDecoder(strings.NewReader(`[1,2,3]`)), 0, &budget); err == nil {
		t.Fatal("a fourth value must be refused")
	}
}

func TestRenderEvidenceMarkdownTruncationAndDigest(t *testing.T) {
	base := map[string]any{
		"generatedAt": "2026-12-13T18:00:00.000Z",
		"incident": map[string]any{
			"id": "ri-1", "status": "open", "severity": "high", "owner": "ops", "resolutionReason": nil,
		},
		"auditTrail":          []map[string]any{{"at": "2026-12-13T17:00:00Z", "action": "dlq.created", "targetType": "dead-letter", "targetId": "dlq-1"}},
		"auditTrailTotal":     60,
		"auditTrailTruncated": true,
		"integrity":           map[string]any{"algorithm": "sha256", "sha256": strings.Repeat("a", 64)},
	}
	truncatedMD := renderEvidenceMarkdown(base)
	if !strings.Contains(truncatedMD, "Canonical JSON Digest (SHA-256): `"+strings.Repeat("a", 64)+"`") {
		t.Fatalf("missing digest line:\n%s", truncatedMD)
	}
	if !strings.Contains(truncatedMD, "Audit trail truncated — showing 1 of 60 entries") {
		t.Fatalf("missing truncation notice:\n%s", truncatedMD)
	}

	base["auditTrailTotal"] = 1
	base["auditTrailTruncated"] = false
	fullMD := renderEvidenceMarkdown(base)
	if strings.Contains(fullMD, "Audit trail truncated") {
		t.Fatalf("unexpected truncation notice when not truncated:\n%s", fullMD)
	}
}
