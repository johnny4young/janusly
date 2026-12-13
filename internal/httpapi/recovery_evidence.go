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
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/orgconfig"
	"github.com/johnny4young/janusly/internal/signature"
	"github.com/johnny4young/janusly/internal/store"
	"github.com/johnny4young/janusly/internal/tokenhmac"
)

const (
	defaultEvidenceAuditTrailLimit          = 1000
	recoveryEvidenceHashAlgorithm           = "sha256"
	recoveryEvidenceHMACPurposePrefix       = "janusly.recovery-evidence.v1:"
	recoveryEvidenceVerifyMaxBytes    int64 = 10 << 20
	maxEvidenceJSONDepth                    = 64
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
		OrgID: orgID, TargetIds: targets, RowLimit: limit,
	})
	if err != nil {
		return nil, 0, err
	}
	return rows, total, nil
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
		return signature.ScrubSecretShapes(typed)
	case []any:
		out := make([]any, len(typed))
		for index, item := range typed {
			out[index] = scrubEvidenceValue(item)
		}
		return out
	case map[string]any:
		out := make(map[string]any, len(typed))
		for key, item := range typed {
			cleanKey := signature.ScrubSecretShapes(key)
			if orgconfig.ForbiddenNamePattern.MatchString(key) {
				out[cleanKey] = "[redacted]"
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
	withoutIntegrity := make(map[string]any, len(payload))
	for key, value := range payload {
		if key == "integrity" {
			continue
		}
		withoutIntegrity[key] = value
	}
	raw, err := json.Marshal(withoutIntegrity)
	if err != nil {
		return nil, err
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var normalized any
	if err := decoder.Decode(&normalized); err != nil {
		return nil, err
	}
	normalized = normalizeEvidenceValue(normalized)
	var buf bytes.Buffer
	encoder := json.NewEncoder(&buf)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(normalized); err != nil {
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
	canonical, err := canonicalEvidenceJSON(payload)
	if err != nil {
		return nil, err
	}
	sum := sha256.Sum256(canonical)
	actualSHA256 := hex.EncodeToString(sum[:])
	actualHMAC, err := tokenhmac.DigestHex(recoveryEvidenceHMACPurposePrefix+orgID, canonical)
	if err != nil {
		return nil, err
	}
	var algorithm, expectedSHA256, expectedHMAC string
	if integrity, ok := payload["integrity"].(map[string]any); ok {
		algorithm, _ = integrity["algorithm"].(string)
		expectedSHA256, _ = integrity["sha256"].(string)
		expectedHMAC, _ = integrity["hmacSha256"].(string)
	}
	algorithmOK := algorithm == recoveryEvidenceHashAlgorithm
	sha256Match := algorithmOK && expectedSHA256 != "" &&
		subtle.ConstantTimeCompare([]byte(expectedSHA256), []byte(actualSHA256)) == 1
	hmacMatch := algorithmOK && expectedHMAC != "" &&
		subtle.ConstantTimeCompare([]byte(expectedHMAC), []byte(actualHMAC)) == 1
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

func decodeStrictJSONValue(dec *json.Decoder, depth int) (any, error) {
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
			val, err := decodeStrictJSONValue(dec, depth+1)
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
			val, err := decodeStrictJSONValue(dec, depth+1)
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
	parsed, err := decodeStrictJSONValue(decoder, 0)
	if err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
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
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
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
