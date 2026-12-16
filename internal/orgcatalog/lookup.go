package orgcatalog

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/store"
)

// LinkView is the wire projection of one outbound catalog link.
type LinkView struct {
	Relation   string `json:"relation"`
	TargetType string `json:"targetType"`
	TargetKey  string `json:"targetKey"`
	TargetName string `json:"targetName"`
}

// Entry is one org-scoped catalog entry with sanitized non-secret attributes.
type Entry struct {
	ID          string         `json:"id"`
	Type        string         `json:"type"`
	ExternalKey string         `json:"externalKey"`
	Name        string         `json:"name"`
	Attributes  map[string]any `json:"attributes"`
	Links       []LinkView     `json:"links,omitempty"`
	Source      string         `json:"source"`
	CreatedAt   time.Time      `json:"createdAt"`
	UpdatedAt   time.Time      `json:"updatedAt"`
}

// EntrySummary is the bounded entry payload returned in lookup responses.
type EntrySummary struct {
	ID          string         `json:"id"`
	Type        string         `json:"type"`
	ExternalKey string         `json:"externalKey"`
	Name        string         `json:"name"`
	Attributes  map[string]any `json:"attributes"`
	Source      string         `json:"source"`
}

func (e Entry) summary() *EntrySummary {
	attrs := e.Attributes
	if attrs == nil {
		attrs = map[string]any{}
	}
	return &EntrySummary{
		ID:          e.ID,
		Type:        e.Type,
		ExternalKey: e.ExternalKey,
		Name:        e.Name,
		Attributes:  attrs,
		Source:      e.Source,
	}
}

func (e Entry) asValueMap() map[string]any {
	attrs := e.Attributes
	if attrs == nil {
		attrs = map[string]any{}
	}
	return map[string]any{
		"id":          e.ID,
		"type":        e.Type,
		"externalKey": e.ExternalKey,
		"name":        e.Name,
		"attributes":  attrs,
		"source":      e.Source,
	}
}

// LookupResult is the deterministic output of Lookup / LookupCoalesce.
type LookupResult struct {
	Found         bool          `json:"found"`
	Type          string        `json:"type"`
	Key           string        `json:"key"`
	ResolvedKey   *string       `json:"resolvedKey"`
	Path          string        `json:"path"`
	Hops          int           `json:"hops"`
	CycleDetected bool          `json:"cycleDetected"`
	UsedDefault   bool          `json:"usedDefault,omitempty"`
	Entry         *EntrySummary `json:"entry"`
	Value         any           `json:"value"`
}

// Reader abstracts read-only org-scoped catalog access so graph traversal
// stays unit-testable without a database.
type Reader interface {
	GetEntryByKey(ctx context.Context, orgID, typeSlug, externalKey string) (Entry, bool, error)
	ListLinksByRelation(ctx context.Context, orgID, fromEntryID, relation string) ([]Entry, error)
}

// StoreReader adapts *store.Queries to Reader.
type StoreReader struct {
	q *store.Queries
}

// NewStoreReader constructs a Reader backed by PostgreSQL queries.
func NewStoreReader(q *store.Queries) StoreReader {
	return StoreReader{q: q}
}

func (r StoreReader) GetEntryByKey(ctx context.Context, orgID, typeSlug, externalKey string) (Entry, bool, error) {
	row, err := r.q.GetCatalogEntryByKey(ctx, store.GetCatalogEntryByKeyParams{
		OrgID: orgID, Slug: typeSlug, ExternalKey: externalKey,
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Entry{}, false, nil
	}
	if err != nil {
		return Entry{}, false, err
	}
	return entryFromLookupRow(row.ID, row.TypeSlug, row.ExternalKey, row.Name, row.AttributesJson, row.Source, row.CreatedAt, row.UpdatedAt), true, nil
}

func (r StoreReader) ListLinksByRelation(ctx context.Context, orgID, fromEntryID, relation string) ([]Entry, error) {
	rows, err := r.q.ListCatalogLinksByRelation(ctx, store.ListCatalogLinksByRelationParams{
		OrgID: orgID, FromEntryID: fromEntryID, Relation: relation,
	})
	if err != nil {
		return nil, err
	}
	out := make([]Entry, 0, len(rows))
	for _, row := range rows {
		out = append(out, entryFromLookupRow(row.ID, row.TypeSlug, row.ExternalKey, row.Name, row.AttributesJson, row.Source, row.CreatedAt, row.UpdatedAt))
	}
	return out, nil
}

func decodeSanitizedAttributes(raw json.RawMessage) map[string]any {
	if len(raw) == 0 {
		return map[string]any{}
	}
	var parsed map[string]any
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := decoder.Decode(&parsed); err != nil || parsed == nil {
		return map[string]any{}
	}
	redacted := 0
	clean, err := sanitizeObject(parsed, 1, &redacted, false)
	if err != nil {
		return map[string]any{}
	}
	return clean
}

func entryFromLookupRow(id, typeSlug, externalKey, name string, rawAttrs json.RawMessage, source string, createdAt, updatedAt time.Time) Entry {
	return Entry{
		ID:          id,
		Type:        typeSlug,
		ExternalKey: externalKey,
		Name:        name,
		Attributes:  decodeSanitizedAttributes(rawAttrs),
		Source:      source,
		CreatedAt:   createdAt,
		UpdatedAt:   updatedAt,
	}
}

// Lookup resolves one entry by (typeSlug, key) within orgID and evaluates an
// optional bounded dot-path (at most 2 relation hops plus a top-level attribute).
func Lookup(ctx context.Context, reader Reader, orgID, typeSlug, key, path string) (LookupResult, error) {
	if orgID == "" {
		return LookupResult{}, fmt.Errorf("%w: orgID is required", ErrInvalidInput)
	}
	if err := ValidateSlug(typeSlug); err != nil {
		return LookupResult{}, err
	}
	if err := ValidateExternalKey(key); err != nil {
		return LookupResult{}, err
	}
	segments, err := ValidateLookupPath(path)
	if err != nil {
		return LookupResult{}, err
	}

	base := LookupResult{Type: typeSlug, Key: key, Path: path}
	current, found, err := reader.GetEntryByKey(ctx, orgID, typeSlug, key)
	if err != nil {
		return LookupResult{}, err
	}
	if !found {
		return base, nil
	}
	resolvedKey := current.ExternalKey
	if len(segments) == 0 {
		base.Found = true
		base.ResolvedKey = &resolvedKey
		base.Entry = current.summary()
		base.Value = current.asValueMap()
		return base, nil
	}

	visited := map[string]bool{current.ID: true}
	hops := 0
	for idx, segment := range segments {
		isLast := idx == len(segments)-1
		if hops < MaxLookupHops && ValidateRelation(segment) == nil {
			targets, err := reader.ListLinksByRelation(ctx, orgID, current.ID, segment)
			if err != nil {
				return LookupResult{}, err
			}
			if len(targets) > 0 {
				var next *Entry
				for i := range targets {
					if !visited[targets[i].ID] {
						next = &targets[i]
						break
					}
				}
				if next == nil {
					base.Hops = hops
					base.CycleDetected = true
					return base, nil
				}
				current = *next
				visited[current.ID] = true
				hops++
				if isLast {
					base.Found = true
					base.ResolvedKey = &resolvedKey
					base.Hops = hops
					base.Entry = current.summary()
					base.Value = current.asValueMap()
					return base, nil
				}
				continue
			}
		}

		if !isLast {
			if hops >= MaxLookupHops {
				return LookupResult{}, ErrHopLimitExceeded
			}
			base.Hops = hops
			return base, nil
		}

		if val, ok := resolveAttributeOrField(current, segment); ok {
			base.Found = true
			base.ResolvedKey = &resolvedKey
			base.Hops = hops
			base.Entry = current.summary()
			base.Value = val
			return base, nil
		}

		if hops >= MaxLookupHops && ValidateRelation(segment) == nil {
			targets, err := reader.ListLinksByRelation(ctx, orgID, current.ID, segment)
			if err != nil {
				return LookupResult{}, err
			}
			if len(targets) > 0 {
				return LookupResult{}, ErrHopLimitExceeded
			}
		}

		base.Hops = hops
		return base, nil
	}
	return base, nil
}

func resolveAttributeOrField(entry Entry, segment string) (any, bool) {
	if entry.Attributes != nil {
		if val, ok := entry.Attributes[segment]; ok {
			return val, true
		}
	}
	switch segment {
	case "name":
		return entry.Name, true
	case "externalKey", "external_key":
		return entry.ExternalKey, true
	case "type":
		return entry.Type, true
	case "source":
		return entry.Source, true
	}
	return nil, false
}

// LookupCoalesce tries candidate keys in order and returns the first match.
// When no key matches and hasDefault is true, it returns defaultValue with UsedDefault=true.
func LookupCoalesce(ctx context.Context, reader Reader, orgID, typeSlug string, keys []string, path string, defaultValue any, hasDefault bool) (LookupResult, error) {
	if orgID == "" {
		return LookupResult{}, fmt.Errorf("%w: orgID is required", ErrInvalidInput)
	}
	if err := ValidateSlug(typeSlug); err != nil {
		return LookupResult{}, err
	}
	if _, err := ValidateLookupPath(path); err != nil {
		return LookupResult{}, err
	}
	candidates := make([]string, 0, len(keys))
	seen := make(map[string]bool, len(keys))
	for _, key := range keys {
		if key == "" || seen[key] {
			continue
		}
		if err := ValidateExternalKey(key); err != nil {
			return LookupResult{}, err
		}
		seen[key] = true
		candidates = append(candidates, key)
	}
	if len(candidates) == 0 {
		return LookupResult{}, fmt.Errorf("%w: at least one lookup key is required", ErrInvalidInput)
	}
	if len(candidates) > MaxCoalesceKeys {
		return LookupResult{}, fmt.Errorf("%w: at most %d candidate keys are allowed", ErrInvalidInput, MaxCoalesceKeys)
	}

	var last LookupResult
	for i, candidate := range candidates {
		res, err := Lookup(ctx, reader, orgID, typeSlug, candidate, path)
		if err != nil {
			return LookupResult{}, err
		}
		if i == 0 {
			last = res
		}
		if res.Found {
			res.Key = candidates[0]
			return res, nil
		}
		if res.CycleDetected {
			last.CycleDetected = true
		}
	}
	last.Key = candidates[0]
	if hasDefault {
		last.UsedDefault = true
		last.Value = defaultValue
	}
	return last, nil
}

// EngineValue returns Value normalized to plain JSON primitives (json.Number
// replaced by float64) for inline grammar expressions and templates.
func (r LookupResult) EngineValue() any {
	return numbersToFloat(r.Value)
}

// EngineMap is the workflow-node projection of a lookup result. Templates,
// expressions, and schema detectors operate on plain JSON primitives, so
// json.Number, *EntrySummary, *string, and int normalize here.
func (r LookupResult) EngineMap() map[string]any {
	var entry any
	if r.Entry != nil {
		attrs, _ := numbersToFloat(r.Entry.Attributes).(map[string]any)
		if attrs == nil {
			attrs = map[string]any{}
		}
		entry = map[string]any{
			"id":          r.Entry.ID,
			"type":        r.Entry.Type,
			"externalKey": r.Entry.ExternalKey,
			"name":        r.Entry.Name,
			"attributes":  attrs,
			"source":      r.Entry.Source,
		}
	}
	var resolvedKey any
	if r.ResolvedKey != nil {
		resolvedKey = *r.ResolvedKey
	}
	return map[string]any{
		"found":         r.Found,
		"type":          r.Type,
		"key":           r.Key,
		"resolvedKey":   resolvedKey,
		"path":          r.Path,
		"hops":          float64(r.Hops),
		"cycleDetected": r.CycleDetected,
		"usedDefault":   r.UsedDefault,
		"entry":         entry,
		"value":         numbersToFloat(r.Value),
	}
}

// numbersToFloat copies v with every json.Number replaced by its float64.
func numbersToFloat(v any) any {
	switch t := v.(type) {
	case json.Number:
		if f, err := t.Float64(); err == nil {
			return f
		}
		return t.String()
	case map[string]any:
		out := make(map[string]any, len(t))
		for k, item := range t {
			out[k] = numbersToFloat(item)
		}
		return out
	case []any:
		out := make([]any, len(t))
		for i, item := range t {
			out[i] = numbersToFloat(item)
		}
		return out
	default:
		return v
	}
}
