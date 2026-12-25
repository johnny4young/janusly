package httpapi

import (
	"bytes"
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"regexp"
	"slices"
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/aiguidance"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/tokenhmac"
)

const (
	defaultEvidenceAuditTrailLimit          = 1000
	recoveryEvidenceHashAlgorithm           = "sha256"
	recoveryEvidenceHMACPurposePrefix       = "janusly.recovery-evidence.v1:"
	recoveryEvidenceVerifyMaxBytes    int64 = 10 << 20
	maxEvidenceJSONDepth                    = 64
	// Far above a full export; it bounds the memory of many tiny values.
	maxEvidenceJSONValues = 500_000
	// Leaves the rest of a package room under the verification body limit.
	maxEvidenceTrailBytes = 8 << 20
)

type evidenceAuditQueryFn func(ctx context.Context, orgID string, targets []string, limit int32) ([]store.ListAuditRowsForTargetsRow, int32, error)

type recoveryEvidenceSeal struct {
	Algorithm  string
	SHA256     string
	HMACSHA256 string
}

func (s *V1Server) recoveryEvidenceAuditLimit() int32 {
	if s.evidenceAuditLimit > 0 {
		if s.evidenceAuditLimit > defaultEvidenceAuditTrailLimit {
			return defaultEvidenceAuditTrailLimit
		}
		return int32(s.evidenceAuditLimit)
	}
	return defaultEvidenceAuditTrailLimit
}

func (s *V1Server) queryEvidenceAuditTrail(ctx context.Context, orgID string, targets []string, limit int32) ([]store.ListAuditRowsForTargetsRow, int32, error) {
	if s.evidenceAuditQuery != nil {
		return s.evidenceAuditQuery(ctx, orgID, targets, limit)
	}
	return s.loadEvidenceAuditTrail(ctx, orgID, targets, limit)
}

func (s *V1Server) loadEvidenceAuditTrail(ctx context.Context, orgID string, targets []string, limit int32) ([]store.ListAuditRowsForTargetsRow, int32, error) {
	// Read count and rows under one RepeatableRead snapshot so auditTrailTotal
	// and auditTrailTruncated cannot diverge under concurrent writes/purges.
	tx, err := s.pool.BeginTx(ctx, pgx.TxOptions{
		IsoLevel:   pgx.RepeatableRead,
		AccessMode: pgx.ReadOnly,
	})
	if err != nil {
		return nil, 0, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	q := store.New(tx)
	total, err := q.CountAuditRowsForTargets(ctx, store.CountAuditRowsForTargetsParams{
		OrgID: orgID, TargetIds: targets,
	})
	if err != nil {
		return nil, 0, err
	}
	rows, err := q.ListAuditRowsForTargets(ctx, store.ListAuditRowsForTargetsParams{
		OrgID: orgID, TargetIds: targets, EarliestRows: earliestEvidenceRows(limit), LatestRows: limit / 2,
	})
	if err != nil {
		return nil, 0, err
	}
	return rows, total, nil
}

// earliestEvidenceRows is how many rows a truncated trail keeps before its gap.
func earliestEvidenceRows(limit int32) int32 { return limit - limit/2 }

// fitEvidenceTrail drops rows from the middle until the trail fits, so every
// exported package can be sent back for verification.
func fitEvidenceTrail(trail []map[string]any, maxBytes int) []map[string]any {
	for len(trail) > 2 {
		raw, err := json.Marshal(trail)
		if err != nil || len(raw) <= maxBytes {
			break
		}
		keep := len(trail) / 2
		first := int(earliestEvidenceRows(int32(keep)))
		trail = slices.Concat(trail[:first], trail[len(trail)-(keep-first):])
	}
	return trail
}

const (
	// A name that contains one of these marks the text after it as a credential.
	credentialName = `[\w.-]*(?:password|passwd|pwd|passphrase|secret|token|jwt|credential|cookie|authorization|` +
		`(?:api|access|account|auth|encryption|private|secret|signing|subscription)[ _-]?key)[\w.-]*`
	authScheme    = `(?:(?:basic|bearer)\s+)`
	urlQueryStart = `(?:[?#]|%(?:25)*(?:3F|23))`
	urlParamNext  = `(?:&(?:amp;)?|\\+u0026|%(?:25)*26)`
	urlParamStart = `(?i)((?:` + urlQueryStart + `|` + urlParamNext + `)`
	// Short names mean a credential only as a parameter of a URL or a form. A
	// code of up to three digits is a status, not an authorization code.
	shortParam    = `(?:key|sig|[\w.-]*signature[\w.-]*|auth|sid)` + urlParamEqual + `)` + authScheme + `?[^&#\s"'<>]+`
	codeParam     = `code` + urlParamEqual + `)` + authScheme + `?(?:[0-9]*[^0-9&#\s"'<>][^&#\s"'<>]*|[0-9]{4,})`
	urlParamEqual = `(?:=|%(?:25)*3D)`
	formStart     = `(?i)((?:^|[^\w.%&?#-])`
	formNext      = `(` + urlParamNext + `[\w.-]+` + urlParamEqual + `)`
	// Marks a hidden URL value, which ends at its delimiter, while the text is scrubbed.
	urlRedaction = "\x00"
	// Go quotes the URL of a failed request before the cause. Only a URL without a
	// separator and these causes count, because none of them repeats a credential.
	goRequestURL   = `\b(?:get|head|post|put|patch|delete|options) "https?://[^\s"%:=>?#/]+(?::[0-9]+)?/[^\s"%:=>?#]*`
	goNetworkError = goRequestURL + `": ` +
		`(?:(?:dial|read|write) tcp|(?:remote error: )?tls: |(?:unexpected )?EOF|context |stopped after |http: server gave HTTP|net/http: (?:TLS|request|timeout))`
	// These causes are whole, so after a URL that ends in a credential name what
	// follows, such as a redirect address, stays hidden.
	goFixedError = goRequestURL + credentialName + `": (?:http2: client connection lost|http: server closed idle connection|HTTP redirect limit exceeded|` +
		`(?:Pinned )?HTTP target (?:IP )?is private and blocked(?:: [0-9]{1,3}(?:\.[0-9]{1,3}){3})?)[\\"']*`
	// Quotes, brackets and an index that may follow a name, also when encoded.
	nameWrapping = `(?:[\\"'*()\[\]\x600-9]|&#?\w+;|%\w\w|\\u\w{4})*`
	// A quoted value ends for certain only before the next key or a closing bracket.
	credentialEnd = `\s*(?:$|[}\]]|,\s*\\*["']?[\w.-]+\\*["']?\s*:)`
	quotedWord    = `\\*(?:"[a-z_.-]{1,32}\\*"|'[a-z_.-]{1,32}\\*')`
)

// Credentials a message shows by their place or name. Fixed token shapes are in
// aiguidance; these stay out of it because its callers also reject workflow text
// that matches, and a workflow may name a password without holding one.
var (
	urlUserinfoPattern = regexp.MustCompile(
		`(?i)([a-z][a-z0-9+.-]*://)(?:[^\s/:@"'<>]*:[0-9]*[^0-9\s/?#"'<>@][^\s"'<>]*|[^\s/?#@"'<>]+)(@)`)
	urlQueryPattern       = regexp.MustCompile(`(?i)` + urlQueryStart + `(?:` + authScheme + `|[^\s"'<>])+`)
	urlSecretParamPattern = regexp.MustCompile(urlParamStart + credentialName + urlParamEqual + `)[^&#]+`)
	// The first two match where a form starts, the others inside a form or a URL.
	shortParamPatterns = []*regexp.Regexp{
		regexp.MustCompile(formStart + shortParam + formNext), regexp.MustCompile(formStart + codeParam + formNext),
		regexp.MustCompile(urlParamStart + shortParam), regexp.MustCompile(urlParamStart + codeParam),
	}
	stripeKeyPattern = regexp.MustCompile(`\b([rs]k_(?:live|test)_)[A-Za-z0-9]{8,}`)
	// The first alternatives skip a colon after an error class, a token count, the
	// name of a missing item or a request URL. In the last two, a quoted name
	// precedes its value or the next item of a list.
	namedSecretPattern = regexp.MustCompile(
		`(?i)(?:missing\s+secret|expression\s+token|after\s+[0-9]+\s+tokens|[\w.-]*(?:error|exception|tokeni[sz]er))\s*:|` +
			`[\w.-]*tokens["']?\s*[:=]\s*[0-9]+(?:[\s,;)}\]]|$)|` +
			goNetworkError + `|` + goRequestURL + `": ` + cutCausePattern("http2: client connection lost", "http: server closed idle connection",
			"http: server gave HTTP", "net/http: request ", "remote error: tls: ", "unexpected EOF", "context ", "stopped after ", "read tcp", "write tcp") + `|` +
			credentialName + urlParamEqual + urlRedaction + `|(` + credentialName + nameWrapping +
			`\s*(?:[:=>]|->|%(?:25)*3[AD])(?:[\s:=>]|%(?:25)*3[AD])*|` + goFixedError + `)|` +
			`(` + credentialName + nameWrapping + `\\*["'][\s,]*\\*["']?value\\*["']?\s*[:=]\s*)|` +
			`(` + credentialName + nameWrapping + `\\*["']\s*,\s*)`)
	// A list that a message announces as names, such as missing fields or allowed
	// options, holds no value. Anything unclear is not matched and stays hidden.
	nameListPattern = regexp.MustCompile(
		`(?i)\b(?:(?:(?:missing|required)\s+(?:(?:required|positional|keyword-only)\s+)*` +
			`(?:properties|fields|columns|parameters|arguments|attributes|variables|keys)|(?:expected|be)\s+one\s+of)\s*:?\s*` +
			quotedWord + `(?:\s*,\s*` + quotedWord + `)+(?:\s*,?\s+(?:or|and)\s+` + quotedWord + `)?|` +
			`expected\s*:?\s*` + quotedWord + `(?:\s*,\s*` + quotedWord + `)+\s*,?\s+or\s+` + quotedWord + `)`)
	credentialNamePattern = regexp.MustCompile(`(?i)` + credentialName)
	quotedKeyPattern      = regexp.MustCompile(`^\\*["'][\w.-]+\\*["']\s*:`)
	openQuotePattern      = regexp.MustCompile(`^\\*["']`)
	credentialEndPattern  = regexp.MustCompile(`^` + credentialEnd)
	emptyValuePattern     = regexp.MustCompile(`(?i)^(?:null|nil|none|undefined|true|false)` + credentialEnd)
	// plainWordsPattern is what an error says about a credential, not the credential.
	plainWordsPattern = regexp.MustCompile(`(?i)^[\s.,:;!)}\]]*(?:(?:an?|and|are|be|been|blank|by|cannot|context|denied|did|does|empty|end|error|` +
		`expected|expired|failed|false|field|forbidden|format|has|header|in|incorrect|input|invalid|is|length|malformed|mismatch|missing|must|` +
		`nil|no|none|not|null|of|or|required|revoked|should|signature|the|too|true|unauthorized|undefined|unexpected|unknown|value|was|wrong)` +
		`(?:[\s.,:;!)}\]]+|$))*$`)
)

// cutCausePattern matches a cause that the end of a shortened signature cuts, so
// scrubbing the signature again keeps it. Under five characters causes look alike.
func cutCausePattern(causes ...string) string {
	var cuts []string
	for _, cause := range causes {
		for end := 5; end < len(cause); end++ {
			cuts = append(cuts, cause[:end])
		}
	}
	return `(?:` + strings.Join(cuts, "|") + `)$`
}

// scrubEvidenceText hides what follows a credential name: a quoted value up to
// its certain end, anything else up to the end of the text.
func scrubEvidenceText(value string) string {
	for _, pattern := range slices.Concat([]*regexp.Regexp{urlUserinfoPattern, stripeKeyPattern}, shortParamPatterns) {
		value = pattern.ReplaceAllString(value, "${1}[redacted]${2}")
	}
	value = urlQueryPattern.ReplaceAllStringFunc(value, func(query string) string {
		return urlSecretParamPattern.ReplaceAllString(query, "${1}"+urlRedaction)
	})
	var out strings.Builder
	done, wider := 0, false
	nameLists := nameListPattern.FindAllStringIndex(value, -1)
	for _, match := range namedSecretPattern.FindAllStringSubmatchIndex(value, -1) {
		start, rest := match[1], value[match[1]:]
		pair, listItem := match[4] >= 0, match[6] >= 0
		if match[2] < 0 && !pair && !listItem || match[0] < done && !wider || emptyValuePattern.MatchString(rest) ||
			listItem && (!openQuotePattern.MatchString(rest) || quotedKeyPattern.MatchString(rest)) {
			continue
		}
		from, to := credentialSpan(rest)
		for len(nameLists) > 0 && nameLists[0][1] <= match[0] {
			nameLists = nameLists[1:]
		}
		inNames := listItem && match[0] >= done && len(nameLists) > 0 && nameLists[0][0] <= match[0] && start < nameLists[0][1]
		if inNames {
			// The names stay; what follows the list is hidden as before.
			from, to = nameLists[0][1]-start, len(rest)
		}
		if plainWordsPattern.MatchString(rest[from:to]) {
			if inNames {
				break // Nothing but status words follows the names.
			}
			continue
		}
		if match[0] < done {
			if start+to > done {
				done = len(value)
			}
			continue
		}
		out.WriteString(value[done:start+from] + "[redacted]")
		// A name inside a pair or a list may hide more than its item.
		done, wider = start+to, pair || listItem
	}
	value = strings.ReplaceAll(out.String()+value[done:], urlRedaction, "[redacted]")
	// Last, because a token shape can also match a long name and hide it.
	return aiguidance.ScrubGuidanceSecrets(value)
}

// scrubStoredSignature also hides the word where a stored signature was cut:
// half a credential matches no pattern.
func scrubStoredSignature(value string) string {
	if cut, shortened := strings.CutSuffix(value, "…"); shortened {
		value = cut[:strings.LastIndexAny(cut, " \t\r\n")+1] + "…"
	}
	return scrubEvidenceText(value)
}

func credentialSpan(value string) (from, to int) {
	from = len(openQuotePattern.FindString(value))
	for at := from; from > 0; at++ {
		next := strings.IndexByte(value[at:], value[from-1])
		if next < 0 {
			break
		}
		at += next
		to = len(strings.TrimRight(value[:at], `\`))
		// More backslashes than the opening quote has: a quote inside the value.
		if at-to >= from {
			continue
		}
		if credentialEndPattern.MatchString(value[at+1:]) {
			return from, to
		}
		break
	}
	return from, len(value)
}

// redactEvidenceField hides a value stored under a credential-shaped name.
// Counters such as inputTokens and the audit actor's token suffix stay
// readable: neither is a credential and both explain who did what.
func redactEvidenceField(key string, value any) bool {
	if key == "serviceTokenSuffix" || !orgconfig.ForbiddenNamePattern.MatchString(key) {
		return false
	}
	switch value.(type) {
	case nil, bool:
		return false
	case json.Number, float64:
		return grammar.IsSensitiveKey(key)
	}
	return true
}

// namesCredential reports a {"name":"x-api-key","value":"..."} object, whose
// value is as secret as one that follows that name in a text. Token
// counts and organization settings, which never hold a credential, stay.
func namesCredential(pair map[string]any, value any) bool {
	if _, flag := value.(bool); flag || value == nil {
		return false
	}
	_, number := value.(json.Number)
	for key, name := range pair {
		text, ok := name.(string)
		if !ok || !strings.EqualFold(key, "name") && !strings.EqualFold(key, "key") || orgconfig.Get(text) != nil {
			continue
		}
		counter := number && strings.Contains(strings.ToLower(text), "token")
		if redactEvidenceField(text, value) || !counter && credentialNamePattern.MatchString(text) {
			return true
		}
	}
	return false
}

func scrubEvidenceMetadata(raw json.RawMessage) any {
	if len(bytes.TrimSpace(raw)) == 0 {
		return nil
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var parsed any
	if err := decoder.Decode(&parsed); err != nil || parsed == nil {
		return nil
	}
	return scrubEvidenceValue(parsed)
}

func scrubEvidenceValue(value any) any {
	switch typed := value.(type) {
	case string:
		return scrubEvidenceText(typed)
	case []any:
		out := make([]any, len(typed))
		for index, item := range typed {
			out[index] = scrubEvidenceValue(item)
		}
		return out
	case map[string]any:
		out := make(map[string]any, len(typed))
		for key, item := range typed {
			cleanKey := scrubEvidenceText(key)
			if redactEvidenceField(key, item) || strings.EqualFold(key, "value") && namesCredential(typed, item) {
				out[cleanKey] = "[redacted]"
				continue
			}
			if text, ok := item.(string); ok && strings.HasSuffix(strings.ToLower(key), "signature") {
				out[cleanKey] = scrubStoredSignature(text)
				continue
			}
			out[cleanKey] = scrubEvidenceValue(item)
		}
		return out
	default:
		return value
	}
}

func normalizeEvidenceValue(value any) any {
	switch typed := value.(type) {
	case json.Number:
		return canonicalEvidenceNumber(typed)
	case []any:
		out := make([]any, len(typed))
		for i, item := range typed {
			out[i] = normalizeEvidenceValue(item)
		}
		return out
	case map[string]any:
		out := make(map[string]any, len(typed))
		for key, item := range typed {
			out[key] = normalizeEvidenceValue(item)
		}
		return out
	default:
		return value
	}
}

func canonicalEvidenceNumber(n json.Number) json.Number {
	raw := strings.TrimSpace(n.String())
	if i, err := strconv.ParseInt(raw, 10, 64); err == nil {
		return json.Number(strconv.FormatInt(i, 10))
	}
	if u, err := strconv.ParseUint(raw, 10, 64); err == nil {
		return json.Number(strconv.FormatUint(u, 10))
	}
	if f, err := strconv.ParseFloat(raw, 64); err == nil {
		if f == 0 {
			return json.Number("0")
		}
		return json.Number(strconv.FormatFloat(f, 'g', -1, 64))
	}
	return n
}

// canonicalEvidenceJSON serializes an evidence payload without its top-level
// integrity block into deterministic, key-sorted compact JSON.
func canonicalEvidenceJSON(payload map[string]any) ([]byte, error) {
	raw, err := json.Marshal(payload)
	if err != nil {
		return nil, err
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var decoded map[string]any
	if err := decoder.Decode(&decoded); err != nil {
		return nil, err
	}
	return canonicalDecodedEvidence(decoded)
}

// canonicalDecodedEvidence takes a payload already decoded with UseNumber, so
// verifying a package never holds a second copy of it.
func canonicalDecodedEvidence(payload map[string]any) ([]byte, error) {
	withoutIntegrity := make(map[string]any, len(payload))
	for key, value := range payload {
		if key == "integrity" {
			continue
		}
		withoutIntegrity[key] = value
	}
	var buf bytes.Buffer
	encoder := json.NewEncoder(&buf)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(normalizeEvidenceValue(withoutIntegrity)); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(buf.Bytes(), []byte("\n")), nil
}

func isValidSHA256Hex(value string) bool {
	if len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

func sealRecoveryEvidence(orgID string, payload map[string]any) (recoveryEvidenceSeal, error) {
	if strings.TrimSpace(orgID) == "" {
		return recoveryEvidenceSeal{}, fmt.Errorf("recovery evidence sealing requires orgID")
	}
	canonical, err := canonicalEvidenceJSON(payload)
	if err != nil {
		return recoveryEvidenceSeal{}, err
	}
	sum := sha256.Sum256(canonical)
	digest := hex.EncodeToString(sum[:])
	mac, err := tokenhmac.DigestHex(recoveryEvidenceHMACPurposePrefix+orgID, canonical)
	if err != nil {
		return recoveryEvidenceSeal{}, err
	}
	return recoveryEvidenceSeal{
		Algorithm:  recoveryEvidenceHashAlgorithm,
		SHA256:     digest,
		HMACSHA256: mac,
	}, nil
}

func verifyRecoveryEvidence(orgID string, payload map[string]any) (map[string]any, error) {
	if strings.TrimSpace(orgID) == "" {
		return nil, fmt.Errorf("recovery evidence verification requires orgID")
	}
	canonical, err := canonicalDecodedEvidence(payload)
	if err != nil {
		return nil, err
	}
	sum := sha256.Sum256(canonical)
	actualSHA256 := hex.EncodeToString(sum[:])
	var algorithm, expectedSHA256, expectedHMAC string
	if integrity, ok := payload["integrity"].(map[string]any); ok {
		algorithm, _ = integrity["algorithm"].(string)
		expectedSHA256, _ = integrity["sha256"].(string)
		expectedHMAC, _ = integrity["hmacSha256"].(string)
	}
	hmacValid, err := tokenhmac.VerifyDigestHex(recoveryEvidenceHMACPurposePrefix+orgID, canonical, expectedHMAC)
	if err != nil {
		return nil, err
	}
	algorithmOK := algorithm == recoveryEvidenceHashAlgorithm
	sha256Match := algorithmOK && expectedSHA256 != "" &&
		subtle.ConstantTimeCompare([]byte(expectedSHA256), []byte(actualSHA256)) == 1
	hmacMatch := algorithmOK && expectedHMAC != "" && hmacValid
	reportedExpected := ""
	if isValidSHA256Hex(expectedSHA256) {
		reportedExpected = expectedSHA256
	}
	return map[string]any{
		"valid":          sha256Match && hmacMatch,
		"sha256Match":    sha256Match,
		"hmacMatch":      hmacMatch,
		"expectedSha256": reportedExpected,
		"actualSha256":   actualSHA256,
	}, nil
}

var errDuplicateEvidenceJSONKey = errors.New("duplicate JSON object key")

func decodeStrictJSONValue(dec *json.Decoder, depth int, budget *int) (any, error) {
	if *budget--; *budget < 0 {
		return nil, fmt.Errorf("JSON value count exceeded")
	}
	if depth > maxEvidenceJSONDepth {
		return nil, fmt.Errorf("JSON nesting depth exceeded")
	}
	tok, err := dec.Token()
	if err != nil {
		return nil, err
	}
	delim, ok := tok.(json.Delim)
	if !ok {
		return tok, nil
	}
	switch delim {
	case '{':
		obj := make(map[string]any)
		for dec.More() {
			keyTok, err := dec.Token()
			if err != nil {
				return nil, err
			}
			key, ok := keyTok.(string)
			if !ok {
				return nil, fmt.Errorf("expected string object key")
			}
			if _, exists := obj[key]; exists {
				return nil, errDuplicateEvidenceJSONKey
			}
			val, err := decodeStrictJSONValue(dec, depth+1, budget)
			if err != nil {
				return nil, err
			}
			obj[key] = val
		}
		if _, err := dec.Token(); err != nil {
			return nil, err
		}
		return obj, nil
	case '[':
		items := make([]any, 0)
		for dec.More() {
			val, err := decodeStrictJSONValue(dec, depth+1, budget)
			if err != nil {
				return nil, err
			}
			items = append(items, val)
		}
		if _, err := dec.Token(); err != nil {
			return nil, err
		}
		return items, nil
	default:
		return nil, fmt.Errorf("unexpected JSON delimiter %q", delim)
	}
}

func decodeEvidencePackageBody(w http.ResponseWriter, r *http.Request) (map[string]any, *opResult) {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, recoveryEvidenceVerifyMaxBytes))
	decoder.UseNumber()
	budget := maxEvidenceJSONValues
	parsed, err := decodeStrictJSONValue(decoder, 0, &budget)
	if err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			rejection := opError(http.StatusRequestEntityTooLarge, "server_request_failed",
				fmt.Sprintf("Request body too large. Limit is %d bytes", recoveryEvidenceVerifyMaxBytes), nil)
			return nil, &rejection
		}
		msg := "Invalid evidence package JSON"
		if errors.Is(err, errDuplicateEvidenceJSONKey) {
			msg = "Evidence package JSON must not contain duplicate keys"
		}
		rejection := opError(http.StatusBadRequest, "recovery_evidence_invalid_body", msg, nil)
		return nil, &rejection
	}
	if _, err := decoder.Token(); !errors.Is(err, io.EOF) {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			rejection := opError(http.StatusRequestEntityTooLarge, "server_request_failed",
				fmt.Sprintf("Request body too large. Limit is %d bytes", recoveryEvidenceVerifyMaxBytes), nil)
			return nil, &rejection
		}
		rejection := opError(http.StatusBadRequest, "recovery_evidence_invalid_body", "Invalid evidence package JSON", nil)
		return nil, &rejection
	}
	payload, ok := parsed.(map[string]any)
	if !ok || payload == nil {
		rejection := opError(http.StatusBadRequest, "recovery_evidence_invalid_body", "Evidence package must be a JSON object", nil)
		return nil, &rejection
	}
	return payload, nil
}

func (s *V1Server) verifyRecoveryEvidenceCore(w http.ResponseWriter, r *http.Request, rc v1Request) opResult {
	payload, rejection := decodeEvidencePackageBody(w, r)
	if rejection != nil {
		return *rejection
	}
	result, err := verifyRecoveryEvidence(rc.orgID, payload)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(result)
}
