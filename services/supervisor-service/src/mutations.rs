use crate::{
    Error,
    identity::Actor,
    store::{self, Change},
};
use contracts::{
    OperationId, ProjectId,
    platform::{
        ConsumerSettings, CreateConsumer, CreateCourseStudentProject, CreateProject, ProjectRole,
        SetProjectMember, UpdateProject,
    },
};
use persistence::mutation::MutationResponse;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// The M11 course project mutations are service-only: experiment-service
/// presents its own service identity, and the synthetic actor it builds carries
/// `service`.
fn require_service(actor: &Actor) -> Result<(), Error> {
    if actor.service.is_some() {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
pub(crate) struct ChangeResult {
    pub status: u16,
    pub project_id: Option<Uuid>,
    pub object_id: Uuid,
    pub body: Value,
    pub background: bool,
}
fn project_result(id: Uuid, body: Value, status: u16) -> ChangeResult {
    ChangeResult {
        status,
        project_id: Some(id),
        object_id: id,
        body,
        background: false,
    }
}
fn client_result(id: Uuid, operation: OperationId) -> ChangeResult {
    ChangeResult {
        status: 202,
        project_id: None,
        object_id: id,
        body: store::accepted(operation),
        background: true,
    }
}
pub(crate) async fn authorize_replay(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    change: &Change,
    response: &Value,
) -> Result<(), Error> {
    match change {
        Change::CreateClient(_)
        | Change::UpdateClient { .. }
        | Change::RotateClient { .. }
        | Change::DisableClient { .. } => store::require_admin(actor)?,
        Change::UpdateProject { id, .. }
        | Change::SetMember { id, .. }
        | Change::RemoveMember { id, .. }
        | Change::SetBilling { id, .. } => store::authorize(tx, actor, *id, true).await?,
        Change::DeleteProject { id, .. } => {
            if project_exists(tx, *id).await? {
                store::authorize(tx, actor, *id, true).await?;
            }
        }
        Change::CreateProject(_) => {
            if let Some(value) = response["id"].as_str() {
                let id = Uuid::parse_str(value)
                    .map_err(|_| Error::invalid("Invalid replay project ID"))?;
                if project_exists(tx, id).await? {
                    store::authorize(tx, actor, id, false).await?;
                }
            }
        }
        Change::ResolveExternal => {}
        Change::CreateCoursePayerProject { .. } | Change::CreateCourseStudentProject(_) => {
            require_service(actor)?;
        }
        Change::Foundation(change) => crate::foundation::authorize_replay(actor, change)?,
    }
    Ok(())
}
async fn project_exists(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM platform.projects WHERE id=$1 AND deleted_at IS NULL)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}
pub(crate) async fn replay_response(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    change: &Change,
    stored: MutationResponse,
) -> Result<MutationResponse, Error> {
    let (id, access) = match change {
        Change::UpdateProject { id, .. } | Change::SetBilling { id, .. } => {
            (*id, owner_access(actor))
        }
        Change::CreateProject(_) | Change::ResolveExternal => {
            let id = stored.body["id"]
                .as_str()
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or_else(|| Error::invalid("Invalid replay project ID"))?;
            let access = if matches!(change, Change::ResolveExternal) {
                resolved_access()
            } else {
                owner_access(actor)
            };
            (id, access)
        }
        _ => return Ok(stored),
    };
    let row = sqlx::query("SELECT * FROM platform.projects WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(MutationResponse {
        status: stored.status,
        body: json!(store::project(&row, access)?),
    })
}
const fn resolved_access() -> contracts::platform::ProjectAccess {
    contracts::platform::ProjectAccess {
        role: contracts::platform::EffectiveProjectRole::Editor,
        via_organization_admin: false,
    }
}
pub(crate) async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    change: Change,
    operation: OperationId,
    smtp: bool,
) -> Result<ChangeResult, Error> {
    match change {
        Change::CreateProject(body) => create_project(tx, actor, body).await,
        Change::UpdateProject { id, revision, body } => {
            update_project(tx, actor, id, revision, body).await
        }
        Change::DeleteProject { id, revision } => delete_project(tx, actor, id, revision).await,
        Change::SetMember { id, member, update } => set_member(tx, actor, id, member, update).await,
        Change::RemoveMember {
            id,
            subject,
            issuer,
        } => remove_member(tx, actor, id, &subject, &issuer).await,
        Change::SetBilling {
            id,
            revision,
            billing,
        } => set_billing(tx, actor, id, revision, billing).await,
        Change::ResolveExternal => resolve_external(tx, actor).await,
        Change::CreateClient(body) => create_client(tx, actor, body, operation).await,
        Change::UpdateClient {
            id,
            revision,
            settings,
        } => update_client(tx, actor, id, revision, settings, operation).await,
        Change::RotateClient { id } => change_client_status(tx, actor, id, false, operation).await,
        Change::DisableClient { id } => change_client_status(tx, actor, id, true, operation).await,
        Change::CreateCoursePayerProject { organization, name } => {
            create_course_payer_project(tx, actor, organization, name).await
        }
        Change::CreateCourseStudentProject(body) => {
            create_course_student_project(tx, actor, body).await
        }
        Change::Foundation(change) => {
            crate::foundation::apply(tx, actor, change, operation, smtp).await
        }
    }
}
async fn create_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateProject,
) -> Result<ChangeResult, Error> {
    if actor.consumer_id.is_some() {
        return Err(Error::forbidden());
    }
    store::validate_project(&body.name, body.description.as_deref())?;
    if let Some(organization) = body.organization_id {
        crate::organizations::require_project_organization(tx, actor, organization).await?;
    }
    let id = Uuid::now_v7();
    let row=sqlx::query("INSERT INTO platform.projects(id,name,description,billing_project_id,organization_id) VALUES($1,$2,$3,$1,$4) RETURNING *").bind(id).bind(body.name).bind(body.description).bind(body.organization_id).fetch_one(&mut **tx).await?;
    sqlx::query("INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'owner')").bind(Uuid::now_v7()).bind(id).bind(&actor.issuer).bind(&actor.subject).execute(&mut **tx).await?;
    Ok(project_result(
        id,
        json!(store::project(&row, owner_access(actor))?),
        201,
    ))
}
/// The hidden project that pays for one course, placed in the course's
/// organization and billed to itself. No membership is recorded: no person
/// operates the payer directly, and the course pool holds its Credits.
async fn create_course_payer_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    organization: Uuid,
    name: String,
) -> Result<ChangeResult, Error> {
    require_service(actor)?;
    store::validate_project(&name, None)?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.organizations WHERE id=$1)")
            .bind(organization)
            .fetch_one(&mut **tx)
            .await?;
    if !exists {
        return Err(Error::invalid(
            "organizationId must be an existing organization",
        ));
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id,organization_id,hidden) VALUES($1,$2,$1,$3,true)")
        .bind(id)
        .bind(name)
        .bind(organization)
        .execute(&mut **tx)
        .await?;
    Ok(project_result(id, json!({"projectId": id}), 201))
}
/// The hidden project one student or group runs a course's experiments in.
/// First creation is serialized on the course's payer project; a repeated
/// request for the same course and student/group resolves to the same project
/// by its receipt or by its project name (the caller's DNS label may change
/// when a course has several students).
async fn create_course_student_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateCourseStudentProject,
) -> Result<ChangeResult, Error> {
    require_service(actor)?;
    store::validate_project(&body.name, None)?;
    if !contracts::names::dns_label(&body.dns_label) {
        return Err(Error::invalid(
            "dnsLabel must be a lowercase DNS label of at most 63 bytes",
        ));
    }
    // Every student project of one course shares the payer, so locking it
    // serializes first creation and its DNS label choice within a course.
    let billing: Option<Option<time::OffsetDateTime>> =
        sqlx::query_scalar("SELECT deleted_at FROM platform.projects WHERE id=$1 FOR UPDATE")
            .bind(body.billing_project_id.as_uuid())
            .fetch_optional(&mut **tx)
            .await?;
    match billing {
        Some(None) => {}
        _ => return Err(Error::invalid("billingProjectId must be a live project")),
    }
    if let Some(organization) = body.organization_id {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.organizations WHERE id=$1)")
                .bind(organization)
                .fetch_one(&mut **tx)
                .await?;
        if !exists {
            return Err(Error::invalid(
                "organizationId must be an existing organization",
            ));
        }
    }
    let mut dns_label = body.dns_label.clone();
    if let Some(row) = sqlx::query(
        "SELECT id,name,hidden,billing_project_id,deleted_at FROM platform.projects WHERE dns_label=$1",
    )
    .bind(&body.dns_label)
    .fetch_optional(&mut **tx)
    .await?
    {
        let id: Uuid = row.try_get("id")?;
        let deleted = row
            .try_get::<Option<time::OffsetDateTime>, _>("deleted_at")?
            .is_some();
        if !deleted
            && row.try_get::<bool, _>("hidden")?
            && row.try_get::<Uuid, _>("billing_project_id")? == body.billing_project_id.as_uuid()
            && row.try_get::<String, _>("name")? == body.name
        {
            return Ok(project_result(id, json!({"projectId": id}), 200));
        }
        // Another student (or a purged project) holds the requested label.
        dns_label = crate::courses::derived_dns_label(&body.dns_label, body.course_id, &body.name)?;
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM platform.projects WHERE dns_label=$1)",
        )
        .bind(&dns_label)
        .fetch_one(&mut **tx)
        .await?;
        if taken {
            return Err(Error::conflict(
                "The derived course project DNS label is already taken",
            ));
        }
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id,organization_id,hidden,dns_label) VALUES($1,$2,$3,$4,true,$5)")
        .bind(id)
        .bind(&body.name)
        .bind(body.billing_project_id.as_uuid())
        .bind(body.organization_id)
        .bind(&dns_label)
        .execute(&mut **tx)
        .await?;
    for member in &body.members {
        sqlx::query("INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,$5) ON CONFLICT (project_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role")
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(&member.issuer)
            .bind(&member.subject_id)
            .bind(course_role(member.role))
            .execute(&mut **tx)
            .await?;
    }
    Ok(project_result(id, json!({"projectId": id}), 201))
}
fn course_role(role: contracts::platform::CourseProjectRole) -> &'static str {
    match role {
        contracts::platform::CourseProjectRole::Owner => "owner",
        contracts::platform::CourseProjectRole::Editor => "editor",
    }
}
async fn update_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    revision: u64,
    body: UpdateProject,
) -> Result<ChangeResult, Error> {
    store::authorize(tx, actor, id, true).await?;
    store::validate_project(&body.name, body.description.as_deref())?;
    let row=sqlx::query("UPDATE platform.projects SET name=$2,description=$3,revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$4 RETURNING *").bind(id).bind(body.name).bind(body.description).bind(store::revision_i64(revision)?).fetch_optional(&mut **tx).await?.ok_or_else(||Error::conflict("Project revision changed"))?;
    Ok(project_result(
        id,
        json!(store::project(&row, owner_access(actor))?),
        200,
    ))
}
async fn delete_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    revision: u64,
) -> Result<ChangeResult, Error> {
    store::authorize(tx, actor, id, true).await?;
    let observed: i64 = sqlx::query_scalar("SELECT revision FROM platform.projects WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if observed != store::revision_i64(revision)? {
        return Err(Error::conflict("Project revision changed"));
    }
    let references = store::project_references(tx, id).await?;
    if !references.is_empty() {
        return Err(crate::still_referenced(
            "conflict",
            "Project is not empty; delete its referenced objects explicitly",
            &references,
        ));
    }
    soft_delete_project(tx, id).await?;
    Ok(project_result(id, json!({"id":id,"deleted":true}), 200))
}
pub(crate) async fn soft_delete_project(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), Error> {
    sqlx::query("DELETE FROM platform.memberships WHERE project_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE platform.projects SET deleted_at=now(),revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE platform.mutation_receipts SET object_deleted_at=now() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(id).execute(&mut **tx).await?;
    Ok(())
}
async fn set_member(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    body: SetProjectMember,
    update: bool,
) -> Result<ChangeResult, Error> {
    store::authorize(tx, actor, id, true).await?;
    store::valid_subject(&body.issuer)?;
    store::valid_subject(&body.subject_id)?;
    store::protect_last_owner(
        tx,
        id,
        &body.issuer,
        &body.subject_id,
        body.role == ProjectRole::Owner,
    )
    .await?;
    let row = if update {
        sqlx::query("UPDATE platform.memberships SET role=$4 WHERE project_id=$1 AND issuer=$2 AND subject_id=$3 RETURNING *").bind(id).bind(body.issuer).bind(body.subject_id).bind(store::role(body.role)).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?
    } else {
        sqlx::query("INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,$5) RETURNING *").bind(Uuid::now_v7()).bind(id).bind(body.issuer).bind(body.subject_id).bind(store::role(body.role)).fetch_one(&mut **tx).await?
    };
    Ok(project_result(id, json!(store::member(&row)?), 200))
}
async fn remove_member(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    subject: &str,
    issuer: &str,
) -> Result<ChangeResult, Error> {
    store::authorize(tx, actor, id, true).await?;
    store::protect_last_owner(tx, id, issuer, subject, false).await?;
    if sqlx::query(
        "DELETE FROM platform.memberships WHERE project_id=$1 AND issuer=$2 AND subject_id=$3",
    )
    .bind(id)
    .bind(issuer)
    .bind(subject)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        != 1
    {
        return Err(Error::not_found());
    }
    Ok(project_result(id, json!({"deleted":true}), 200))
}
async fn set_billing(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    revision: u64,
    billing: ProjectId,
) -> Result<ChangeResult, Error> {
    let mut accounts = [id, billing.as_uuid()];
    accounts.sort_unstable();
    for account in accounts {
        store::authorize(tx, actor, account, true).await?;
    }
    store::validate_billing(tx, billing.as_uuid()).await?;
    if id!=billing.as_uuid() && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM platform.projects WHERE billing_project_id=$1 AND id<>$1 AND deleted_at IS NULL) OR EXISTS(SELECT 1 FROM platform.service_clients WHERE billing_project_id=$1) OR EXISTS(SELECT 1 FROM experiment.project_references WHERE project_id=$1 AND kind='course')").bind(id).fetch_one(&mut **tx).await?{return Err(Error::conflict("Billing bindings must remain one hop"))}
    let row=sqlx::query("UPDATE platform.projects SET billing_project_id=$2,revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$3 RETURNING *").bind(id).bind(billing.as_uuid()).bind(store::revision_i64(revision)?).fetch_optional(&mut **tx).await?.ok_or_else(||Error::conflict("Project revision changed"))?;
    Ok(project_result(
        id,
        json!(store::project(&row, owner_access(actor))?),
        200,
    ))
}
async fn resolve_external(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
) -> Result<ChangeResult, Error> {
    let consumer = actor.consumer_id.ok_or_else(Error::forbidden)?;
    let tenant = actor.tenant.as_deref().ok_or_else(Error::forbidden)?;
    let client=sqlx::query("SELECT billing_project_id,enabled,provisioning_state,allowed_tenants FROM platform.service_clients WHERE consumer_id=$1 FOR UPDATE").bind(consumer).fetch_one(&mut **tx).await?;
    if !client.try_get::<bool, _>("enabled")?
        || client.try_get::<String, _>("provisioning_state")? != "ready"
        || !client
            .try_get::<Vec<String>, _>("allowed_tenants")?
            .iter()
            .any(|v| v == tenant)
    {
        return Err(Error::forbidden());
    }
    let existing:Option<Uuid>=sqlx::query_scalar("SELECT project_id FROM platform.external_subjects WHERE consumer_id=$1 AND tenant_id=$2 AND subject_id=$3").bind(consumer).bind(tenant).bind(&actor.subject).fetch_optional(&mut **tx).await?;
    let id = if let Some(id) = existing {
        id
    } else {
        let id = Uuid::now_v7();
        let billing: Uuid = client.try_get("billing_project_id")?;
        store::validate_billing(tx, billing).await?;
        sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id,technical) VALUES($1,$2,$3,true)").bind(id).bind(format!("External subject {id}")).bind(billing).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO platform.external_subjects(id,consumer_id,tenant_id,subject_id,project_id) VALUES($1,$2,$3,$4,$5)").bind(Uuid::now_v7()).bind(consumer).bind(tenant).bind(&actor.subject).bind(id).execute(&mut **tx).await?;
        id
    };
    let row = sqlx::query("SELECT * FROM platform.projects WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(project_result(
        id,
        json!(store::project(&row, resolved_access())?),
        200,
    ))
}
async fn create_client(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    body: CreateConsumer,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    store::require_admin(actor)?;
    store::validate_client_id(&body.client_id)?;
    store::validate_consumer(&body.settings)?;
    store::validate_cluster(tx, body.settings.default_cluster_id).await?;
    store::validate_billing(tx, body.settings.billing_project_id.as_uuid()).await?;
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.service_clients(consumer_id,client_id,allowed_tenants,allowed_profiles,max_active_sandboxes,default_cluster_id,billing_project_id,can_delegate_subject,enabled,provisioning_state) VALUES($1,$2,$3,$4,$5,$6,$7,$8,false,'pending')").bind(id).bind(body.client_id).bind(&body.settings.allowed_tenants).bind(&body.settings.allowed_profiles).bind(i32::try_from(body.settings.max_active_sandboxes).map_err(|_|Error::invalid("Consumer limit exceeds storage range"))?).bind(body.settings.default_cluster_id).bind(body.settings.billing_project_id.as_uuid()).bind(body.settings.can_delegate_subject).execute(&mut **tx).await?;
    store::enqueue_client(tx, operation, id, "create", json!(body.settings)).await?;
    Ok(client_result(id, operation))
}
async fn update_client(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    revision: u64,
    settings: ConsumerSettings,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    store::require_admin(actor)?;
    store::validate_consumer(&settings)?;
    store::validate_cluster(tx, settings.default_cluster_id).await?;
    if sqlx::query(
        "SELECT consumer_id FROM platform.service_clients WHERE consumer_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .is_none()
    {
        return Err(Error::not_found());
    }
    store::validate_billing(tx, settings.billing_project_id.as_uuid()).await?;
    let updated=sqlx::query("UPDATE platform.service_clients SET allowed_tenants=$2,allowed_profiles=$3,max_active_sandboxes=$4,default_cluster_id=$5,billing_project_id=$6,can_delegate_subject=$7,enabled=false,provisioning_state='pending',revision=revision+1 WHERE consumer_id=$1 AND revision=$8 AND provisioning_state IN ('ready','failed')").bind(id).bind(&settings.allowed_tenants).bind(&settings.allowed_profiles).bind(i32::try_from(settings.max_active_sandboxes).map_err(|_|Error::invalid("Consumer limit exceeds storage range"))?).bind(settings.default_cluster_id).bind(settings.billing_project_id.as_uuid()).bind(settings.can_delegate_subject).bind(store::revision_i64(revision)?).execute(&mut **tx).await?;
    if updated.rows_affected() != 1 {
        return Err(Error::conflict(
            "Client revision changed or another client operation is active",
        ));
    }
    sqlx::query("UPDATE platform.projects SET billing_project_id=$2,revision=revision+1,updated_at=now() WHERE id IN (SELECT project_id FROM platform.external_subjects WHERE consumer_id=$1) AND billing_project_id IS DISTINCT FROM $2").bind(id).bind(settings.billing_project_id.as_uuid()).execute(&mut **tx).await?;
    store::enqueue_client(tx, operation, id, "update", json!(settings)).await?;
    Ok(client_result(id, operation))
}
async fn change_client_status(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    disable: bool,
    operation: OperationId,
) -> Result<ChangeResult, Error> {
    store::require_admin(actor)?;
    let client=sqlx::query("SELECT enabled,provisioning_state FROM platform.service_clients WHERE consumer_id=$1 FOR UPDATE").bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    let was_enabled: bool = client.try_get("enabled")?;
    if !matches!(
        client.try_get::<String, _>("provisioning_state")?.as_str(),
        "ready" | "failed"
    ) {
        return Err(Error::conflict("Another client operation is active"));
    }
    sqlx::query("UPDATE platform.service_clients SET enabled=false,provisioning_state=$2,revision=revision+1 WHERE consumer_id=$1").bind(id).bind(if disable{"disabling"}else{"rotating"}).execute(&mut **tx).await?;
    store::enqueue_client(
        tx,
        operation,
        id,
        if disable { "disable" } else { "rotate" },
        json!({"enabled":!disable && was_enabled}),
    )
    .await?;
    Ok(client_result(id, operation))
}
fn owner_access(actor: &Actor) -> contracts::platform::ProjectAccess {
    contracts::platform::ProjectAccess {
        role: if actor.admin {
            contracts::platform::EffectiveProjectRole::PlatformAdmin
        } else {
            contracts::platform::EffectiveProjectRole::Owner
        },
        via_organization_admin: false,
    }
}
