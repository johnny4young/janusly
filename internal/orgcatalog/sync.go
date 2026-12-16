package orgcatalog

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"

	"github.com/johnny4young/janusly/internal/store"
)

// TypeView is the wire projection of one catalog type.
type TypeView struct {
	ID          string    `json:"id"`
	Slug        string    `json:"slug"`
	Name        string    `json:"name"`
	Description string    `json:"description"`
	EntryCount  int64     `json:"entryCount"`
	CreatedAt   time.Time `json:"createdAt"`
	UpdatedAt   time.Time `json:"updatedAt"`
}

// UpsertTypeInput describes a catalog type creation or metadata update.
type UpsertTypeInput struct {
	Slug        string
	Name        string
	Description string
}

// SyncLinkInput describes one directed outbound link for a synced entry.
type SyncLinkInput struct {
	Relation   string `json:"relation"`
	TargetType string `json:"targetType"`
	TargetKey  string `json:"targetKey"`
}

// SyncEntryInput describes one entry in a declarative sync batch.
type SyncEntryInput struct {
	ExternalKey string          `json:"externalKey"`
	Name        string          `json:"name"`
	Attributes  map[string]any  `json:"attributes"`
	Links       []SyncLinkInput `json:"links"`
}

// SyncInput is one declarative sync request for a single catalog type.
type SyncInput struct {
	TypeSlug     string
	Source       string
	PruneMissing bool
	// AllowEmptyPrune confirms that an empty batch with PruneMissing removes
	// every entry this source owns in the type.
	AllowEmptyPrune bool
	// ReassignSource lets the batch take over keys another source owns.
	ReassignSource bool
	Entries        []SyncEntryInput
}

// SourceOwner names an existing entry and the source that owns it.
type SourceOwner struct {
	ExternalKey string `json:"externalKey"`
	Source      string `json:"source"`
}

// SourceConflictError lists batch keys that another source already owns.
type SourceConflictError struct {
	Source string
	// Owners holds at most the first 10 conflicts; Total counts all of them.
	Owners []SourceOwner
	Total  int
}

func (e *SourceConflictError) Error() string {
	parts := make([]string, len(e.Owners))
	for i, owner := range e.Owners {
		parts[i] = fmt.Sprintf("%s (%s)", owner.ExternalKey, owner.Source)
	}
	msg := "entries owned by another source: " + strings.Join(parts, ", ")
	if extra := e.Total - len(e.Owners); extra > 0 {
		msg += fmt.Sprintf(" and %d more", extra)
	}
	return msg + fmt.Sprintf("; set reassignSource to move them to %q", e.Source)
}

func (e *SourceConflictError) Unwrap() error { return ErrSourceConflict }

// SyncResult summarizes an atomic sync operation.
type SyncResult struct {
	TypeSlug string `json:"typeSlug"`
	// Source is the normalized source the prune was scoped to.
	Source   string `json:"source"`
	Upserted int    `json:"upserted"`
	Pruned   int    `json:"pruned"`
	// PrunedInboundLinks counts links from entries outside the batch that the prune cascaded away.
	PrunedInboundLinks int `json:"prunedInboundLinks"`
	// Reassigned counts existing entries the batch took over from another source.
	Reassigned     int `json:"reassigned"`
	Links          int `json:"links"`
	RedactedFields int `json:"redactedFields"`
}

// ListTypes returns all catalog types for orgID ordered by slug with entry counts.
func ListTypes(ctx context.Context, q *store.Queries, orgID string) ([]TypeView, error) {
	rows, err := q.ListCatalogTypes(ctx, orgID)
	if err != nil {
		return nil, err
	}
	counts, err := q.CountCatalogEntriesByType(ctx, orgID)
	if err != nil {
		return nil, err
	}
	countByType := make(map[string]int64, len(counts))
	for _, row := range counts {
		countByType[row.TypeID] = row.EntryCount
	}
	out := make([]TypeView, 0, len(rows))
	for _, row := range rows {
		out = append(out, TypeView{
			ID:          row.ID,
			Slug:        row.Slug,
			Name:        row.Name,
			Description: row.Description,
			EntryCount:  countByType[row.ID],
			CreatedAt:   row.CreatedAt,
			UpdatedAt:   row.UpdatedAt,
		})
	}
	return out, nil
}

func prepareUpsertType(in UpsertTypeInput) (string, string, error) {
	if err := ValidateSlug(in.Slug); err != nil {
		return "", "", err
	}
	name, err := ValidateTypeName(in.Name)
	if err != nil {
		return "", "", err
	}
	description, err := ValidateDescription(in.Description)
	if err != nil {
		return "", "", err
	}
	return name, description, nil
}

// ValidateUpsertType checks a catalog type slug, name, and description without
// touching the database.
func ValidateUpsertType(in UpsertTypeInput) error {
	_, _, err := prepareUpsertType(in)
	return err
}

// UpsertType creates or updates one org-scoped catalog type.
func UpsertType(ctx context.Context, q *store.Queries, orgID string, newID func() string, in UpsertTypeInput) (TypeView, error) {
	if orgID == "" {
		return TypeView{}, fmt.Errorf("%w: orgID is required", ErrInvalidInput)
	}
	name, description, err := prepareUpsertType(in)
	if err != nil {
		return TypeView{}, err
	}
	row, err := q.UpsertCatalogType(ctx, store.UpsertCatalogTypeParams{
		ID:          newID(),
		OrgID:       orgID,
		Slug:        in.Slug,
		Name:        name,
		Description: description,
	})
	if err != nil {
		return TypeView{}, err
	}
	counts, err := q.CountCatalogEntriesByType(ctx, orgID)
	if err != nil {
		return TypeView{}, err
	}
	var entryCount int64
	for _, item := range counts {
		if item.TypeID == row.ID {
			entryCount = item.EntryCount
			break
		}
	}
	return TypeView{
		ID:          row.ID,
		Slug:        row.Slug,
		Name:        row.Name,
		Description: row.Description,
		EntryCount:  entryCount,
		CreatedAt:   row.CreatedAt,
		UpdatedAt:   row.UpdatedAt,
	}, nil
}

// ListEntries returns one page of entries and their outbound links for a type.
func ListEntries(ctx context.Context, q *store.Queries, orgID, typeSlug string, limit, offset int32) (TypeView, []Entry, error) {
	if err := ValidateSlug(typeSlug); err != nil {
		return TypeView{}, nil, err
	}
	if limit <= 0 {
		limit = DefaultListLimit
	}
	if limit > MaxListLimit {
		limit = MaxListLimit
	}
	if offset < 0 {
		offset = 0
	}
	catType, err := q.GetCatalogTypeBySlug(ctx, store.GetCatalogTypeBySlugParams{OrgID: orgID, Slug: typeSlug})
	if errors.Is(err, pgx.ErrNoRows) {
		return TypeView{}, nil, ErrTypeNotFound
	}
	if err != nil {
		return TypeView{}, nil, err
	}
	counts, err := q.CountCatalogEntriesByType(ctx, orgID)
	if err != nil {
		return TypeView{}, nil, err
	}
	var entryCount int64
	for _, item := range counts {
		if item.TypeID == catType.ID {
			entryCount = item.EntryCount
			break
		}
	}
	typeView := TypeView{
		ID:          catType.ID,
		Slug:        catType.Slug,
		Name:        catType.Name,
		Description: catType.Description,
		EntryCount:  entryCount,
		CreatedAt:   catType.CreatedAt,
		UpdatedAt:   catType.UpdatedAt,
	}
	rows, err := q.ListCatalogEntriesByType(ctx, store.ListCatalogEntriesByTypeParams{
		OrgID: orgID, TypeID: catType.ID, Limit: limit, Offset: offset,
	})
	if err != nil {
		return TypeView{}, nil, err
	}
	entryIDs := make([]string, 0, len(rows))
	for _, row := range rows {
		entryIDs = append(entryIDs, row.ID)
	}
	linksByEntry := map[string][]LinkView{}
	if len(entryIDs) > 0 {
		linkRows, err := q.ListCatalogLinksFromEntries(ctx, store.ListCatalogLinksFromEntriesParams{
			OrgID: orgID, Column2: entryIDs,
		})
		if err != nil {
			return TypeView{}, nil, err
		}
		for _, link := range linkRows {
			linksByEntry[link.FromEntryID] = append(linksByEntry[link.FromEntryID], LinkView{
				Relation:   link.Relation,
				TargetType: link.ToTypeSlug,
				TargetKey:  link.ToExternalKey,
				TargetName: link.ToName,
			})
		}
	}
	entries := make([]Entry, 0, len(rows))
	for _, row := range rows {
		links := linksByEntry[row.ID]
		if links == nil {
			links = []LinkView{}
		}
		entries = append(entries, Entry{
			ID:          row.ID,
			Type:        catType.Slug,
			ExternalKey: row.ExternalKey,
			Name:        row.Name,
			Attributes:  decodeSanitizedAttributes(row.AttributesJson),
			Links:       links,
			Source:      row.Source,
			CreatedAt:   row.CreatedAt,
			UpdatedAt:   row.UpdatedAt,
		})
	}
	return typeView, entries, nil
}

type validatedEntry struct {
	externalKey string
	name        string
	attrsJSON   json.RawMessage
	links       []SyncLinkInput
}

func prepareSyncBatch(in SyncInput) (string, []validatedEntry, int, error) {
	if err := ValidateSlug(in.TypeSlug); err != nil {
		return "", nil, 0, err
	}
	source, err := ValidateSource(in.Source)
	if err != nil {
		return "", nil, 0, err
	}
	if in.PruneMissing && len(in.Entries) == 0 && !in.AllowEmptyPrune {
		return "", nil, 0, fmt.Errorf("%w: pruneMissing with no entries deletes every entry from source %q; set allowEmptyPrune to confirm", ErrInvalidInput, source)
	}
	if len(in.Entries) > MaxSyncEntries {
		return "", nil, 0, fmt.Errorf("%w: batch size %d exceeds maximum %d entries", ErrInvalidInput, len(in.Entries), MaxSyncEntries)
	}
	seenKeys := make(map[string]bool, len(in.Entries))
	prepared := make([]validatedEntry, 0, len(in.Entries))
	totalRedacted := 0
	for i, entry := range in.Entries {
		if err := ValidateExternalKey(entry.ExternalKey); err != nil {
			return "", nil, 0, fmt.Errorf("entries[%d]: %w", i, err)
		}
		if seenKeys[entry.ExternalKey] {
			return "", nil, 0, fmt.Errorf("%w: duplicate externalKey %q in sync batch", ErrInvalidInput, entry.ExternalKey)
		}
		seenKeys[entry.ExternalKey] = true
		name, err := ValidateEntryName(entry.Name)
		if err != nil {
			return "", nil, 0, fmt.Errorf("entries[%d]: %w", i, err)
		}
		cleanAttrs, redacted, err := SanitizeAttributes(entry.Attributes)
		if err != nil {
			return "", nil, 0, fmt.Errorf("entries[%d]: %w", i, err)
		}
		totalRedacted += redacted
		attrsJSON, err := json.Marshal(cleanAttrs)
		if err != nil {
			return "", nil, 0, fmt.Errorf("entries[%d]: %w: encode attributes", i, ErrInvalidInput)
		}
		if len(entry.Links) > MaxLinksPerEntry {
			return "", nil, 0, fmt.Errorf("entries[%d]: %w: exceeds maximum %d links", i, ErrInvalidInput, MaxLinksPerEntry)
		}
		for j, link := range entry.Links {
			if err := ValidateRelation(link.Relation); err != nil {
				return "", nil, 0, fmt.Errorf("entries[%d].links[%d]: %w", i, j, err)
			}
			if err := ValidateSlug(link.TargetType); err != nil {
				return "", nil, 0, fmt.Errorf("entries[%d].links[%d]: targetType: %w", i, j, err)
			}
			if err := ValidateExternalKey(link.TargetKey); err != nil {
				return "", nil, 0, fmt.Errorf("entries[%d].links[%d]: targetKey: %w", i, j, err)
			}
		}
		prepared = append(prepared, validatedEntry{
			externalKey: entry.ExternalKey,
			name:        name,
			attrsJSON:   attrsJSON,
			links:       entry.Links,
		})
	}
	return source, prepared, totalRedacted, nil
}

// ValidateSyncBatch runs the same validation and secret-redaction check as
// SyncEntries without touching the database.
func ValidateSyncBatch(in SyncInput) (string, int, error) {
	source, _, redacted, err := prepareSyncBatch(in)
	return source, redacted, err
}

// SyncEntries atomically upserts entries, optionally prunes the source's own
// omitted entries of the same type, and replaces outbound links. Callers must pass a tx-bound *store.Queries.
func SyncEntries(ctx context.Context, q *store.Queries, orgID string, newID func() string, in SyncInput) (SyncResult, error) {
	if orgID == "" {
		return SyncResult{}, fmt.Errorf("%w: orgID is required", ErrInvalidInput)
	}
	source, prepared, redactedFields, err := prepareSyncBatch(in)
	if err != nil {
		return SyncResult{}, err
	}
	catType, err := q.LockCatalogTypeBySlug(ctx, store.LockCatalogTypeBySlugParams{OrgID: orgID, Slug: in.TypeSlug})
	if errors.Is(err, pgx.ErrNoRows) {
		return SyncResult{}, ErrTypeNotFound
	}
	if err != nil {
		return SyncResult{}, err
	}
	// Key order keeps concurrent syncs that share entries from deadlocking.
	slices.SortFunc(prepared, func(a, b validatedEntry) int { return strings.Compare(a.externalKey, b.externalKey) })

	keys := make([]string, 0, len(prepared))
	for _, item := range prepared {
		keys = append(keys, item.externalKey)
	}
	// The type lock above keeps ownership stable until the upserts run.
	owned, err := q.ListCatalogEntriesOwnedByOtherSources(ctx, store.ListCatalogEntriesOwnedByOtherSourcesParams{
		OrgID: orgID, TypeID: catType.ID, Source: source, Keys: keys,
	})
	if err != nil {
		return SyncResult{}, err
	}
	if len(owned) > 0 && !in.ReassignSource {
		owners := make([]SourceOwner, 0, min(len(owned), maxReportedOwners))
		for _, row := range owned[:cap(owners)] {
			owners = append(owners, SourceOwner{ExternalKey: row.ExternalKey, Source: row.Source})
		}
		return SyncResult{}, &SourceConflictError{Source: source, Owners: owners, Total: len(owned)}
	}

	entryIDs := make([]string, len(prepared))
	for i, item := range prepared {
		row, err := q.UpsertCatalogEntry(ctx, store.UpsertCatalogEntryParams{
			ID:             newID(),
			OrgID:          orgID,
			TypeID:         catType.ID,
			ExternalKey:    item.externalKey,
			Name:           item.name,
			AttributesJson: item.attrsJSON,
			Source:         source,
		})
		if err != nil {
			return SyncResult{}, err
		}
		entryIDs[i] = row.ID
	}

	var pruned store.DeleteCatalogEntriesAndCountInboundLinksRow
	if in.PruneMissing {
		doomedIDs, err := q.LockPrunableCatalogEntries(ctx, store.LockPrunableCatalogEntriesParams{
			OrgID: orgID, TypeID: catType.ID, Source: source, Keys: keys,
		})
		if err != nil {
			return SyncResult{}, err
		}
		if len(doomedIDs) > 0 {
			pruned, err = q.DeleteCatalogEntriesAndCountInboundLinks(ctx, store.DeleteCatalogEntriesAndCountInboundLinksParams{
				OrgID: orgID, Ids: doomedIDs, BatchIds: entryIDs,
			})
			if err != nil {
				return SyncResult{}, err
			}
		}
	}

	type targetKey struct{ slug, key string }
	resolvedTargets := make(map[targetKey]string)
	totalLinks := 0
	for i, item := range prepared {
		fromID := entryIDs[i]
		if err := q.DeleteCatalogLinksFromEntry(ctx, store.DeleteCatalogLinksFromEntryParams{
			OrgID: orgID, FromEntryID: fromID,
		}); err != nil {
			return SyncResult{}, err
		}
		seenLink := make(map[string]bool, len(item.links))
		for _, link := range item.links {
			tk := targetKey{slug: link.TargetType, key: link.TargetKey}
			toID, cached := resolvedTargets[tk]
			if !cached {
				targetRow, err := q.GetCatalogEntryByKey(ctx, store.GetCatalogEntryByKeyParams{
					OrgID: orgID, Slug: link.TargetType, ExternalKey: link.TargetKey,
				})
				if errors.Is(err, pgx.ErrNoRows) {
					return SyncResult{}, fmt.Errorf("%w: %s:%s", ErrUnknownLinkTarget, link.TargetType, link.TargetKey)
				}
				if err != nil {
					return SyncResult{}, err
				}
				toID = targetRow.ID
				resolvedTargets[tk] = toID
			}
			dedupeKey := link.Relation + "\x00" + toID
			if seenLink[dedupeKey] {
				continue
			}
			seenLink[dedupeKey] = true
			if err := q.InsertCatalogLink(ctx, store.InsertCatalogLinkParams{
				ID:          newID(),
				OrgID:       orgID,
				FromEntryID: fromID,
				Relation:    link.Relation,
				ToEntryID:   toID,
			}); err != nil {
				// A concurrent sync of the target's type pruned it after we resolved it.
				var pgErr *pgconn.PgError
				if errors.As(err, &pgErr) && pgErr.Code == "23503" {
					return SyncResult{}, fmt.Errorf("%w: %s:%s", ErrUnknownLinkTarget, link.TargetType, link.TargetKey)
				}
				return SyncResult{}, err
			}
			totalLinks++
		}
	}

	return SyncResult{
		TypeSlug:           catType.Slug,
		Source:             source,
		Upserted:           len(prepared),
		Pruned:             int(pruned.Pruned),
		PrunedInboundLinks: int(pruned.InboundLinks),
		Reassigned:         len(owned),
		Links:              totalLinks,
		RedactedFields:     redactedFields,
	}, nil
}
