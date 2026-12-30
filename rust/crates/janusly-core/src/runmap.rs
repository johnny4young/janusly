use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::wire::format_rfc3339_nano;

pub const ACTOR_PERSON: &str = "person";
pub const ACTOR_AGENT: &str = "agent";
pub const ACTOR_SYSTEM: &str = "system";
pub const ACTOR_AGENT_STEP: &str = "agent_step";
pub const ACTOR_AI: &str = "ai";

pub const STDIO_OPERATOR_ACTOR_ID: &str = "mcp";
pub const ENGINE_ACTOR_ID: &str = "system:engine";
pub const JANUSLY_AI_ACTOR_ID: &str = "ai:janusly";
pub const JANUSLY_AI_NAME: &str = "Janusly AI";
pub const SERVICE_TOKEN_ACTOR: &str = "service-token";
pub const AGENT_STEP_PREFIX: &str = "agent-step:";

pub const RUN_ACTIVITY_MCP_CALL: &str = "mcp_call";
pub const RUN_ACTIVITY_ASK_ANSWER: &str = "ask_answer";
pub const TOOL_APPROVAL_KIND: &str = "tool_approval";
pub const TOOL_APPROVAL_ON_TIMEOUT: &str = "auto_reject";

pub const DENIED_ERROR_PATH: &str = "error_path";
pub const DENIED_RUN_FAILS: &str = "run_fails";

pub const EXCLUDED_STARTED_RUN: &str = "started_run";
pub const EXCLUDED_SAVED_VERSION: &str = "saved_version";
pub const EXCLUDED_OWNS_AGENT: &str = "owns_agent";
pub const EXCLUDED_ACTED_IN_RUN: &str = "acted_in_run";
pub const EXCLUDED_SUBMITTER_UNKNOWN: &str = "submitter_unknown";

/// Stands for an event submitter nobody recorded. It could be anyone, so while
/// a second person is required it bars every approver.
pub const UNKNOWN_SUBMITTER_ACTOR_ID: &str = "system:unknown-submitter";

pub const WRITE_ATTEMPTS_PER_EXECUTION: i32 = 1;
pub const STUCK_FACTOR: f64 = 3.0;
pub const STUCK_FLOOR_MS: i64 = 30_000;
pub const STUCK_NO_HISTORY_MS: i64 = 10 * 60 * 1000;
pub const MAX_LANE_EVENTS: usize = 200;
pub const MAX_ACTIVITY_ENTRIES: usize = 100;
pub const MAX_PRIOR_STEPS: i32 = 20;

const MAX_DAY_START_AGE_SECS: i64 = 48 * 3600;
const MAX_DAY_START_SKEW_SECS: i64 = 5 * 60;

static APPROVAL_INSTANT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?(Z|([+-])(\d{2}):(\d{2}))$")
        .expect("valid approval instant regex")
});

/* ------------------------- actor classification ------------------------- */

pub fn actor_kind_of(id: &str) -> &'static str {
    if id.starts_with("agent:") {
        ACTOR_AGENT
    } else if id.starts_with("ai:") {
        ACTOR_AI
    } else if id.is_empty()
        || id == STDIO_OPERATOR_ACTOR_ID
        || id.starts_with("system:")
        || id.starts_with("service-token:")
    {
        ACTOR_SYSTEM
    } else {
        ACTOR_PERSON
    }
}

pub fn run_event_actor_kind_of(id: &str) -> &'static str {
    if id.starts_with(AGENT_STEP_PREFIX) {
        ACTOR_AGENT_STEP
    } else {
        actor_kind_of(id)
    }
}

pub fn run_event_actor_id(id: &str) -> &str {
    if id.is_empty() { ENGINE_ACTOR_ID } else { id }
}

pub fn public_run_event_actor_id(id: &str) -> &str {
    if id.starts_with("service-token:") {
        SERVICE_TOKEN_ACTOR
    } else {
        id
    }
}

#[derive(Debug, Default, Clone)]
pub struct ActorNames {
    pub members: HashMap<String, String>,
    pub agents: HashMap<String, String>,
}

impl ActorNames {
    pub fn actor(&self, id: &str) -> Value {
        let kind = actor_kind_of(id);
        match kind {
            ACTOR_AGENT => {
                let client_id = id.strip_prefix("agent:").unwrap_or("");
                let name = self
                    .agents
                    .get(client_id)
                    .filter(|s| !s.is_empty())
                    .cloned();
                json!({ "id": id, "kind": kind, "name": name })
            }
            ACTOR_PERSON => {
                let name = self.members.get(id).filter(|s| !s.is_empty()).cloned();
                json!({ "id": id, "kind": kind, "name": name })
            }
            ACTOR_AI => {
                let name = if id == JANUSLY_AI_ACTOR_ID {
                    Some(JANUSLY_AI_NAME)
                } else {
                    None
                };
                json!({ "id": id, "kind": kind, "name": name })
            }
            _ => json!({ "id": Value::Null, "kind": kind, "name": Value::Null }),
        }
    }

    pub fn run_event_actor(&self, raw_id: &str) -> Value {
        let id = run_event_actor_id(raw_id);
        let kind = run_event_actor_kind_of(id);
        if kind == ACTOR_PERSON || kind == ACTOR_AGENT {
            self.actor(id)
        } else {
            json!({
                "id": public_run_event_actor_id(id),
                "kind": kind,
                "name": Value::Null,
            })
        }
    }
}

/* --------------------- write-side & write-lease rules --------------------- */

pub fn http_method_write_side(method: &str) -> bool {
    !matches!(
        method.trim().to_ascii_uppercase().as_str(),
        "" | "GET" | "HEAD" | "OPTIONS"
    )
}

pub fn is_builtin_write_side_tool(name: &str) -> bool {
    matches!(
        name,
        "db.query.write"
            | "db.query.transaction"
            | "email.send"
            | "github.create_comment"
            | "github.add_labels"
            | "slack.post"
            | "github.create_issue"
            | "webhook.send"
            | "pagerduty.incident.acknowledge"
            | "pagerduty.incident.snooze"
            | "pdf.generate"
            | "sheet.append"
            | "vector.upsert"
    )
}

pub fn tool_call_write_side(name: &str, input: Option<&Map<String, Value>>) -> bool {
    if name == "http.request" {
        let method = input
            .and_then(|m| m.get("method"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return http_method_write_side(method);
    }
    is_builtin_write_side_tool(name)
}

pub fn holds_write_lease(node_type: &str, config: Option<&Map<String, Value>>) -> bool {
    match node_type {
        "loop" => false,
        "http" => {
            let method = config
                .and_then(|c| c.get("method"))
                .and_then(Value::as_str)
                .unwrap_or("");
            http_method_write_side(method)
        }
        "tool" => {
            let Some(tool) = config.and_then(|c| c.get("tool")).and_then(Value::as_str) else {
                return false;
            };
            let input = config
                .and_then(|c| c.get("input"))
                .and_then(Value::as_object);
            tool_call_write_side(tool, input)
        }
        "mcp_tool" => true,
        "agent" | "multi_agent" => config
            .and_then(|c| c.get("allowWriteTools"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

pub fn approval_tool_name(node_type: &str, config: Option<&Map<String, Value>>) -> String {
    if node_type == "http" {
        return "http.request".to_owned();
    }
    config
        .and_then(|c| c.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

pub fn is_live_status(status: &str) -> bool {
    matches!(status, "pending" | "queued" | "running" | "waiting")
}

pub fn is_person_waiting_kind(kind: &str) -> bool {
    matches!(kind, "approval" | "human_form" | TOOL_APPROVAL_KIND)
}

pub fn write_lease_view(
    holds: bool,
    listed: bool,
    status: &str,
    waiting_kind: &str,
    mut used: i32,
    deciders: Option<i32>,
) -> Value {
    if !holds {
        return Value::Null;
    }
    if status == "pending" || status == "queued" {
        used = 0;
    }
    let mut left = (WRITE_ATTEMPTS_PER_EXECUTION - used).max(0);
    if !is_live_status(status) {
        left = 0;
    }
    let waiting = is_person_waiting_kind(waiting_kind);
    let deciders_val = if waiting_kind == TOOL_APPROVAL_KIND {
        deciders.map(Value::from).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    json!({
        "asksPerson": waiting || listed,
        "attemptsAllowed": WRITE_ATTEMPTS_PER_EXECUTION,
        "attemptsLeft": left,
        "attemptsUsed": used,
        "deciders": deciders_val,
        "waitingForPerson": waiting,
    })
}

pub fn is_stuck(elapsed_ms: i64, median_ms: Option<f64>) -> bool {
    match median_ms {
        None => elapsed_ms > STUCK_NO_HISTORY_MS,
        Some(med) => {
            let limit = ((med * STUCK_FACTOR) as i64).max(STUCK_FLOOR_MS);
            elapsed_ms > limit
        }
    }
}

/// The requester ids that keep `user` from deciding when a second person is required.
pub fn barring_requesters(user: &str) -> Vec<String> {
    vec![user.to_owned(), UNKNOWN_SUBMITTER_ACTOR_ID.to_owned()]
}

pub fn is_barred_requester(requesters: &[String], user: &str) -> bool {
    let barring = barring_requesters(user);
    requesters.iter().any(|r| barring.contains(r))
}

pub fn can_decide(
    kind: &str,
    permissions: &HashSet<String>,
    requesters: Option<&[String]>,
    viewer: &str,
    require_second_person: bool,
) -> bool {
    if !permissions.contains("runs.start") {
        return false;
    }
    match kind {
        "approval" | "human_form" => true,
        TOOL_APPROVAL_KIND => match requesters {
            Some(reqs) => !require_second_person || !is_barred_requester(reqs, viewer),
            None => false,
        },
        _ => false,
    }
}

pub fn form_resumable(kind: &str, waiting: &Map<String, Value>, now: DateTime<Utc>) -> bool {
    if kind != "human_form" {
        return true;
    }
    let Some(raw) = waiting.get("resumeTokenExpiresAt").and_then(Value::as_str) else {
        return false;
    };
    DateTime::parse_from_rfc3339(raw)
        .map(|exp| now < exp.with_timezone(&Utc))
        .unwrap_or(false)
}

/* --------------------- instants, inbox & ordering --------------------- */

pub fn parse_absolute_instant(value: &str) -> Option<DateTime<Utc>> {
    let caps = APPROVAL_INSTANT_PATTERN.captures(value.trim())?;
    let year: i32 = caps.get(1)?.as_str().parse().ok()?;
    let month: u32 = caps.get(2)?.as_str().parse().ok()?;
    let day: u32 = caps.get(3)?.as_str().parse().ok()?;
    let hour: u32 = caps.get(4)?.as_str().parse().ok()?;
    let minute: u32 = caps.get(5)?.as_str().parse().ok()?;
    let second: u32 = caps
        .get(6)
        .map(|m| m.as_str().parse())
        .transpose()
        .ok()?
        .unwrap_or(0);
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let millis: u32 = match caps.get(7) {
        Some(m) => {
            let s = m.as_str();
            let padded = format!("{s}{}", "0".repeat(3 - s.len()));
            padded.parse().ok()?
        }
        None => 0,
    };
    let tz_str = caps.get(8)?.as_str();
    let offset_secs: i32 = if tz_str == "Z" {
        0
    } else {
        let sign = caps.get(9)?.as_str();
        let oh: i32 = caps.get(10)?.as_str().parse().ok()?;
        let om: i32 = caps.get(11)?.as_str().parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        let total = oh * 3600 + om * 60;
        if sign == "-" { -total } else { total }
    };
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let naive = date.and_hms_milli_opt(hour, minute, second, millis)?;
    let offset = FixedOffset::east_opt(offset_secs)?;
    offset
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn parse_day_start(raw: Option<&str>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let Some(text) = raw.filter(|s| !s.is_empty()) else {
        // Midnight UTC matching Go's now.Truncate(24 * time.Hour).
        let date = now.date_naive();
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    };
    let parsed = DateTime::parse_from_rfc3339(text).ok()?.with_timezone(&Utc);
    if parsed - now > Duration::seconds(MAX_DAY_START_SKEW_SECS)
        || now - parsed > Duration::seconds(MAX_DAY_START_AGE_SECS)
    {
        return None;
    }
    if parsed > now {
        Some(now)
    } else {
        Some(parsed)
    }
}

pub fn step_timeout(kind: &str, policy: &str) -> &'static str {
    if kind == "human_form" {
        return "expire";
    }
    match policy {
        "fail" => "fail",
        "auto_reject" => "auto_reject",
        "escalate" => "escalate",
        "expire" => "expire",
        _ => "fail",
    }
}

pub fn accountable_for(
    viewer: &str,
    on_behalf_of: &str,
    drafted_by: &str,
    creators: &HashMap<String, String>,
) -> bool {
    if on_behalf_of == viewer || drafted_by == viewer {
        return true;
    }
    if actor_kind_of(drafted_by) != ACTOR_AGENT {
        return false;
    }
    match creators.get(drafted_by) {
        Some(creator) => creator == viewer,
        None => true,
    }
}

#[derive(Debug, Clone)]
pub struct InboxEntry {
    pub fields: Map<String, Value>,
    pub title: String,
    pub workflow_name: String,
    pub requester: String,
    pub since: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub on_timeout: String,
    pub asked_by: String,
    pub assignee: String,
}

impl InboxEntry {
    pub fn render(self, names: &ActorNames) -> Value {
        let mut view = self.fields;
        view.insert("title".to_owned(), Value::String(self.title));
        view.insert(
            "workflowName".to_owned(),
            if self.workflow_name.is_empty() {
                Value::Null
            } else {
                Value::String(self.workflow_name)
            },
        );
        view.insert("requester".to_owned(), names.actor(&self.requester));
        view.insert(
            "since".to_owned(),
            self.since
                .map(|t| Value::String(format_rfc3339_nano(t)))
                .unwrap_or(Value::Null),
        );
        view.insert(
            "expiresAt".to_owned(),
            self.expires_at
                .map(|t| Value::String(format_rfc3339_nano(t)))
                .unwrap_or(Value::Null),
        );
        view.insert(
            "onTimeout".to_owned(),
            if self.on_timeout.is_empty() {
                Value::Null
            } else {
                Value::String(self.on_timeout)
            },
        );
        if !self.asked_by.is_empty() {
            view.insert("askedBy".to_owned(), names.actor(&self.asked_by));
        }
        if !self.assignee.is_empty() {
            view.insert("assignee".to_owned(), names.actor(&self.assignee));
        }
        Value::Object(view)
    }
}

pub fn by_deadline(a: &InboxEntry, b: &InboxEntry) -> Ordering {
    match (a.expires_at, b.expires_at) {
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(ea), Some(eb)) if ea != eb => ea.cmp(&eb),
        _ => match (a.since, b.since) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(sa), Some(sb)) => sa.cmp(&sb),
        },
    }
}

pub fn excluded_for_policy(
    requester_ids: &[String],
    started_by: &str,
    version_saved_by: &str,
    names: &ActorNames,
    creators: &HashMap<String, String>,
    require_second_person: bool,
) -> Vec<Value> {
    if !require_second_person {
        return Vec::new();
    }
    let owners: HashSet<&str> = creators.values().map(String::as_str).collect();
    let mut out = Vec::new();
    for id in requester_ids {
        if id == UNKNOWN_SUBMITTER_ACTOR_ID {
            out.push(json!({ "actor": names.actor(id), "reason": EXCLUDED_SUBMITTER_UNKNOWN }));
        }
        if actor_kind_of(id) != ACTOR_PERSON {
            continue;
        }
        let reason = if id == started_by {
            EXCLUDED_STARTED_RUN
        } else if id == version_saved_by {
            EXCLUDED_SAVED_VERSION
        } else if owners.contains(id.as_str()) {
            EXCLUDED_OWNS_AGENT
        } else {
            EXCLUDED_ACTED_IN_RUN
        };
        out.push(json!({
            "actor": names.actor(id),
            "reason": reason,
        }));
    }
    out
}

pub fn lane_step(
    event_type: &str,
    created_at: Option<DateTime<Utc>>,
    payload_raw: Option<&str>,
) -> Value {
    let mut step = Map::new();
    step.insert(
        "at".to_owned(),
        created_at
            .map(|t| Value::String(format_rfc3339_nano(t)))
            .unwrap_or(Value::Null),
    );
    step.insert("type".to_owned(), Value::String(event_type.to_owned()));

    if let Some(raw) = payload_raw
        && let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(raw)
    {
        for key in ["tool", "status", "agent", "name"] {
            if let Some(val) = payload.get(key).and_then(Value::as_str)
                && !val.is_empty()
            {
                step.insert(key.to_owned(), Value::String(val.to_owned()));
            }
        }
        if !step.contains_key("tool")
            && let Some(plan) = payload.get("plan").and_then(Value::as_object)
            && let Some(tool) = plan.get("tool").and_then(Value::as_str)
            && !tool.is_empty()
        {
            step.insert("tool".to_owned(), Value::String(tool.to_owned()));
        }
        for key in ["iteration", "index"] {
            if let Some(val) = payload.get(key).and_then(Value::as_f64)
                && val >= 0.0
                && val == (val as i64) as f64
            {
                step.insert(key.to_owned(), json!(val as i64));
            }
        }
    }

    Value::Object(step)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_classification_and_public_id_masking() {
        assert_eq!(actor_kind_of("agent:c1"), ACTOR_AGENT);
        assert_eq!(actor_kind_of("ai:janusly"), ACTOR_AI);
        assert_eq!(actor_kind_of("system:cron"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("service-token:abc"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("mcp"), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of(""), ACTOR_SYSTEM);
        assert_eq!(actor_kind_of("user-1"), ACTOR_PERSON);
        assert_eq!(run_event_actor_kind_of("agent-step:n1"), ACTOR_AGENT_STEP);
        assert_eq!(
            public_run_event_actor_id("service-token:xyz"),
            "service-token"
        );
        assert_eq!(run_event_actor_id(""), ENGINE_ACTOR_ID);
    }

    #[test]
    fn parse_absolute_instant_enforces_calendar_bounds() {
        assert!(parse_absolute_instant("2026-06-15T12:30:00Z").is_some());
        assert!(parse_absolute_instant("2026-06-15T12:30:00.5+02:00").is_some());
        assert!(parse_absolute_instant("2026-02-30T12:00:00Z").is_none());
        assert!(parse_absolute_instant("2026-06-15T12:00:00").is_none());
    }

    #[test]
    fn holds_write_lease_matches_tool_and_http_rules() {
        let mut post_cfg = Map::new();
        post_cfg.insert("method".into(), json!("POST"));
        assert!(holds_write_lease("http", Some(&post_cfg)));

        let mut get_cfg = Map::new();
        get_cfg.insert("method".into(), json!("get"));
        assert!(!holds_write_lease("http", Some(&get_cfg)));

        let mut slack_cfg = Map::new();
        slack_cfg.insert("tool".into(), json!("slack.post"));
        assert!(holds_write_lease("tool", Some(&slack_cfg)));
        assert!(!holds_write_lease("loop", Some(&slack_cfg)));
        assert!(holds_write_lease("mcp_tool", None));
    }

    #[test]
    fn parse_day_start_clamps_skew_and_rejects_old() {
        let now = Utc.with_ymd_and_hms(2026, 6, 15, 14, 0, 0).unwrap();
        let default = parse_day_start(None, now).unwrap();
        assert_eq!(default, Utc.with_ymd_and_hms(2026, 6, 15, 0, 0, 0).unwrap());
        let slight_future = parse_day_start(Some("2026-06-15T14:03:00Z"), now).unwrap();
        assert_eq!(slight_future, now);
        assert!(parse_day_start(Some("2026-06-15T14:10:00Z"), now).is_none());
        assert!(parse_day_start(Some("2026-06-10T00:00:00Z"), now).is_none());
    }
}
