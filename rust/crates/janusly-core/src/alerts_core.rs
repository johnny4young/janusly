//! Pure domain helpers for alert policy matching, Slack Block Kit interactive cards,
//! PDF 1.4 Markdown/HTML generation, customer SQL validation, and PagerDuty policy evaluation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Datelike, NaiveTime, Timelike, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use url::Url;

use crate::grammar::matches_glob;
use crate::orgconfig::scrub_secret_shapes;

/* ----------------------------- Alert Catalog ------------------------------ */

pub const ALERT_TRIGGERS: &[&str] = &[
    "dlq.entry_created",
    "approval.stalled",
    "tool_approval.requested",
    "agent_gate.opened",
    "publish_request.created",
    "recovery_item.created",
    "workflow.circuit_breaker_tripped",
];

pub const SLACK_ACTION_RECOVERY_ACKNOWLEDGE: &str = "janusly_recovery_acknowledge";
pub const SLACK_ACTION_RECOVERY_ASSIGN_TO_ME: &str = "janusly_recovery_assign_to_me";
pub const SLACK_ACTION_TOOL_APPROVAL_APPROVE: &str = "janusly_tool_approval_approve";
pub const SLACK_ACTION_TOOL_APPROVAL_DENY: &str = "janusly_tool_approval_deny";
pub const SLACK_ACTION_AGENT_GATE_APPROVE: &str = "janusly_agent_gate_approve";
pub const SLACK_ACTION_AGENT_GATE_DENY: &str = "janusly_agent_gate_deny";
pub const SLACK_ACTION_PUBLISH_APPROVE: &str = "janusly_publish_request_approve";
pub const SLACK_ACTION_PUBLISH_REJECT: &str = "janusly_publish_request_reject";
pub const SLACK_ACTION_NODE_APPROVAL_APPROVE: &str = "janusly_node_approval_approve";
pub const SLACK_ACTION_NODE_APPROVAL_REJECT: &str = "janusly_node_approval_reject";

const SLACK_BLOCK_TEXT_MAX: usize = 1500;

static SLACK_USER_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Z0-9]+$").expect("valid slack user id regex"));

pub fn is_valid_alert_trigger(trigger: &str) -> bool {
    ALERT_TRIGGERS.contains(&trigger)
}

pub fn alert_url_usable(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let host = parsed.host_str().unwrap_or("").trim_end_matches('.');
    if host.is_empty() {
        return false;
    }
    if let Some(port) = parsed.port() {
        port > 0
    } else {
        true
    }
}

fn alert_string_list(params: &Map<String, Value>, key: &str) -> Vec<String> {
    params
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn alert_list_allows(list: &[String], value: &str) -> bool {
    list.is_empty() || list.iter().any(|item| item == value)
}

fn alert_pattern_matches(signature: &str, pattern: &str) -> bool {
    matches_glob(signature, &format!("*{pattern}*")).unwrap_or_else(|_| signature.contains(pattern))
}

pub fn alert_policy_matches(
    trigger: &str,
    params: &Map<String, Value>,
    payload: &Map<String, Value>,
) -> bool {
    let workflow_id = payload
        .get("workflowId")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !alert_list_allows(&alert_string_list(params, "workflowIds"), workflow_id) {
        return false;
    }
    match trigger {
        "dlq.entry_created" => {
            if let Some(pattern) = params
                .get("errorSignaturePattern")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let sig = payload
                    .get("errorSignature")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !alert_pattern_matches(sig, pattern) {
                    return false;
                }
            }
        }
        "approval.stalled" => {
            if let Some(minutes) = params.get("stalledMinutes").and_then(Value::as_f64)
                && minutes > 0.0
            {
                let waited = payload
                    .get("waitingMs")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                if waited < minutes * 60_000.0 {
                    return false;
                }
            }
        }
        "recovery_item.created" => {
            let severity = payload
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !alert_list_allows(&alert_string_list(params, "severities"), severity) {
                return false;
            }
        }
        _ => {}
    }
    true
}

/* --------------------------- Slack Alert Cards ---------------------------- */

pub fn slack_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '`' => out.push('\''),
            other => out.push(other),
        }
    }
    out
}

fn slack_code(s: &str) -> String {
    format!("`{}`", slack_escape(s))
}

fn slack_button(action_id: &str, label: &str, value: &str, style: &str) -> Value {
    let mut btn = Map::new();
    btn.insert("type".to_owned(), json!("button"));
    btn.insert("action_id".to_owned(), json!(action_id));
    btn.insert(
        "text".to_owned(),
        json!({ "type": "plain_text", "text": label }),
    );
    btn.insert("value".to_owned(), json!(value));
    if !style.is_empty() {
        btn.insert("style".to_owned(), json!(style));
    }
    Value::Object(btn)
}

fn payload_text(payload: &Map<String, Value>, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

fn payload_int(payload: &Map<String, Value>, key: &str) -> i64 {
    payload
        .get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn payload_string_slice(payload: &Map<String, Value>, key: &str) -> Vec<String> {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub fn truncate_slack_text(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_owned();
    }
    const ELLIPSIS: &str = "…";
    let Some(mut cut) = max_len.checked_sub(ELLIPSIS.len()) else {
        return String::new();
    };
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{ELLIPSIS}", &s[..cut])
}

pub fn build_slack_alert_payload(
    trigger: &str,
    policy_name: &str,
    payload: &Map<String, Value>,
) -> Value {
    let prefix = if policy_name.trim().is_empty() {
        "Janusly".to_owned()
    } else {
        format!("Janusly · {}", policy_name.trim())
    };
    let (title, summary, actions) = match trigger {
        "approval.stalled" => {
            let run_id = payload_text(payload, "runId");
            let node_id = payload_text(payload, "nodeId");
            let mut lines =
                vec!["A workflow approval step is waiting for a human decision.".to_owned()];
            let step_title = payload_text(payload, "title");
            if !step_title.is_empty() {
                lines.push(format!("*Step:* {}", slack_escape(&step_title)));
            }
            if !run_id.is_empty() && !node_id.is_empty() {
                lines.push(format!(
                    "*Run:* {} · *Node:* {}",
                    slack_code(&run_id),
                    slack_code(&node_id)
                ));
            }
            let assignee = payload_text(payload, "assignee");
            if !assignee.is_empty() {
                lines.push(format!("*Assignee:* {}", slack_escape(&assignee)));
            }
            let nudge_count = payload_int(payload, "nudgeCount");
            if nudge_count > 0 {
                let max_nudges = payload_int(payload, "maxNudges");
                if max_nudges > 0 {
                    lines.push(format!("*Reminder:* {nudge_count} of {max_nudges}"));
                } else {
                    lines.push(format!("*Reminder:* #{nudge_count}"));
                }
            }
            let deadline = payload_text(payload, "deadlineAt");
            if !deadline.is_empty() {
                lines.push(format!("*Deadline:* {}", slack_code(&deadline)));
            }
            let mut actions = Vec::new();
            if !run_id.is_empty() && !node_id.is_empty() {
                let val = format!("{run_id}:{node_id}");
                if val.len() <= 256 {
                    actions.push(slack_button(
                        SLACK_ACTION_NODE_APPROVAL_APPROVE,
                        "Approve",
                        &val,
                        "primary",
                    ));
                    actions.push(slack_button(
                        SLACK_ACTION_NODE_APPROVAL_REJECT,
                        "Reject",
                        &val,
                        "danger",
                    ));
                }
            }
            (
                format!("{prefix} · Approval needed"),
                lines.join("\n"),
                actions,
            )
        }
        "tool_approval.requested" => {
            let approval_id = payload_text(payload, "approvalId");
            let digest = payload_text(payload, "paramsDigest");
            let tool = payload_text(payload, "tool");
            let run_id = payload_text(payload, "runId");
            let mut lines = vec!["A write-capable tool call is waiting for approval.".to_owned()];
            if !tool.is_empty() {
                lines.push(format!("*Tool:* {}", slack_code(&tool)));
            }
            if !run_id.is_empty() {
                lines.push(format!("*Run:* {}", slack_code(&run_id)));
            }
            let expires_at = payload_text(payload, "expiresAt");
            if !expires_at.is_empty() {
                lines.push(format!("*Expires:* {}", slack_code(&expires_at)));
            }
            let mut actions = Vec::new();
            if !approval_id.is_empty() && !digest.is_empty() {
                let val = format!("{approval_id}:{digest}");
                if val.len() <= 256 {
                    actions.push(slack_button(
                        SLACK_ACTION_TOOL_APPROVAL_APPROVE,
                        "Approve tool",
                        &val,
                        "primary",
                    ));
                    actions.push(slack_button(
                        SLACK_ACTION_TOOL_APPROVAL_DENY,
                        "Deny",
                        &val,
                        "danger",
                    ));
                }
            }
            (
                format!("{prefix} · Tool approval"),
                lines.join("\n"),
                actions,
            )
        }
        "agent_gate.opened" => {
            let gate_id = payload_text(payload, "gateId");
            let tool = payload_text(payload, "tool");
            let session_id = payload_text(payload, "sessionId");
            let mut lines =
                vec!["An external coding agent is paused on a gated tool call.".to_owned()];
            if payload.get("escalated").and_then(Value::as_bool) == Some(true) {
                lines.push("Nobody answered in time; escalated.".to_owned());
            }
            let slack_id = payload_text(payload, "assigneeSlackId");
            if SLACK_USER_ID_RE.is_match(&slack_id) {
                lines.push(format!("*Assigned to:* <@{slack_id}>"));
            } else if !payload_text(payload, "assigneeUserId").is_empty() {
                lines.push("*Assigned to:* a member; see who in Janusly".to_owned());
            }
            if !tool.is_empty() {
                lines.push(format!("*Tool:* {}", slack_code(&tool)));
            }
            if !session_id.is_empty() {
                lines.push(format!("*Session:* {}", slack_code(&session_id)));
            }
            let expires_at = payload_text(payload, "expiresAt");
            if !expires_at.is_empty() {
                lines.push(format!("*Expires:* {}", slack_code(&expires_at)));
            }
            let mut actions = Vec::new();
            if !gate_id.is_empty() && gate_id.len() <= 256 {
                actions.push(slack_button(
                    SLACK_ACTION_AGENT_GATE_APPROVE,
                    "Approve gate",
                    &gate_id,
                    "primary",
                ));
                actions.push(slack_button(
                    SLACK_ACTION_AGENT_GATE_DENY,
                    "Deny",
                    &gate_id,
                    "danger",
                ));
            }
            (format!("{prefix} · Agent gate"), lines.join("\n"), actions)
        }
        "publish_request.created" => {
            let req_id = payload_text(payload, "publishRequestId");
            let wf_id = payload_text(payload, "workflowId");
            let mut lines = vec!["An agent proposed a workflow publish request.".to_owned()];
            if !wf_id.is_empty() {
                lines.push(format!("*Workflow:* {}", slack_code(&wf_id)));
            }
            let reasons = payload_string_slice(payload, "reasons");
            if !reasons.is_empty() {
                let codes: Vec<String> = reasons.iter().map(|r| slack_code(r)).collect();
                lines.push(format!("*Reasons:* {}", codes.join(", ")));
            }
            let expires_at = payload_text(payload, "expiresAt");
            if !expires_at.is_empty() {
                lines.push(format!("*Expires:* {}", slack_code(&expires_at)));
            }
            let mut actions = Vec::new();
            if !req_id.is_empty() && req_id.len() <= 256 {
                actions.push(slack_button(
                    SLACK_ACTION_PUBLISH_APPROVE,
                    "Approve & publish",
                    &req_id,
                    "primary",
                ));
                actions.push(slack_button(
                    SLACK_ACTION_PUBLISH_REJECT,
                    "Reject",
                    &req_id,
                    "danger",
                ));
            }
            (
                format!("{prefix} · Publish request"),
                lines.join("\n"),
                actions,
            )
        }
        "recovery_item.created" => {
            let item_id = payload_text(payload, "recoveryItemId");
            let mut lines = vec![format!("*Trigger:* {}", slack_code(trigger))];
            let wf_id = payload_text(payload, "workflowId");
            if !wf_id.is_empty() {
                lines.push(format!("*Workflow:* {}", slack_code(&wf_id)));
            }
            let severity = payload_text(payload, "severity");
            if !severity.is_empty() {
                lines.push(format!("*Severity:* {}", slack_escape(&severity)));
            }
            let mut actions = Vec::new();
            if !item_id.is_empty() && item_id.len() <= 256 {
                actions.push(slack_button(
                    SLACK_ACTION_RECOVERY_ACKNOWLEDGE,
                    "Acknowledge",
                    &item_id,
                    "primary",
                ));
                actions.push(slack_button(
                    SLACK_ACTION_RECOVERY_ASSIGN_TO_ME,
                    "Assign to me",
                    &item_id,
                    "",
                ));
            }
            (
                format!("{prefix} · Recovery alert"),
                lines.join("\n"),
                actions,
            )
        }
        _ => {
            let mut lines = vec![format!("*Trigger:* {}", slack_code(trigger))];
            let wf_id = payload_text(payload, "workflowId");
            if !wf_id.is_empty() {
                lines.push(format!("*Workflow:* {}", slack_code(&wf_id)));
            }
            let run_id = payload_text(payload, "runId");
            if !run_id.is_empty() {
                lines.push(format!("*Run:* {}", slack_code(&run_id)));
            }
            (format!("{prefix} · Alert"), lines.join("\n"), Vec::new())
        }
    };

    let mut blocks = vec![
        json!({
            "type": "header",
            "text": { "type": "plain_text", "text": truncate_slack_text(&title, 150) }
        }),
        json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": truncate_slack_text(&summary, SLACK_BLOCK_TEXT_MAX) }
        }),
    ];
    if !actions.is_empty() {
        blocks.push(json!({
            "type": "actions",
            "elements": actions
        }));
    }
    json!({
        "text": truncate_slack_text(&format!("{} — {summary}", slack_escape(&title)), 500),
        "blocks": blocks
    })
}

/* ----------------------------- PDF 1.4 Writer ----------------------------- */

pub const PDF_TEMPLATE_MAX: usize = 200_000;
pub const PDF_EXPANDED_TEMPLATE_MAX: usize = 1 << 20;
pub const PDF_FILENAME_MAX_RUNES: usize = 128;

static PDF_PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([A-Za-z0-9_]{1,64})\}\}").expect("placeholder regex"));
static PDF_NUMBERED_LIST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\s+").expect("numbered list regex"));
static PDF_BOLD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*(.+?)\*\*").expect("bold regex"));
static PDF_ITALIC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*(.+?)\*").expect("italic regex"));
static HTML_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]+>").expect("html tag regex"));

pub fn validate_pdf_filename(filename: &str) -> Result<(), String> {
    if filename.is_empty()
        || filename != filename.trim()
        || filename == "."
        || filename == ".."
        || filename.contains("..")
        || filename.contains('/')
        || filename.contains('\\')
        || filename.len() > 512
        || filename.chars().count() > PDF_FILENAME_MAX_RUNES
    {
        return Err(format!(
            "filename must be a safe base name of at most {PDF_FILENAME_MAX_RUNES} characters"
        ));
    }
    if filename.chars().any(|c| c.is_control()) {
        return Err("filename must not contain control characters".to_owned());
    }
    Ok(())
}

pub fn substitute_pdf_variables_bounded(
    template: &str,
    variables: &HashMap<String, String>,
    maximum: usize,
) -> Option<String> {
    let mut out = String::with_capacity(template.len().min(maximum));
    let mut last = 0usize;
    for caps in PDF_PLACEHOLDER_RE.captures_iter(template) {
        let m = caps.get(0)?;
        let prefix = &template[last..m.start()];
        if out.len() + prefix.len() > maximum {
            return None;
        }
        out.push_str(prefix);
        let key = caps.get(1)?.as_str();
        let replacement = variables.get(key).map(String::as_str).unwrap_or(m.as_str());
        if out.len() + replacement.len() > maximum {
            return None;
        }
        out.push_str(replacement);
        last = m.end();
    }
    let tail = &template[last..];
    if out.len() + tail.len() > maximum {
        return None;
    }
    out.push_str(tail);
    Some(out)
}

struct PdfLine {
    text: String,
    font: &'static str,
    size: f64,
}

fn strip_inline_md(text: &str) -> String {
    let no_bold = PDF_BOLD_RE.replace_all(text, "$1");
    PDF_ITALIC_RE.replace_all(&no_bold, "$1").into_owned()
}

fn wrap_pdf_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(20);
    if text.len() <= width {
        return vec![text.to_owned()];
    }
    let mut wrapped = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            wrapped.push(current);
            current = word.to_owned();
        }
    }
    if !current.is_empty() {
        wrapped.push(current);
    }
    if wrapped.is_empty() {
        vec![String::new()]
    } else {
        wrapped
    }
}

fn escape_pdf_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() => out.push(c),
            // Base-14 Helvetica uses WinAnsi/Latin-1; map common punctuation cleanly.
            '•' => out.push('-'),
            '—' | '–' => out.push('-'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            '…' => out.push_str("..."),
            c if (c as u32) <= 0xFF => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

pub fn render_markdown_pdf(markdown: &str) -> Vec<u8> {
    let mut lines: Vec<PdfLine> = Vec::new();
    let mut in_code = false;
    let mut list_index = 0usize;

    let push = |lines: &mut Vec<PdfLine>, text: String, font: &'static str, size: f64| {
        let width = ((495.0 / (size * 0.55)) as usize).max(20);
        for chunk in wrap_pdf_text(&text, width) {
            lines.push(PdfLine {
                text: chunk,
                font,
                size,
            });
        }
    };

    for raw in markdown.split('\n') {
        let line = raw.trim_end_matches([' ', '\t', '\r']);
        if line.starts_with("```") {
            in_code = !in_code;
            list_index = 0;
        } else if in_code {
            lines.push(PdfLine {
                text: raw.trim_end_matches('\r').to_owned(),
                font: "F4",
                size: 9.0,
            });
        } else if let Some(rest) = line.strip_prefix("### ") {
            push(&mut lines, strip_inline_md(rest), "F2", 12.0);
            list_index = 0;
        } else if let Some(rest) = line.strip_prefix("## ") {
            push(&mut lines, strip_inline_md(rest), "F2", 14.0);
            list_index = 0;
        } else if let Some(rest) = line.strip_prefix("# ") {
            push(&mut lines, strip_inline_md(rest), "F2", 18.0);
            list_index = 0;
        } else if line == "---" {
            lines.push(PdfLine {
                text: "_".repeat(70),
                font: "F1",
                size: 8.0,
            });
            list_index = 0;
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            push(
                &mut lines,
                format!("-  {}", strip_inline_md(rest)),
                "F1",
                11.0,
            );
        } else if PDF_NUMBERED_LIST_RE.is_match(line) {
            list_index += 1;
            let rest = PDF_NUMBERED_LIST_RE.replace(line, "");
            push(
                &mut lines,
                format!("{list_index}.  {}", strip_inline_md(&rest)),
                "F1",
                11.0,
            );
        } else if line.is_empty() {
            lines.push(PdfLine {
                text: String::new(),
                font: "F1",
                size: 11.0,
            });
            list_index = 0;
        } else {
            let font = if PDF_BOLD_RE.is_match(line) && PDF_BOLD_RE.replace_all(line, "").is_empty()
            {
                "F2"
            } else if PDF_ITALIC_RE.is_match(line) && PDF_ITALIC_RE.replace_all(line, "").is_empty()
            {
                "F3"
            } else {
                "F1"
            };
            push(&mut lines, strip_inline_md(line), font, 11.0);
            list_index = 0;
        }
    }
    build_pdf_bytes(&lines)
}

pub fn render_html_pdf(html: &str) -> Vec<u8> {
    let normalized = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n\n")
        .replace("</h1>", "\n\n")
        .replace("</h2>", "\n\n")
        .replace("</h3>", "\n\n")
        .replace("</li>", "\n")
        .replace("<h1>", "# ")
        .replace("<h2>", "## ")
        .replace("<h3>", "### ")
        .replace("<li>", "- ")
        .replace("<hr>", "\n---\n")
        .replace("<hr/>", "\n---\n");
    let stripped = HTML_TAG_RE.replace_all(&normalized, "");
    let decoded = stripped
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    render_markdown_pdf(&decoded)
}

fn build_pdf_bytes(lines: &[PdfLine]) -> Vec<u8> {
    const TOP_MARGIN: f64 = 760.0;
    const BOTTOM_MARGIN: f64 = 40.0;
    let mut pages: Vec<String> = vec![String::new()];
    let mut cursor = TOP_MARGIN;

    for line in lines {
        let line_height = line.size * 1.45;
        if cursor - line_height < BOTTOM_MARGIN {
            pages.push(String::new());
            cursor = TOP_MARGIN;
        }
        cursor -= line_height;
        if line.text.is_empty() {
            continue;
        }
        let page = pages.last_mut().expect("at least one page");
        page.push_str(&format!(
            "BT /{} {:.1} Tf 50 {:.1} Td ({}) Tj ET\n",
            line.font,
            line.size,
            cursor,
            escape_pdf_text(&line.text)
        ));
    }

    let mut out = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");

    let write_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &str| {
        offsets.push(out.len());
        let id = offsets.len();
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    };

    let page_obj_ids: Vec<usize> = (0..pages.len()).map(|i| 7 + i * 2 + 1).collect();
    let kids: Vec<String> = page_obj_ids.iter().map(|id| format!("{id} 0 R")).collect();

    write_obj(&mut out, &mut offsets, "<< /Type /Catalog /Pages 2 0 R >>");
    write_obj(
        &mut out,
        &mut offsets,
        &format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        ),
    );
    for (font_key, base) in [
        ("F1", "Helvetica"),
        ("F2", "Helvetica-Bold"),
        ("F3", "Helvetica-Oblique"),
        ("F4", "Courier"),
    ] {
        let _ = font_key;
        write_obj(
            &mut out,
            &mut offsets,
            &format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} >>"),
        );
    }

    for (idx, content) in pages.iter().enumerate() {
        let content_id = 7 + idx * 2;
        write_obj(
            &mut out,
            &mut offsets,
            &format!(
                "<< /Length {} >>\nstream\n{}endstream",
                content.len(),
                content
            ),
        );
        write_obj(
            &mut out,
            &mut offsets,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> >>"
            ),
        );
    }

    let xref_offset = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

/* ------------------------- Customer SQL Validation ------------------------ */

pub const DB_SQL_TEXT_MAX: usize = 20_000;

static DB_SAFE_IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("ident regex"));
static DB_COMMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"--|/\*").expect("comment regex"));
static DB_DANGEROUS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(create|alter|drop|truncate|grant|revoke|copy|listen|notify|vacuum|analyze|call|do|execute|prepare|deallocate|reset|show|begin|commit|rollback|savepoint|release)\b")
        .expect("dangerous sql regex")
});
static DB_CTE_WRITE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(insert|update|delete|merge)\b").expect("cte write regex"));
static DB_PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$(\d+)").expect("placeholder regex"));
static DB_QUOTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'(?:[^']|'')*'|"(?:[^"]|"")*""#).expect("quoted regex"));
static DB_PG_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)postgres(?:ql)?://\S+").expect("pg url regex"));

pub fn is_safe_db_identifier(ident: &str) -> bool {
    !ident.is_empty() && ident.len() <= 63 && DB_SAFE_IDENT_RE.is_match(ident)
}

pub fn redact_db_error(err: &str) -> String {
    let no_urls = DB_PG_URL_RE.replace_all(err, "[REDACTED_DSN]");
    scrub_secret_shapes(&no_urls)
}

pub fn validate_customer_sql(
    sql: &str,
    write_allowed: bool,
    param_count: usize,
) -> Result<(), String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() || trimmed.len() > DB_SQL_TEXT_MAX {
        return Err(format!(
            "sql must be non-empty and at most {DB_SQL_TEXT_MAX} bytes"
        ));
    }
    if trimmed.contains(';') {
        return Err("sql must be a single statement without semicolons".to_owned());
    }
    if trimmed.contains("$$") {
        return Err("dollar-quoted SQL strings are not allowed".to_owned());
    }
    let code = DB_QUOTED_RE.replace_all(trimmed, " '' ");
    if DB_COMMENT_RE.is_match(&code) {
        return Err("SQL comments are not allowed".to_owned());
    }
    let verb = code
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if write_allowed {
        if !matches!(verb.as_str(), "insert" | "update" | "delete" | "with") {
            return Err(
                "db.query.write only accepts INSERT, UPDATE, DELETE, or WITH statements".to_owned(),
            );
        }
    } else {
        if !matches!(verb.as_str(), "select" | "with" | "values") {
            return Err("db.query.read only accepts SELECT, WITH, or VALUES statements".to_owned());
        }
        if DB_CTE_WRITE_RE.is_match(&code) {
            return Err(
                "db.query.read cannot contain write verbs (INSERT/UPDATE/DELETE/MERGE)".to_owned(),
            );
        }
    }
    // Allow `ON CONFLICT (...) DO NOTHING / DO UPDATE` while rejecting standalone `DO` blocks.
    let without_upsert_do = Regex::new(r"(?i)\bdo\s+(?:nothing|update)\b")
        .expect("upsert regex")
        .replace_all(&code, " ");
    if DB_DANGEROUS_RE.is_match(&without_upsert_do) {
        return Err("SQL contains a disallowed DDL or session statement".to_owned());
    }
    let mut max_placeholder = 0usize;
    let mut seen: HashSet<usize> = HashSet::new();
    for caps in DB_PLACEHOLDER_RE.captures_iter(&code) {
        let idx: usize = caps
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        if idx == 0 {
            return Err("SQL placeholders must start at $1".to_owned());
        }
        max_placeholder = max_placeholder.max(idx);
        seen.insert(idx);
    }
    if max_placeholder != param_count || seen.len() != param_count {
        return Err(format!(
            "SQL placeholders ($1..${max_placeholder}) do not match params length ({param_count})"
        ));
    }
    Ok(())
}

/* --------------------- PagerDuty Policy & Verification -------------------- */

pub fn evaluate_pagerduty_policy(input: &Map<String, Value>) -> Result<Value, String> {
    let event_type = input.get("eventType").and_then(Value::as_str).unwrap_or("");
    let evaluated_at_str = input
        .get("evaluatedAt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let evaluated_at: DateTime<Utc> = DateTime::parse_from_rfc3339(evaluated_at_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| "evaluatedAt must be valid RFC3339".to_owned())?;
    let incident = input
        .get("incident")
        .and_then(Value::as_object)
        .ok_or_else(|| "incident must be an object".to_owned())?;
    let target_user = input
        .get("pagerDutyUserId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let snooze_seconds = input
        .get("snoozeSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if snooze_seconds <= 0 {
        return Err("snoozeSeconds must be positive".to_owned());
    }

    let actionable_types: Vec<&str> = input
        .get("actionableEventTypes")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_else(|| {
            vec![
                "incident.triggered",
                "incident.escalated",
                "incident.reassigned",
            ]
        });

    let mut reasons: Vec<String> = Vec::new();
    if !actionable_types.contains(&event_type) {
        reasons.push(format!("eventType {event_type} is not actionable"));
    }
    let inc_status = incident.get("status").and_then(Value::as_str).unwrap_or("");
    if inc_status == "resolved" {
        reasons.push("incident is already resolved".to_owned());
    }
    if let Some(allowed_services) = input.get("serviceIds").and_then(Value::as_array)
        && !allowed_services.is_empty()
    {
        let svc_id = incident
            .get("service")
            .and_then(Value::as_object)
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !allowed_services
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s == svc_id)
        {
            reasons.push("incident service not in policy serviceIds".to_owned());
        }
    }
    if let Some(urgencies) = input.get("urgencies").and_then(Value::as_array)
        && !urgencies.is_empty()
    {
        let urg = incident
            .get("urgency")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !urgencies.iter().filter_map(Value::as_str).any(|u| u == urg) {
            reasons.push("incident urgency not in policy urgencies".to_owned());
        }
    }
    if !target_user.is_empty() {
        let assigned = incident
            .get("assignments")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|a| {
                    a.get("assignee")
                        .and_then(Value::as_object)
                        .and_then(|u| u.get("id"))
                        .and_then(Value::as_str)
                        == Some(target_user)
                })
            });
        if !assigned {
            reasons.push("incident is not assigned to pagerDutyUserId".to_owned());
        }
    }

    // Check working hours window against UTC weekday/time (matches standard schedules).
    let in_working_hours = if let Some(wh) = input.get("workingHours").and_then(Value::as_array) {
        let day_num = evaluated_at.weekday().num_days_from_sunday();
        let now_time = evaluated_at.time();
        wh.iter().any(|slot| {
            let Some(obj) = slot.as_object() else {
                return false;
            };
            let days_match = obj.get("days").and_then(Value::as_array).is_some_and(|ds| {
                ds.iter()
                    .filter_map(Value::as_u64)
                    .any(|d| d as u32 == day_num)
            });
            let start = obj
                .get("start")
                .and_then(Value::as_str)
                .and_then(|s| NaiveTime::parse_from_str(s, "%H:%M").ok());
            let end = obj
                .get("end")
                .and_then(Value::as_str)
                .and_then(|s| NaiveTime::parse_from_str(s, "%H:%M").ok());
            match (days_match, start, end) {
                (true, Some(s), Some(e)) => now_time >= s && now_time < e,
                _ => false,
            }
        })
    } else {
        false
    };
    let window_mode = input
        .get("windowMode")
        .and_then(Value::as_str)
        .unwrap_or("outside_working_hours");
    let window_matches = match window_mode {
        "during_working_hours" => in_working_hours,
        "always" => true,
        _ => !in_working_hours,
    };
    if !window_matches {
        reasons.push(format!("outside configured windowMode ({window_mode})"));
    }

    let should_act = reasons.is_empty();
    let expected_snooze_until = evaluated_at + chrono::Duration::seconds(snooze_seconds);
    let _ = evaluated_at.hour();
    let mut out = BTreeMap::new();
    out.insert("shouldAct".to_owned(), json!(should_act));
    out.insert(
        "action".to_owned(),
        json!(if should_act {
            "acknowledge_and_snooze"
        } else {
            "ignore"
        }),
    );
    out.insert("reasons".to_owned(), json!(reasons));
    out.insert("snoozeSeconds".to_owned(), json!(snooze_seconds));
    out.insert(
        "expectedSnoozeUntil".to_owned(),
        json!(expected_snooze_until.to_rfc3339()),
    );
    Ok(Value::Object(out.into_iter().collect()))
}

pub fn verify_pagerduty_outcome(input: &Map<String, Value>) -> Result<Value, String> {
    let incident = input
        .get("incident")
        .and_then(Value::as_object)
        .ok_or_else(|| "incident must be an object".to_owned())?;
    let expected_id = input
        .get("expectedIncidentId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let actual_id = incident.get("id").and_then(Value::as_str).unwrap_or("");
    let status = incident.get("status").and_then(Value::as_str).unwrap_or("");
    let id_ok = !expected_id.is_empty() && actual_id == expected_id;
    let ack_ok = status == "acknowledged";
    let mut problems = Vec::new();
    if !id_ok {
        problems.push(format!(
            "incident id mismatch: got {actual_id}, expected {expected_id}"
        ));
    }
    if !ack_ok {
        problems.push(format!(
            "incident status is {status}, expected acknowledged"
        ));
    }
    Ok(json!({
        "verified": problems.is_empty(),
        "incidentId": actual_id,
        "status": status,
        "problems": problems,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_policy_matches_filters_workflows_glob_and_severity() {
        let params: Map<String, Value> = serde_json::from_value(json!({
            "workflowIds": ["wf-1"],
            "errorSignaturePattern": "timeout"
        }))
        .unwrap();
        let payload: Map<String, Value> = serde_json::from_value(json!({
            "workflowId": "wf-1",
            "errorSignature": "HTTP timeout calling downstream"
        }))
        .unwrap();
        assert!(alert_policy_matches("dlq.entry_created", &params, &payload));
        let wrong_wf: Map<String, Value> = serde_json::from_value(json!({
            "workflowId": "wf-2",
            "errorSignature": "HTTP timeout calling downstream"
        }))
        .unwrap();
        assert!(!alert_policy_matches(
            "dlq.entry_created",
            &params,
            &wrong_wf
        ));
    }

    #[test]
    fn slack_card_builds_interactive_buttons_and_escapes_mrkdwn() {
        let payload: Map<String, Value> = serde_json::from_value(json!({
            "approvalId": "apr-1",
            "paramsDigest": "abc123",
            "tool": "slack.post",
            "runId": "run-1"
        }))
        .unwrap();
        let card = build_slack_alert_payload("tool_approval.requested", "Ops <Alert>", &payload);
        assert_eq!(card["blocks"][0]["type"], json!("header"));
        assert_eq!(card["blocks"][2]["type"], json!("actions"));
        assert_eq!(
            card["blocks"][2]["elements"][0]["action_id"],
            json!(SLACK_ACTION_TOOL_APPROVAL_APPROVE)
        );
        assert!(card["text"].as_str().unwrap().contains("&lt;Alert&gt;"));
    }

    #[test]
    fn pdf_writer_produces_valid_pdf14_header_and_substitutes_variables() {
        let mut vars = HashMap::new();
        vars.insert("name".to_owned(), "Janusly".to_owned());
        let expanded = substitute_pdf_variables_bounded(
            "# Report for {{name}}\n\nHello **world**",
            &vars,
            1024,
        )
        .unwrap();
        assert!(expanded.contains("Report for Janusly"));
        let bytes = render_markdown_pdf(&expanded);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn customer_sql_validator_enforces_read_only_and_placeholders() {
        assert!(
            validate_customer_sql("SELECT id, name FROM users WHERE id = $1", false, 1).is_ok()
        );
        assert!(validate_customer_sql("SELECT 1; DROP TABLE users", false, 0).is_err());
        assert!(
            validate_customer_sql(
                "WITH x AS (DELETE FROM users RETURNING *) SELECT * FROM x",
                false,
                0
            )
            .is_err()
        );
        assert!(
            validate_customer_sql(
                "INSERT INTO logs (msg) VALUES ($1) ON CONFLICT (id) DO NOTHING",
                true,
                1
            )
            .is_ok()
        );
        assert!(validate_customer_sql("SELECT * FROM users WHERE id = $1", false, 0).is_err());
    }
}
