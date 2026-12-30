pub mod agent_clients;
pub mod agent_hooks;
pub mod agent_sessions;
pub mod ai_surfaces;
pub mod alerts;
pub mod audit;
pub mod auth_context;
pub mod authoring;
pub mod billing;
pub mod credentials;
pub mod dlq;
pub mod dlq_replay;
pub mod evals;
pub mod identity;
pub mod mcp;
pub mod mcp_http;
pub mod members;
pub mod oauth;
pub mod ops_rollout;
pub mod org_catalog;
pub mod org_config;
pub mod productsurface;
pub mod prompts;
pub mod publish_requests;
pub mod recovery;
pub mod recovery_extra;
pub mod recovery_ops;
pub mod reports;
pub mod roles;
pub mod run_comparison;
pub mod run_lifecycle;
pub mod runmap;
pub mod runs;
pub mod schedule;
pub mod scim;
pub mod semantic_recovery;
pub mod slack_interactions;
pub mod sso;
pub mod status_page;
pub mod stream;
pub mod system_ops;
pub mod trigger_ingest;
pub mod upstream_health;
pub mod usage;
pub mod workflow_health;
pub mod workflow_lifecycle;
pub mod workflow_meta;
pub mod workflow_save;
pub mod workflows;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, Uri};
use axum::routing::{delete, get, post, put};
use janusly_core::orgconfig::AGENTS_REQUIRE_SECOND_PERSON_KEY;
use janusly_db::org_admin as db_org;
use sqlx::PgPool;

use crate::AppState;
use crate::auth::{AuthContext, RouteGate, check_session_csrf};
use crate::response::{OpResult, write_unversioned, write_v1_unauthorized, write_versioned};

pub fn mount_native_routes(router: Router<AppState>) -> Router<AppState> {
    let router = router
        // Auth context, workflows, and runs reads
        .route("/auth/context", get(auth_context::get_auth_context))
        .route("/v1/workflows", get(workflows::list_workflows_v1))
        .route("/workflows", get(workflows::list_workflows_unversioned))
        .route("/v1/workflows/latest", get(workflows::latest_workflow_v1))
        .route(
            "/workflows/latest",
            get(workflows::latest_workflow_unversioned),
        )
        .route("/v1/workflows/versions", get(workflows::list_versions_v1))
        .route(
            "/workflows/versions",
            get(workflows::list_versions_unversioned),
        )
        .route(
            "/v1/workflows/versions/{versionId}",
            get(workflows::get_version_snapshot_v1),
        )
        .route("/v1/runs", get(runs::list_runs_v1))
        .route("/runs", get(runs::list_runs_unversioned))
        .route("/v1/run", get(runs::get_run_v1))
        .route("/run", get(runs::get_run_unversioned))
        .route("/v1/status", get(runs::get_run_v1))
        .route("/status", get(runs::get_run_unversioned))
        // Run lifecycle: start, cancel, tool-approval decide, workflow resume, trigger-event replay
        .route("/start", post(run_lifecycle::start_run_unversioned))
        .route("/v1/start", post(run_lifecycle::start_run_v1))
        .route("/resume", post(run_lifecycle::resume_run_unversioned))
        .route("/v1/resume", post(run_lifecycle::resume_run_v1))
        .route("/run/cancel", post(run_lifecycle::cancel_run_unversioned))
        .route("/v1/run/cancel", post(run_lifecycle::cancel_run_v1))
        .route("/runs/draft-test", post(run_lifecycle::post_draft_test))
        .route(
            "/runs/rerun/preview",
            post(run_lifecycle::post_rerun_preview),
        )
        .route("/runs/rerun", post(run_lifecycle::post_rerun))
        .route("/runs/redrive", post(dlq_replay::runs_redrive_unversioned))
        .route("/v1/runs/redrive", post(dlq_replay::runs_redrive_v1))
        .route("/runs/replay-lab", post(dlq_replay::post_replay_lab))
        .route(
            "/runs/replay-lab/fork",
            post(dlq_replay::post_replay_lab_fork),
        )
        .route("/dlq/replay", post(dlq_replay::dlq_replay_unversioned))
        .route("/v1/dlq/replay", post(dlq_replay::dlq_replay_v1))
        .route("/v1/dlq/redrive", post(dlq_replay::dlq_redrive_v1))
        .route(
            "/dlq/validate-fix",
            post(dlq_replay::validate_fix_unversioned),
        )
        .route("/v1/dlq/validate-fix", post(dlq_replay::validate_fix_v1))
        .route("/dlq/bulk-replay", post(dlq_replay::post_bulk_replay))
        .route("/dlq/cluster-apply", post(dlq_replay::post_cluster_apply))
        .route(
            "/runs/tool-approvals/decide",
            post(run_lifecycle::post_decide_tool_approval),
        )
        .route(
            "/workflows/{id}/resume",
            post(run_lifecycle::resume_workflow_unversioned),
        )
        .route(
            "/v1/workflows/{id}/resume",
            post(run_lifecycle::resume_workflow_v1),
        )
        .route(
            "/workflows/{id}/replay-event",
            post(run_lifecycle::replay_event_unversioned),
        )
        .route(
            "/v1/workflows/{id}/replay-event",
            post(run_lifecycle::replay_event_v1),
        )
        // Live SSE stream, DLQ reads, audit reads, run usage
        .route("/runs/{runId}/stream", get(stream::stream_run))
        .route("/v1/dlq", get(dlq::list_dlq_v1))
        .route("/dlq/counts", get(dlq::dlq_counts_unversioned))
        .route("/v1/audit", get(audit::get_audit_v1))
        .route("/audit", get(audit::get_audit_unversioned))
        .route("/v1/audit/activity", get(audit::get_audit_activity_v1))
        .route("/v1/run/usage", get(usage::get_run_usage_v1))
        .route("/run/usage", get(usage::get_run_usage_unversioned))
        // Credentials CRUD, rotation, expiry, and health
        .route(
            "/credentials",
            get(credentials::list_credentials).post(credentials::create_credential),
        )
        .route("/credentials/health", get(credentials::credential_health))
        .route(
            "/credentials/{name}/bulk-update",
            post(credentials::bulk_update_credential),
        )
        .route(
            "/credentials/{name}",
            delete(credentials::delete_credential),
        )
        .route(
            "/credentials/{name}/expiry",
            post(credentials::set_credential_expiry),
        )
        // Org roles, permission catalog, members, invitations, owner transfer
        .route(
            "/org/permissions/catalog",
            get(roles::get_permissions_catalog),
        )
        .route(
            "/org/roles",
            get(roles::list_roles).post(roles::create_role),
        )
        .route(
            "/org/roles/{name}",
            post(roles::update_role).delete(roles::delete_role),
        )
        .route(
            "/members",
            get(members::list_members).delete(members::remove_member),
        )
        .route("/members/invitations", get(members::list_invitations))
        .route("/members/invite", post(members::invite_member))
        .route(
            "/members/invitations/{id}/revoke",
            post(members::revoke_invitation),
        )
        .route("/members/role", post(members::set_member_role))
        .route("/organizations/owner", post(members::transfer_owner))
        // Org config, workflow metadata/folders/tags/SLO/upstream, input presets
        .route(
            "/org/config",
            get(org_config::list_org_config).post(org_config::update_org_config),
        )
        .route("/workflows/tags", get(workflow_meta::list_workflow_tags))
        .route(
            "/workflows/folders",
            get(workflow_meta::list_workflow_folders),
        )
        .route(
            "/workflows/folders/rename",
            post(workflow_meta::rename_workflow_folder_bulk),
        )
        .route(
            "/workflows/folders/delete",
            post(workflow_meta::delete_workflow_folder_bulk),
        )
        .route(
            "/workflows/folders/assign",
            post(workflow_meta::assign_workflow_folder_bulk),
        )
        .route(
            "/workflows/tags/assign",
            post(workflow_meta::assign_workflow_tags_bulk),
        )
        .route(
            "/workflows/tags/rename",
            post(workflow_meta::rename_workflow_tag_bulk),
        )
        .route(
            "/workflows/tags/delete",
            post(workflow_meta::delete_workflow_tag_bulk),
        )
        .route(
            "/workflows/{workflowId}/metadata",
            get(workflow_meta::get_workflow_metadata).post(workflow_meta::post_workflow_metadata),
        )
        .route(
            "/workflows/{workflowId}/slo",
            post(workflow_meta::post_workflow_slo),
        )
        .route(
            "/workflows/{workflowId}/upstream-sources",
            post(workflow_meta::post_workflow_upstream_sources),
        )
        .route(
            "/workflows/{workflowId}/folder",
            post(workflow_meta::post_workflow_folder),
        )
        .route(
            "/workflows/{workflowId}/tags",
            post(workflow_meta::post_workflow_tags),
        )
        .route(
            "/workflows/{workflowId}/input-presets",
            get(workflow_meta::list_input_presets).put(workflow_meta::put_input_preset),
        )
        .route(
            "/workflows/{workflowId}/input-presets/{name}",
            delete(workflow_meta::delete_input_preset),
        )
        // Workflow trash, status pages, tool-approval-policy, alerts CRUD
        .route("/workflows/trash", get(workflow_meta::list_workflow_trash))
        .route(
            "/workflows/{workflowId}/status-page",
            get(status_page::get_status_page)
                .post(status_page::rotate_status_page)
                .delete(status_page::revoke_status_page),
        )
        .route(
            "/public/status/{token}",
            get(status_page::serve_public_status_page),
        )
        .route(
            "/org/tool-approval-policy",
            post(org_config::set_tool_approval_policy),
        )
        .route(
            "/alerts/policies",
            get(alerts::list_alert_policies).post(alerts::create_alert_policy),
        )
        .route(
            "/alerts/policies/{id}",
            post(alerts::update_alert_policy).delete(alerts::delete_alert_policy),
        )
        .route("/alerts/recent", get(alerts::recent_alert_dispatches))
        // Upstream health sources & SSRF-safe check-now
        .route(
            "/upstream/sources",
            get(upstream_health::list_sources).post(upstream_health::create_source),
        )
        .route(
            "/upstream/sources/{id}",
            post(upstream_health::update_source).delete(upstream_health::delete_source),
        )
        .route(
            "/upstream/sources/{id}/check",
            post(upstream_health::check_source),
        )
        // Agent clients (unversioned and v1)
        .route(
            "/agent-clients",
            get(agent_clients::list_unversioned).post(agent_clients::create_unversioned),
        )
        .route(
            "/v1/agent-clients",
            get(agent_clients::list_v1).post(agent_clients::create_v1),
        )
        .route(
            "/agent-clients/{id}",
            get(agent_clients::detail_unversioned),
        )
        .route("/v1/agent-clients/{id}", get(agent_clients::detail_v1))
        .route(
            "/agent-clients/{id}/rotate",
            post(agent_clients::rotate_unversioned),
        )
        .route(
            "/v1/agent-clients/{id}/rotate",
            post(agent_clients::rotate_v1),
        )
        .route(
            "/agent-clients/{id}/revoke",
            post(agent_clients::revoke_unversioned),
        )
        .route(
            "/v1/agent-clients/{id}/revoke",
            post(agent_clients::revoke_v1),
        )
        // Observed agent sessions and human gate decisions
        .route("/agent-sessions", get(agent_sessions::list_unversioned))
        .route("/v1/agent-sessions", get(agent_sessions::list_v1))
        .route(
            "/agent-sessions/{sessionId}/map",
            get(agent_sessions::map_unversioned),
        )
        .route(
            "/v1/agent-sessions/{sessionId}/map",
            get(agent_sessions::map_v1),
        )
        .route(
            "/agent-sessions/{sessionId}/draft",
            post(agent_sessions::to_draft_unversioned),
        )
        .route(
            "/v1/agent-sessions/{sessionId}/draft",
            post(agent_sessions::to_draft_v1),
        )
        .route(
            "/agent-sessions/gates/{gateId}/decide",
            post(agent_sessions::decide_gate_unversioned),
        )
        .route(
            "/v1/agent-sessions/gates/{gateId}/decide",
            post(agent_sessions::decide_gate_v1),
        )
        // Publish requests list, detail, approve, and reject
        .route("/publish-requests", get(publish_requests::list_unversioned))
        .route("/v1/publish-requests", get(publish_requests::list_v1))
        .route(
            "/publish-requests/{id}",
            get(publish_requests::detail_unversioned),
        )
        .route(
            "/v1/publish-requests/{id}",
            get(publish_requests::detail_v1),
        )
        .route(
            "/publish-requests/{id}/approve",
            post(publish_requests::approve_unversioned),
        )
        .route(
            "/v1/publish-requests/{id}/approve",
            post(publish_requests::approve_v1),
        )
        .route(
            "/publish-requests/{id}/reject",
            post(publish_requests::reject_unversioned),
        )
        .route(
            "/v1/publish-requests/{id}/reject",
            post(publish_requests::reject_v1),
        )
        // External MCP connections CRUD, discovery, and tool flags
        .route(
            "/mcp/connections",
            get(mcp::list_connections).post(mcp::create_connection),
        )
        .route(
            "/mcp/connections/{alias}/rediscover",
            post(mcp::rediscover_connection),
        )
        .route("/mcp/connections/{alias}/tools", get(mcp::list_tools))
        .route(
            "/mcp/connections/{alias}",
            post(mcp::set_connection_enabled).delete(mcp::delete_connection),
        )
        .route(
            "/mcp/connections/{alias}/tools/{toolName}",
            post(mcp::set_tool_flags),
        )
        // Slack interaction connections CRUD & public signed webhook/trigger callbacks
        .route(
            "/integrations/slack/interactions",
            get(slack_interactions::list_connections).post(slack_interactions::create_connection),
        )
        .route(
            "/integrations/slack/interactions/{id}",
            post(slack_interactions::update_connection)
                .delete(slack_interactions::delete_connection),
        )
        .route(
            "/webhooks/slack/interactions/{id}",
            post(slack_interactions::slack_callback),
        )
        .route(
            "/webhooks/inbound/{provider}/{workflowId}/{nodeId}",
            post(trigger_ingest::inbound_webhook_callback),
        )
        .route(
            "/webhooks/pagerduty/{workflowId}/{nodeId}",
            post(trigger_ingest::pagerduty_callback),
        )
        .route(
            "/triggers/webhook/ingest",
            post(trigger_ingest::ingest_webhook_by_selector),
        )
        .route(
            "/v1/webhooks/{workflowId}",
            post(trigger_ingest::ingest_webhook_v1),
        )
        .route(
            "/v1/triggers/email/ingest",
            post(trigger_ingest::ingest_email_v1),
        )
        .route(
            "/v1/triggers/file/ingest",
            post(trigger_ingest::ingest_file_v1),
        )
        .route(
            "/v1/triggers/mcp/ingest",
            post(trigger_ingest::ingest_mcp_v1),
        )
        // Org catalog types, entries sync, and bounded lookup
        .route("/v1/catalog/types", get(org_catalog::list_types))
        .route("/v1/catalog/types/{slug}", put(org_catalog::upsert_type))
        .route(
            "/v1/catalog/types/{slug}/entries",
            get(org_catalog::list_entries),
        )
        .route(
            "/v1/catalog/types/{slug}/entries/sync",
            put(org_catalog::sync_entries),
        )
        .route("/v1/catalog/lookup", get(org_catalog::lookup))
        // Billing usage, CSV export, and AI budgets
        .route("/billing/usage", get(billing::get_billing_usage))
        .route("/billing/usage/export", get(billing::export_billing_usage))
        .route("/billing/budget", get(billing::get_billing_budget))
        .route(
            "/workflows/{workflowId}/budget",
            post(billing::set_workflow_budget),
        )
        // Browser sessions, organizations, profile, invitation accept, and plugins
        .route("/auth/session", get(identity::get_browser_session))
        .route(
            "/auth/session/logout",
            post(identity::post_browser_session_logout),
        )
        .route(
            "/auth/session/organization",
            post(identity::post_browser_session_organization),
        )
        .route(
            "/organizations",
            get(identity::list_organizations).post(identity::create_organization),
        )
        .route("/users/me", post(identity::post_users_me))
        .route(
            "/auth/invitations/accept",
            post(identity::post_accept_invitation),
        )
        .route("/plugins/install", post(identity::post_plugin_install))
        .route("/plugins/installed", get(identity::get_plugins_installed))
        // Prompts registry, memory governance, calibrations, handoff reads, templates, and AI usage costs
        .route(
            "/prompts",
            get(prompts::list_prompts).post(prompts::create_prompt),
        )
        .route(
            "/prompts/{name}/versions",
            post(prompts::create_prompt_version),
        )
        .route(
            "/prompts/{name}/versions/{version}/pin",
            post(prompts::pin_prompt_version),
        )
        .route(
            "/memory/consent-status",
            get(prompts::get_memory_consent_status_unversioned),
        )
        .route(
            "/v1/memory/consent-status",
            get(prompts::get_memory_consent_status_v1),
        )
        .route("/recovery/calibrations", get(prompts::list_calibrations))
        .route(
            "/recovery/calibration-status",
            get(prompts::get_calibration_status),
        )
        .route(
            "/handoffs/{handoffId}",
            get(prompts::get_handoff_unversioned),
        )
        .route("/v1/handoffs/{handoffId}", get(prompts::get_handoff_v1))
        .route(
            "/handoffs/{handoffId}/answer",
            post(authoring::answer_handoff_unversioned),
        )
        .route(
            "/v1/handoffs/{handoffId}/answer",
            post(authoring::answer_handoff_v1),
        )
        .route("/templates", get(prompts::get_templates_unversioned))
        .route("/v1/templates", get(prompts::get_templates_v1))
        .route("/v1/usage/costs", get(prompts::get_usage_costs_v1))
        // Cron schedule preview & history, run comparison, eval datasets & experiments reads
        .route(
            "/workflows/schedule-preview",
            get(schedule::get_schedule_preview_unversioned),
        )
        .route(
            "/v1/workflows/schedule-preview",
            get(schedule::get_schedule_preview_v1),
        )
        .route(
            "/workflows/{workflowId}/schedule-history",
            get(schedule::get_schedule_history),
        )
        .route("/runs/compare", get(run_comparison::get_run_comparison))
        .route(
            "/eval/datasets",
            get(evals::list_eval_datasets).post(evals::create_eval_dataset),
        )
        .route(
            "/eval/datasets/{id}",
            get(evals::get_eval_dataset).delete(evals::delete_eval_dataset),
        )
        .route(
            "/eval/datasets/{id}/export",
            get(evals::export_eval_dataset),
        )
        .route("/experiments", get(evals::list_experiments))
        .route("/experiments/run", post(ai_surfaces::post_experiments_run))
        .route("/experiments/{id}", get(evals::get_experiment))
        // WorkOS SSO admin + public start/callback
        .route(
            "/org/sso/connections",
            get(sso::list_sso_connections).post(sso::create_sso_connection),
        )
        .route(
            "/org/sso/connections/{id}",
            post(sso::update_sso_connection).delete(sso::revoke_sso_connection),
        )
        .route("/auth/sso/start", get(sso::start_sso))
        .route("/auth/sso/callback", get(sso::callback_sso))
        // SCIM directory sync admin, group-role mappings, bulk resync, and WorkOS webhook
        .route(
            "/org/scim/directories",
            get(scim::list_directories).post(scim::create_directory),
        )
        .route(
            "/org/scim/directories/{id}",
            post(scim::update_directory).delete(scim::delete_directory),
        )
        .route("/org/scim/groups", get(scim::list_groups))
        .route(
            "/org/scim/group-role-mappings",
            get(scim::list_group_role_mappings).post(scim::create_group_role_mapping),
        )
        .route(
            "/org/scim/group-role-mappings/{id}",
            post(scim::update_group_role_mapping).delete(scim::delete_group_role_mapping),
        )
        .route("/org/scim/resync", post(scim::resync_directory))
        .route(
            "/webhooks/workos/directory",
            post(scim::workos_directory_webhook),
        )
        // OAuth 2.1 consent routes (always mounted) + public endpoints (mounted when issuer configured)
        .route(
            "/oauth/requests/{requestId}",
            get(oauth::get_consent_request),
        )
        .route(
            "/oauth/requests/{requestId}/decision",
            post(oauth::decide_consent_request),
        )
        // Recovery queue, items, ledger, my-wins, cases list, metrics, clusters, and causal replay
        .route("/dlq/queue", get(recovery::get_dlq_queue))
        .route("/dlq/clusters", get(recovery::get_dlq_clusters_unversioned))
        .route("/v1/dlq/clusters", get(recovery::get_dlq_clusters_v1))
        .route("/recovery/items", get(recovery::list_recovery_items))
        .route("/recovery/items/{id}", get(recovery::get_recovery_item))
        .route(
            "/recovery/items/{id}/children",
            get(recovery::get_recovery_item_children),
        )
        .route(
            "/recovery/items/{id}/evidence",
            post(reports::post_recovery_evidence),
        )
        .route(
            "/recovery/items/{id}/{action}",
            post(recovery::post_recovery_item_action),
        )
        .route(
            "/recovery/cases",
            get(recovery::list_recovery_cases_unversioned),
        )
        .route("/v1/recovery/cases", get(recovery::list_recovery_cases_v1))
        .route(
            "/recovery/ledger",
            get(recovery::get_recovery_ledger_unversioned),
        )
        .route("/v1/recovery/ledger", get(recovery::get_recovery_ledger_v1))
        .route(
            "/recovery/my-wins",
            get(recovery::get_recovery_my_wins_unversioned),
        )
        .route(
            "/v1/recovery/my-wins",
            get(recovery::get_recovery_my_wins_v1),
        )
        .route(
            "/recovery/metrics",
            get(recovery::get_recovery_metrics_unversioned),
        )
        .route(
            "/v1/recovery/metrics",
            get(recovery::get_recovery_metrics_v1),
        )
        .route("/causal", get(recovery::get_causal))
        // Drills, validation dossier, coalesced recovery home, campaigns reads/cancel, playbooks match/lifecycle, evidence verify
        .route(
            "/recovery/drills/outcome",
            get(recovery_extra::get_drill_outcome),
        )
        .route(
            "/recovery/drills/dossier",
            get(recovery_extra::get_recovery_validation),
        )
        .route(
            "/recovery/validation",
            get(recovery_extra::get_recovery_validation),
        )
        .route(
            "/recovery/home",
            get(recovery_extra::get_recovery_home_unversioned),
        )
        .route(
            "/v1/recovery/home",
            get(recovery_extra::get_recovery_home_v1),
        )
        // Replay campaigns preview, create, list, detail, cancel
        .route(
            "/recovery/campaigns",
            get(recovery_extra::list_campaigns).post(recovery_ops::create_campaign),
        )
        .route(
            "/recovery/campaigns/preview",
            post(recovery_ops::preview_campaign),
        )
        .route(
            "/recovery/campaigns/{id}",
            get(recovery_extra::get_campaign),
        )
        .route(
            "/recovery/campaigns/{id}/cancel",
            post(recovery_extra::cancel_campaign),
        )
        .route("/recovery/playbooks", post(recovery_ops::create_playbook))
        .route(
            "/recovery/playbooks/match",
            get(recovery_extra::match_playbook),
        )
        .route(
            "/recovery/playbooks/{id}/use",
            post(recovery_ops::use_playbook_unversioned),
        )
        .route(
            "/v1/recovery/playbooks/{id}/use",
            post(recovery_ops::use_playbook_v1),
        )
        .route(
            "/recovery/playbooks/{id}/outcome",
            post(recovery_ops::playbook_outcome),
        )
        .route(
            "/recovery/playbooks/{id}/activate",
            post(recovery_extra::activate_playbook),
        )
        .route(
            "/recovery/playbooks/{id}/retire",
            post(recovery_extra::retire_playbook),
        )
        .route(
            "/recovery/evidence/verify",
            post(recovery_extra::verify_evidence_unversioned),
        )
        .route(
            "/v1/recovery/evidence/verify",
            post(recovery_extra::verify_evidence_v1),
        )
        // Reports exports, delivery, and Operations Brief
        .route("/reports/run-explain", get(reports::get_run_explain))
        .route("/v1/reports/run-explain", get(reports::get_run_explain))
        .route(
            "/reports/run-explain/deliver",
            post(reports::deliver_run_explain),
        )
        .route(
            "/reports/recovery-validation",
            get(reports::get_recovery_validation_report),
        )
        .route(
            "/reports/value-dashboard",
            get(reports::get_value_dashboard_report),
        )
        .route("/v1/operations/brief", get(reports::get_operations_brief))
        // RunMap, Run Activity, Decision Inbox, and Tool Approval Decision
        .route("/runs/{runId}/map", get(runmap::get_run_map_unversioned))
        .route("/v1/runs/{runId}/map", get(runmap::get_run_map_v1))
        .route(
            "/runs/{runId}/activity",
            get(runmap::get_run_activity_unversioned),
        )
        .route(
            "/v1/runs/{runId}/activity",
            get(runmap::get_run_activity_v1),
        )
        .route("/needs-you", get(runmap::get_needs_you_unversioned))
        .route("/v1/needs-you", get(runmap::get_needs_you_v1))
        .route(
            "/needs-you/tool-approvals/{approvalId}",
            get(runmap::get_tool_approval_decision_unversioned),
        )
        .route(
            "/v1/needs-you/tool-approvals/{approvalId}",
            get(runmap::get_tool_approval_decision_v1),
        )
        // Snippets CRUD and insertion audit
        .route(
            "/snippets",
            get(productsurface::list_snippets).post(productsurface::create_snippet),
        )
        .route(
            "/snippets/{id}",
            delete(productsurface::delete_snippet).post(productsurface::update_snippet),
        )
        .route(
            "/snippets/{id}/inserted",
            post(productsurface::post_snippet_inserted),
        )
        // Solution packs catalog reads and pack import
        .route("/solution-packs", get(productsurface::list_solution_packs))
        .route(
            "/solution-packs/{id}",
            get(productsurface::get_solution_pack_handler),
        )
        .route(
            "/solution-packs/{id}/sample-run",
            post(dlq_replay::post_solution_pack_sample_run),
        )
        .route(
            "/solution-packs/{id}/inject-failure",
            post(dlq_replay::post_solution_pack_inject_failure),
        )
        .route(
            "/workflows/import-pack",
            post(productsurface::post_workflows_import_pack),
        )
        // Onboarding progress
        .route(
            "/onboarding",
            get(productsurface::get_onboarding).post(productsurface::post_onboarding),
        )
        // DLQ entry detail
        .route(
            "/dlq/entries/{deadLetterId}",
            get(productsurface::get_dlq_entry_unversioned),
        )
        .route(
            "/v1/dlq/entries/{deadLetterId}",
            get(productsurface::get_dlq_entry_v1),
        )
        // External runtimes CRUD and signed CloudEvents callback
        .route(
            "/integrations/external-runtimes",
            get(productsurface::list_external_runtimes)
                .post(productsurface::create_external_runtime),
        )
        .route(
            "/integrations/external-runtimes/{id}",
            post(productsurface::update_external_runtime)
                .delete(productsurface::delete_external_runtime),
        )
        .route(
            "/webhooks/external-runtimes/{id}",
            post(productsurface::external_runtime_callback),
        )
        // System health, queue/workers/rate-limiter, DLQ cluster-members & resolve/bulk-resolve, trigger events, OpenAPI, AI health
        .route("/health", get(system_ops::get_public_health))
        .route("/system/queue", get(system_ops::get_system_queue))
        .route("/system/workers", get(system_ops::get_system_workers))
        .route(
            "/system/rate-limiter",
            get(system_ops::get_system_rate_limiter),
        )
        .route(
            "/dlq/cluster-members",
            get(system_ops::get_dlq_cluster_members),
        )
        .route(
            "/dlq/resolve",
            post(system_ops::post_dlq_resolve_unversioned),
        )
        .route("/v1/dlq/resolve", post(system_ops::post_dlq_resolve_v1))
        .route("/dlq/bulk-resolve", post(system_ops::post_dlq_bulk_resolve))
        .route(
            "/workflows/{id}/trigger-events",
            get(system_ops::get_workflow_trigger_events_unversioned),
        )
        .route(
            "/v1/workflows/{id}/trigger-events",
            get(system_ops::get_workflow_trigger_events_v1),
        )
        .route("/v1/openapi.json", get(system_ops::serve_openapi))
        .route("/ai/health", get(system_ops::get_ai_health))
        .route(
            "/ai/explain-workflow",
            post(ai_surfaces::post_ai_explain_workflow),
        )
        .route("/ai/explain-run", post(ai_surfaces::post_ai_explain_run))
        .route(
            "/ai/review-workflow",
            post(ai_surfaces::post_ai_review_workflow),
        )
        .route(
            "/ai/suggest-improvement",
            post(ai_surfaces::post_ai_suggest_improvement),
        )
        .route(
            "/ai/patch-workflow",
            post(ai_surfaces::post_ai_patch_workflow_unversioned),
        )
        .route(
            "/v1/ai/patch-workflow",
            post(ai_surfaces::post_ai_patch_workflow_v1),
        )
        .route(
            "/runs/semantic-search",
            get(ai_surfaces::get_run_semantic_search_unversioned),
        )
        .route(
            "/v1/runs/semantic-search",
            get(ai_surfaces::get_run_semantic_search_v1),
        )
        .route(
            "/recovery/feedback",
            post(ai_surfaces::post_recovery_feedback),
        )
        // Built-in tools catalog, unversioned DLQ list/detail, workflow delete/pause, authoring capabilities
        .route("/tools", get(workflow_lifecycle::get_tools_unversioned))
        .route("/v1/tools", get(workflow_lifecycle::get_tools_v1))
        .route("/dlq", get(dlq::get_dlq_unversioned))
        // Serve SPA shell for GET /workflows/{workflowId} deep links while keeping DELETE native.
        .route(
            "/workflows/{workflowId}",
            delete(workflow_lifecycle::delete_workflow).get(crate::spa_fallback_handler),
        )
        .route(
            "/workflows/{id}/pause",
            post(workflow_lifecycle::pause_workflow_unversioned),
        )
        .route(
            "/v1/workflows/{id}/pause",
            post(workflow_lifecycle::pause_workflow_v1),
        )
        .route(
            "/v1/authoring/capabilities",
            get(workflow_lifecycle::get_authoring_capabilities_v1),
        )
        // Authoring briefs, proposals, workflow generation, and experiences registry
        .route(
            "/ai/workflow-briefs/compile",
            post(authoring::compile_workflow_brief_unversioned),
        )
        .route(
            "/v1/ai/workflow-briefs/compile",
            post(authoring::compile_workflow_brief_v1),
        )
        .route(
            "/ai/workflow-proposals",
            post(authoring::workflow_proposal_unversioned),
        )
        .route(
            "/v1/ai/workflow-proposals",
            post(authoring::workflow_proposal_v1),
        )
        .route("/ai/generate-workflow", post(authoring::generate_workflow))
        .route(
            "/v1/authoring/experiences",
            get(authoring::list_authoring_experiences_v1),
        )
        .route(
            "/v1/authoring/experiences/register",
            post(authoring::register_authoring_experience_v1),
        )
        .route(
            "/v1/authoring/experiences/revoke",
            post(authoring::revoke_authoring_experience_v1),
        )
        // Workflow health rollup & before/after delta
        .route(
            "/workflows/health",
            get(workflow_health::get_workflow_health_unversioned),
        )
        .route(
            "/v1/workflows/health",
            get(workflow_health::get_workflow_health_v1),
        )
        .route(
            "/workflows/health/delta",
            get(workflow_health::get_workflow_health_delta_unversioned),
        )
        .route(
            "/v1/workflows/health/delta",
            get(workflow_health::get_workflow_health_delta_v1),
        )
        // Workflow restore, rollback, and write-keys governance read model
        .route(
            "/workflows/{workflowId}/restore",
            post(workflow_lifecycle::restore_workflow),
        )
        .route(
            "/workflows/rollback",
            post(workflow_lifecycle::rollback_workflow_unversioned),
        )
        .route(
            "/v1/workflows/rollback",
            post(workflow_lifecycle::rollback_workflow_v1),
        )
        .route("/v1/write-keys", get(workflow_lifecycle::get_write_keys_v1))
        // Rollouts, recovery qualification reads, run investigation, and recovery case detail
        .route(
            "/workflows/{workflowId}/rollout",
            get(ops_rollout::get_rollout_unversioned).post(ops_rollout::create_rollout_unversioned),
        )
        .route(
            "/v1/workflows/{workflowId}/rollout",
            post(ops_rollout::create_rollout_v1),
        )
        .route(
            "/workflows/{workflowId}/rollout/{rolloutId}/{decision}",
            post(ops_rollout::decide_rollout_unversioned),
        )
        .route(
            "/v1/workflows/{workflowId}/rollout/{rolloutId}/{decision}",
            post(ops_rollout::decide_rollout_v1),
        )
        .route(
            "/workflows/{workflowId}/rollout/qualification",
            get(ops_rollout::get_qualification_unversioned)
                .post(ops_rollout::record_qualification_unversioned),
        )
        .route(
            "/v1/workflows/{workflowId}/rollout/qualification",
            get(ops_rollout::get_qualification_v1).post(ops_rollout::record_qualification_v1),
        )
        .route(
            "/v1/runs/{runId}/investigation",
            get(ops_rollout::get_run_investigation_v1),
        )
        .route(
            "/recovery/cases/{caseId}",
            get(ops_rollout::get_recovery_case_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}",
            get(ops_rollout::get_recovery_case_v1),
        )
        .route(
            "/recovery/cases/{caseId}/diagnose",
            post(semantic_recovery::diagnose_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}/diagnose",
            post(semantic_recovery::diagnose_v1),
        )
        .route(
            "/recovery/cases/{caseId}/candidates",
            post(semantic_recovery::candidates_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}/candidates",
            post(semantic_recovery::candidates_v1),
        )
        .route(
            "/recovery/cases/{caseId}/validate",
            post(semantic_recovery::validate_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}/validate",
            post(semantic_recovery::validate_v1),
        )
        .route(
            "/recovery/cases/{caseId}/approve",
            post(semantic_recovery::approve_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}/approve",
            post(semantic_recovery::approve_v1),
        )
        .route(
            "/recovery/cases/{caseId}/apply",
            post(semantic_recovery::apply_unversioned),
        )
        .route(
            "/v1/recovery/cases/{caseId}/apply",
            post(semantic_recovery::apply_v1),
        )
        // Workflow structural validation, production readiness check, and versioned save
        .route("/validate", post(workflow_save::validate_unversioned))
        .route("/v1/validate", post(workflow_save::validate_v1))
        .route(
            "/workflows/readiness",
            post(workflow_save::readiness_unversioned),
        )
        .route("/v1/workflows/readiness", post(workflow_save::readiness_v1))
        .route(
            "/workflows/save",
            post(workflow_save::save_workflow_unversioned),
        )
        .route("/v1/workflows/save", post(workflow_save::save_workflow_v1))
        // Auto-healing reads, scan, and operator decisions
        .route(
            "/auto-healing/pending",
            get(recovery_ops::list_pending_auto_healing),
        )
        .route(
            "/auto-healing/scan",
            post(dlq_replay::post_auto_healing_scan),
        )
        .route("/auto-healing/{id}", get(recovery_ops::get_auto_healing))
        .route(
            "/auto-healing/{id}/decide",
            post(dlq_replay::post_auto_healing_decide),
        );

    let router = if std::env::var("JANUSLY_MCP_HTTP_ENABLED")
        .map(|v| v.trim() == "true")
        .unwrap_or(false)
    {
        router
            .route(
                "/mcp",
                post(mcp_http::handle_mcp)
                    .get(mcp_http::handle_mcp)
                    .delete(mcp_http::handle_mcp),
            )
            .route(
                "/agent-sessions/events",
                post(agent_hooks::post_agent_session_events),
            )
            .route(
                "/agent-sessions/gates",
                post(agent_hooks::post_agent_session_gates),
            )
            .route(
                "/agent-sessions/gates/{gateId}/decision",
                get(agent_hooks::get_agent_session_gate_decision),
            )
    } else {
        router
    };

    if janusly_core::oauth::resolve_oauth_issuer_from_env().is_some() {
        router
            .route(
                "/.well-known/oauth-protected-resource",
                get(oauth::resource_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(oauth::resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(oauth::server_metadata),
            )
            .route("/oauth/register", post(oauth::register))
            .route("/oauth/authorize", get(oauth::authorize))
            .route("/oauth/token", post(oauth::token))
    } else {
        router
    }
}

pub async fn authenticate_and_gate(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    request_id: &str,
    gate: RouteGate,
) -> Result<AuthContext, Response<Body>> {
    let is_v1 = uri.path().starts_with("/v1/");
    let Some(resolver) = state.auth.as_ref() else {
        return Err(write_rejection(
            is_v1,
            request_id,
            OpResult::internal_error(),
        ));
    };

    let (ctx, preloaded) = match resolver.resolve_context_with_snapshot(headers).await {
        Ok(Some(pair)) => pair,
        Ok(None) => return Err(write_v1_unauthorized(request_id)),
        Err(err) => {
            tracing::error!(error = %err, request_id = %request_id, "auth resolution failed");
            return Err(write_versioned(request_id, OpResult::internal_error()));
        }
    };

    match resolver
        .check_gate_with_snapshot(&ctx, gate, preloaded.as_ref())
        .await
    {
        Ok(None) => {}
        Ok(Some(denied)) => return Err(write_rejection(is_v1, request_id, denied)),
        Err(err) => {
            tracing::error!(error = %err, request_id = %request_id, "authz gate failed");
            return Err(write_rejection(
                is_v1,
                request_id,
                OpResult::internal_error(),
            ));
        }
    }

    if let Some(csrf_err) = check_session_csrf(method, headers, ctx.mode, &state.headers_policy) {
        return Err(write_rejection(is_v1, request_id, csrf_err));
    }

    Ok(ctx)
}

fn write_rejection(is_v1: bool, request_id: &str, result: OpResult) -> Response<Body> {
    if is_v1 {
        write_versioned(request_id, result)
    } else {
        write_unversioned(result)
    }
}

pub fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    uri.query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn query_first<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

// Fail-closed reader matching orgconfig.LoadAgentsRequireSecondPerson: missing
// row returns Some(false); DB or JSON error returns None so callers refuse self-approval.
pub async fn load_agents_require_second_person(pool: &PgPool, org_id: &str) -> Option<bool> {
    match db_org::get_org_config_value(pool, org_id, AGENTS_REQUIRE_SECOND_PERSON_KEY).await {
        Ok(None) => Some(false),
        Ok(Some(raw)) => serde_json::from_str::<bool>(raw.0.get()).ok(),
        Err(_) => None,
    }
}

pub async fn agent_creator_excluded(pool: &PgPool, org_id: &str) -> bool {
    load_agents_require_second_person(pool, org_id)
        .await
        .unwrap_or(true)
}
