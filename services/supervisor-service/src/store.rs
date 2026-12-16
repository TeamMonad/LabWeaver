use crate::{Error, identity::Actor};
use contracts::{
    OperationId, ProjectId, Revision, UtcTimestamp,
    platform::{
        AcceptedOperation, AcceptedStatus, Consumer, ConsumerSettings, CreateConsumer,
        CreateCourseStudentProject, CreateProject, EffectiveProjectRole, ListQuery, Page,
        PagePosition, PlatformOperation, Project, ProjectAccess, ProjectMember, ProjectReference,
        ProjectRole, SetProjectMember, UpdateProject, UserOperationEvent,
    },
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use std::str::FromStr;
use uuid::Uuid;
// A materialized hidden-project membership is not itself a grant. Intersect
// with current teaching facts and active accounts, even during sync outages.
// Ordinary projects retain their normal membership and organization rules.
macro_rules! effective_memberships {
    () => {
        "(SELECT pm.* FROM platform.memberships pm JOIN platform.projects pp ON pp.id=pm.project_id
          WHERE pp.deleted_at IS NULL AND (NOT pp.hidden OR (pp.id<>pp.billing_project_id AND EXISTS (
              SELECT 1 FROM experiment.course_project_access ca
              JOIN platform.accounts ac ON ac.issuer=ca.issuer AND ac.subject=ca.subject_id AND ac.status='active'
              WHERE ca.project_id=pm.project_id AND ca.issuer=pm.issuer AND ca.subject_id=pm.subject_id
                AND pm.role=CASE WHEN ca.role='teacher' THEN 'owner' ELSE 'editor' END))))"
    };
}
pub(crate) use effective_memberships;
macro_rules! org_admin_of {
    ($alias:literal) => {
        concat!(
            "EXISTS(SELECT 1 FROM platform.organizations o JOIN platform.organization_admins a ON a.org_id IN (o.id,o.parent_id) WHERE o.id=",
            $alias,
            ".organization_id AND a.issuer=$3 AND a.subject=$4)"
        )
    };
}
macro_rules! project_access {
    () => {
        concat!(
            "CASE WHEN $2 THEN 'platform_admin' WHEN p.id=$5 THEN 'editor' ELSE (SELECT role FROM ",
            effective_memberships!(),
            " m WHERE m.project_id=p.id AND m.issuer=$3 AND m.subject_id=$4) END AS member_role, NOT p.hidden AND ",
            org_admin_of!("p"),
            " AS via_org"
        )
    };
}
#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
    pub smtp: bool,
}
pub enum Change {
    CreateProject(CreateProject),
    UpdateProject {
        id: Uuid,
        revision: u64,
        body: UpdateProject,
    },
    DeleteProject {
        id: Uuid,
        revision: u64,
    },
    SetMember {
        id: Uuid,
        member: SetProjectMember,
        update: bool,
    },
    RemoveMember {
        id: Uuid,
        subject: String,
        issuer: String,
    },
    SetBilling {
        id: Uuid,
        revision: u64,
        billing: ProjectId,
    },
    ResolveExternal,
    CreateClient(CreateConsumer),
    UpdateClient {
        id: Uuid,
        revision: u64,
        settings: ConsumerSettings,
    },
    RotateClient {
        id: Uuid,
    },
    DisableClient {
        id: Uuid,
    },
    /// M11: the hidden project that pays for one course, created for
    /// experiment-service with a caller-supplied idempotency key.
    CreateCoursePayerProject {
        organization: Uuid,
        name: String,
    },
    /// M11: the hidden project one student or group runs a course's experiments
    /// in, idempotent by course and student/group.
    CreateCourseStudentProject(CreateCourseStudentProject),
    Foundation(crate::foundation::FoundationChange),
}
impl Change {
    fn identity(&self) -> (&'static str, &'static str, &'static str, Value) {
        match self {
            Self::CreateProject(_) => ("createProject", "POST", "/api/v1/projects", json!({})),
            Self::UpdateProject { id, .. } => (
                "updateProject",
                "PATCH",
                "/api/v1/projects/{id}",
                json!({"id":id}),
            ),
            Self::DeleteProject { id, .. } => (
                "deleteProject",
                "DELETE",
                "/api/v1/projects/{id}",
                json!({"id":id}),
            ),
            Self::SetMember {
                id, update: false, ..
            } => (
                "setProjectMember",
                "POST",
                "/api/v1/projects/{id}/members",
                json!({"id":id}),
            ),
            Self::SetMember {
                id,
                member,
                update: true,
            } => (
                "updateProjectMember",
                "PATCH",
                "/api/v1/projects/{id}/members/{subjectId}",
                json!({"id":id,"subjectId":member.subject_id}),
            ),
            Self::RemoveMember {
                id,
                subject,
                issuer,
            } => (
                "deleteProjectMember",
                "DELETE",
                "/api/v1/projects/{id}/members/{subjectId}",
                json!({"id":id,"subjectId":subject,"issuer":issuer}),
            ),
            Self::SetBilling { id, .. } => (
                "setProjectBilling",
                "PUT",
                "/api/v1/projects/{id}/billing",
                json!({"id":id}),
            ),
            Self::ResolveExternal => (
                "resolveExternalSubject",
                "POST",
                "/internal/v1/external-subjects/resolve",
                json!({}),
            ),
            Self::CreateClient(_) => ("createConsumer", "POST", "/api/v1/admin/clients", json!({})),
            Self::UpdateClient { id, .. } => (
                "updateConsumer",
                "PATCH",
                "/api/v1/admin/clients/{id}",
                json!({"id":id}),
            ),
            Self::RotateClient { id } => (
                "rotateConsumer",
                "POST",
                "/api/v1/admin/clients/{id}/rotate",
                json!({"id":id}),
            ),
            Self::DisableClient { id } => (
                "disableConsumer",
                "DELETE",
                "/api/v1/admin/clients/{id}",
                json!({"id":id}),
            ),
            Self::CreateCoursePayerProject { .. } => (
                "createCoursePayerProject",
                "POST",
                "/internal/v1/courses/payer-project",
                json!({}),
            ),
            Self::CreateCourseStudentProject(_) => (
                "createCourseStudentProject",
                "POST",
                "/internal/v1/courses/student-project",
                json!({}),
            ),
            Self::Foundation(change) => change.identity(),
        }
    }
}
impl Store {
    pub async fn authorize_directory(&self, actor: &Actor) -> Result<(), Error> {
        if actor.admin {
            return Ok(());
        }
        if actor.consumer_id.is_some() {
            return Err(Error::forbidden());
        }
        let owner: bool = sqlx::query_scalar(concat!("SELECT EXISTS(SELECT 1 FROM ", effective_memberships!(), " m WHERE m.issuer=$1 AND m.subject_id=$2 AND m.role='owner')"))
            .bind(&actor.issuer).bind(&actor.subject).fetch_one(&self.pool).await?;
        if owner {
            Ok(())
        } else {
            Err(Error::forbidden())
        }
    }
    pub async fn change(
        &self,
        actor: &Actor,
        key: &str,
        change: Change,
        body: &Value,
    ) -> Result<MutationResponse, Error> {
        let (operation, method, route, path) = change.identity();
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: &path,
            body,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Platform,
            &actor.scope,
            operation,
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(response) => {
                crate::mutations::authorize_replay(&mut tx, actor, &change, &response.body).await?;
                let response =
                    crate::mutations::replay_response(&mut tx, actor, &change, response).await?;
                tx.rollback().await?;
                return Ok(response);
            }
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key was already used with a different request",
                ));
            }
            MutationDecision::Reserved => {}
        }
        let operation_id = OperationId::new();
        let crate::mutations::ChangeResult {
            status,
            project_id,
            object_id,
            body: result,
            background,
        } = crate::mutations::apply(&mut tx, actor, change, operation_id, self.smtp).await?;
        sqlx::query("INSERT INTO platform.operations(operation_id,project_id,actor,client_id,object_id,action,status,result,sync_pending,actor_issuer) VALUES($1,$2,$3,$4,$5,$6,$7,$8,false,$9)").bind(operation_id.as_uuid()).bind(project_id).bind(&actor.subject).bind(&actor.client_id).bind(object_id).bind(operation).bind(if background{"accepted"}else{"succeeded"}).bind((!background).then_some(&result)).bind(&actor.issuer).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO platform.user_operations(source_service,source_operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer) SELECT 'supervisor',operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer FROM platform.operations WHERE operation_id=$1").bind(operation_id.as_uuid()).execute(&mut *tx).await?;
        let response = MutationResponse {
            status,
            body: result,
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Platform,
            &actor.scope,
            operation,
            key,
            object_id,
            operation_id.as_uuid(),
            &response,
        )
        .await?;
        if operation == "deleteProject" {
            sqlx::query("UPDATE platform.mutation_receipts SET object_deleted_at=now() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(object_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(response)
    }
    pub async fn get_project(&self, actor: &Actor, id: Uuid) -> Result<Project, Error> {
        load_project(&self.pool, actor, id).await
    }
    pub async fn list_projects(
        &self,
        actor: &Actor,
        query: &ListQuery,
    ) -> Result<Page<Project>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let rows=sqlx::query(concat!("SELECT * FROM (SELECT p.*,", project_access!(),
            " FROM platform.projects p WHERE p.deleted_at IS NULL) visible
              WHERE (member_role IS NOT NULL OR via_org) AND ($6::timestamptz IS NULL OR (created_at,id)<($6,$7))
              ORDER BY created_at DESC,id DESC LIMIT $1"))
            .bind(i64::from(limit)+1).bind(actor.admin).bind(&actor.issuer).bind(&actor.subject).bind(actor.mapped_project).bind(position.as_ref().map(|p|p.created_at.get())).bind(position.as_ref().map(|p|p.id)).fetch_all(&self.pool).await?;
        let mut items = rows
            .iter()
            .map(project_with_access)
            .collect::<Result<Vec<_>, Error>>()?;
        let more = items.len() > usize::from(limit);
        items.truncate(usize::from(limit));
        let next_cursor = if more {
            items
                .last()
                .map(|p| {
                    mutation::encode_position(&PagePosition {
                        created_at: p.created_at,
                        id: p.id.as_uuid(),
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
    pub async fn list_members(
        &self,
        actor: &Actor,
        id: Uuid,
        query: &ListQuery,
    ) -> Result<Page<ProjectMember>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        let pos = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let mut tx = self.pool.begin().await?;
        authorize(&mut tx, actor, id, false).await?;
        let rows=sqlx::query(concat!("SELECT * FROM ", effective_memberships!(), " m WHERE project_id=$1 AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) ORDER BY created_at DESC,id DESC LIMIT $4")).bind(id).bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut items = rows.iter().map(member).collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > usize::from(limit);
        items.truncate(usize::from(limit));
        let next_cursor = if more {
            items
                .last()
                .map(|m| {
                    mutation::encode_position(&PagePosition {
                        created_at: m.created_at,
                        id: m.id,
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
    pub async fn list_clients(
        &self,
        actor: &Actor,
        query: &ListQuery,
    ) -> Result<Page<Consumer>, Error> {
        require_admin(actor)?;
        let limit = query.limit().map_err(Error::invalid)?;
        let pos = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let rows=sqlx::query("SELECT * FROM platform.service_clients WHERE ($1::timestamptz IS NULL OR (created_at,consumer_id)<($1,$2)) ORDER BY created_at DESC,consumer_id DESC LIMIT $3").bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&self.pool).await?;
        let mut items = rows.iter().map(consumer).collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > usize::from(limit);
        items.truncate(usize::from(limit));
        let next_cursor = if more {
            items
                .last()
                .map(|c| {
                    mutation::encode_position(&PagePosition {
                        created_at: c.created_at,
                        id: c.consumer_id,
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
    pub async fn get_client(&self, actor: &Actor, id: Uuid) -> Result<Consumer, Error> {
        require_admin(actor)?;
        consumer(
            &sqlx::query("SELECT * FROM platform.service_clients WHERE consumer_id=$1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or_else(Error::not_found)?,
        )
    }
    pub async fn get_operation(
        &self,
        actor: &Actor,
        id: Uuid,
        keys: &auth::KeyRing,
    ) -> Result<PlatformOperation, Error> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query("SELECT * FROM platform.operations WHERE operation_id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(Error::not_found)?;
        let project_id: Option<Uuid> = row.try_get("project_id")?;
        if let Some(project_id) = project_id {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM platform.projects WHERE id=$1 AND deleted_at IS NULL)",
            )
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await?;
            if exists {
                load_project(&mut *tx, actor, project_id).await?;
            } else if !(actor.admin
                || (row.try_get::<String, _>("actor_issuer")? == actor.issuer
                    && row.try_get::<String, _>("actor")? == actor.subject
                    && row.try_get::<String, _>("client_id")? == actor.client_id
                    && row.try_get::<String, _>("action")? == "deleteProject"))
            {
                return Err(Error::not_found());
            }
        } else {
            require_admin(actor)?;
        }
        let mut result: Option<Value> = row.try_get("result")?;
        if actor.admin
            && row.try_get::<String, _>("status")? == "succeeded"
            && row.try_get::<String, _>("actor_issuer")? == actor.issuer
            && row.try_get::<String, _>("actor")? == actor.subject
            && row.try_get::<String, _>("client_id")? == actor.client_id
            && let Some(payload) = row.try_get::<Option<Vec<u8>>, _>("credential_ciphertext")?
        {
            let key_id: String = row.try_get("credential_key_id")?;
            let secret = keys
                .decrypt(
                    &auth::crypto::EncryptedValue { payload, key_id },
                    id.as_bytes(),
                )
                .map_err(|_| {
                    Error::new(
                        http::StatusCode::SERVICE_UNAVAILABLE,
                        "capability_unavailable",
                        "Credential decryption failed",
                    )
                })?;
            let secret = String::from_utf8(secret)
                .map_err(|_| Error::invalid("Invalid encrypted credential"))?;
            result
                .as_mut()
                .ok_or_else(|| Error::invalid("Missing credential result"))?["clientSecret"] =
                json!(secret);
            sqlx::query("UPDATE platform.operations SET credential_ciphertext=NULL,credential_key_id=NULL,credential_delivered_at=clock_timestamp() WHERE operation_id=$1")
                .bind(id).execute(&mut *tx).await?;
        }
        if actor.admin
            && row.try_get::<String, _>("status")? == "succeeded"
            && row.try_get::<String, _>("actor_issuer")? == actor.issuer
            && row.try_get::<String, _>("actor")? == actor.subject
            && row.try_get::<String, _>("client_id")? == actor.client_id
            && let Some(result) = result.as_mut()
        {
            crate::accounts::reveal_passwords(&mut tx, id, result, keys).await?;
        }
        tx.commit().await?;
        Ok(PlatformOperation {
            operation_id: OperationId::from_str(&id.to_string())
                .map_err(|_| Error::invalid("Invalid operation ID"))?,
            project_id: project_id.map(project_id_from_uuid).transpose()?,
            actor: row.try_get("actor")?,
            client_id: row.try_get("client_id")?,
            object_id: row.try_get("object_id")?,
            action: row.try_get("action")?,
            status: serde_json::from_value(json!(row.try_get::<String, _>("status")?))?,
            result,
            created_at: timestamp(row.try_get("created_at")?)?,
        })
    }
    /// Projects one trusted source service's operation event into the platform
    /// timeline. Identity and creation time are immutable across retries.
    pub async fn project_user_operation(
        &self,
        event: &UserOperationEvent,
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let status = serde_json::to_value(event.status)?;
        let status = status
            .as_str()
            .ok_or_else(|| Error::invalid("Invalid operation status"))?;
        sqlx::query("INSERT INTO platform.user_operations(source_service,source_operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING")
            .bind(&event.source_service)
            .bind(event.source_operation_id.as_uuid())
            .bind(event.project_id.map(ProjectId::as_uuid))
            .bind(&event.actor)
            .bind(&event.client_id)
            .bind(event.object_id)
            .bind(&event.action)
            .bind(status)
            .bind(event.created_at.get())
            .bind(&event.actor_issuer)
            .execute(&mut *tx)
            .await?;
        let row=sqlx::query("SELECT to_jsonb(u) AS facts,created_at FROM platform.user_operations u WHERE source_service=$1 AND source_operation_id=$2 FOR UPDATE").bind(&event.source_service).bind(event.source_operation_id.as_uuid()).fetch_optional(&mut *tx).await?.ok_or_else(||Error::conflict("Operation ID belongs to another source"))?;
        let existing: Value = row.try_get("facts")?;
        for (key, value) in [
            ("actor", json!(event.actor)),
            ("actor_issuer", json!(event.actor_issuer)),
            ("client_id", json!(event.client_id)),
            ("project_id", json!(event.project_id)),
            ("object_id", json!(event.object_id)),
            ("action", json!(event.action)),
        ] {
            if existing[key] != value {
                return Err(Error::conflict("Source operation identity cannot change"));
            }
        }
        if row.try_get::<time::OffsetDateTime, _>("created_at")? != event.created_at.get() {
            return Err(Error::conflict("Source operation timestamp cannot change"));
        }
        let observed = existing["status"]
            .as_str()
            .ok_or_else(|| Error::conflict("Invalid stored source status"))?;
        match operation_projection_transition(
            &event.source_service,
            &event.action,
            observed,
            status,
        ) {
            ProjectionTransition::Reject => {
                return Err(Error::conflict("Source operation status cannot regress"));
            }
            ProjectionTransition::Ignore => {}
            ProjectionTransition::Update => {
                sqlx::query("UPDATE platform.user_operations SET status=$3 WHERE source_service=$1 AND source_operation_id=$2")
                    .bind(&event.source_service)
                    .bind(event.source_operation_id.as_uuid())
                    .bind(status)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
    pub async fn list_user_operations(
        &self,
        actor: &Actor,
        query: &ListQuery,
    ) -> Result<Page<UserOperationEvent>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let rows=sqlx::query(concat!("SELECT u.* FROM platform.user_operations u WHERE ($1 OR u.project_id=$4 OR EXISTS(SELECT 1 FROM ", effective_memberships!(), " m WHERE m.project_id=u.project_id AND m.issuer=$2 AND m.subject_id=$3) OR (u.actor_issuer=$2 AND u.actor=$3 AND u.client_id=$5 AND NOT EXISTS(SELECT 1 FROM platform.projects p WHERE p.id=u.project_id AND p.deleted_at IS NULL))) AND ($6::timestamptz IS NULL OR (u.created_at,u.source_operation_id)<($6,$7)) ORDER BY u.created_at DESC,u.source_operation_id DESC LIMIT $8"))
            .bind(actor.admin).bind(&actor.issuer).bind(&actor.subject).bind(actor.mapped_project).bind(&actor.client_id).bind(position.as_ref().map(|p|p.created_at.get())).bind(position.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).fetch_all(&self.pool).await?;
        let mut items = rows
            .iter()
            .map(|row| {
                Ok(UserOperationEvent {
                    source_service: row.try_get("source_service")?,
                    source_operation_id: OperationId::from_str(
                        &row.try_get::<Uuid, _>("source_operation_id")?.to_string(),
                    )
                    .map_err(|_| Error::invalid("Invalid operation ID"))?,
                    project_id: row
                        .try_get::<Option<Uuid>, _>("project_id")?
                        .map(project_id_from_uuid)
                        .transpose()?,
                    actor: row.try_get("actor")?,
                    actor_issuer: row.try_get("actor_issuer")?,
                    client_id: row.try_get("client_id")?,
                    object_id: row.try_get("object_id")?,
                    action: row.try_get("action")?,
                    status: serde_json::from_value(json!(row.try_get::<String, _>("status")?))?,
                    created_at: timestamp(row.try_get("created_at")?)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let more = items.len() > usize::from(limit);
        items.truncate(usize::from(limit));
        let next_cursor = if more {
            items
                .last()
                .map(|v| {
                    mutation::encode_position(&PagePosition {
                        created_at: v.created_at,
                        id: v.source_operation_id.as_uuid(),
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectionTransition {
    Ignore,
    Update,
    Reject,
}
const RESOURCE_RETRY_ACTIONS: &[&str] = &[
    "create", "delete", "start", "stop", "update", "manifest", "pi",
];
const WORKSPACE_RETRY_ACTIONS: &[&str] = &[
    "create",
    "start",
    "stop",
    "delete",
    "upgrade",
    "manifest",
    "add_resource",
    "cancel_task",
    "resource_action",
    "pi_create",
    "pi_resume",
    "pi_stop",
    "reclaim_volume",
];
fn operation_retry_allowed(source_service: &str, action: &str) -> bool {
    match source_service {
        "resource" => RESOURCE_RETRY_ACTIONS.contains(&action),
        "workspace" => WORKSPACE_RETRY_ACTIONS.contains(&action),
        _ => false,
    }
}
fn operation_projection_transition(
    source_service: &str,
    action: &str,
    observed: &str,
    next: &str,
) -> ProjectionTransition {
    if observed == next {
        return ProjectionTransition::Ignore;
    }
    match observed {
        "accepted" if matches!(next, "running" | "succeeded" | "failed" | "cancelled") => {
            ProjectionTransition::Update
        }
        "running" if matches!(next, "succeeded" | "failed" | "cancelled") => {
            ProjectionTransition::Update
        }
        // A late intermediate event can arrive after the terminal failed state.
        // Acknowledge it so the source can clear its pending flag without
        // regressing the projection. Only an explicit retry may later finalize.
        "failed" if matches!(next, "accepted" | "running") => ProjectionTransition::Ignore,
        "failed"
            if matches!(next, "succeeded" | "cancelled")
                && operation_retry_allowed(source_service, action) =>
        {
            ProjectionTransition::Update
        }
        _ => ProjectionTransition::Reject,
    }
}
pub async fn authorize(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    owner: bool,
) -> Result<(), Error> {
    if sqlx::query("SELECT id FROM platform.projects WHERE id=$1 AND deleted_at IS NULL FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .is_none()
    {
        return Err(Error::not_found());
    }
    if actor.admin {
        return Ok(());
    }
    if actor.mapped_project == Some(id) {
        return if owner {
            Err(Error::forbidden())
        } else {
            Ok(())
        };
    }
    let member: Option<String> = sqlx::query_scalar(
        concat!("SELECT role FROM ", effective_memberships!(), " m WHERE project_id=$1 AND issuer=$2 AND subject_id=$3"),
    )
    .bind(id)
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .fetch_optional(&mut **tx)
    .await?;
    let visible = member.is_some() || org_admin(tx, actor, id).await?;
    match contracts::platform::scope_status(visible, !owner || member.as_deref() == Some("owner")) {
        404 => Err(Error::not_found()),
        403 => Err(Error::forbidden()),
        _ => Ok(()),
    }
}
pub(crate) async fn org_admin(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    project: Uuid,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.projects p JOIN platform.organizations o ON o.id=p.organization_id JOIN platform.organization_admins a ON a.org_id IN (o.id,o.parent_id) WHERE p.id=$1 AND NOT p.hidden AND a.issuer=$2 AND a.subject=$3)")
        .bind(project)
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .fetch_one(&mut **tx)
        .await?)
}
pub(crate) fn require_admin(actor: &Actor) -> Result<(), Error> {
    if actor.admin {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
pub(crate) async fn validate_billing(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), Error> {
    let binding: Option<Uuid> = sqlx::query_scalar(
        "SELECT billing_project_id FROM platform.projects WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    match binding {
        Some(binding) if binding == id => Ok(()),
        Some(_) => Err(Error::conflict(
            "Billing binding must directly reference a self-billed account",
        )),
        None => Err(Error::not_found()),
    }
}
pub(crate) async fn validate_cluster(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), Error> {
    let registered: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM resource.cluster_catalog WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    match registered {
        Some(_) => Ok(()),
        None => Err(Error::new(
            http::StatusCode::UNPROCESSABLE_ENTITY,
            "cluster_not_found",
            "defaultClusterId is not a registered cluster",
        )),
    }
}
pub(crate) async fn protect_last_owner(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    issuer: &str,
    subject: &str,
    remains_owner: bool,
) -> Result<(), Error> {
    if remains_owner {
        return Ok(());
    }
    let last:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.memberships WHERE project_id=$1 AND issuer=$2 AND subject_id=$3 AND role='owner') AND (SELECT count(*) FROM platform.memberships WHERE project_id=$1 AND role='owner')=1").bind(id).bind(issuer).bind(subject).fetch_one(&mut **tx).await?;
    if last {
        Err(Error::new(
            http::StatusCode::CONFLICT,
            "last_owner_required",
            "Project must keep at least one owner",
        ))
    } else {
        Ok(())
    }
}
pub(crate) async fn project_references(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Vec<ProjectReference>, Error> {
    let rows=sqlx::query("SELECT 'resource' AS service,object_id,kind FROM resource.project_references WHERE project_id=$1 UNION ALL SELECT 'sandbox',object_id,kind FROM sandbox.project_references WHERE project_id=$1 UNION ALL SELECT 'workspace',object_id,kind FROM workspace.project_references WHERE project_id=$1 UNION ALL SELECT 'experiment',object_id,kind FROM experiment.project_references WHERE project_id=$1 UNION ALL SELECT 'supervisor',consumer_id,'consumer' FROM platform.service_clients WHERE billing_project_id=$1 UNION ALL SELECT 'supervisor',id,'billing_project' FROM platform.projects WHERE billing_project_id=$1 AND id<>$1 AND deleted_at IS NULL UNION ALL SELECT 'supervisor',id,'external_subject' FROM platform.external_subjects WHERE project_id=$1").bind(id).fetch_all(&mut **tx).await?;
    rows.iter()
        .map(|r| {
            Ok(ProjectReference {
                service: r.try_get("service")?,
                object_id: r.try_get("object_id")?,
                kind: r.try_get("kind")?,
            })
        })
        .collect()
}
pub(crate) async fn enqueue_client(
    tx: &mut Transaction<'_, Postgres>,
    operation: OperationId,
    id: Uuid,
    kind: &str,
    settings: Value,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO platform.client_commands(operation_id,consumer_id,kind,settings) VALUES($1,$2,$3,$4)").bind(operation.as_uuid()).bind(id).bind(kind).bind(settings).execute(&mut **tx).await?;
    persistence::wake::notify_tx(tx, "lw_supervisor").await;
    Ok(())
}
pub(crate) fn accepted(id: OperationId) -> Value {
    json!(AcceptedOperation {
        operation_id: id,
        status: AcceptedStatus::Accepted,
        status_url: format!("/api/v1/projects/operations/{id}")
    })
}
pub(crate) fn revision_i64(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::invalid("Revision exceeds storage range"))
}
pub(crate) fn project_id_from_uuid(id: Uuid) -> Result<ProjectId, Error> {
    ProjectId::from_str(&id.to_string()).map_err(|_| Error::invalid("Invalid project ID"))
}
pub(crate) fn timestamp(value: time::OffsetDateTime) -> Result<UtcTimestamp, Error> {
    UtcTimestamp::from_utc(value).map_err(|_| Error::invalid("Invalid stored UTC timestamp"))
}
pub(crate) fn optional_timestamp(
    value: Option<time::OffsetDateTime>,
) -> Result<Option<UtcTimestamp>, Error> {
    value.map(timestamp).transpose()
}
pub(crate) fn stored_revision(row: &PgRow) -> Result<Revision, Error> {
    Revision::new(
        u64::try_from(row.try_get::<i64, _>("revision")?)
            .map_err(|_| Error::invalid("Invalid revision"))?,
    )
    .map_err(|_| Error::invalid("Invalid revision"))
}
// Lock-free read: `project_access!()` + `project_with_access()` enforce the exact
// same visibility verdict as `authorize(..., owner = false)` without acquiring an
// exclusive `FOR UPDATE` lock on `platform.projects`. Accepts either a pool or a
// transaction executor so callers inside a transaction never borrow a second pool
// connection.
async fn load_project<'e>(
    db: impl sqlx::Executor<'e, Database = Postgres>,
    actor: &Actor,
    id: Uuid,
) -> Result<Project, Error> {
    let row = sqlx::query(concat!(
        "SELECT p.*,",
        project_access!(),
        " FROM platform.projects p WHERE p.id=$1 AND p.deleted_at IS NULL"
    ))
    .bind(id)
    .bind(actor.admin)
    .bind(&actor.issuer)
    .bind(&actor.subject)
    .bind(actor.mapped_project)
    .fetch_optional(db)
    .await?
    .ok_or_else(Error::not_found)?;
    project_with_access(&row)
}
pub(crate) fn project_with_access(row: &PgRow) -> Result<Project, Error> {
    let via_organization_admin: bool = row.try_get("via_org")?;
    let role = match row.try_get::<Option<String>, _>("member_role")? {
        Some(role) => serde_json::from_value(json!(role))?,
        None if via_organization_admin => EffectiveProjectRole::OrgAdmin,
        None => return Err(Error::not_found()),
    };
    project(
        row,
        ProjectAccess {
            role,
            via_organization_admin,
        },
    )
}
pub(crate) fn project(row: &PgRow, access: ProjectAccess) -> Result<Project, Error> {
    Ok(Project {
        effective_role: access.role,
        access,
        id: project_id_from_uuid(row.try_get("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        billing_project_id: project_id_from_uuid(row.try_get("billing_project_id")?)?,
        organization_id: row.try_get("organization_id")?,
        hidden: row.try_get("hidden")?,
        dns_label: row.try_get("dns_label")?,
        revision: stored_revision(row)?,
        created_at: timestamp(row.try_get("created_at")?)?,
        updated_at: timestamp(row.try_get("updated_at")?)?,
    })
}
pub(crate) fn member(row: &PgRow) -> Result<ProjectMember, Error> {
    Ok(ProjectMember {
        id: row.try_get("id")?,
        project_id: project_id_from_uuid(row.try_get("project_id")?)?,
        issuer: row.try_get("issuer")?,
        subject_id: row.try_get("subject_id")?,
        role: serde_json::from_value(json!(row.try_get::<String, _>("role")?))?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
pub fn consumer(row: &PgRow) -> Result<Consumer, Error> {
    Ok(Consumer {
        consumer_id: row.try_get("consumer_id")?,
        client_id: row.try_get("client_id")?,
        settings: ConsumerSettings {
            allowed_tenants: row.try_get("allowed_tenants")?,
            allowed_profiles: row.try_get("allowed_profiles")?,
            max_active_sandboxes: u32::try_from(row.try_get::<i32, _>("max_active_sandboxes")?)
                .map_err(|_| Error::invalid("Invalid stored limit"))?,
            default_cluster_id: row.try_get("default_cluster_id")?,
            billing_project_id: project_id_from_uuid(row.try_get("billing_project_id")?)?,
            can_delegate_subject: row.try_get("can_delegate_subject")?,
            enabled: row.try_get("enabled")?,
        },
        revision: Revision::new(
            u64::try_from(row.try_get::<i64, _>("revision")?)
                .map_err(|_| Error::invalid("Invalid revision"))?,
        )
        .map_err(|_| Error::invalid("Invalid revision"))?,
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
pub(crate) fn role(role: ProjectRole) -> &'static str {
    match role {
        ProjectRole::Owner => "owner",
        ProjectRole::Editor => "editor",
        ProjectRole::Viewer => "viewer",
    }
}
pub(crate) fn valid_subject(value: &str) -> Result<(), Error> {
    if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_control) {
        Err(Error::invalid("Invalid issuer or subject"))
    } else {
        Ok(())
    }
}
pub(crate) fn validate_project(name: &str, description: Option<&str>) -> Result<(), Error> {
    if name.trim().is_empty()
        || name.chars().count() > 120
        || name.chars().any(char::is_control)
        || description.is_some_and(|v| v.chars().count() > 2000 || v.chars().any(char::is_control))
    {
        Err(Error::invalid("Invalid project name or description"))
    } else {
        Ok(())
    }
}
pub(crate) fn validate_client_id(id: &str) -> Result<(), Error> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        Err(Error::invalid("Invalid OAuth client ID"))
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::{ProjectionTransition, operation_projection_transition};
    #[test]
    fn operation_projection_only_retries_allowed_sources_and_actions() {
        for (source, action) in [
            ("resource", "create"),
            ("resource", "stop"),
            ("resource", "pi"),
            ("workspace", "create"),
            ("workspace", "pi_create"),
            ("workspace", "reclaim_volume"),
        ] {
            assert_eq!(
                operation_projection_transition(source, action, "failed", "succeeded"),
                ProjectionTransition::Update,
                "{source}/{action}"
            );
            assert_eq!(
                operation_projection_transition(source, action, "failed", "cancelled"),
                ProjectionTransition::Update,
                "{source}/{action}"
            );
        }
        for (source, action) in [
            ("resource", "fileWrite"),
            ("resource", "cancelOperation"),
            ("workspace", "publish_template"),
            ("workspace", "unknown"),
            ("experiment", "experimentCreateAssignment"),
            ("sandbox", "deleteSandbox"),
            ("supervisor", "deleteProject"),
        ] {
            assert_eq!(
                operation_projection_transition(source, action, "failed", "succeeded"),
                ProjectionTransition::Reject,
                "{source}/{action}"
            );
            assert_eq!(
                operation_projection_transition(source, action, "failed", "cancelled"),
                ProjectionTransition::Reject,
                "{source}/{action}"
            );
        }
    }
    #[test]
    fn stale_intermediates_are_ignored_and_terminal_states_cannot_regress() {
        for source in ["resource", "workspace", "experiment", "sandbox"] {
            for next in ["accepted", "running"] {
                assert_eq!(
                    operation_projection_transition(source, "create", "failed", next),
                    ProjectionTransition::Ignore,
                    "{source} failed -> {next}"
                );
            }
        }
        for (observed, next) in [
            ("accepted", "running"),
            ("accepted", "succeeded"),
            ("accepted", "failed"),
            ("accepted", "cancelled"),
            ("running", "succeeded"),
            ("running", "failed"),
            ("running", "cancelled"),
        ] {
            assert_eq!(
                operation_projection_transition("resource", "stop", observed, next),
                ProjectionTransition::Update,
                "{observed} -> {next}"
            );
        }
        for (observed, next) in [
            ("accepted", "accepted"),
            ("running", "running"),
            ("failed", "failed"),
            ("succeeded", "succeeded"),
            ("cancelled", "cancelled"),
        ] {
            assert_eq!(
                operation_projection_transition("resource", "stop", observed, next),
                ProjectionTransition::Ignore,
                "{observed} -> {next}"
            );
        }
        for (source, action, observed, next) in [
            ("resource", "stop", "running", "accepted"),
            ("resource", "stop", "succeeded", "failed"),
            ("resource", "stop", "succeeded", "running"),
            ("workspace", "create", "succeeded", "accepted"),
            ("workspace", "create", "succeeded", "cancelled"),
            ("workspace", "create", "cancelled", "succeeded"),
            ("workspace", "create", "cancelled", "failed"),
            ("experiment", "experimentCreateAssignment", "failed", "succeeded"),
        ] {
            assert_eq!(
                operation_projection_transition(source, action, observed, next),
                ProjectionTransition::Reject,
                "{source}/{action} {observed} -> {next}"
            );
        }
    }
}
pub(crate) fn validate_consumer(settings: &ConsumerSettings) -> Result<(), Error> {
    if settings.max_active_sandboxes == 0
        || settings.max_active_sandboxes > i32::MAX as u32
        || settings.allowed_profiles.is_empty()
        || settings.allowed_tenants.is_empty()
        || settings.default_cluster_id.get_version_num() != 7
    {
        return Err(Error::invalid(
            "Invalid consumer limits, cluster or allowlists",
        ));
    }
    for value in settings
        .allowed_profiles
        .iter()
        .chain(&settings.allowed_tenants)
    {
        valid_subject(value)?;
    }
    Ok(())
}
