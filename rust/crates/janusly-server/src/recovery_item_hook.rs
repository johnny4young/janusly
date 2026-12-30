//! Opens the recovery item of a dead letter, inside the transaction that fails
//! the node.

use std::collections::HashMap;

use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row_tx};
use janusly_db::{dag_worker as db_dw, org_extras as db_ex};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const DEBOUNCE_MIN_SECONDS: i64 = 30;
const DEBOUNCE_MAX_SECONDS: i64 = 3600;
const CREATED_BY: &str = "system";

pub(crate) struct NewIncident<'a> {
    pub org_id: &'a str,
    pub dead_letter_id: &'a str,
    pub workflow_id: &'a str,
    pub error_signature: &'a str,
}

fn default_sla_minutes(severity: &str) -> Option<i64> {
    match severity {
        "p1" => Some(60),
        "p2" => Some(240),
        "p3" => Some(1440),
        "p4" => Some(10080),
        _ => None,
    }
}

/// `policies` is `recovery.slaPolicies`: minutes by severity, as JSON text.
fn sla_minutes(severity: &str, policies: &Value) -> i64 {
    policies
        .as_str()
        .and_then(|raw| serde_json::from_str::<HashMap<String, f64>>(raw).ok())
        .and_then(|minutes| minutes.get(severity).copied())
        .filter(|minutes| (1.0..=43200.0).contains(minutes))
        .map(|minutes| minutes as i64)
        .or_else(|| default_sla_minutes(severity))
        .unwrap_or(1440)
}

/// Runs `work` so that its failure undoes only itself. An error means that the
/// transaction is lost.
macro_rules! in_savepoint {
    ($conn:expr, $name:literal, $work:expr) => {{
        sqlx::query(concat!("SAVEPOINT ", $name))
            .execute(&mut *$conn)
            .await?;
        let result = $work;
        if let Err(error) = &result {
            tracing::warn!(%error, step = $name, "optional recovery item step failed");
            sqlx::query(concat!("ROLLBACK TO SAVEPOINT ", $name))
                .execute(&mut *$conn)
                .await?;
        }
        sqlx::query(concat!("RELEASE SAVEPOINT ", $name))
            .execute(&mut *$conn)
            .await?;
        result
    }};
}

/// An incident is optional, so its problems never fail the caller; one that is
/// written commits together with its audit row.
pub(crate) async fn auto_create_recovery_item(
    conn: &mut PgConnection,
    incident: &NewIncident<'_>,
) -> Result<(), sqlx::Error> {
    let settings = in_savepoint!(
        conn,
        "recovery_item_settings",
        recovery_settings(conn, incident.org_id).await
    )
    .unwrap_or_default();
    let setting = |key: &str| {
        get_definition(key)
            .map(|def| resolve_one(def, &settings, &|name: &str| std::env::var(name).ok()).0)
            .unwrap_or_default()
    };
    if setting("recovery.autoCreateItems") != json!(true) {
        return Ok(());
    }
    let window = setting("recovery.debounceWindowSeconds")
        .as_f64()
        .unwrap_or(0.0) as i64;
    let policies = setting("recovery.slaPolicies");
    let _ = in_savepoint!(
        conn,
        "recovery_item_create",
        create_or_attach(conn, incident, window, &policies).await
    );
    Ok(())
}

async fn recovery_settings(
    conn: &mut PgConnection,
    org_id: &str,
) -> Result<HashMap<String, Value>, sqlx::Error> {
    let mut settings = HashMap::new();
    for key in [
        "recovery.autoCreateItems",
        "recovery.debounceWindowSeconds",
        "recovery.slaPolicies",
    ] {
        if let Some(value) = db_ex::get_org_config_value_tx(conn, org_id, key).await? {
            settings.insert(key.to_owned(), value.0);
        }
    }
    Ok(settings)
}

async fn create_or_attach(
    conn: &mut PgConnection,
    incident: &NewIncident<'_>,
    window: i64,
    policies: &Value,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    let mut metadata = Map::from_iter([
        ("deadLetterId".to_owned(), json!(incident.dead_letter_id)),
        ("errorSignature".to_owned(), json!(incident.error_signature)),
        ("workflowId".to_owned(), json!(incident.workflow_id)),
        ("actor".to_owned(), json!(CREATED_BY)),
    ]);

    // A storm of one failure is one incident with many occurrences.
    if window > 0 && !incident.error_signature.is_empty() && !incident.workflow_id.is_empty() {
        let seconds = window.clamp(DEBOUNCE_MIN_SECONDS, DEBOUNCE_MAX_SECONDS);
        if let Some(parent) = db_dw::find_open_recovery_item_for_debounce_tx(
            conn,
            incident.org_id,
            incident.workflow_id,
            incident.error_signature,
            now - ChronoDuration::seconds(seconds),
        )
        .await?
        {
            if parent.dead_letter_id == incident.dead_letter_id {
                return Ok(());
            }
            let attached = db_dw::insert_recovery_item_child_tx(
                conn,
                &Uuid::new_v4().to_string(),
                incident.org_id,
                &parent.id,
                incident.dead_letter_id,
            )
            .await?;
            if attached == 0 {
                return Ok(());
            }
            let count =
                db_dw::bump_recovery_item_occurrence_tx(conn, incident.org_id, &parent.id).await?;
            metadata.insert("occurrenceCount".to_owned(), json!(count));
            return write_audit(
                conn,
                incident,
                "recovery.item.occurrence_attached",
                &parent.id,
                metadata,
            )
            .await;
        }
    }

    let stored = if incident.workflow_id.is_empty() {
        None
    } else {
        db_dw::get_workflow_severity_default_tx(conn, incident.org_id, incident.workflow_id).await?
    };
    let severity = stored
        .filter(|severity| default_sla_minutes(severity).is_some())
        .unwrap_or_else(|| "p3".to_owned());
    let item_id = Uuid::new_v4().to_string();
    let created = db_dw::insert_recovery_item_tx(
        conn,
        &item_id,
        incident.org_id,
        incident.dead_letter_id,
        (!incident.workflow_id.is_empty()).then_some(incident.workflow_id),
        &severity,
        now + ChronoDuration::minutes(sla_minutes(&severity, policies)),
        incident.error_signature,
        CREATED_BY,
    )
    .await?;
    if created == 0 {
        return Ok(());
    }
    metadata.insert("severity".to_owned(), json!(severity));
    write_audit(conn, incident, "recovery.item.created", &item_id, metadata).await
}

async fn write_audit(
    conn: &mut PgConnection,
    incident: &NewIncident<'_>,
    action: &str,
    item_id: &str,
    metadata: Map<String, Value>,
) -> Result<(), sqlx::Error> {
    let metadata = Value::Object(metadata);
    let id = Uuid::new_v4().to_string();
    let row = NewAuditLog {
        id: &id,
        org_id: incident.org_id,
        user_id: None,
        action,
        target_type: Some("recovery-item"),
        target_id: Some(item_id),
        metadata: &metadata,
    };
    let _ = in_savepoint!(
        conn,
        "recovery_item_audit",
        insert_audit_log_row_tx(conn, row).await
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_replaces_only_the_severities_it_names() {
        let policies = json!("{\"p1\": 30, \"p2\": 50000}");
        assert_eq!(sla_minutes("p1", &policies), 30);
        assert_eq!(sla_minutes("p2", &policies), 240);
        assert_eq!(sla_minutes("p4", &policies), 10080);
        assert_eq!(sla_minutes("p1", &json!("")), 60);
        assert_eq!(sla_minutes("p1", &json!("not json")), 60);
    }
}
