use std::collections::HashSet;
use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::evidence::scrub_guidance_secrets;
use crate::orgconfig::scrub_secret_shapes;

pub const CATALOG_SCHEMA_VERSION: &str = "1";
pub const MAX_DYNAMIC_CATALOG_ENTRIES: usize = 200;
pub const MAX_EXPOSED_MCP_TOOLS: usize = 60;
pub const MAX_EXPOSED_MCP_DESCRIPTION_BYTES: usize = 20_000;
pub const MAX_EXPOSED_MCP_INPUT_FIELDS: usize = 30;
pub const MAX_MCP_DESCRIPTION_CHARS: usize = 300;
pub const MAX_MCP_PROMPT_LABEL_CHARS: usize = 120;
pub const MAX_OPERATOR_REASON_RUNES: usize = 500;
pub const WORKFLOW_STATUS_PAUSED_MANUAL: &str = "paused_manual";
pub const WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER: &str = "paused_circuit_breaker";

#[derive(Debug, Clone, Serialize)]
pub struct ToolField {
    pub name: String,
    pub kind: String,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    pub required: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optional: Option<Vec<String>>,
    pub input_fields: Vec<ToolField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_example: Option<Map<String, Value>>,
    pub write_side: bool,
}

struct BuiltinToolMeta {
    entry: CatalogEntry,
    local: bool,
}

fn field(name: &str, kind: &str, required: bool) -> ToolField {
    ToolField {
        name: name.to_owned(),
        kind: kind.to_owned(),
        required,
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn opt_strings(items: &[&str]) -> Option<Vec<String>> {
    if items.is_empty() {
        None
    } else {
        Some(strings(items))
    }
}

fn example_map(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn build_builtin_tools() -> Vec<BuiltinToolMeta> {
    let pd_incident_fields = || {
        vec![
            field("credential", "string", true),
            field("requesterEmail", "string", true),
            field("region", "string", false),
            field("rateLimitPerMin", "number", false),
            field("incidentId", "string", true),
        ]
    };
    let pd_connection_example = || {
        example_map(json!({
            "credential": "pagerduty-api",
            "requesterEmail": "operator@example.com",
            "region": "us",
            "incidentId": "{{context.on_pagerduty.output.event.incidentId}}",
        }))
    };

    let mut tools = vec![
        // JSON tools (local)
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "json.parse".to_owned(),
                description: "Parse a JSON string into its native object, array, or primitive value.".to_owned(),
                required: strings(&["value"]),
                optional: None,
                input_fields: vec![field("value", "string", true)],
                input_example: example_map(json!({"value": "{\"customer\":{\"id\":42}}"})),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "json.pick".to_owned(),
                description: "Pick a value from workflow context using a dot path.".to_owned(),
                required: strings(&["path"]),
                optional: opt_strings(&["source"]),
                input_fields: vec![field("path", "string", true), field("source", "object", false)],
                input_example: example_map(json!({"path": "fetch.output.statusCode"})),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "json.set".to_owned(),
                description: "Return a copy of `source` with `value` set at the dotted `path`.".to_owned(),
                required: strings(&["path", "value"]),
                optional: opt_strings(&["source"]),
                input_fields: vec![
                    field("path", "string", true),
                    field("value", "unknown", true),
                    field("source", "object", false),
                ],
                input_example: example_map(json!({
                    "source": {"user": {"id": 1}},
                    "path": "user.name",
                    "value": "Ada",
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "json.merge".to_owned(),
                description: "Deep-merge two objects; `b` wins on key conflicts. Arrays are replaced wholesale.".to_owned(),
                required: strings(&["a", "b"]),
                optional: None,
                input_fields: vec![field("a", "object", true), field("b", "object", true)],
                input_example: example_map(json!({
                    "a": {"user": {"id": 1}},
                    "b": {"user": {"name": "Ada"}},
                })),
                write_side: false,
            },
        },
        // CSV tools (local: parse/stringify/filter; external: fetch)
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "csv.fetch".to_owned(),
                description: "Stream a CSV URL row-by-row and return a bounded summary (counts + sample). Use this for multi-MB CSV payloads instead of `http.request` + `csv.parse` — memory stays O(sampleRows). Set `delimiter` to `;`, `|` or `\\t` when the file does not use commas.".to_owned(),
                required: strings(&["url"]),
                optional: opt_strings(&[
                    "headers",
                    "sampleRows",
                    "filter",
                    "delimiter",
                    "maxBytes",
                    "timeoutMs",
                    "maxRedirects",
                ]),
                input_fields: vec![
                    field("url", "string", true),
                    field("headers", "object", false),
                    field("sampleRows", "number", false),
                    field("filter", "object", false),
                    field("delimiter", "string", false),
                    field("maxBytes", "number", false),
                    field("timeoutMs", "number", false),
                    field("maxRedirects", "number", false),
                ],
                input_example: example_map(json!({
                    "url": "https://example.com/data.csv",
                    "sampleRows": 10,
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "csv.parse".to_owned(),
                description: "Parse a CSV string into rows. Default `hasHeader: true` returns objects keyed by header. Set `delimiter` to `;`, `|` or `\\t` when the file does not use commas.".to_owned(),
                required: strings(&["value"]),
                optional: opt_strings(&["hasHeader", "delimiter"]),
                input_fields: vec![
                    field("value", "string", true),
                    field("hasHeader", "boolean", false),
                    field("delimiter", "string", false),
                ],
                input_example: example_map(json!({"value": "a,b\n1,2", "hasHeader": true})),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "csv.stringify".to_owned(),
                description: "Serialise rows to CSV. Provide `header` for object-rows; omit for array-rows.".to_owned(),
                required: strings(&["rows"]),
                optional: opt_strings(&["header"]),
                input_fields: vec![field("rows", "array", true), field("header", "array", false)],
                input_example: example_map(json!({
                    "rows": [{"a": "1", "b": "2"}],
                    "header": ["a", "b"],
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "csv.filter".to_owned(),
                description: "Filter object-rows by an exact-match `where` map (every entry must match).".to_owned(),
                required: strings(&["rows", "where"]),
                optional: None,
                input_fields: vec![field("rows", "array", true), field("where", "object", true)],
                input_example: example_map(json!({
                    "rows": [{"id": "1", "status": "open"}],
                    "where": {"status": "open"},
                })),
                write_side: false,
            },
        },
        // Vector memory tools
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "vector.search".to_owned(),
                description: "Search the org's vector memory (workflow_vector kind) by semantic similarity.".to_owned(),
                required: strings(&["query"]),
                optional: None,
                input_fields: vec![field("query", "string", true)],
                input_example: example_map(json!({"query": "prior fixes for the billing webhook"})),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "vector.upsert".to_owned(),
                description: "Store one entry in the org's vector memory (workflow_vector kind). Consent-gated.".to_owned(),
                required: strings(&["content"]),
                optional: None,
                input_fields: vec![field("content", "string", true), field("metadata", "object", false)],
                input_example: example_map(json!({"content": "retries with backoff fixed the timeout"})),
                write_side: true,
            },
        },
        // Org catalog lookup
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "catalog.lookup".to_owned(),
                description: "Resolve operational metadata (owners, channels, approvers) from the organization's context catalog by type, key, optional fallbackKey, and optional bounded relation path (max 2 hops).".to_owned(),
                required: strings(&["type", "key"]),
                optional: opt_strings(&["fallbackKey", "path", "default"]),
                input_fields: vec![
                    field("type", "string", true),
                    field("key", "string", true),
                    field("fallbackKey", "string", false),
                    field("path", "string", false),
                    field("default", "json", false),
                ],
                input_example: example_map(json!({
                    "type": "service",
                    "key": "payments",
                    "fallbackKey": "default",
                    "path": "owned_by.slack_channel",
                    "default": "#ops-triage",
                })),
                write_side: false,
            },
        },
        // HTTP request tool (external, write-side conservatively true)
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "http.request".to_owned(),
                description: "Make an HTTP request to an external API.".to_owned(),
                required: strings(&["url"]),
                optional: opt_strings(&[
                    "method",
                    "headers",
                    "body",
                    "timeoutMs",
                    "maxResponseBytes",
                    "maxRedirects",
                ]),
                input_fields: vec![
                    field("url", "string", true),
                    field("method", "string", false),
                    field("headers", "object", false),
                    field("body", "unknown", false),
                    field("timeoutMs", "number", false),
                    field("maxResponseBytes", "number", false),
                    field("maxRedirects", "number", false),
                ],
                input_example: example_map(json!({
                    "url": "https://example.com",
                    "method": "GET",
                })),
                write_side: true,
            },
        },
        // Integration tools
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "slack.post".to_owned(),
                description: "Send a message to a Slack channel via a stored Incoming Webhook URL.".to_owned(),
                required: strings(&["credential"]),
                optional: opt_strings(&["text", "blocks"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("text", "string", false),
                    field("blocks", "json", false),
                ],
                input_example: example_map(json!({
                    "credential": "incidents-slack",
                    "text": "Incident detected.",
                })),
                write_side: true,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.create_issue".to_owned(),
                description: "Create a GitHub issue using a stored PAT credential.".to_owned(),
                required: strings(&["credential", "owner", "repo", "title"]),
                optional: opt_strings(&["body", "labels", "assignees"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("title", "string", true),
                    field("body", "string", false),
                    field("labels", "json", false),
                    field("assignees", "json", false),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "title": "Incident triage",
                    "body": "Details…",
                })),
                write_side: true,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "webhook.send".to_owned(),
                description: "POST a signed JSON payload to an external URL with an HMAC-SHA256 signature header.".to_owned(),
                required: strings(&["credential", "url", "payload"]),
                optional: opt_strings(&["signatureHeader", "headers"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("url", "string", true),
                    field("payload", "object", true),
                    field("signatureHeader", "string", false),
                    field("headers", "object", false),
                ],
                input_example: example_map(json!({
                    "credential": "partner-webhook",
                    "url": "https://partner.example.com/hooks/incident",
                    "payload": {"event": "incident", "severity": "high"},
                })),
                write_side: true,
            },
        },
        // GitHub extra tools
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.list_pull_requests".to_owned(),
                description: "List pull requests for a GitHub repository using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo"]),
                optional: opt_strings(&["state", "base", "head", "perPage", "page"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("state", "string", false),
                    field("base", "string", false),
                    field("head", "string", false),
                    field("perPage", "number", false),
                    field("page", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "state": "open",
                    "perPage": 20,
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.get_pull_request".to_owned(),
                description: "Fetch details for a single GitHub pull request using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo", "pullNumber"]),
                optional: None,
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("pullNumber", "number", true),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "pullNumber": 42,
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.list_issues".to_owned(),
                description: "List issues (excluding pull requests) for a GitHub repository using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo"]),
                optional: opt_strings(&["state", "labels", "since", "perPage", "page"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("state", "string", false),
                    field("labels", "json", false),
                    field("since", "string", false),
                    field("perPage", "number", false),
                    field("page", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "state": "open",
                    "perPage": 20,
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.list_commits".to_owned(),
                description: "List recent commits on a GitHub repository using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo"]),
                optional: opt_strings(&["sha", "since", "until", "perPage", "page"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("sha", "string", false),
                    field("since", "string", false),
                    field("until", "string", false),
                    field("perPage", "number", false),
                    field("page", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "perPage": 20,
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.create_comment".to_owned(),
                description: "Post a comment on a GitHub issue or pull request using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo", "issueNumber", "body"]),
                optional: None,
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("issueNumber", "number", true),
                    field("body", "string", true),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "issueNumber": 42,
                    "body": "Triage note…",
                })),
                write_side: true,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "github.add_labels".to_owned(),
                description: "Add one or more labels to a GitHub issue or pull request using a stored github_token credential.".to_owned(),
                required: strings(&["credential", "owner", "repo", "issueNumber", "labels"]),
                optional: None,
                input_fields: vec![
                    field("credential", "string", true),
                    field("owner", "string", true),
                    field("repo", "string", true),
                    field("issueNumber", "number", true),
                    field("labels", "json", true),
                ],
                input_example: example_map(json!({
                    "credential": "bot-github",
                    "owner": "janusly",
                    "repo": "demo",
                    "issueNumber": 42,
                    "labels": ["triage"],
                })),
                write_side: true,
            },
        },
        // Email
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "email.send".to_owned(),
                description: "Send a transactional email via the configured mailer (Resend, SendGrid, or Cloudflare Email Service).".to_owned(),
                required: strings(&["to", "subject"]),
                optional: opt_strings(&["from", "text", "html", "metadata", "credential"]),
                input_fields: vec![
                    field("to", "string", true),
                    field("subject", "string", true),
                    field("from", "string", false),
                    field("text", "string", false),
                    field("html", "string", false),
                    field("metadata", "object", false),
                    field("credential", "string", false),
                ],
                input_example: example_map(json!({
                    "to": "user@example.com",
                    "subject": "Hello",
                    "text": "Body of the email.",
                })),
                write_side: true,
            },
        },
        // Sheet
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "sheet.append".to_owned(),
                description: concat!(
                    "Append rows to a named per-organization CSV sheet in the object store. ",
                    "Creates the sheet on first append; later appends keep the sheet's existing columns. ",
                    "Pass header when rows are arrays; without it the sheet has no column names and later rows are placed by position. ",
                    "Appends to the same sheet are serialized across Janusly replicas."
                )
                .to_owned(),
                required: strings(&["name", "rows"]),
                optional: opt_strings(&["header"]),
                input_fields: vec![
                    field("name", "string", true),
                    field("rows", "array", true),
                    field("header", "array", false),
                ],
                input_example: example_map(json!({
                    "name": "weekly-report",
                    "rows": [{"customer": "acme", "total": 42}],
                })),
                write_side: true,
            },
        },
        // PDF
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "pdf.generate".to_owned(),
                description: "Render a Markdown template to a PDF and store it in the object store.".to_owned(),
                required: strings(&["template"]),
                optional: opt_strings(&["format", "variables", "filename"]),
                input_fields: vec![
                    field("template", "string", true),
                    field("format", "string", false),
                    field("variables", "object", false),
                    field("filename", "string", false),
                ],
                input_example: example_map(json!({
                    "format": "markdown",
                    "template": "# Invoice {{number}}\n\nAmount: **{{amount}}**",
                    "variables": {"number": "INV-001", "amount": "$100.00"},
                    "filename": "invoice.pdf",
                })),
                write_side: true,
            },
        },
        // Time window tools (local)
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "time.now".to_owned(),
                description: "Return the current UTC instant for an explicit action-time policy check.".to_owned(),
                required: vec![],
                optional: None,
                input_fields: vec![],
                input_example: example_map(json!({})),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "time.window".to_owned(),
                description: concat!(
                    "Check whether an instant falls inside recurring local time windows (e.g. business hours) ",
                    "in an IANA time zone. `days` uses 0=Sunday..6=Saturday; `start`/`end` are 24h `HH:MM` local times ",
                    "and a window whose end precedes its start crosses midnight. Omit `at` for now. ",
                    "Returns `inWindow` plus the matched window."
                )
                .to_owned(),
                required: strings(&["timeZone", "windows"]),
                optional: opt_strings(&["at"]),
                input_fields: vec![
                    field("timeZone", "string", true),
                    field("windows", "array", true),
                    field("at", "json", false),
                ],
                input_example: example_map(json!({
                    "timeZone": "America/Bogota",
                    "windows": [{"days": [1, 2, 3, 4, 5], "start": "09:00", "end": "17:00"}],
                })),
                write_side: false,
            },
        },
        // PagerDuty tools (policy.evaluate & outcome.verify are local; incident.* are external)
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "pagerduty.incident.get".to_owned(),
                description: "Read one authoritative PagerDuty incident using a stored API token.".to_owned(),
                required: strings(&["credential", "requesterEmail", "incidentId"]),
                optional: opt_strings(&["region", "rateLimitPerMin"]),
                input_fields: pd_incident_fields(),
                input_example: pd_connection_example(),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "pagerduty.policy.evaluate".to_owned(),
                description: "Evaluate PagerDuty event type, assignment, finite activation, filters, and event/receipt/action time windows without an LLM.".to_owned(),
                required: strings(&[
                    "eventType",
                    "occurredAt",
                    "receivedAt",
                    "evaluatedAt",
                    "incident",
                    "pagerDutyUserId",
                    "snoozeSeconds",
                    "timeZone",
                    "workingHours",
                ]),
                optional: opt_strings(&[
                    "serviceIds",
                    "urgencies",
                    "actionableEventTypes",
                    "windowMode",
                    "activeFrom",
                    "activeUntil",
                ]),
                input_fields: vec![
                    field("eventType", "string", true),
                    field("occurredAt", "string", true),
                    field("receivedAt", "string", true),
                    field("evaluatedAt", "string", true),
                    field("incident", "object", true),
                    field("pagerDutyUserId", "string", true),
                    field("snoozeSeconds", "number", true),
                    field("timeZone", "string", true),
                    field("workingHours", "array", true),
                    field("serviceIds", "array", false),
                    field("urgencies", "array", false),
                    field("actionableEventTypes", "array", false),
                    field("windowMode", "string", false),
                    field("activeFrom", "string", false),
                    field("activeUntil", "string", false),
                ],
                input_example: example_map(json!({
                    "eventType": "{{context.on_pagerduty.output.event.eventType}}",
                    "occurredAt": "{{context.on_pagerduty.output.event.occurredAt}}",
                    "receivedAt": "{{context.on_pagerduty.output.event.receivedAt}}",
                    "evaluatedAt": "{{context.action_clock.output.result.at}}",
                    "incident": "{{context.load_incident.output.result.incident}}",
                    "pagerDutyUserId": "PAGERDUTY_USER_ID",
                    "snoozeSeconds": 43200,
                    "timeZone": "UTC",
                    "workingHours": [{"days": [1, 2, 3, 4, 5], "start": "09:00", "end": "17:00"}],
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "pagerduty.outcome.verify".to_owned(),
                description: "Verify an authoritative PagerDuty re-read is the same acknowledged incident and retains the exact snooze deadline returned by the write receipt.".to_owned(),
                required: strings(&["incident", "expectedIncidentId", "expectedSnoozeUntil"]),
                optional: None,
                input_fields: vec![
                    field("incident", "object", true),
                    field("expectedIncidentId", "string", true),
                    field("expectedSnoozeUntil", "string", true),
                ],
                input_example: example_map(json!({
                    "incident": "{{context.verify_incident.output.result.incident}}",
                    "expectedIncidentId": "{{context.snooze_incident.output.result.incident.id}}",
                    "expectedSnoozeUntil": "{{context.snooze_incident.output.result.snoozeUntil}}",
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "pagerduty.incident.acknowledge".to_owned(),
                description: "Acknowledge one PagerDuty incident using a stored API token.".to_owned(),
                required: strings(&["credential", "requesterEmail", "incidentId"]),
                optional: opt_strings(&["region", "rateLimitPerMin"]),
                input_fields: pd_incident_fields(),
                input_example: pd_connection_example(),
                write_side: true,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "pagerduty.incident.snooze".to_owned(),
                description: "Snooze one PagerDuty incident for a bounded duration using a stored API token.".to_owned(),
                required: strings(&["credential", "requesterEmail", "incidentId", "durationSeconds"]),
                optional: opt_strings(&["region", "rateLimitPerMin"]),
                input_fields: {
                    let mut fields = pd_incident_fields();
                    fields.push(field("durationSeconds", "number", true));
                    fields
                },
                input_example: example_map(json!({
                    "credential": "pagerduty-api",
                    "requesterEmail": "operator@example.com",
                    "region": "us",
                    "incidentId": "{{context.on_pagerduty.output.event.incidentId}}",
                    "durationSeconds": 43200,
                })),
                write_side: true,
            },
        },
        // Postgres DB tools
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "db.schema.describe".to_owned(),
                description: "Describe tables and columns from a stored Postgres credential without running arbitrary SQL.".to_owned(),
                required: strings(&["credential"]),
                optional: opt_strings(&["schema", "tables"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("schema", "string", false),
                    field("tables", "array", false),
                ],
                input_example: example_map(json!({
                    "credential": "customer-postgres",
                    "schema": "public",
                    "tables": ["customers"],
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "db.query.read".to_owned(),
                description: "Run a parameterized SELECT against a stored Postgres credential and return bounded rows.".to_owned(),
                required: strings(&["credential", "sql"]),
                optional: opt_strings(&["params", "maxRows", "timeoutMs"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("sql", "string", true),
                    field("params", "array", false),
                    field("maxRows", "number", false),
                    field("timeoutMs", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "customer-postgres",
                    "sql": "select id, email from customers where status = $1",
                    "params": ["active"],
                })),
                write_side: false,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "db.query.write".to_owned(),
                description: "Run one parameterized INSERT, UPDATE, or DELETE against a stored Postgres credential.".to_owned(),
                required: strings(&["credential", "sql"]),
                optional: opt_strings(&["params", "maxRows", "timeoutMs"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("sql", "string", true),
                    field("params", "array", false),
                    field("maxRows", "number", false),
                    field("timeoutMs", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "customer-postgres",
                    "sql": "insert into customers (id, status) values ($1, $2) on conflict (id) do update set status = excluded.status",
                    "params": ["cus_123", "active"],
                })),
                write_side: true,
            },
        },
        BuiltinToolMeta {
            local: false,
            entry: CatalogEntry {
                name: "db.query.transaction".to_owned(),
                description: "Run a bounded transaction of parameterized Postgres SELECT/DML statements through a stored credential.".to_owned(),
                required: strings(&["credential", "statements"]),
                optional: opt_strings(&["maxRowsPerStatement", "timeoutMs"]),
                input_fields: vec![
                    field("credential", "string", true),
                    field("statements", "array", true),
                    field("maxRowsPerStatement", "number", false),
                    field("timeoutMs", "number", false),
                ],
                input_example: example_map(json!({
                    "credential": "customer-postgres",
                    "statements": [
                        {"sql": "update customers set status = $1 where id = $2", "params": ["active", "cus_123"]},
                        {"sql": "select id, status from customers where id = $1", "params": ["cus_123"]},
                    ],
                })),
                write_side: true,
            },
        },
        // Text helper (local)
        BuiltinToolMeta {
            local: true,
            entry: CatalogEntry {
                name: "text.uppercase".to_owned(),
                description: "Uppercase a text value.".to_owned(),
                required: strings(&["value"]),
                optional: None,
                input_fields: vec![field("value", "string", true)],
                input_example: example_map(json!({"value": "hello"})),
                write_side: false,
            },
        },
    ];
    tools.sort_by(|a, b| a.entry.name.cmp(&b.entry.name));
    tools
}

static BUILTIN_TOOLS: OnceLock<Vec<BuiltinToolMeta>> = OnceLock::new();
static BUILTIN_CATALOG: OnceLock<Vec<CatalogEntry>> = OnceLock::new();

fn registry_tools() -> &'static [BuiltinToolMeta] {
    BUILTIN_TOOLS.get_or_init(build_builtin_tools)
}

pub fn builtin_catalog_entries() -> &'static [CatalogEntry] {
    BUILTIN_CATALOG.get_or_init(|| registry_tools().iter().map(|t| t.entry.clone()).collect())
}

pub fn has_builtin_tool(name: &str) -> bool {
    registry_tools()
        .binary_search_by(|t| t.entry.name.as_str().cmp(name))
        .is_ok()
}

pub fn is_write_side_tool(name: &str) -> bool {
    registry_tools()
        .binary_search_by(|t| t.entry.name.as_str().cmp(name))
        .ok()
        .is_some_and(|i| registry_tools()[i].entry.write_side)
}

// Fail-safe: unknown tools report external so readiness retry checks still apply.
pub fn is_external_tool(name: &str) -> bool {
    match registry_tools().binary_search_by(|t| t.entry.name.as_str().cmp(name)) {
        Ok(i) => !registry_tools()[i].local,
        Err(_) => true,
    }
}

/* --------------------- MCP prompt hardening & catalog --------------------- */

fn is_unicode_injection_rune(r: char) -> bool {
    let cp = r as u32;
    (0x200b..=0x200f).contains(&cp)
        || (0x202a..=0x202e).contains(&cp)
        || (0x2060..=0x206f).contains(&cp)
        || cp == 0xfeff
}

fn is_ascii_control(r: char) -> bool {
    let cp = r as u32;
    cp <= 0x1f || cp == 0x7f
}

fn apply_unicode_hardening(input: &str) -> String {
    input
        .nfkc()
        .filter(|&r| !is_unicode_injection_rune(r))
        .collect()
}

pub fn sanitize_mcp_tool_description(description: &str) -> String {
    if description.is_empty() {
        return "(no description)".to_owned();
    }
    let unicoded = apply_unicode_hardening(description);
    let stripped: String = unicoded
        .chars()
        .map(|r| if is_ascii_control(r) { ' ' } else { r })
        .collect();
    let scrubbed = scrub_secret_shapes(&stripped);
    let chars: Vec<char> = scrubbed.chars().collect();
    if chars.len() <= MAX_MCP_DESCRIPTION_CHARS {
        return scrubbed;
    }
    let mut out: String = chars[..MAX_MCP_DESCRIPTION_CHARS - 1].iter().collect();
    out.push('…');
    out
}

pub fn sanitize_mcp_prompt_label(label: &str, fallback: &str) -> String {
    let fb = if fallback.is_empty() {
        "unnamed"
    } else {
        fallback
    };
    if label.is_empty() {
        return fb.to_owned();
    }
    let unicoded = apply_unicode_hardening(label);
    let stripped: String = unicoded
        .chars()
        .map(|r| if is_ascii_control(r) { ' ' } else { r })
        .collect();
    let scrubbed = scrub_secret_shapes(&stripped);
    let mut out = String::with_capacity(scrubbed.len());
    for r in scrubbed.trim().chars() {
        if r.is_ascii_alphanumeric() || matches!(r, '_' | '.' | '-') {
            out.push(r);
        } else {
            out.push('_');
        }
    }
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        return fb.to_owned();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > MAX_MCP_PROMPT_LABEL_CHARS {
        chars[..MAX_MCP_PROMPT_LABEL_CHARS].iter().collect()
    } else {
        trimmed.to_owned()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExposedMcpInputField {
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExposedMcpTool {
    pub connection_alias: String,
    pub tool_name: String,
    pub description: String,
    pub write_side: bool,
    pub input_fields: Vec<ExposedMcpInputField>,
}

pub fn project_mcp_input_fields(raw_schema: Option<&str>) -> Vec<ExposedMcpInputField> {
    let Some(raw) = raw_schema.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(props) = val.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let required: HashSet<&str> = val
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut names: Vec<&String> = props.keys().collect();
    names.sort();
    let mut fields = Vec::with_capacity(names.len().min(MAX_EXPOSED_MCP_INPUT_FIELDS));
    for name in names {
        if fields.len() == MAX_EXPOSED_MCP_INPUT_FIELDS {
            break;
        }
        let prompt_name = sanitize_mcp_prompt_label(name, "");
        if prompt_name != *name {
            continue;
        }
        let raw_type = props
            .get(name)
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let field_type = match raw_type {
            "string" | "number" | "integer" | "boolean" | "object" | "array" => raw_type,
            _ => "unknown",
        };
        fields.push(ExposedMcpInputField {
            name: prompt_name,
            field_type: field_type.to_owned(),
            required: required.contains(name.as_str()),
        });
    }
    fields
}

pub struct RawExposedMcpRow<'a> {
    pub alias: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub input_schema: Option<&'a str>,
    pub write_side: bool,
}

pub fn project_exposed_mcp_tools(rows: &[RawExposedMcpRow<'_>]) -> (Vec<ExposedMcpTool>, bool) {
    let mut out = Vec::with_capacity(rows.len().min(MAX_EXPOSED_MCP_TOOLS));
    let mut total_bytes = 0usize;
    let mut truncated = 0usize;

    for (index, row) in rows.iter().enumerate() {
        if out.len() >= MAX_EXPOSED_MCP_TOOLS {
            truncated += rows.len() - index;
            break;
        }
        let alias = sanitize_mcp_prompt_label(row.alias, "");
        let tool_name = sanitize_mcp_prompt_label(row.name, "");
        if alias != row.alias || tool_name != row.name {
            truncated += 1;
            continue;
        }
        let desc = scrub_guidance_secrets(&sanitize_mcp_tool_description(
            row.description.unwrap_or(""),
        ));
        let projected = total_bytes + desc.len();
        if projected > MAX_EXPOSED_MCP_DESCRIPTION_BYTES {
            truncated += rows.len() - index;
            break;
        }
        out.push(ExposedMcpTool {
            connection_alias: alias,
            tool_name,
            description: desc,
            write_side: row.write_side,
            input_fields: project_mcp_input_fields(row.input_schema),
        });
        total_bytes = projected;
    }

    let was_truncated = truncated > 0;
    if was_truncated {
        out.push(ExposedMcpTool {
            connection_alias: "_truncated".to_owned(),
            tool_name: "_truncated".to_owned(),
            description: format!("({truncated} more truncated — narrow your opt-ins)"),
            write_side: false,
            input_fields: Vec::new(),
        });
    }
    (out, was_truncated)
}

/* --------------------- Authoring Capability Catalog ----------------------- */

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerCapability {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_type: Option<String>,
    pub required_config: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrimitiveCapability {
    pub node_type: String,
    pub required_config: Vec<String>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialCapability {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub expired: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubworkflowCapability {
    pub workflow_id: String,
    pub name: String,
    pub status: String,
    pub latest_version: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthoringCatalog {
    pub schema_version: String,
    pub version: String,
    pub builtin_tools: Vec<CatalogEntry>,
    pub mcp_tools: Vec<ExposedMcpTool>,
    pub triggers: Vec<TriggerCapability>,
    pub credentials: Vec<CredentialCapability>,
    pub subworkflows: Vec<SubworkflowCapability>,
    pub primitives: Vec<PrimitiveCapability>,
    pub warnings: Vec<String>,
}

pub fn trigger_capabilities() -> Vec<TriggerCapability> {
    vec![
        TriggerCapability {
            id: "manual".to_owned(),
            node_type: None,
            required_config: vec![],
            endpoint: Some("POST /v1/start".to_owned()),
        },
        TriggerCapability {
            id: "schedule".to_owned(),
            node_type: Some("schedule".to_owned()),
            required_config: strings(&["cronExpression"]),
            endpoint: None,
        },
        TriggerCapability {
            id: "webhook".to_owned(),
            node_type: Some("webhook_received".to_owned()),
            required_config: strings(&["endpointKey"]),
            endpoint: Some("POST /v1/webhooks/{workflowId}".to_owned()),
        },
        TriggerCapability {
            id: "email".to_owned(),
            node_type: Some("email_received".to_owned()),
            required_config: strings(&["aliasKey"]),
            endpoint: Some("POST /v1/triggers/email/ingest".to_owned()),
        },
        TriggerCapability {
            id: "file".to_owned(),
            node_type: Some("file_dropped".to_owned()),
            required_config: strings(&["bucket"]),
            endpoint: Some("POST /v1/triggers/file/ingest".to_owned()),
        },
        TriggerCapability {
            id: "mcp_event".to_owned(),
            node_type: Some("mcp_server_event".to_owned()),
            required_config: strings(&["connectionAlias", "resourceUri"]),
            endpoint: Some("POST /v1/triggers/mcp/ingest".to_owned()),
        },
        TriggerCapability {
            id: "pagerduty".to_owned(),
            node_type: Some("pagerduty_incident".to_owned()),
            required_config: strings(&["webhookCredential"]),
            endpoint: Some("POST /webhooks/pagerduty/{workflowId}/{nodeId}".to_owned()),
        },
    ]
}

pub fn primitive_capabilities() -> Vec<PrimitiveCapability> {
    let mut entries = vec![
        PrimitiveCapability {
            node_type: "wait_until".to_owned(),
            required_config: strings(&["duration|until"]),
            notes: "Exactly one ISO-8601 duration or timezone-qualified instant.".to_owned(),
        },
        PrimitiveCapability {
            node_type: "schedule".to_owned(),
            required_config: strings(&["cronExpression"]),
            notes: "Valid five-field cron expression.".to_owned(),
        },
        PrimitiveCapability {
            node_type: "multi_agent".to_owned(),
            required_config: strings(&["agents"]),
            notes: "One to 16 agents with explicit goals; sequential or parallel; bounded to 50 steps per member.".to_owned(),
        },
        PrimitiveCapability {
            node_type: "router_llm".to_owned(),
            required_config: strings(&["candidates"]),
            notes: "At least two direct-successor candidates.".to_owned(),
        },
        PrimitiveCapability {
            node_type: "subworkflow".to_owned(),
            required_config: strings(&["workflowId"]),
            notes: "Exact saved workflow from subworkflows catalog.".to_owned(),
        },
    ];
    entries.sort_by(|a, b| a.node_type.cmp(&b.node_type));
    entries
}

pub fn catalog_digest(catalog: &AuthoringCatalog) -> String {
    let mut copy = catalog.clone();
    copy.version = String::new();
    match serde_json::to_vec(&copy) {
        Ok(raw) => hex::encode(Sha256::digest(&raw)),
        Err(_) => "0".repeat(64),
    }
}

pub fn sanitize_operator_reason(reason: &str) -> String {
    let scrubbed = scrub_secret_shapes(reason);
    let mapped: String = scrubbed
        .chars()
        .map(|r| if r.is_control() { ' ' } else { r })
        .collect();
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() > MAX_OPERATOR_REASON_RUNES {
        chars[..MAX_OPERATOR_REASON_RUNES].iter().collect()
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_has_expected_count_order_and_capabilities() {
        let entries = builtin_catalog_entries();
        assert_eq!(entries.len(), 36);
        for pair in entries.windows(2) {
            assert!(pair[0].name < pair[1].name, "catalog must stay sorted");
        }
        assert!(is_write_side_tool("slack.post"));
        assert!(is_write_side_tool("db.query.write"));
        assert!(!is_write_side_tool("json.parse"));
        assert!(!is_external_tool("json.parse"));
        assert!(!is_external_tool("pagerduty.policy.evaluate"));
        assert!(is_external_tool("pagerduty.incident.get"));
        assert!(is_external_tool("unknown.future.tool"));
    }

    #[test]
    fn mcp_sanitizers_harden_unicode_and_controls() {
        assert_eq!(sanitize_mcp_tool_description(""), "(no description)");
        let injected = "Read\u{200B}ing\x07\tdata";
        assert_eq!(sanitize_mcp_tool_description(injected), "Reading  data");
        assert_eq!(sanitize_mcp_prompt_label("crm_api.v1", ""), "crm_api.v1");
        assert_eq!(sanitize_mcp_prompt_label("bad name!!", ""), "bad_name");
    }

    #[test]
    fn operator_reason_sanitizes_control_chars_and_secrets() {
        assert_eq!(
            sanitize_operator_reason("line one\n\tline two"),
            "line one line two"
        );
        assert_eq!(sanitize_operator_reason(" \t\x07\n "), "");
        let fake_key = ["sk", "ant", "abcdefghijklmnopqrstuvwx"].join("-");
        let scrubbed = sanitize_operator_reason(&format!("token {fake_key} leaked"));
        assert!(!scrubbed.contains(&fake_key));
    }
}
