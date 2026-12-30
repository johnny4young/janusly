use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::webhooksig::{self, Posture};

pub const SCIM_ACTOR: &str = "scim:webhook";
pub const SCIM_BODY_MAX_BYTES: usize = 1 << 20;
pub const SCIM_SIGNATURE_TOLERANCE_SECONDS: i64 = 300;
pub const SCIM_RESYNC_MAX_MEMBERS: i64 = 5000;
pub const SCIM_GROUP_STATE_DEFAULT_LIMIT: i64 = 100;
pub const SCIM_GROUP_STATE_MAX_LIMIT: i64 = 200;

pub fn role_rank(role: &str) -> i32 {
    match role {
        "viewer" => 1,
        "editor" => 2,
        "admin" => 3,
        _ => -1,
    }
}

pub fn is_scim_builtin_role(role: &str) -> bool {
    role_rank(role) > 0
}

pub fn derive_scim_role(
    user_group_ids: &[String],
    mappings: &HashMap<String, String>,
    default_role: &str,
) -> String {
    let mut best = "";
    let mut best_rank = 0_i32;
    for group_id in user_group_ids {
        let Some(role) = mappings.get(group_id) else {
            continue;
        };
        let rank = role_rank(role);
        if rank > best_rank {
            best_rank = rank;
            best = role.as_str();
        }
    }
    if best.is_empty() {
        default_role.to_owned()
    } else {
        best.to_owned()
    }
}

pub fn verify_workos_signature(
    header: &str,
    raw_body: &str,
    secret: &str,
    now: DateTime<Utc>,
) -> Result<(), &'static str> {
    if secret.is_empty() {
        return Err("missing_secret");
    }
    if header.is_empty() {
        return Err("missing_header");
    }
    let (timestamp_raw, candidates) = webhooksig::parse_header(header, "t", "v1");
    if timestamp_raw.is_empty() || candidates.is_empty() {
        return Err("malformed_header");
    }
    let posture = Posture {
        compose: &|t, body| format!("{t}.{body}"),
        tolerance_seconds: SCIM_SIGNATURE_TOLERANCE_SECONDS,
        timestamp_millis: true,
        asymmetric_skew_reasons: true,
    };
    webhooksig::verify(
        &timestamp_raw,
        &candidates,
        raw_body,
        secret,
        now.timestamp(),
        &posture,
    )
    .map(|_| ())
}

#[derive(Debug, Clone)]
pub struct ScimEvent {
    pub id: String,
    pub event: String,
    pub created_at: String,
    pub data: Map<String, Value>,
}

pub fn parse_scim_event(raw: &Map<String, Value>) -> Option<ScimEvent> {
    let id = raw.get("id")?.as_str()?;
    let event = raw.get("event")?.as_str()?;
    let created_at = raw.get("created_at")?.as_str()?;
    let data = raw.get("data")?.as_object()?;
    if id.is_empty() || event.is_empty() || created_at.is_empty() {
        return None;
    }
    Some(ScimEvent {
        id: id.to_owned(),
        event: event.to_owned(),
        created_at: created_at.to_owned(),
        data: data.clone(),
    })
}

pub fn scim_string_field<'a>(data: &'a Map<String, Value>, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn scim_primary_email(data: &Map<String, Value>) -> String {
    let direct = scim_string_field(data, "email");
    if !direct.is_empty() {
        return direct.to_owned();
    }
    if let Some(arr) = data.get("emails")
        && let Some(found) = scim_primary_email_from_array(arr)
    {
        return found;
    }
    if let Some(custom) = data.get("custom_attributes").and_then(Value::as_object)
        && let Some(arr) = custom.get("emails")
        && let Some(found) = scim_primary_email_from_array(arr)
    {
        return found;
    }
    String::new()
}

fn scim_primary_email_from_array(emails: &Value) -> Option<String> {
    let entries = emails.as_array()?;
    let mut first: Option<String> = None;
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let value = scim_string_field(obj, "value");
        if value.is_empty() {
            continue;
        }
        if obj.get("primary").and_then(Value::as_bool) == Some(true) {
            return Some(value.to_owned());
        }
        if first.is_none() {
            first = Some(value.to_owned());
        }
    }
    first
}

pub fn extract_scim_directory_id(event: &ScimEvent) -> String {
    let direct = scim_string_field(&event.data, "directory_id");
    if !direct.is_empty() {
        return direct.to_owned();
    }
    if let Some(dir) = event.data.get("directory").and_then(Value::as_object) {
        return scim_string_field(dir, "id").to_owned();
    }
    String::new()
}

pub fn parse_scim_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn highest_rank_role_wins_or_falls_back_to_default() {
        let mut mappings = HashMap::new();
        mappings.insert("g_view".to_owned(), "viewer".to_owned());
        mappings.insert("g_admin".to_owned(), "admin".to_owned());
        mappings.insert("g_custom".to_owned(), "super_custom".to_owned());

        assert_eq!(
            derive_scim_role(&["g_view".into(), "g_admin".into()], &mappings, "viewer"),
            "admin"
        );
        assert_eq!(
            derive_scim_role(&["g_custom".into()], &mappings, "editor"),
            "editor"
        );
        assert_eq!(derive_scim_role(&[], &mappings, "viewer"), "viewer");
    }

    #[test]
    fn extracts_primary_email_across_workos_shapes() {
        let direct = json!({ "email": "a@example.com" });
        assert_eq!(
            scim_primary_email(direct.as_object().unwrap()),
            "a@example.com"
        );

        let arr = json!({
            "emails": [
                { "value": "secondary@example.com", "primary": false },
                { "value": "primary@example.com", "primary": true }
            ]
        });
        assert_eq!(
            scim_primary_email(arr.as_object().unwrap()),
            "primary@example.com"
        );

        let nested = json!({
            "custom_attributes": { "emails": [{ "value": "custom@example.com" }] }
        });
        assert_eq!(
            scim_primary_email(nested.as_object().unwrap()),
            "custom@example.com"
        );
    }
}
