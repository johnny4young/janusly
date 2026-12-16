// Package catalogcli implements `janusly catalog sync`, a standalone CLI for
// declarative YAML/JSON catalog synchronization from Git and CI runners.
package catalogcli

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"strings"

	"gopkg.in/yaml.v3"

	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/orgcatalog"
)

const maxManifestBytes = 10 << 20

// PlanOptions are CLI flags applied on top of a manifest. PruneDefault yields
// to a type that states pruneMissing itself.
type PlanOptions struct {
	TypeOverride     string
	SourceOverride   string
	PruneDefault     *bool
	ReassignOverride *bool
}

// TypePlan is one validated catalog type sync operation ready for execution.
type TypePlan struct {
	Slug           string
	UpsertType     bool
	Name           string
	Description    string
	Source         string
	PruneMissing   bool
	ReassignSource bool
	Entries        []orgcatalog.SyncEntryInput
	PlannedLinks   int
	RedactedFields int
	syncBody       []byte
}

type rawManifest struct {
	Type           string        `json:"type" yaml:"type"`
	Name           string        `json:"name" yaml:"name"`
	Description    string        `json:"description" yaml:"description"`
	Source         string        `json:"source" yaml:"source"`
	PruneMissing   *bool         `json:"pruneMissing" yaml:"pruneMissing"`
	ReassignSource *bool         `json:"reassignSource" yaml:"reassignSource"`
	Entries        []rawEntry    `json:"entries" yaml:"entries"`
	Types          []rawTypeSpec `json:"types" yaml:"types"`
}

type rawTypeSpec struct {
	Slug           string     `json:"slug" yaml:"slug"`
	Name           string     `json:"name" yaml:"name"`
	Description    string     `json:"description" yaml:"description"`
	Source         string     `json:"source" yaml:"source"`
	PruneMissing   *bool      `json:"pruneMissing" yaml:"pruneMissing"`
	ReassignSource *bool      `json:"reassignSource" yaml:"reassignSource"`
	Entries        []rawEntry `json:"entries" yaml:"entries"`
}

type rawEntry struct {
	ExternalKey string        `json:"externalKey" yaml:"externalKey"`
	Name        string        `json:"name" yaml:"name"`
	Attributes  rawAttributes `json:"attributes" yaml:"attributes"`
	Links       []rawLink     `json:"links" yaml:"links"`
}

type rawLink struct {
	Relation   string `json:"relation" yaml:"relation"`
	TargetType string `json:"targetType" yaml:"targetType"`
	TargetKey  string `json:"targetKey" yaml:"targetKey"`
}

// BuildPlan decodes a YAML or JSON manifest and validates every type and entry
// upfront using internal/orgcatalog rules before any network call is made.
func BuildPlan(raw []byte, opts PlanOptions) ([]TypePlan, error) {
	manifest, err := decodeManifest(raw)
	if err != nil {
		return nil, err
	}
	if manifest.Types != nil {
		return buildMultiTypePlan(manifest, opts)
	}
	return buildSingleTypePlan(manifest, opts)
}

func decodeManifest(raw []byte) (rawManifest, error) {
	raw = bytes.TrimPrefix(raw, []byte{0xef, 0xbb, 0xbf})
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 {
		return rawManifest{}, errors.New("manifest is empty")
	}
	if json.Valid(trimmed) {
		if trimmed[0] != '{' {
			return rawManifest{}, errors.New("manifest must be a YAML or JSON object")
		}
		if err := rejectDuplicateKeys(json.NewDecoder(bytes.NewReader(trimmed))); err != nil {
			return rawManifest{}, fmt.Errorf("parse JSON manifest: %w", err)
		}
		var doc rawManifest
		dec := json.NewDecoder(bytes.NewReader(trimmed))
		dec.DisallowUnknownFields()
		dec.UseNumber()
		if err := dec.Decode(&doc); err != nil {
			return rawManifest{}, fmt.Errorf("parse JSON manifest: %w", err)
		}
		var trailing any
		if err := dec.Decode(&trailing); !errors.Is(err, io.EOF) {
			return rawManifest{}, errors.New("JSON manifest must contain a single object")
		}
		return doc, nil
	}
	var doc rawManifest
	dec := yaml.NewDecoder(bytes.NewReader(raw))
	dec.KnownFields(true)
	if err := dec.Decode(&doc); err != nil {
		if errors.Is(err, io.EOF) {
			return rawManifest{}, errors.New("manifest is empty")
		}
		return rawManifest{}, fmt.Errorf("parse YAML manifest: %w", err)
	}
	var trailing any
	if err := dec.Decode(&trailing); !errors.Is(err, io.EOF) {
		return rawManifest{}, errors.New("YAML manifest must contain a single document")
	}
	return doc, nil
}

// rejectDuplicateKeys refuses what encoding/json resolves by keeping the last
// value: a dropped entries list would be pruned. The YAML decoder already does.
func rejectDuplicateKeys(dec *json.Decoder) error {
	tok, err := dec.Token()
	open, nested := tok.(json.Delim)
	if err != nil || !nested {
		return err
	}
	seen := map[json.Token]bool{}
	for dec.More() {
		if open == '{' {
			key, err := dec.Token()
			if err != nil {
				return err
			}
			if seen[key] {
				return fmt.Errorf("duplicate key %q", key)
			}
			seen[key] = true
		}
		if err := rejectDuplicateKeys(dec); err != nil {
			return err
		}
	}
	_, err = dec.Token()
	return err
}

func buildMultiTypePlan(manifest rawManifest, opts PlanOptions) ([]TypePlan, error) {
	if len(manifest.Types) == 0 {
		return nil, errors.New("manifest \"types\" must contain at least one type")
	}
	if strings.TrimSpace(opts.TypeOverride) != "" {
		return nil, errors.New("--type cannot be used with a multi-type manifest")
	}
	if manifest.Type != "" || manifest.Name != "" || manifest.Description != "" || manifest.Entries != nil {
		return nil, errors.New("multi-type manifest cannot also set top-level type, name, description, or entries")
	}
	defaultSource := manifest.Source
	if strings.TrimSpace(opts.SourceOverride) != "" {
		defaultSource = opts.SourceOverride
	}
	seenSlugs := make(map[string]bool, len(manifest.Types))
	plans := make([]TypePlan, 0, len(manifest.Types))
	for i, item := range manifest.Types {
		slug := strings.TrimSpace(item.Slug)
		if slug == "" {
			return nil, fmt.Errorf("types[%d]: slug is required", i)
		}
		if seenSlugs[slug] {
			return nil, fmt.Errorf("types[%d]: duplicate catalog type slug %q", i, slug)
		}
		seenSlugs[slug] = true

		source := defaultSource
		if strings.TrimSpace(item.Source) != "" {
			source = item.Source
		}
		prune := resolveBool(manifest.PruneMissing, opts.PruneDefault, item.PruneMissing)
		reassign := resolveBool(manifest.ReassignSource, item.ReassignSource, opts.ReassignOverride)

		plan, err := validateTypePlan(slug, item.Name, item.Description, source, prune, reassign, item.Entries)
		if err != nil {
			return nil, fmt.Errorf("types[%d] (%s): %w", i, slug, err)
		}
		plans = append(plans, plan)
	}
	return orderByLinks(plans)
}

// orderByLinks moves a type ahead of the bundle types that link to it, because
// the server refuses links to entries it does not have yet. Declared order is
// kept otherwise.
func orderByLinks(plans []TypePlan) ([]TypePlan, error) {
	bySlug := make(map[string]TypePlan, len(plans))
	for _, plan := range plans {
		bySlug[plan.Slug] = plan
	}
	ordered := make([]TypePlan, 0, len(plans))
	done := make(map[string]bool, len(plans))
	var visit func(plan TypePlan, path []string) error
	visit = func(plan TypePlan, path []string) error {
		if done[plan.Slug] {
			return nil
		}
		if at := slices.Index(path, plan.Slug); at >= 0 {
			return fmt.Errorf("catalog types link to each other: %s; sync them in two runs, the first without those links",
				strings.Join(append(path[at:], plan.Slug), " -> "))
		}
		path = append(path, plan.Slug)
		for _, entry := range plan.Entries {
			for _, link := range entry.Links {
				target, inBundle := bySlug[link.TargetType]
				if !inBundle || link.TargetType == plan.Slug {
					continue
				}
				if err := visit(target, path); err != nil {
					return err
				}
			}
		}
		done[plan.Slug] = true
		ordered = append(ordered, plan)
		return nil
	}
	for _, plan := range plans {
		if err := visit(plan, nil); err != nil {
			return nil, err
		}
	}
	return ordered, nil
}

func buildSingleTypePlan(manifest rawManifest, opts PlanOptions) ([]TypePlan, error) {
	slug := strings.TrimSpace(manifest.Type)
	if strings.TrimSpace(opts.TypeOverride) != "" {
		slug = strings.TrimSpace(opts.TypeOverride)
	}
	if slug == "" {
		return nil, errors.New("catalog type slug is required (set \"type\" in manifest or pass --type)")
	}
	source := manifest.Source
	if strings.TrimSpace(opts.SourceOverride) != "" {
		source = opts.SourceOverride
	}
	prune := resolveBool(opts.PruneDefault, manifest.PruneMissing)
	reassign := resolveBool(manifest.ReassignSource, opts.ReassignOverride)

	plan, err := validateTypePlan(slug, manifest.Name, manifest.Description, source, prune, reassign, manifest.Entries)
	if err != nil {
		return nil, err
	}
	return []TypePlan{plan}, nil
}

func resolveBool(overrides ...*bool) bool {
	val := false
	for _, ov := range overrides {
		if ov != nil {
			val = *ov
		}
	}
	return val
}

func validateTypePlan(
	slug, name, description, source string,
	pruneMissing, reassignSource bool,
	rawEntries []rawEntry,
) (TypePlan, error) {
	trimmedName := strings.TrimSpace(name)
	trimmedDesc := strings.TrimSpace(description)
	upsertType := trimmedName != ""
	if !upsertType && trimmedDesc != "" {
		return TypePlan{}, errors.New("description requires name to upsert catalog type")
	}
	if upsertType {
		if err := orgcatalog.ValidateUpsertType(orgcatalog.UpsertTypeInput{
			Slug:        slug,
			Name:        name,
			Description: description,
		}); err != nil {
			return TypePlan{}, err
		}
	}
	if len(rawEntries) == 0 {
		return TypePlan{}, errors.New("entries must contain at least one entry")
	}
	entries, plannedLinks := convertEntries(rawEntries)
	normalizedSource, redactedFields, err := orgcatalog.ValidateSyncBatch(orgcatalog.SyncInput{
		TypeSlug:       slug,
		Source:         source,
		PruneMissing:   pruneMissing,
		ReassignSource: reassignSource,
		Entries:        entries,
	})
	if err != nil {
		return TypePlan{}, err
	}
	body, err := json.Marshal(syncEntriesPayload{
		Source:         normalizedSource,
		PruneMissing:   pruneMissing,
		ReassignSource: reassignSource,
		Entries:        entries,
	})
	if err != nil {
		return TypePlan{}, fmt.Errorf("encode entries: %w", err)
	}
	if int64(len(body)) > httpkit.DefaultBodyLimit {
		return TypePlan{}, fmt.Errorf("entries take %d bytes as JSON; the server accepts at most %d per type", len(body), httpkit.DefaultBodyLimit)
	}
	return TypePlan{
		Slug:           slug,
		UpsertType:     upsertType,
		Name:           trimmedName,
		Description:    trimmedDesc,
		Source:         normalizedSource,
		PruneMissing:   pruneMissing,
		ReassignSource: reassignSource,
		Entries:        entries,
		PlannedLinks:   plannedLinks,
		RedactedFields: redactedFields,
		syncBody:       body,
	}, nil
}

func convertEntries(rawEntries []rawEntry) ([]orgcatalog.SyncEntryInput, int) {
	entries := make([]orgcatalog.SyncEntryInput, 0, len(rawEntries))
	plannedLinks := 0
	for _, item := range rawEntries {
		links := make([]orgcatalog.SyncLinkInput, 0, len(item.Links))
		seenLinks := make(map[string]bool, len(item.Links))
		for _, link := range item.Links {
			links = append(links, orgcatalog.SyncLinkInput{
				Relation:   link.Relation,
				TargetType: link.TargetType,
				TargetKey:  link.TargetKey,
			})
			dedupeKey := link.Relation + "\x00" + link.TargetType + "\x00" + link.TargetKey
			if !seenLinks[dedupeKey] {
				seenLinks[dedupeKey] = true
				plannedLinks++
			}
		}
		entries = append(entries, orgcatalog.SyncEntryInput{
			ExternalKey: item.ExternalKey,
			Name:        item.Name,
			Attributes:  item.Attributes,
			Links:       links,
		})
	}
	return entries, plannedLinks
}

// rawAttributes holds attribute values as the HTTP API decodes them, whichever
// format the manifest uses.
type rawAttributes map[string]any

func (a *rawAttributes) UnmarshalYAML(unmarshal func(any) error) error {
	var fields map[string]attributeValue
	if err := unmarshal(&fields); err != nil {
		return err
	}
	*a = plainMap(fields)
	return nil
}

// attributeValue decodes one YAML value without changing how it was written:
// dates stay text and numbers keep every digit. The callback form of
// UnmarshalYAML keeps the decoder's alias-cycle and expansion limits.
type attributeValue struct{ value any }

type capturedNode struct{ *yaml.Node }

func (c *capturedNode) UnmarshalYAML(node *yaml.Node) error {
	c.Node = node
	return nil
}

func (v *attributeValue) UnmarshalYAML(unmarshal func(any) error) error {
	var node capturedNode
	if err := unmarshal(&node); err != nil {
		return err
	}
	switch {
	case node.Kind == yaml.MappingNode:
		var fields map[string]attributeValue
		if err := unmarshal(&fields); err != nil {
			return err
		}
		v.value = plainMap(fields)
	case node.Kind == yaml.SequenceNode:
		var items []attributeValue
		if err := unmarshal(&items); err != nil {
			return err
		}
		list := make([]any, len(items))
		for i, item := range items {
			list[i] = item.value
		}
		v.value = list
	case node.ShortTag() == "!!timestamp":
		v.value = node.Value
	case node.ShortTag() == "!!int", node.ShortTag() == "!!float":
		// YAML reads 0123 as octal and JSON has no .inf.
		if !json.Valid([]byte(node.Value)) {
			return fmt.Errorf("line %d: number is not valid JSON; quote this value", node.Line)
		}
		v.value = json.Number(node.Value)
	default:
		return unmarshal(&v.value)
	}
	return nil
}

func plainMap(fields map[string]attributeValue) map[string]any {
	out := make(map[string]any, len(fields))
	for key, field := range fields {
		out[key] = field.value
	}
	return out
}
