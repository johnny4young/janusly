use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use janusly_core::rbac::Mode;
use janusly_db::auth as db_auth;
use serde::Serialize;

use crate::AppState;
use crate::auth::{AuthResolver, Identity, check_session_csrf};
use crate::response::{OpResult, write_identity_unauthorized, write_unversioned};

const IDENTITY_MEMBERSHIP_LIMIT: usize = 200;
const IDENTITY_INVITATION_LIMIT: usize = 50;

#[derive(Serialize)]
struct AuthContextPayload {
    #[serde(rename = "currentOrganizationId")]
    current_organization_id: Option<String>,
    identity: IdentityView,
    invitations: Vec<InvitationView>,
    #[serde(rename = "invitationsTruncated")]
    invitations_truncated: bool,
    #[serde(rename = "needsOrganization")]
    needs_organization: bool,
    organizations: Vec<OrganizationView>,
    profile: ProfileView,
    #[serde(rename = "selectionRequired")]
    selection_required: bool,
    truncated: bool,
}

#[derive(Serialize)]
struct IdentityView {
    email: Option<String>,
    mode: String,
    source: String,
    #[serde(rename = "userId")]
    user_id: String,
}

#[derive(Serialize)]
struct ProfileView {
    email: Option<String>,
    name: Option<String>,
}

#[derive(Serialize)]
struct OrganizationView {
    #[serde(rename = "developmentFallback")]
    development_fallback: bool,
    id: String,
    #[serde(rename = "isOwner")]
    is_owner: bool,
    name: String,
    permissions: Vec<String>,
    plan: Option<String>,
    role: String,
    #[serde(rename = "roleBase")]
    role_base: Option<String>,
    usable: bool,
}

#[derive(Serialize)]
struct InvitationView {
    id: String,
    #[serde(rename = "organizationId")]
    organization_id: String,
    #[serde(rename = "organizationName")]
    organization_name: String,
    role: String,
}

fn non_empty_opt(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_owned())
    }
}

fn display_name(value: Option<&str>, fallback: &str) -> String {
    match value.map(str::trim) {
        Some(v) if !v.is_empty() => v.to_owned(),
        _ => fallback.to_owned(),
    }
}

pub async fn get_auth_context(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response<Body> {
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };

    let identity = match resolver.resolve_identity(&headers).await {
        Ok(Some(id)) => id,
        Ok(None) => return write_identity_unauthorized(),
        Err(err) => {
            tracing::error!(error = %err, "identity resolution failed");
            return write_unversioned(OpResult::internal_error());
        }
    };

    if let Some(csrf_err) =
        check_session_csrf(&method, &headers, identity.mode, &state.headers_policy)
    {
        return write_unversioned(csrf_err);
    }

    write_unversioned(build_auth_context(resolver, identity, StatusCode::OK).await)
}

pub(crate) async fn build_auth_context(
    resolver: &AuthResolver,
    identity: Identity,
    status: StatusCode,
) -> OpResult {
    let pool = resolver.pool();
    let mut rows = match db_auth::list_identity_memberships(pool, &identity.user_id).await {
        Ok(r) => r,
        Err(err) => {
            tracing::error!(error = %err, "list_identity_memberships failed");
            return OpResult::internal_error();
        }
    };

    let truncated = rows.len() > IDENTITY_MEMBERSHIP_LIMIT;
    if truncated {
        rows.truncate(IDENTITY_MEMBERSHIP_LIMIT);
    }

    let mut organizations = Vec::with_capacity(rows.len() + 1);
    for row in rows {
        let resolved = match resolver
            .resolve_member_role(&row.org_id, &identity.user_id, identity.mode)
            .await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        };
        let perms = match resolver
            .effective_permissions(&row.org_id, resolved.as_ref())
            .await
        {
            Ok(p) => p,
            Err(_) => return OpResult::internal_error(),
        };
        let mut perm_keys: Vec<String> = perms.into_iter().collect();
        perm_keys.sort();

        let (role_name, role_base) = match resolved.as_ref() {
            Some(r) => (r.name.clone(), Some(r.inherits_from.as_str().to_owned())),
            None => (row.role.clone(), None),
        };

        organizations.push(OrganizationView {
            development_fallback: false,
            id: row.org_id.clone(),
            is_owner: row.is_owner,
            name: display_name(row.organization_name.as_deref(), &row.org_id),
            permissions: perm_keys,
            plan: row.organization_plan,
            role: role_name,
            role_base,
            usable: resolved.is_some(),
        });
    }

    if identity.mode == Mode::DevHeaders && !identity.org_hint.is_empty() {
        let found = organizations.iter().any(|o| o.id == identity.org_hint);
        if !found {
            let resolved = match resolver
                .resolve_member_role(&identity.org_hint, &identity.user_id, identity.mode)
                .await
            {
                Ok(r) => r,
                Err(_) => return OpResult::internal_error(),
            };
            let perms = match resolver
                .effective_permissions(&identity.org_hint, resolved.as_ref())
                .await
            {
                Ok(p) => p,
                Err(_) => return OpResult::internal_error(),
            };
            let mut perm_keys: Vec<String> = perms.into_iter().collect();
            perm_keys.sort();

            let (role_name, role_base) = match resolved.as_ref() {
                Some(r) => (r.name.clone(), Some(r.inherits_from.as_str().to_owned())),
                None => ("admin".to_owned(), Some("admin".to_owned())),
            };

            organizations.insert(
                0,
                OrganizationView {
                    development_fallback: true,
                    id: identity.org_hint.clone(),
                    is_owner: false,
                    name: identity.org_hint.clone(),
                    permissions: perm_keys,
                    plan: None,
                    role: role_name,
                    role_base,
                    usable: true,
                },
            );
        }
    }

    let mut profile_name: Option<String> = None;
    let mut profile_email: Option<String> = non_empty_opt(&identity.email);
    match db_auth::get_user_profile(pool, &identity.user_id).await {
        Ok(Some(profile)) => {
            profile_name = profile.name;
            if let Some(email) = profile.email {
                profile_email = Some(email);
            }
        }
        Ok(None) => {}
        Err(_) => return OpResult::internal_error(),
    }

    let mut invitations = Vec::new();
    let mut invitations_truncated = false;
    if !identity.email.is_empty() {
        match db_auth::list_identity_invitations(pool, &identity.email).await {
            Ok(mut inv_rows) => {
                invitations_truncated = inv_rows.len() > IDENTITY_INVITATION_LIMIT;
                if invitations_truncated {
                    inv_rows.truncate(IDENTITY_INVITATION_LIMIT);
                }
                for inv in inv_rows {
                    invitations.push(InvitationView {
                        id: inv.id,
                        organization_id: inv.org_id.clone(),
                        organization_name: display_name(
                            inv.organization_name.as_deref(),
                            &inv.org_id,
                        ),
                        role: inv.role,
                    });
                }
            }
            Err(_) => return OpResult::internal_error(),
        }
    }

    let mut current_organization_id: Option<String> = None;
    let mut usable_count = 0usize;
    let mut only_usable: Option<String> = None;
    for org in &organizations {
        if !org.usable {
            continue;
        }
        usable_count += 1;
        only_usable = Some(org.id.clone());
        if org.id == identity.org_hint {
            current_organization_id = Some(identity.org_hint.clone());
        }
    }
    if current_organization_id.is_none() && usable_count == 1 {
        current_organization_id = only_usable;
    }

    let payload = AuthContextPayload {
        selection_required: current_organization_id.is_none() && usable_count > 1,
        needs_organization: usable_count == 0,
        current_organization_id,
        identity: IdentityView {
            email: non_empty_opt(&identity.email),
            mode: identity.mode.as_str().to_owned(),
            source: identity.source.as_str().to_owned(),
            user_id: identity.user_id,
        },
        invitations,
        invitations_truncated,
        organizations,
        profile: ProfileView {
            email: profile_email,
            name: profile_name,
        },
        truncated,
    };

    let mut res = OpResult::ok(&payload);
    if res.data_raw.is_some() {
        res.status = status;
    }
    res
}
