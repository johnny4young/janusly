package contract

import "github.com/johnny4young/janusly/internal/writegate"

// auditRefusedBy is the key a refused write's audit row names.
var auditRefusedBy = closedObj(map[string]any{
	"result": strEnum(writegate.RefusedResults), "key": str(),
}, "result", "key")

var auditPage = closedObj(map[string]any{
	"rows": arr(closedObj(map[string]any{
		"id": str(), "orgId": str(), "userId": nullableString(), "action": str(),
		"targetType": nullableString(), "targetId": nullableString(),
		"metadata":  nullable(obj(map[string]any{"refusedBy": auditRefusedBy})),
		"createdAt": nullableString(),
	}, "id", "orgId", "userId", "action", "targetType", "targetId", "metadata", "createdAt")),
	"nextCursor": nullableString(), "hasMore": boolT(),
}, "rows", "nextCursor", "hasMore")

var auditActivity = closedObj(map[string]any{
	"actor": str(), "since": str(), "until": str(),
	"calls": countT(), "writes": countT(), "refused": countT(),
}, "actor", "since", "until", "calls", "writes", "refused")
