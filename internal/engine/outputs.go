// Declared-outputs projection: when a run flips to succeeded, each entry of
// the workflow's outputs map (name → template string) renders against the
// terminal context and the run input, and the result persists to
// runs.output_json. Output templates are user-visible, so secret/env
// references are masked before rendering — they must never resolve here.
package engine

import (
	"regexp"

	"github.com/johnny4young/janusly/internal/grammar"
)

var persistenceOnlyRef = regexp.MustCompile(`(?i)\{\{\s*(?:secret|env)\.[^}]+\s*\}\}`)

// projectOutputs renders every declared output template against
// {context, inputs}. Single-reference templates preserve native types;
// interpolated strings coerce, matching the template contract.
func projectOutputs(spec map[string]string, runContext map[string]any, runInput map[string]any, lookupCatalog grammar.CatalogLookupFunc) (map[string]any, error) {
	projected := make(map[string]any, len(spec))
	scope := map[string]any{"context": runContext, "inputs": runInput}
	opts := grammar.RenderOptions{LookupCatalog: lookupCatalog}
	for key, template := range spec {
		masked := persistenceOnlyRef.ReplaceAllString(template, "[redacted]")
		rendered, err := grammar.RenderTemplateWithRedactions(masked, scope, opts)
		if isCatalogUnavailable(err) {
			return nil, err
		}
		if err != nil {
			projected[key] = ""
			continue
		}
		projected[key] = rendered.Rendered
	}
	return projected, nil
}
