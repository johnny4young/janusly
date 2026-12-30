# MCP client

`rust/crates/janusly-server/src/mcp_client.rs` (backed by
`rust/crates/janusly-db/src/mcp.rs` and `rust/crates/janusly-server/src/routes/mcp.rs`)
lets workflow tasks consume external MCP tools over stdio,
Streamable HTTP, or SSE.

Network transports use the shared outbound HTTP policy with strict origin
pinning and no redirect following. Specifically:

- HTTP and SSE MCP transports never follow HTTP redirects (including same-origin
  `307` hops such as `/mcp` → `/mcp/`); configure the final endpoint URL.
- SSE servers that announce an `endpoint` event pointing to a different origin
  (scheme, hostname, or port) fail closed even when no `envRefs` are attached.
- Remote `http://` URLs are rejected at registration (`POST /mcp/connections`)
  and at runtime when `envRefs` are configured unless
  `ALLOW_PRIVATE_HTTP_TARGETS=true` is set. Loopback IP literals (`127.0.0.1`,
  `::1`) pass this check, but the outbound policy still blocks connecting to
  them without that setting.
- URLs with embedded `userinfo` credentials are rejected at registration and at
  runtime with `envRefs`; pass credentials through `envRefs` headers instead.

Stdio uses an operator command allowlist, bounded environment, lifetime, stderr,
working directory, and platform resource limits. A server that passes the stderr
cap is stopped; an answer it already gave still counts, and the run records an
`mcp.sandbox.terminated` event.

An answer has exactly these fields: `output.isError`, `output.text` (the first
text), `output.structuredContent` and `output.raw` (the whole result). Read any
other part from `raw`, for example `output.raw.content`. A result field that the
protocol does not define is dropped, and a warning in the log names it. A result
or a content item that does not follow the protocol fails the step; a
write-capable call may have written by then, so it is not retried. An answer over the
1,000,000-byte limit of a stored step is replaced by a truncation marker, as for
any other step. The input check knows required fields, property types and `additionalProperties: false`. A schema part
it does not know, such as `patternProperties` or `$ref`, is left to the server.

Discovery results are validated and bounded before storage. Tool input and
output pass schema checks. A write-capable tool requires process consent,
tenant consent, and a non-validation run.

Connection `envRefs` use one closed
`Record<string, { kind: "env", name: string }>` contract, capped at 64 entries
and 64 KiB. Creation canonicalizes that shape; execution, discovery, workflow
readiness, and credential health all decode it through the same parser.
Malformed persisted references never disappear into an apparently
credential-free connection: calls and readiness fail closed, while the health
inventory marks the connection unhealthy. Tenant-scoped database failures are
errors, not empty-success readiness projections. Error payloads may identify
the operator-owned reference key but never the deployment environment-variable
name or its value.

## Approved definitions

An admin approves a tool's definition, not its name. Discovery stores a SHA-256
of the title, description, input and output schemas and annotations. When a
later discovery finds another one for a tool that was enabled, exposed to AI or
marked read-only, the tool goes back to disabled, write-side and hidden from
AI, with `reviewRequired: true`, and `mcp.tool.definition_changed` records which
parts changed, both hashes and the previous flags, never the server's text.
Workflow steps that call it fail until an admin enables it again. A tool nobody
approved is refreshed in place.

`POST /mcp/connections/{alias}/tools/{toolName}` accepts the `definitionSha256`
that `GET …/tools` returned, and answers `409 mcp_tool_definition_changed` when
it is no longer the stored one, so an approval can't land on a definition the
admin didn't see. Definitions are compared when a connection is created or
rediscovered, not before each call, and a tool the server stops listing keeps
its stored definition and flags.

## AI authoring exposure

Discovery does not make a tool visible to AI by itself. A connection must be
enabled and opted into `exposeToAi`; each descriptor must independently be
enabled and opted in too. Workflow generation receives only that tenant-scoped
intersection, in stable alias/name order. `GET /mcp/connections` counts, per
connection, its tools, the enabled ones, the enabled ones shown to the AI (none
when the connection is not exposed) and the enabled write-side ones.

The prompt projection is deliberately smaller than the stored MCP descriptor:

- exact prompt-safe connection alias and tool name;
- the administrator-owned `writeSide` classification;
- bounded top-level input field names, primitive types, and requiredness;
- a scrubbed, single-line, bounded description.

Nested schema descriptions, examples, defaults, and arbitrary schema prose are
not sent to the provider. Identifiers that would require lossy sanitization are
omitted rather than presented under a name that could not execute. The whole
catalog is capped and framed as untrusted JSON data. AI may emit an `mcp_tool`
node only for an exact exposed pair; write-side nodes require an upstream human
approval while the existing runtime consent and validation-mode gates remain
authoritative. CapabilityCatalog discovery retains database failure as an
explicit degraded warning rather than silently presenting an empty MCP set;
the lower-level prompt enrichment path remains fail-closed and empty on the
same failure.
