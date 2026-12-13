package contract

var catalogType = closedObj(map[string]any{
	"id":          str(),
	"slug":        str(),
	"name":        str(),
	"description": str(),
	"entryCount":  countT(),
	"createdAt":   str(),
	"updatedAt":   str(),
}, "id", "slug", "name", "description", "entryCount", "createdAt", "updatedAt")

var catalogLink = closedObj(map[string]any{
	"relation":   str(),
	"targetType": str(),
	"targetKey":  str(),
	"targetName": str(),
}, "relation", "targetType", "targetKey", "targetName")

var catalogEntry = closedObj(map[string]any{
	"id":          str(),
	"type":        str(),
	"externalKey": str(),
	"name":        str(),
	"attributes":  catalogAttributes,
	"links":       arr(catalogLink),
	"source":      str(),
	"createdAt":   str(),
	"updatedAt":   str(),
}, "id", "type", "externalKey", "name", "attributes", "links", "source", "createdAt", "updatedAt")

var catalogEntrySummary = closedObj(map[string]any{
	"id":          str(),
	"type":        str(),
	"externalKey": str(),
	"name":        str(),
	"attributes":  catalogAttributes,
	"source":      str(),
}, "id", "type", "externalKey", "name", "attributes", "source")

var catalogTypeUpsertRequest = closedObj(map[string]any{
	"name":        map[string]any{"type": "string", "minLength": 1, "maxLength": 120},
	"description": map[string]any{"type": "string", "maxLength": 500},
}, "name")

var catalogSyncLinkInput = closedObj(map[string]any{
	"relation":   map[string]any{"type": "string", "minLength": 1, "maxLength": 64},
	"targetType": map[string]any{"type": "string", "minLength": 1, "maxLength": 64},
	"targetKey":  map[string]any{"type": "string", "minLength": 1, "maxLength": 128},
}, "relation", "targetType", "targetKey")

var catalogSyncEntryInput = closedObj(map[string]any{
	"externalKey": map[string]any{"type": "string", "minLength": 1, "maxLength": 128},
	"name":        map[string]any{"type": "string", "minLength": 1, "maxLength": 200},
	"attributes":  catalogAttributes,
	"links":       cappedArr(catalogSyncLinkInput, 50),
}, "externalKey", "name")

var catalogSyncRequest = closedObj(map[string]any{
	"source":          map[string]any{"type": "string", "maxLength": 64},
	"pruneMissing":    boolT(),
	"allowEmptyPrune": boolT(),
	"reassignSource":  boolT(),
	"entries":         map[string]any{"type": "array", "items": catalogSyncEntryInput, "maxItems": 500},
}, "entries")

var catalogSyncResult = closedObj(map[string]any{
	"typeSlug":           str(),
	"upserted":           countT(),
	"pruned":             countT(),
	"prunedInboundLinks": countT(),
	"reassigned":         countT(),
	"links":              countT(),
	"redactedFields":     countT(),
}, "typeSlug", "upserted", "pruned", "prunedInboundLinks", "reassigned", "links", "redactedFields")

var catalogLookupResponse = closedObj(map[string]any{
	"found":         boolT(),
	"type":          str(),
	"key":           str(),
	"resolvedKey":   nullableString(),
	"path":          str(),
	"hops":          countT(),
	"cycleDetected": boolT(),
	"entry":         nullable(catalogEntrySummary),
	"value":         catalogLookupValue,
}, "found", "type", "key", "resolvedKey", "path", "hops", "cycleDetected", "entry", "value")
