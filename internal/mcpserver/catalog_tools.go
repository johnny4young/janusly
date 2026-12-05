package mcpserver

import (
	"context"
	"errors"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/store"
)

type catalogListTypesArgs struct{}

type catalogLookupArgs struct {
	Type        string `json:"type" jsonschema:"catalog type slug (e.g. service, team)"`
	Key         string `json:"key" jsonschema:"external key of the catalog entry to resolve"`
	FallbackKey string `json:"fallbackKey,omitempty" jsonschema:"optional fallback external key tried if key is not found"`
	Path        string `json:"path,omitempty" jsonschema:"optional dot path with up to 2 relation hops and an attribute (e.g. owned_by.slack_channel)"`
}

func registerOrgCatalogTools(server *mcp.Server, deps Deps) {
	mcp.AddTool(server, readTool(
		"catalog.list_types", "List catalog types",
		"List the organization's context catalog types and their entry counts. Non-secret operational metadata only.",
	), func(ctx context.Context, _ *mcp.CallToolRequest, _ catalogListTypesArgs) (*mcp.CallToolResult, any, error) {
		return deps.at(ctx).listOrgCatalogTypes(ctx)
	})
	mcp.AddTool(server, readTool(
		"catalog.lookup", "Lookup catalog context",
		"Resolve an organization context catalog entry by type and key, optionally following up to 2 relation hops and reading an attribute. Never returns secrets.",
	), func(ctx context.Context, _ *mcp.CallToolRequest, args catalogLookupArgs) (*mcp.CallToolResult, any, error) {
		return deps.at(ctx).lookupOrgCatalog(ctx, args)
	})
}

func (d Deps) listOrgCatalogTypes(ctx context.Context) (*mcp.CallToolResult, any, error) {
	if allowed, message := d.guardTool(ctx, "catalog.list_types", "workflows.read"); !allowed {
		return expected(message)
	}
	types, err := orgcatalog.ListTypes(ctx, store.New(d.Pool), d.OrgID)
	if err != nil {
		return nil, nil, err
	}
	views := make([]map[string]any, 0, len(types))
	for _, item := range types {
		views = append(views, map[string]any{
			"id":          item.ID,
			"slug":        item.Slug,
			"name":        item.Name,
			"description": item.Description,
			"entryCount":  item.EntryCount,
			"createdAt":   item.CreatedAt.UTC().Format(time.RFC3339Nano),
			"updatedAt":   item.UpdatedAt.UTC().Format(time.RFC3339Nano),
		})
	}
	return ok(map[string]any{"types": views})
}

func (d Deps) lookupOrgCatalog(ctx context.Context, args catalogLookupArgs) (*mcp.CallToolResult, any, error) {
	if allowed, message := d.guardTool(ctx, "catalog.lookup", "workflows.read"); !allowed {
		return expected(message)
	}
	keys := []string{args.Key}
	if args.FallbackKey != "" {
		keys = append(keys, args.FallbackKey)
	}
	res, err := orgcatalog.LookupCoalesce(ctx, orgcatalog.NewStoreReader(store.New(d.Pool)), d.OrgID, args.Type, keys, args.Path, nil, false)
	if err != nil {
		if errors.Is(err, orgcatalog.ErrInvalidInput) || errors.Is(err, orgcatalog.ErrHopLimitExceeded) {
			return expected(err.Error())
		}
		return nil, nil, err
	}
	return ok(map[string]any{
		"found":         res.Found,
		"type":          res.Type,
		"key":           res.Key,
		"resolvedKey":   res.ResolvedKey,
		"path":          res.Path,
		"hops":          res.Hops,
		"cycleDetected": res.CycleDetected,
		"entry":         res.Entry,
		"value":         res.Value,
	})
}
