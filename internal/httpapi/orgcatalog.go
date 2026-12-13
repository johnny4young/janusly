package httpapi

import (
	"errors"
	"net/http"
	"strconv"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/auth"
	"github.com/johnny4young/janusly/internal/httpkit"
	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/store"
)

const (
	auditActionCatalogTypeUpserted  audit.Action = "catalog.type.upserted"
	auditActionCatalogEntriesSynced audit.Action = "catalog.entries.synced"
)

func init() {
	audit.RegisterRuntimeAction(auditActionCatalogTypeUpserted)
	audit.RegisterRuntimeAction(auditActionCatalogEntriesSynced)
}

func (s *V1Server) mountOrgCatalogRoutes(mux *http.ServeMux) {
	s.route(mux, "GET /v1/catalog/types", routeGate{auth.RoleViewer, "workflows.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.listCatalogTypesCore(r, rc))
	})
	s.route(mux, "PUT /v1/catalog/types/{slug}", routeGate{auth.RoleAdmin, "org.config.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.upsertCatalogTypeCore(r, rc, r.PathValue("slug")))
	})
	s.route(mux, "GET /v1/catalog/types/{slug}/entries", routeGate{auth.RoleViewer, "workflows.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.listCatalogEntriesCore(r, rc, r.PathValue("slug")))
	})
	s.route(mux, "PUT /v1/catalog/types/{slug}/entries/sync", routeGate{auth.RoleAdmin, "org.config.write"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.syncCatalogEntriesCore(r, rc, r.PathValue("slug")))
	})
	s.route(mux, "GET /v1/catalog/lookup", routeGate{auth.RoleViewer, "workflows.read"}, func(w http.ResponseWriter, r *http.Request, rc v1Request) {
		writeVersioned(w, rc.id, s.catalogLookupCore(r, rc))
	})
}

func catalogTypeWire(t orgcatalog.TypeView) map[string]any {
	return map[string]any{
		"id":          t.ID,
		"slug":        t.Slug,
		"name":        t.Name,
		"description": t.Description,
		"entryCount":  t.EntryCount,
		"createdAt":   t.CreatedAt.UTC().Format(time.RFC3339Nano),
		"updatedAt":   t.UpdatedAt.UTC().Format(time.RFC3339Nano),
	}
}

func catalogEntryWire(e orgcatalog.Entry) map[string]any {
	links := make([]map[string]any, 0, len(e.Links))
	for _, link := range e.Links {
		links = append(links, map[string]any{
			"relation":   link.Relation,
			"targetType": link.TargetType,
			"targetKey":  link.TargetKey,
			"targetName": link.TargetName,
		})
	}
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
		"links":       links,
		"source":      e.Source,
		"createdAt":   e.CreatedAt.UTC().Format(time.RFC3339Nano),
		"updatedAt":   e.UpdatedAt.UTC().Format(time.RFC3339Nano),
	}
}

func (s *V1Server) listCatalogTypesCore(r *http.Request, rc v1Request) opResult {
	types, err := orgcatalog.ListTypes(r.Context(), store.New(s.pool), rc.orgID)
	if err != nil {
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	out := make([]map[string]any, 0, len(types))
	for _, item := range types {
		out = append(out, catalogTypeWire(item))
	}
	return opOK(map[string]any{"types": out})
}

type upsertCatalogTypeRequest struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (s *V1Server) upsertCatalogTypeCore(r *http.Request, rc v1Request, slug string) opResult {
	var body upsertCatalogTypeRequest
	if err := decodeBodyBounded(r, &body, 32<<10); err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			return opError(http.StatusRequestEntityTooLarge, "server_request_failed", "Request body too large", nil)
		}
		return opError(http.StatusBadRequest, "catalog_type_invalid", "Invalid JSON body", nil)
	}
	var view orgcatalog.TypeView
	err := s.audit.WithAuditTx(r.Context(), s.pool, rc.authContext, func(tx pgx.Tx, txAudit audit.TxAudit) error {
		var txErr error
		view, txErr = orgcatalog.UpsertType(r.Context(), store.New(tx), rc.orgID, s.newID, orgcatalog.UpsertTypeInput{
			Slug:        slug,
			Name:        body.Name,
			Description: body.Description,
		})
		if txErr != nil {
			return txErr
		}
		return txAudit(auditActionCatalogTypeUpserted, audit.Options{
			TargetType: "catalog_type",
			TargetID:   view.Slug,
			Metadata: map[string]any{
				"slug": view.Slug,
				"name": view.Name,
			},
		})
	})
	if err != nil {
		if errors.Is(err, orgcatalog.ErrInvalidInput) {
			return opError(http.StatusBadRequest, "catalog_type_invalid", err.Error(), nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(map[string]any{"type": catalogTypeWire(view)})
}

func (s *V1Server) listCatalogEntriesCore(r *http.Request, rc v1Request, slug string) opResult {
	limit := int32(orgcatalog.DefaultListLimit)
	if raw := r.URL.Query().Get("limit"); raw != "" {
		parsed, err := parsePositiveInt(raw, orgcatalog.MaxListLimit)
		if err != nil {
			return opError(http.StatusBadRequest, "catalog_query_invalid", "limit must be a positive integer", nil)
		}
		limit = int32(parsed)
	}
	var offset int32
	if raw := r.URL.Query().Get("offset"); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil || parsed < 0 || parsed > 100_000 {
			return opError(http.StatusBadRequest, "catalog_query_invalid", "offset must be a non-negative integer", nil)
		}
		offset = int32(parsed)
	}
	typeView, entries, err := orgcatalog.ListEntries(r.Context(), store.New(s.pool), rc.orgID, slug, limit, offset)
	if err != nil {
		switch {
		case errors.Is(err, orgcatalog.ErrInvalidInput):
			return opError(http.StatusBadRequest, "catalog_type_invalid", err.Error(), nil)
		case errors.Is(err, orgcatalog.ErrTypeNotFound):
			return opError(http.StatusNotFound, "catalog_type_not_found", "Catalog type not found", nil)
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
	}
	out := make([]map[string]any, 0, len(entries))
	for _, entry := range entries {
		out = append(out, catalogEntryWire(entry))
	}
	return opOK(map[string]any{
		"type":    catalogTypeWire(typeView),
		"entries": out,
	})
}

type syncCatalogEntriesRequest struct {
	Source          string                      `json:"source"`
	PruneMissing    bool                        `json:"pruneMissing"`
	AllowEmptyPrune bool                        `json:"allowEmptyPrune"`
	ReassignSource  bool                        `json:"reassignSource"`
	Entries         []orgcatalog.SyncEntryInput `json:"entries"`
}

func (s *V1Server) syncCatalogEntriesCore(r *http.Request, rc v1Request, slug string) opResult {
	var body syncCatalogEntriesRequest
	if err := httpkit.DecodeBodyNumbers(r, &body); err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			return opError(http.StatusRequestEntityTooLarge, "server_request_failed", "Request body too large", nil)
		}
		return opError(http.StatusBadRequest, "catalog_sync_invalid", "Invalid JSON body", nil)
	}
	if body.Entries == nil {
		return opError(http.StatusBadRequest, "catalog_sync_invalid", "entries is required", nil)
	}
	var result orgcatalog.SyncResult
	// Each attempt is a fresh transaction, so a deadlock victim replays cleanly.
	err := orgcatalog.RetryContended(r.Context(), func() error {
		return s.audit.WithAuditTx(r.Context(), s.pool, rc.authContext, func(tx pgx.Tx, txAudit audit.TxAudit) error {
			var txErr error
			result, txErr = orgcatalog.SyncEntries(r.Context(), store.New(tx), rc.orgID, s.newID, orgcatalog.SyncInput{
				TypeSlug:        slug,
				Source:          body.Source,
				PruneMissing:    body.PruneMissing,
				AllowEmptyPrune: body.AllowEmptyPrune,
				ReassignSource:  body.ReassignSource,
				Entries:         body.Entries,
			})
			if txErr != nil {
				return txErr
			}
			return txAudit(auditActionCatalogEntriesSynced, audit.Options{
				TargetType: "catalog_type",
				TargetID:   result.TypeSlug,
				Metadata: map[string]any{
					"slug":               result.TypeSlug,
					"upserted":           result.Upserted,
					"pruned":             result.Pruned,
					"prunedInboundLinks": result.PrunedInboundLinks,
					"reassigned":         result.Reassigned,
					"links":              result.Links,
					"source":             result.Source,
					"pruneMissing":       body.PruneMissing,
					"allowEmptyPrune":    body.AllowEmptyPrune,
					"reassignSource":     body.ReassignSource,
					"redactedFields":     result.RedactedFields,
				},
			})
		})
	})
	if err != nil {
		var conflict *orgcatalog.SourceConflictError
		switch {
		case errors.Is(err, orgcatalog.ErrTypeNotFound):
			return opError(http.StatusNotFound, "catalog_type_not_found", "Catalog type not found", nil)
		case errors.As(err, &conflict):
			return opError(http.StatusConflict, "catalog_source_conflict", err.Error(), map[string]any{"owners": conflict.Owners, "total": conflict.Total})
		case errors.Is(err, orgcatalog.ErrInvalidInput), errors.Is(err, orgcatalog.ErrUnknownLinkTarget):
			return opError(http.StatusBadRequest, "catalog_sync_invalid", err.Error(), nil)
		case orgcatalog.IsContended(err):
			busy := opError(http.StatusServiceUnavailable, "catalog_sync_contended", "Catalog sync collided with a concurrent sync; retry", nil)
			busy.retryAfterSec = 1
			return busy
		default:
			return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
		}
	}
	return opOK(map[string]any{
		"typeSlug":           result.TypeSlug,
		"upserted":           result.Upserted,
		"pruned":             result.Pruned,
		"prunedInboundLinks": result.PrunedInboundLinks,
		"reassigned":         result.Reassigned,
		"links":              result.Links,
		"redactedFields":     result.RedactedFields,
	})
}

func (s *V1Server) catalogLookupCore(r *http.Request, rc v1Request) opResult {
	query := r.URL.Query()
	typeSlug := query.Get("type")
	key := query.Get("key")
	fallbackKey := query.Get("fallbackKey")
	path := query.Get("path")

	keys := []string{key}
	if fallbackKey != "" {
		keys = append(keys, fallbackKey)
	}
	res, err := orgcatalog.LookupCoalesce(r.Context(), orgcatalog.NewStoreReader(store.New(s.pool)), rc.orgID, typeSlug, keys, path, nil, false)
	if err != nil {
		if errors.Is(err, orgcatalog.ErrInvalidInput) || errors.Is(err, orgcatalog.ErrHopLimitExceeded) {
			return opError(http.StatusBadRequest, "catalog_lookup_invalid", err.Error(), nil)
		}
		return opError(http.StatusInternalServerError, "internal_error", "Internal error", nil)
	}
	return opOK(map[string]any{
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
