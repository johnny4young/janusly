use std::collections::HashSet;

use http::{HeaderMap, Method, StatusCode};
use janusly_core::browsersession;
use janusly_core::config::{dev_auth_headers_active, is_production};
use janusly_core::headers::BrowserHeadersPolicy;
use janusly_core::rbac::{
    Mode, ResolvedRole, Role, Source, default_permissions_for_role, is_permission,
};
use janusly_core::tokenhmac::{SigningKeyRing, constant_time_eq};
use janusly_db::auth as db_auth;
use sqlx::PgPool;

use crate::response::OpResult;
use crate::supabase::SupabaseVerifier;

pub const AGENT_TOKEN_PREFIX: &str = "jly_agent_";
const POLICY_ENFORCED_SSO: &str = "sso_connections.enforced_sso";
const POLICY_ALLOWED_DOMAIN: &str = "auth.allowedEmailDomains";
const POLICY_UNAVAILABLE: &str = "auth.policyUnavailable";

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub supabase_url: String,
    pub supabase_key: String,
    pub service_token: String,
    pub production: bool,
    pub allow_dev_headers: bool,
    pub allow_dev_sso_bypass: bool,
}

impl AuthConfig {
    pub fn from_env() -> Self {
        Self::load(|k| std::env::var(k).ok())
    }

    pub fn load<F>(getenv: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| getenv(name).unwrap_or_default();
        let production = is_production(&get);
        Self {
            supabase_url: get("SUPABASE_URL"),
            supabase_key: get("SUPABASE_SERVICE_ROLE_KEY"),
            service_token: get("JANUSLY_API_SERVICE_TOKEN"),
            production,
            allow_dev_headers: get("ALLOW_DEV_AUTH_HEADERS") == "true",
            allow_dev_sso_bypass: get("ALLOW_DEV_SSO_BYPASS") == "true",
        }
    }

    pub fn boot_error(&self) -> Result<(), String> {
        if self.production && self.allow_dev_sso_bypass {
            return Err(
                "ALLOW_DEV_SSO_BYPASS must not be set when JANUSLY_ENV=production".to_owned(),
            );
        }
        if self.supabase_url.is_empty() && self.production && !self.allow_dev_headers {
            return Err(
                "Production requires Supabase auth (SUPABASE_URL + SUPABASE_SERVICE_ROLE_KEY) or explicit ALLOW_DEV_AUTH_HEADERS=true."
                    .to_owned(),
            );
        }
        if self.production && !self.supabase_url.is_empty() && self.supabase_key.is_empty() {
            return Err(
                "Production Supabase auth requires SUPABASE_SERVICE_ROLE_KEY when SUPABASE_URL is set."
                    .to_owned(),
            );
        }
        if self.production && self.allow_dev_headers && !self.supabase_url.is_empty() {
            return Err(
                "ALLOW_DEV_AUTH_HEADERS=true must not be combined with Supabase auth when JANUSLY_ENV=production."
                    .to_owned(),
            );
        }
        Ok(())
    }

    pub fn dev_headers_enabled(&self) -> bool {
        dev_auth_headers_active(
            !self.supabase_url.is_empty(),
            self.production,
            self.allow_dev_headers,
        )
    }

    pub fn dev_sso_bypass_effective(&self) -> bool {
        self.allow_dev_sso_bypass && !self.production
    }
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub user_id: String,
    pub email: String,
    pub mode: Mode,
    pub source: Source,
    pub org_hint: String,
    pub service_token_suffix: String,
    pub browser_session_id: String,
}

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub org_id: String,
    pub user_id: String,
    pub mode: Mode,
    pub source: Source,
    pub service_token_suffix: String,
    pub browser_session_id: String,
    pub membership_role: String,
    pub email: String,
}

#[derive(Debug, Clone, Copy)]
pub struct RouteGate {
    pub role: Option<Role>,
    pub permission: Option<&'static str>,
}

#[derive(Debug)]
struct Principal {
    mode: Mode,
    user_id: String,
    email: String,
    org_hint: String,
    source: Source,
    service_token_suffix: String,
    browser_session_id: String,
}

#[derive(Debug, Clone)]
pub struct PreloadedAuthz {
    pub resolved_role: Option<ResolvedRole>,
    pub permissions: HashSet<String>,
}

fn role_and_permissions_from_snapshot(
    membership_role: &str,
    mode: Mode,
    snap: &db_auth::AuthRequestSnapshotRow,
) -> PreloadedAuthz {
    let resolved_role = if membership_role.is_empty() {
        if mode == Mode::DevHeaders {
            Some(ResolvedRole {
                name: Role::Admin.as_str().to_owned(),
                inherits_from: Role::Admin,
            })
        } else {
            None
        }
    } else if let Some(builtin) = Role::parse(membership_role) {
        Some(ResolvedRole {
            name: membership_role.to_owned(),
            inherits_from: builtin,
        })
    } else if let (Some(name), Some(inherits_raw)) = (
        snap.role_name.as_deref(),
        snap.role_inherits_from.as_deref(),
    ) && let Some(inherits) = Role::parse(inherits_raw)
    {
        Some(ResolvedRole {
            name: name.to_owned(),
            inherits_from: inherits,
        })
    } else {
        None
    };

    let permissions = match resolved_role.as_ref() {
        None => HashSet::new(),
        Some(role) => {
            if let Some(ref raw) = snap.role_granted_permissions {
                let text = raw.0.get();
                if !text.is_empty() && text != "null" {
                    let keys = serde_json::from_str::<Vec<String>>(text).unwrap_or_default();
                    keys.into_iter().filter(|k| is_permission(k)).collect()
                } else if Role::parse(&role.name).is_some() {
                    default_permissions_for_role(role.inherits_from)
                } else {
                    HashSet::new()
                }
            } else if Role::parse(&role.name).is_some() {
                default_permissions_for_role(role.inherits_from)
            } else {
                HashSet::new()
            }
        }
    };

    PreloadedAuthz {
        resolved_role,
        permissions,
    }
}

fn parse_allowed_domains_json(
    raw: Option<&sqlx::types::Json<Box<serde_json::value::RawValue>>>,
) -> Vec<String> {
    let Some(val) = raw else {
        return Vec::new();
    };
    let Ok(s) = serde_json::from_str::<String>(val.0.get()) else {
        return Vec::new();
    };
    s.split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

#[derive(Clone)]
pub struct AuthResolver {
    pool: PgPool,
    cfg: AuthConfig,
    signing_keys: SigningKeyRing,
    supabase: SupabaseVerifier,
}

impl AuthResolver {
    pub fn new(pool: PgPool, cfg: AuthConfig, signing_keys: SigningKeyRing) -> Self {
        Self {
            pool,
            cfg,
            signing_keys,
            supabase: SupabaseVerifier::new(),
        }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn signing_keys(&self) -> &SigningKeyRing {
        &self.signing_keys
    }

    pub async fn resolve_identity(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<Identity>, sqlx::Error> {
        let Some(p) = self.extract(headers).await? else {
            return Ok(None);
        };
        Ok(Some(Identity {
            user_id: p.user_id,
            email: p.email.to_ascii_lowercase(),
            mode: p.mode,
            source: p.source,
            org_hint: p.org_hint,
            service_token_suffix: p.service_token_suffix,
            browser_session_id: p.browser_session_id,
        }))
    }

    pub async fn resolve_context(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<AuthContext>, sqlx::Error> {
        Ok(self
            .resolve_context_with_snapshot(headers)
            .await?
            .map(|(ctx, _)| ctx))
    }

    pub async fn resolve_context_with_snapshot(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<(AuthContext, Option<PreloadedAuthz>)>, sqlx::Error> {
        let Some(p) = self.extract(headers).await? else {
            return Ok(None);
        };

        match p.mode {
            Mode::ServiceToken => {
                let org_id = if p.org_hint.is_empty() {
                    "default".to_owned()
                } else {
                    p.org_hint.clone()
                };
                let snap =
                    db_auth::load_auth_request_snapshot(&self.pool, &org_id, &p.user_id, None)
                        .await?;
                let membership_role = snap.membership_role.clone().unwrap_or_default();
                let preloaded =
                    role_and_permissions_from_snapshot(&membership_role, Mode::ServiceToken, &snap);
                let ctx = AuthContext {
                    org_id,
                    user_id: p.user_id,
                    mode: Mode::ServiceToken,
                    source: p.source,
                    service_token_suffix: p.service_token_suffix,
                    browser_session_id: String::new(),
                    membership_role,
                    email: String::new(),
                };
                Ok(Some((ctx, Some(preloaded))))
            }
            Mode::DevHeaders | Mode::Agent => {
                let snap = match db_auth::load_auth_request_snapshot(
                    &self.pool,
                    &p.org_hint,
                    &p.user_id,
                    Some(Role::Admin.as_str()),
                )
                .await
                {
                    Ok(s) => s,
                    Err(err) => {
                        tracing::error!(error = %err, org_id = %p.org_hint, "auth snapshot read failed; denying");
                        let tmp_ctx = AuthContext {
                            org_id: p.org_hint,
                            user_id: p.user_id,
                            mode: Mode::DevHeaders,
                            source: p.source,
                            service_token_suffix: String::new(),
                            browser_session_id: String::new(),
                            membership_role: String::new(),
                            email: p.email,
                        };
                        self.audit_policy_rejection(
                            &tmp_ctx,
                            POLICY_UNAVAILABLE,
                            "auth policy store unavailable",
                        )
                        .await;
                        return Ok(None);
                    }
                };
                let membership_role = snap.membership_role.clone().unwrap_or_default();
                let ctx = AuthContext {
                    org_id: p.org_hint,
                    user_id: p.user_id,
                    mode: Mode::DevHeaders,
                    source: p.source,
                    service_token_suffix: String::new(),
                    browser_session_id: String::new(),
                    membership_role: membership_role.clone(),
                    email: p.email,
                };
                if snap.active_enforced_sso && !self.cfg.dev_sso_bypass_effective() {
                    self.audit_policy_rejection(
                        &ctx,
                        POLICY_ENFORCED_SSO,
                        "org requires SSO login",
                    )
                    .await;
                    return Ok(None);
                }
                let preloaded =
                    role_and_permissions_from_snapshot(&membership_role, Mode::DevHeaders, &snap);
                Ok(Some((ctx, Some(preloaded))))
            }
            Mode::Supabase | Mode::JanuslySession => {
                if !p.org_hint.is_empty() {
                    let snap = db_auth::load_auth_request_snapshot(
                        &self.pool,
                        &p.org_hint,
                        &p.user_id,
                        None,
                    )
                    .await?;
                    if let Some(ref role) = snap.membership_role {
                        let ctx = AuthContext {
                            org_id: p.org_hint.clone(),
                            user_id: p.user_id.clone(),
                            mode: p.mode,
                            source: p.source,
                            service_token_suffix: String::new(),
                            browser_session_id: p.browser_session_id.clone(),
                            membership_role: role.clone(),
                            email: p.email.to_ascii_lowercase(),
                        };
                        if p.mode == Mode::Supabase
                            && snap.active_enforced_sso
                            && !self.cfg.dev_sso_bypass_effective()
                        {
                            self.audit_policy_rejection(
                                &ctx,
                                POLICY_ENFORCED_SSO,
                                "org requires SSO login",
                            )
                            .await;
                            return Ok(None);
                        }
                        let allowed_domains =
                            parse_allowed_domains_json(snap.allowed_email_domains_json.as_ref());
                        if !allowed_domains.is_empty()
                            && !domain_allowed(&ctx.email, &allowed_domains)
                        {
                            self.audit_policy_rejection(
                                &ctx,
                                POLICY_ALLOWED_DOMAIN,
                                "email domain not in allowed list",
                            )
                            .await;
                            return Ok(None);
                        }
                        let preloaded = role_and_permissions_from_snapshot(role, p.mode, &snap);
                        return Ok(Some((ctx, Some(preloaded))));
                    }
                }
                let Some(ctx) = self.resolve_human_membership(&p).await? else {
                    return Ok(None);
                };
                if !self.evaluate_policy(&ctx).await {
                    return Ok(None);
                }
                Ok(Some((ctx, None)))
            }
        }
    }

    async fn extract(&self, headers: &HeaderMap) -> Result<Option<Principal>, sqlx::Error> {
        // 1. Janusly browser session cookie.
        if let Some(session_id) = browsersession::read_session_id(&self.signing_keys, headers)
            && let Some(session) = db_auth::get_active_auth_session(&self.pool, &session_id).await?
        {
            return Ok(Some(Principal {
                mode: Mode::JanuslySession,
                user_id: session.user_id,
                email: session.email,
                org_hint: session.org_id,
                source: Source::Sso,
                service_token_suffix: String::new(),
                browser_session_id: session.id,
            }));
        }

        let auth_header = headers
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        // Refuse agent tokens before forwarding anything to Supabase.
        if auth_header
            .to_ascii_lowercase()
            .contains(AGENT_TOKEN_PREFIX)
        {
            return Ok(None);
        }

        // 2. Supabase Bearer token.
        if !self.cfg.supabase_url.is_empty()
            && let Some(token) = auth_header.strip_prefix("Bearer ")
            && !constant_time_bearer_match(auth_header, &self.cfg.service_token)
        {
            if let Some(user) = self
                .supabase
                .verify(&self.cfg.supabase_url, &self.cfg.supabase_key, token)
                .await
            {
                return Ok(Some(Principal {
                    mode: Mode::Supabase,
                    user_id: user.user_id,
                    email: user.email,
                    org_hint: header_trimmed(headers, "x-org-id"),
                    source: Source::Web,
                    service_token_suffix: String::new(),
                    browser_session_id: String::new(),
                }));
            }
            return Ok(None);
        }

        // 3. Service token.
        if !self.cfg.service_token.is_empty()
            && constant_time_bearer_match(auth_header, &self.cfg.service_token)
        {
            let mut user_id = header_trimmed(headers, "x-user-id");
            if user_id.is_empty() {
                user_id = "service".to_owned();
            }
            let suffix_len = self.cfg.service_token.len().min(4);
            let suffix =
                self.cfg.service_token[self.cfg.service_token.len() - suffix_len..].to_owned();
            return Ok(Some(Principal {
                mode: Mode::ServiceToken,
                user_id,
                email: String::new(),
                org_hint: header_trimmed(headers, "x-org-id"),
                source: declared_source(headers, Source::Service),
                service_token_suffix: suffix,
                browser_session_id: String::new(),
            }));
        }

        // 4. Dev headers.
        if self.cfg.dev_headers_enabled() {
            let org_id = header_trimmed(headers, "x-org-id");
            let user_id = header_trimmed(headers, "x-user-id");
            if !org_id.is_empty() && !user_id.is_empty() {
                return Ok(Some(Principal {
                    mode: Mode::DevHeaders,
                    user_id,
                    email: String::new(),
                    org_hint: org_id,
                    source: declared_source(headers, Source::Dev),
                    service_token_suffix: String::new(),
                    browser_session_id: String::new(),
                }));
            }
        }

        Ok(None)
    }

    async fn resolve_human_membership(
        &self,
        p: &Principal,
    ) -> Result<Option<AuthContext>, sqlx::Error> {
        if !p.org_hint.is_empty() {
            if let Some(m) =
                db_auth::get_org_membership(&self.pool, &p.org_hint, &p.user_id).await?
            {
                return Ok(Some(AuthContext {
                    org_id: p.org_hint.clone(),
                    user_id: p.user_id.clone(),
                    mode: p.mode,
                    source: p.source,
                    service_token_suffix: String::new(),
                    browser_session_id: p.browser_session_id.clone(),
                    membership_role: m.role,
                    email: p.email.to_ascii_lowercase(),
                }));
            }

            if !p.email.is_empty()
                && let Some(by_email) =
                    db_auth::find_org_member_by_email(&self.pool, &p.org_hint, &p.email).await?
                && by_email.user_id != p.user_id
                && by_email.user_id.contains('@')
            {
                db_auth::migrate_org_member_user_id(
                    &self.pool,
                    &by_email.id,
                    &p.org_hint,
                    &p.user_id,
                )
                .await?;
                return Ok(Some(AuthContext {
                    org_id: p.org_hint.clone(),
                    user_id: p.user_id.clone(),
                    mode: p.mode,
                    source: p.source,
                    service_token_suffix: String::new(),
                    browser_session_id: p.browser_session_id.clone(),
                    membership_role: by_email.role,
                    email: p.email.to_ascii_lowercase(),
                }));
            }

            return Ok(None);
        }

        let memberships = db_auth::list_org_memberships_for_user(&self.pool, &p.user_id).await?;
        if memberships.len() == 1 {
            return Ok(Some(AuthContext {
                org_id: memberships[0].org_id.clone(),
                user_id: p.user_id.clone(),
                mode: p.mode,
                source: p.source,
                service_token_suffix: String::new(),
                browser_session_id: p.browser_session_id.clone(),
                membership_role: memberships[0].role.clone(),
                email: p.email.to_ascii_lowercase(),
            }));
        }

        Ok(None)
    }

    async fn evaluate_policy(&self, ctx: &AuthContext) -> bool {
        if ctx.mode == Mode::ServiceToken {
            return true;
        }

        let config_rows = match db_auth::list_auth_policy_config_rows(&self.pool, &ctx.org_id).await
        {
            Ok(rows) => rows,
            Err(err) => {
                tracing::error!(error = %err, org_id = %ctx.org_id, "auth policy config read failed; denying");
                self.audit_policy_rejection(
                    ctx,
                    POLICY_UNAVAILABLE,
                    "auth policy store unavailable",
                )
                .await;
                return false;
            }
        };

        let mut allowed_domains: Vec<String> = Vec::new();
        for row in config_rows {
            if row.key == POLICY_ALLOWED_DOMAIN
                && let Ok(raw) = serde_json::from_str::<String>(row.value_json.0.get())
            {
                allowed_domains = raw
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        }

        if matches!(ctx.mode, Mode::Supabase | Mode::DevHeaders) {
            let conn = match db_auth::find_sso_connection_for_org(&self.pool, &ctx.org_id).await {
                Ok(c) => c,
                Err(err) => {
                    tracing::error!(error = %err, org_id = %ctx.org_id, "sso connection read failed; denying");
                    self.audit_policy_rejection(
                        ctx,
                        POLICY_UNAVAILABLE,
                        "auth policy store unavailable",
                    )
                    .await;
                    return false;
                }
            };
            if let Some(c) = conn
                && c.status == "active"
                && c.enforced_sso
                && !self.cfg.dev_sso_bypass_effective()
            {
                self.audit_policy_rejection(ctx, POLICY_ENFORCED_SSO, "org requires SSO login")
                    .await;
                return false;
            }
        }

        if !allowed_domains.is_empty()
            && matches!(ctx.mode, Mode::Supabase | Mode::JanuslySession)
            && !domain_allowed(&ctx.email, &allowed_domains)
        {
            self.audit_policy_rejection(
                ctx,
                POLICY_ALLOWED_DOMAIN,
                "email domain not in allowed list",
            )
            .await;
            return false;
        }

        true
    }

    async fn audit_policy_rejection(&self, ctx: &AuthContext, policy_key: &str, reason: &str) {
        let email = if ctx.email.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::String(ctx.email.clone())
        };
        let metadata = serde_json::json!({
            "policyKey": policy_key,
            "reason": reason,
            "mode": ctx.mode.as_str(),
            "email": email,
        });
        db_auth::write_audit_log_best_effort(
            &self.pool,
            &ctx.org_id,
            &ctx.user_id,
            "auth.policy.rejected",
            Some("user"),
            Some(&ctx.user_id),
            &metadata,
        )
        .await;
    }

    pub async fn resolve_member_role(
        &self,
        org_id: &str,
        user_id: &str,
        mode: Mode,
    ) -> Result<Option<ResolvedRole>, sqlx::Error> {
        let membership = db_auth::get_org_membership(&self.pool, org_id, user_id).await?;
        let literal = membership.map(|m| m.role).unwrap_or_default();
        self.resolve_role_from_membership(org_id, &literal, mode)
            .await
    }

    pub async fn resolve_role_from_membership(
        &self,
        org_id: &str,
        membership_role: &str,
        mode: Mode,
    ) -> Result<Option<ResolvedRole>, sqlx::Error> {
        if membership_role.is_empty() {
            if mode == Mode::DevHeaders {
                return Ok(Some(ResolvedRole {
                    name: Role::Admin.as_str().to_owned(),
                    inherits_from: Role::Admin,
                }));
            }
            return Ok(None);
        }
        if let Some(builtin) = Role::parse(membership_role) {
            return Ok(Some(ResolvedRole {
                name: membership_role.to_owned(),
                inherits_from: builtin,
            }));
        }
        if let Some(org_role) = db_auth::get_org_role(&self.pool, org_id, membership_role).await?
            && let Some(inherits) = Role::parse(&org_role.inherits_from)
        {
            return Ok(Some(ResolvedRole {
                name: org_role.name,
                inherits_from: inherits,
            }));
        }
        Ok(None)
    }

    pub async fn effective_permissions(
        &self,
        org_id: &str,
        role: Option<&ResolvedRole>,
    ) -> Result<HashSet<String>, sqlx::Error> {
        let Some(role) = role else {
            return Ok(HashSet::new());
        };
        let row = db_auth::get_org_role(&self.pool, org_id, &role.name).await?;
        if let Some(ref r) = row
            && let Some(ref raw) = r.granted_permissions
        {
            let text = raw.0.get();
            if !text.is_empty() && text != "null" {
                let Ok(keys) = serde_json::from_str::<Vec<String>>(text) else {
                    return Ok(HashSet::new());
                };
                return Ok(keys.into_iter().filter(|k| is_permission(k)).collect());
            }
        }
        if Role::parse(&role.name).is_some() {
            return Ok(default_permissions_for_role(role.inherits_from));
        }
        // Custom role with null permissions fails closed.
        Ok(HashSet::new())
    }

    pub async fn check_gate(
        &self,
        ctx: &AuthContext,
        gate: RouteGate,
    ) -> Result<Option<OpResult>, sqlx::Error> {
        self.check_gate_with_snapshot(ctx, gate, None).await
    }

    pub async fn check_gate_with_snapshot(
        &self,
        ctx: &AuthContext,
        gate: RouteGate,
        preloaded: Option<&PreloadedAuthz>,
    ) -> Result<Option<OpResult>, sqlx::Error> {
        let owned_resolved;
        let resolved = match preloaded {
            Some(p) => p.resolved_role.as_ref(),
            None => {
                owned_resolved = self
                    .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
                    .await?;
                owned_resolved.as_ref()
            }
        };

        if let Some(required_role) = gate.role {
            let clears = resolved.is_some_and(|r| r.inherits_from.rank() >= required_role.rank());
            if !clears {
                return Ok(Some(OpResult::error(
                    StatusCode::FORBIDDEN,
                    "server_request_failed",
                    format!("Forbidden: requires {} role", required_role.as_str()),
                    None,
                )));
            }
        }

        if let Some(required_perm) = gate.permission {
            let has_perm = match preloaded {
                Some(p) => resolved.is_some() && p.permissions.contains(required_perm),
                None => {
                    let perms = self.effective_permissions(&ctx.org_id, resolved).await?;
                    resolved.is_some() && perms.contains(required_perm)
                }
            };
            if !has_perm {
                return Ok(Some(OpResult::error(
                    StatusCode::FORBIDDEN,
                    "server_request_failed",
                    format!("Forbidden: requires permission {required_perm}"),
                    None,
                )));
            }
        }

        Ok(None)
    }
}

pub fn check_session_csrf(
    method: &Method,
    headers: &HeaderMap,
    mode: Mode,
    policy: &BrowserHeadersPolicy,
) -> Option<OpResult> {
    if mode != Mode::JanuslySession || matches!(*method, Method::GET | Method::HEAD) {
        return None;
    }
    if let Err(msg) = browsersession::require_csrf(headers, policy) {
        return Some(OpResult::error(
            StatusCode::FORBIDDEN,
            "server_request_failed",
            msg,
            None,
        ));
    }
    None
}

fn constant_time_bearer_match(header: &str, expected: &str) -> bool {
    if header.is_empty() || expected.is_empty() {
        return false;
    }
    let want = format!("Bearer {expected}");
    constant_time_eq(header.as_bytes(), want.as_bytes())
}

fn header_trimmed(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("")
        .to_owned()
}

fn declared_source(headers: &HeaderMap, fallback: Source) -> Source {
    let raw = headers
        .get("x-janusly-source")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if raw.eq_ignore_ascii_case("mcp") {
        Source::Mcp
    } else {
        fallback
    }
}

fn domain_allowed(email: &str, allowed: &[String]) -> bool {
    let lower = email.to_ascii_lowercase();
    let Some((_, domain)) = lower.split_once('@') else {
        return false;
    };
    !domain.is_empty() && allowed.iter().any(|d| d == domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_supabase_auth_requires_service_role_key() {
        let cfg = AuthConfig {
            production: true,
            allow_dev_headers: false,
            allow_dev_sso_bypass: false,
            supabase_url: "https://example.supabase.co".to_owned(),
            supabase_key: String::new(),
            service_token: String::new(),
        };
        let err = cfg.boot_error().unwrap_err();
        assert!(
            err.contains("SUPABASE_SERVICE_ROLE_KEY"),
            "unexpected: {err}"
        );

        let ok_cfg = AuthConfig {
            supabase_key: "srv-key".to_owned(),
            ..cfg
        };
        assert!(ok_cfg.boot_error().is_ok());
    }
}
