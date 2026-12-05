// The org-scoped context catalog read tool: catalog.lookup. Its execution
// requires engine context (org scope + store), so the tool-node executor
// intercepts it before generic dispatch.
package tools

import (
	"context"
	"fmt"

	"github.com/johnny4young/janusly/internal/orgcatalog"
)

const catalogDefaultMaxBytes = 16 << 10

func validateCatalogLookupInput(input map[string]any, options InputValidationOptions) error {
	if raw, present := input["type"]; present && !isDeferredWholeTemplate(raw, options) {
		if err := orgcatalog.ValidateSlug(raw.(string)); err != nil {
			return fmt.Errorf("type: %w", err)
		}
	}
	if raw, present := input["key"]; present && !isDeferredWholeTemplate(raw, options) {
		if err := orgcatalog.ValidateExternalKey(raw.(string)); err != nil {
			return fmt.Errorf("key: %w", err)
		}
	}
	if raw, present := input["fallbackKey"]; present && !isDeferredWholeTemplate(raw, options) {
		if key := raw.(string); key != "" {
			if err := orgcatalog.ValidateExternalKey(key); err != nil {
				return fmt.Errorf("fallbackKey: %w", err)
			}
		}
	}
	if raw, present := input["path"]; present && !isDeferredWholeTemplate(raw, options) {
		if _, err := orgcatalog.ValidateLookupPath(raw.(string)); err != nil {
			return fmt.Errorf("path: %w", err)
		}
	}
	if raw, present := input["default"]; present && !isDeferredWholeTemplate(raw, options) {
		if err := validateBoundedJSONValue(raw, catalogDefaultMaxBytes); err != nil {
			return fmt.Errorf("default: %w", err)
		}
	}
	return nil
}

func catalogTools() []Definition {
	engineOnly := func(context.Context, map[string]any) (map[string]any, error) {
		return nil, fmt.Errorf("catalog.lookup requires engine context")
	}
	return []Definition{
		{
			Name:        "catalog.lookup",
			Description: "Resolve operational metadata (owners, channels, approvers) from the organization's context catalog by type, key, optional fallbackKey, and optional bounded relation path (max 2 hops).",
			Required:    []string{"type", "key"},
			Optional:    []string{"fallbackKey", "path", "default"},
			Fields: []Field{
				{Name: "type", Type: "string", Required: true},
				{Name: "key", Type: "string", Required: true},
				{Name: "fallbackKey", Type: "string"},
				{Name: "path", Type: "string"},
				{Name: "default", Type: "json"},
			},
			InputExample: map[string]any{
				"type":        "service",
				"key":         "payments",
				"fallbackKey": "default",
				"path":        "owned_by.slack_channel",
				"default":     "#ops-triage",
			},
			Validate:  validateCatalogLookupInput,
			WriteSide: false,
			Execute:   engineOnly,
		},
	}
}
