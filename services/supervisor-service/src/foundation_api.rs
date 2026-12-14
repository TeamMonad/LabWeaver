use crate::{
    Error,
    api::{ApiState, EmptyMutation, IssuerQuery, MutationJson, id, key, response, revision},
    foundation::{AccountAction, FoundationChange as F},
    identity::Actor,
    store::Change,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use contracts::platform::{
    AcceptPolicies, AccessSnapshot, AccessSnapshotQuery, Account, AccountQuery,
    AddOrganizationSubject, AddSshKey, Announcement, AssignmentRule, AuditPage, AuditQuery,
    ConnectionAuditEvent, ConsentQuery, ConsentState, CreateAccount, CreateAnnouncement,
    CreateAssignmentRule, CreateFeedback, CreateNotification, CreateOrganization, CsvImport,
    CurrentPolicies, Feedback, FeedbackQuery, ListQuery, MarkNotificationsRead, MarkedRead, Me,
    NotificationPage, NotificationQuery, NotificationReceipt, Organization, OrganizationSubject,
    Page, PolicyDocument, PublishPolicy, ResolveFeedback, Site, SiteSettings, SshKey,
    UpdateAccount, UpdateOrganization, UpdateSiteSettings,
};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use std::sync::Arc;
use uuid::Uuid;
type S = State<Arc<ApiState>>;
type A = Extension<Actor>;
pub fn authenticated() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/api/v1/admin/accounts", get(list_accounts).post(create_account))
        .route("/api/v1/admin/accounts/import", post(import_accounts))
        .route("/api/v1/admin/accounts/disable", post(disable_accounts))
        .route("/api/v1/admin/accounts/{id}", get(get_account).patch(update_account))
        .route("/api/v1/admin/accounts/{id}/reset-password", post(reset_password))
        .route("/api/v1/admin/accounts/{id}/disable", post(disable_account))
        .route("/api/v1/admin/accounts/{id}/enable", post(enable_account))
        .route("/api/v1/admin/organizations", get(list_organizations).post(create_organization))
        .route(
            "/api/v1/admin/organizations/{id}",
            get(get_organization)
                .patch(update_organization)
                .delete(delete_organization),
        )
        .route("/api/v1/admin/organizations/{id}/members", get(list_members).post(add_member))
        .route("/api/v1/admin/organizations/{id}/members/{subjectId}", axum::routing::delete(remove_member))
        .route("/api/v1/admin/organizations/{id}/admins", get(list_admins).post(add_admin))
        .route("/api/v1/admin/organizations/{id}/admins/{subjectId}", axum::routing::delete(remove_admin))
        .route("/api/v1/admin/organizations/{id}/rules", get(list_rules).post(create_rule))
        .route("/api/v1/admin/organizations/{id}/rules/{ruleId}", axum::routing::delete(delete_rule))
        .route("/api/v1/admin/organizations/{id}/import", post(import_members))
        .route("/api/v1/policies/current", get(current_policies))
        .route("/api/v1/policies/accept", post(accept_policies))
        .route("/api/v1/admin/policies", get(list_policies).post(publish_policy))
        .route("/api/v1/notifications", get(list_notifications))
        .route("/api/v1/notifications/read", post(mark_read))
        .route("/api/v1/announcements", get(current_announcements))
        .route("/api/v1/admin/announcements", get(list_announcements).post(create_announcement))
        .route("/api/v1/admin/announcements/{id}", axum::routing::delete(withdraw_announcement))
        .route("/api/v1/admin/audit", get(list_audit))
        .route("/api/v1/projects/{id}/audit", get(project_audit))
        .route("/api/v1/me", get(me))
        .route("/api/v1/me/ssh-keys", get(list_ssh_keys).post(add_ssh_key))
        .route("/api/v1/me/ssh-keys/{id}", axum::routing::delete(delete_ssh_key))
        .route("/api/v1/admin/site-settings", get(site_settings).put(update_site_settings))
        .route("/api/v1/feedback", post(create_feedback))
        .route("/api/v1/admin/feedback", get(list_feedback))
        .route("/api/v1/admin/feedback/{id}/resolve", post(resolve_feedback))
}
pub fn unauthenticated() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/api/v1/site", get(site))
        .route("/api/v1/site/logo", get(site_logo))
        .route("/internal/v1/access-snapshot", get(access_snapshot))
        .route("/internal/v1/notifications", post(create_notification))
        .route("/internal/v1/consent", get(consent))
        .route("/internal/v1/audit-events", post(record_audit_event))
}
async fn change(
    s: &ApiState,
    a: &Actor,
    h: &HeaderMap,
    change: F,
    raw: &serde_json::Value,
) -> Result<Response, Error> {
    response(
        s.store
            .change(a, key(h)?, Change::Foundation(change), raw)
            .await?,
    )
}
const NULL: &serde_json::Value = &serde_json::Value::Null;
async fn list_accounts(
    State(s): S,
    Extension(a): A,
    Query(q): Query<AccountQuery>,
) -> Result<Json<Page<Account>>, Error> {
    Ok(Json(crate::accounts::list(&s.store.pool, &a, &q).await?))
}
async fn create_account(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CreateAccount>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::CreateAccount(typed), &raw).await
}
async fn import_accounts(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CsvImport>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::ImportAccounts(typed.csv), &raw).await
}
async fn disable_accounts(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CsvImport>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::DisableAccounts(typed.csv), &raw).await
}
async fn get_account(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
) -> Result<Json<Account>, Error> {
    Ok(Json(
        crate::accounts::get(&s.store.pool, &a, id(value)?).await?,
    ))
}
async fn update_account(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<UpdateAccount>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::UpdateAccount {
            id: id(value)?,
            revision: revision(&h)?,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn account_action(
    s: &ApiState,
    a: &Actor,
    h: &HeaderMap,
    value: Uuid,
    action: AccountAction,
) -> Result<Response, Error> {
    change(
        s,
        a,
        h,
        F::Account {
            id: id(value)?,
            action,
        },
        NULL,
    )
    .await
}
async fn reset_password(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    account_action(&s, &a, &h, value, AccountAction::ResetPassword).await
}
async fn disable_account(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    account_action(&s, &a, &h, value, AccountAction::Disable).await
}
async fn enable_account(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    account_action(&s, &a, &h, value, AccountAction::Enable).await
}
async fn list_organizations(
    State(s): S,
    Extension(a): A,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Organization>>, Error> {
    Ok(Json(
        crate::organizations::list(&s.store.pool, &a, &q).await?,
    ))
}
async fn create_organization(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CreateOrganization>,
) -> Result<Response, Error> {
    let parent = typed.parent_id;
    // The pool is created after the organization row commits, so resolve its parent
    // first: the pools table requires every organization pool to have a parent, a
    // top-level organization hangs from the platform root pool, and a group from its
    // parent organization's pool. A missing parent pool therefore fails before the
    // organization row exists.
    let parent_pool = match parent {
        Some(parent) => s.resource.organization_pool(parent).await?.ok_or_else(|| {
            Error::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "The parent organization has no resource pool",
            )
        })?,
        None => s.resource.platform_pool().await?,
    };
    let result = s
        .store
        .change(
            &a,
            key(&h)?,
            Change::Foundation(F::CreateOrganization(typed)),
            &raw,
        )
        .await?;
    let id = result.body["id"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            Error::unavailable("Organization creation response lost its identifier")
        })?;
    // A mutation receipt can replay a create whose row was rolled back after a
    // failed pool creation. Creating the pool for that id would leave a pool whose
    // organization does not exist, and returning the stored 201 would lie. The
    // caller retries under a new idempotency key.
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.organizations WHERE id=$1)")
            .bind(id)
            .fetch_one(&s.store.pool)
            .await?;
    if !exists {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "The organization was rolled back after a failed pool creation; retry with a new key",
        ));
    }
    // A replayed create already has its pool; creating it again would answer a
    // conflict, so look first and keep the handler idempotent. Its ceiling starts at
    // zero until an administrator or an approved request raises it. A failed lookup
    // still attempts the create: an unreachable Resource is about to refuse it, and
    // a bounded duplicate check is safer than leaving the organization unpooled.
    let pooled = s.resource.organization_pool(id).await.ok().flatten();
    if pooled.is_none()
        && let Err(error) = s
            .resource
            .create_organization_pool(id, Some(parent_pool), None)
            .await
    {
        // The organization row is already committed. Remove it so a failed pool does
        // not leave an organization without one; the caller sees the pool refusal.
        if let Err(cleanup) = compensate_organization(&s, &a, id).await {
            tracing::warn!(
                event = "supervisor.organization.pool_compensation_failed",
                organization = %id,
                diagnostic_code = cleanup.code,
                detail = %cleanup.detail
            );
        }
        return Err(error);
    }
    response(result)
}

/// Undo an organization whose pool could not be created. The pool is removed first
/// (it is empty by construction), then the row goes through the same store path as
/// the public delete. A pool cleanup failure is logged instead of keeping an
/// organization that the caller was told did not exist.
async fn compensate_organization(s: &ApiState, a: &Actor, id: Uuid) -> Result<(), Error> {
    if let Err(error) = crate::m9::delete_organization_pool(&s.resource, id).await {
        tracing::warn!(
            event = "supervisor.organization.pool_rollback_failed",
            organization = %id,
            diagnostic_code = error.code,
            detail = %error.detail
        );
    }
    let revision: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM platform.organizations WHERE id=$1")
            .bind(id)
            .fetch_optional(&s.store.pool)
            .await?;
    let Some(revision) = revision else {
        return Ok(());
    };
    let revision =
        u64::try_from(revision).map_err(|_| Error::invalid("Invalid organization revision"))?;
    s.store
        .change(
            a,
            &format!("organization-pool-compensation:{id}"),
            Change::Foundation(F::DeleteOrganization { id, revision }),
            NULL,
        )
        .await?;
    Ok(())
}
async fn get_organization(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
) -> Result<Json<Organization>, Error> {
    Ok(Json(
        crate::organizations::get(&s.store.pool, &a, id(value)?).await?,
    ))
}
async fn update_organization(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<UpdateOrganization>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::UpdateOrganization {
            id: id(value)?,
            revision: revision(&h)?,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn delete_organization(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    let organization = id(value)?;
    // A pool that still holds an allocation keeps its organization.
    crate::m9::delete_organization_pool(&s.resource, organization).await?;
    change(
        &s,
        &a,
        &h,
        F::DeleteOrganization {
            id: organization,
            revision: revision(&h)?,
        },
        NULL,
    )
    .await
}
async fn list_members(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<OrganizationSubject>>, Error> {
    Ok(Json(
        crate::organizations::list_subjects(&s.store.pool, &a, id(value)?, false, &q).await?,
    ))
}
async fn list_admins(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<OrganizationSubject>>, Error> {
    Ok(Json(
        crate::organizations::list_subjects(&s.store.pool, &a, id(value)?, true, &q).await?,
    ))
}
async fn add_member(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<AddOrganizationSubject>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::AddOrganizationSubject {
            id: id(value)?,
            admin: false,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn add_admin(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<AddOrganizationSubject>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::AddOrganizationSubject {
            id: id(value)?,
            admin: true,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn remove_member(
    State(s): S,
    Extension(a): A,
    Path((value, subject)): Path<(Uuid, String)>,
    Query(q): Query<IssuerQuery>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::RemoveOrganizationSubject {
            id: id(value)?,
            admin: false,
            subject,
            issuer: q.issuer,
        },
        NULL,
    )
    .await
}
async fn remove_admin(
    State(s): S,
    Extension(a): A,
    Path((value, subject)): Path<(Uuid, String)>,
    Query(q): Query<IssuerQuery>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::RemoveOrganizationSubject {
            id: id(value)?,
            admin: true,
            subject,
            issuer: q.issuer,
        },
        NULL,
    )
    .await
}
async fn list_rules(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
) -> Result<Json<Vec<AssignmentRule>>, Error> {
    Ok(Json(
        crate::organizations::list_rules(&s.store.pool, &a, id(value)?).await?,
    ))
}
async fn create_rule(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CreateAssignmentRule>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::CreateRule {
            id: id(value)?,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn delete_rule(
    State(s): S,
    Extension(a): A,
    Path((value, rule)): Path<(Uuid, Uuid)>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::DeleteRule {
            id: id(value)?,
            rule: id(rule)?,
        },
        NULL,
    )
    .await
}
async fn import_members(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CsvImport>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::ImportOrganizationMembers {
            id: id(value)?,
            csv: typed.csv,
        },
        &raw,
    )
    .await
}
async fn current_policies(State(s): S, Extension(a): A) -> Result<Json<CurrentPolicies>, Error> {
    Ok(Json(crate::policies::current(&s.store.pool, &a).await?))
}
async fn accept_policies(
    State(s): S,
    Extension(a): A,
    MutationJson { typed, .. }: MutationJson<AcceptPolicies>,
) -> Result<Json<ConsentState>, Error> {
    Ok(Json(
        crate::policies::accept(&s.store.pool, &a, &typed).await?,
    ))
}
async fn list_policies(State(s): S, Extension(a): A) -> Result<Json<Vec<PolicyDocument>>, Error> {
    Ok(Json(crate::policies::list(&s.store.pool, &a).await?))
}
async fn publish_policy(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<PublishPolicy>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::PublishPolicy(typed), &raw).await
}
async fn list_notifications(
    State(s): S,
    Extension(a): A,
    Query(q): Query<NotificationQuery>,
) -> Result<Json<NotificationPage>, Error> {
    Ok(Json(crate::notify::list(&s.store.pool, &a, &q).await?))
}
async fn mark_read(
    State(s): S,
    Extension(a): A,
    MutationJson { typed, .. }: MutationJson<MarkNotificationsRead>,
) -> Result<Json<MarkedRead>, Error> {
    Ok(Json(
        crate::notify::mark_read(&s.store.pool, &a, &typed).await?,
    ))
}
async fn current_announcements(State(s): S) -> Result<Json<Vec<Announcement>>, Error> {
    Ok(Json(
        crate::notify::current_announcements(&s.store.pool).await?,
    ))
}
async fn list_announcements(
    State(s): S,
    Extension(a): A,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Announcement>>, Error> {
    Ok(Json(
        crate::notify::list_announcements(&s.store.pool, &a, &q).await?,
    ))
}
async fn create_announcement(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CreateAnnouncement>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::CreateAnnouncement(typed), &raw).await
}
async fn withdraw_announcement(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::WithdrawAnnouncement { id: id(value)? }, NULL).await
}
async fn list_audit(
    State(s): S,
    Extension(a): A,
    Query(q): Query<AuditQuery>,
) -> Result<Json<AuditPage>, Error> {
    Ok(Json(crate::audit::list_all(&s.store.pool, &a, &q).await?))
}
async fn project_audit(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<AuditPage>, Error> {
    Ok(Json(
        crate::audit::list_project(&s.store.pool, &a, id(value)?, &q).await?,
    ))
}
async fn me(State(s): S, Extension(a): A) -> Result<Json<Me>, Error> {
    Ok(Json(crate::profile::me(&s.store.pool, &a).await?))
}
async fn list_ssh_keys(State(s): S, Extension(a): A) -> Result<Json<Vec<SshKey>>, Error> {
    Ok(Json(
        crate::profile::list_ssh_keys(&s.store.pool, &a).await?,
    ))
}
async fn add_ssh_key(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<AddSshKey>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::AddSshKey(typed), &raw).await
}
async fn delete_ssh_key(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    _: EmptyMutation,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::DeleteSshKey { id: id(value)? }, NULL).await
}
async fn site_settings(State(s): S, Extension(a): A) -> Result<Json<SiteSettings>, Error> {
    Ok(Json(
        crate::profile::site_settings(&s.store.pool, &a).await?,
    ))
}
async fn update_site_settings(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<UpdateSiteSettings>,
) -> Result<Response, Error> {
    if h.get_all(http::header::IF_MATCH).iter().count() != 1 {
        return Err(Error::invalid("A single If-Match revision is required"));
    }
    let update = F::UpdateSiteSettings {
        revision: revision(&h)?,
        body: typed,
    };
    change(&s, &a, &h, update, &raw).await
}
async fn create_feedback(
    State(s): S,
    Extension(a): A,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<CreateFeedback>,
) -> Result<Response, Error> {
    change(&s, &a, &h, F::CreateFeedback(typed), &raw).await
}
async fn list_feedback(
    State(s): S,
    Extension(a): A,
    Query(q): Query<FeedbackQuery>,
) -> Result<Json<Page<Feedback>>, Error> {
    Ok(Json(
        crate::profile::list_feedback(&s.store.pool, &a, &q).await?,
    ))
}
async fn resolve_feedback(
    State(s): S,
    Extension(a): A,
    Path(value): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed, raw }: MutationJson<ResolveFeedback>,
) -> Result<Response, Error> {
    change(
        &s,
        &a,
        &h,
        F::ResolveFeedback {
            id: id(value)?,
            body: typed,
        },
        &raw,
    )
    .await
}
async fn site(State(s): S) -> Result<Json<Site>, Error> {
    Ok(Json(crate::profile::site(&s.store.pool).await?))
}
async fn site_logo(State(s): S) -> Result<Response, Error> {
    let (content_type, bytes) = crate::profile::logo(&s.store.pool).await?;
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    Ok(response)
}
pub(crate) async fn service(s: &ApiState, h: &HeaderMap) -> Result<auth::ServiceIdentity, Error> {
    s.services
        .authenticate_with_permission(h, "invoke")
        .await
        .map_err(|_| {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "Verified service token required",
            )
        })
}
async fn access_snapshot(
    State(s): S,
    h: HeaderMap,
    Query(q): Query<AccessSnapshotQuery>,
) -> Result<Json<AccessSnapshot>, Error> {
    if service(&s, &h).await?.client_id != s.resource_service_client_id {
        return Err(Error::forbidden());
    }
    Ok(Json(crate::access::snapshot(&s.store.pool, q.since).await?))
}
async fn create_notification(
    State(s): S,
    h: HeaderMap,
    MutationJson { typed, .. }: MutationJson<CreateNotification>,
) -> Result<Json<NotificationReceipt>, Error> {
    service(&s, &h).await?;
    Ok(Json(
        crate::notify::create_internal(&s.store.pool, &typed, s.store.smtp).await?,
    ))
}
async fn consent(
    State(s): S,
    h: HeaderMap,
    Query(q): Query<ConsentQuery>,
) -> Result<Json<ConsentState>, Error> {
    service(&s, &h).await?;
    crate::store::valid_subject(&q.issuer)?;
    crate::store::valid_subject(&q.subject)?;
    Ok(Json(
        crate::policies::consent(&s.store.pool, &q.issuer, &q.subject).await?,
    ))
}
async fn record_audit_event(
    State(s): S,
    h: HeaderMap,
    MutationJson { typed, .. }: MutationJson<ConnectionAuditEvent>,
) -> Result<StatusCode, Error> {
    let source = service(&s, &h).await?;
    crate::audit::event_source(&source.client_id, &s.resource_service_client_id, typed.kind)?;
    if h.contains_key(auth::caller::CALLER_TOKEN) || h.contains_key("x-labweaver-on-behalf-of-operation") {
        return Err(Error::forbidden());
    }
    crate::audit::record_connection(&s.store.pool, &typed).await?;
    Ok(StatusCode::NO_CONTENT)
}
