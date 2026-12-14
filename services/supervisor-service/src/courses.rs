//! M11 teaching endpoints that experiment-service calls with its own service
//! identity (no forwarded caller): the organization verdict for a course
//! teacher, the hidden payer and student projects, roster username resolution
//! and the purge of a course's student projects.
//!
//! Course ownership lives in `experiment`; Supervisor only records the projects
//! a course runs in. Every handler first verifies the service token with the
//! `invoke` permission on this audience, because these routes sit outside the
//! caller-token middleware: experiment-service has no forwarded person for
//! them.
use crate::{
    Error,
    api::{ApiState, MutationJson, key},
    identity::Actor,
    store::{self, Change},
};
use auth::ServiceIdentity;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::{
    OperationId,
    platform::{
        CourseProjectSync, CreateCoursePayerProject, CreateCourseStudentProject, DirectoryUser,
        InternalProject, OrganizationMembership, ResolveDirectoryUsers, ResolvedDirectoryUsers,
    },
};
use persistence::mutation::MutationScope;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uuid::Uuid;
/// The usernames one roster import may resolve in a single call.
const MAX_RESOLVE_USERNAMES: usize = 500;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MembershipQuery {
    issuer: String,
    subject_id: String,
}
async fn experiment_service(s: &ApiState, h: &HeaderMap) -> Result<ServiceIdentity, Error> {
    let caller = crate::foundation_api::service(s, h).await?;
    if s.operation_sources.get(&caller.client_id).map(String::as_str) != Some("experiment") {
        return Err(Error::forbidden());
    }
    Ok(caller)
}
fn service_actor(service: &ServiceIdentity) -> Actor {
    Actor {
        issuer: service.issuer.clone(),
        subject: service.subject.clone(),
        client_id: service.client_id.clone(),
        admin: false,
        teacher: false,
        // The receipt namespace is per service account: a retry of the same
        // service call replays, while a person's key never collides with it.
        scope: MutationScope::User {
            issuer: service.issuer.clone(),
            client_id: service.client_id.clone(),
            subject: service.subject.clone(),
        },
        consumer_id: None,
        tenant: None,
        mapped_project: None,
        service: Some(service.client_id.clone()),
    }
}
/// An identity is an organization member when it is listed directly, and an
/// administrator when it administers the organization or its parent; an
/// administrator is always a member.
fn membership_answer(member: bool, admin: bool) -> (bool, Option<&'static str>) {
    if admin {
        (true, Some("admin"))
    } else if member {
        (true, Some("member"))
    } else {
        (false, None)
    }
}
/// The idempotency key of one course student project. `name` carries the
/// student or group the project belongs to and is the only field experiment
/// derives from that identity, so the same course and name always resolve to
/// the same project even after the member list changed.
fn student_project_key(course: Uuid, name: &str) -> Result<String, Error> {
    persistence::Sha256Digest::of_canonical(&json!({"courseId":course,"name":name}))
        .map(|digest| digest.to_string())
        .map_err(|_| Error::invalid("Invalid student project identity"))
}
/// A label for a student project whose requested DNS label is already used by
/// another project of the same course. Experiment derives the label from the
/// course name only, so every student of one course asks for the same label;
/// appending the project identity keeps each student's project addressable.
pub(crate) fn derived_dns_label(
    requested: &str,
    course: Uuid,
    name: &str,
) -> Result<String, Error> {
    let digest = persistence::Sha256Digest::of_canonical(&json!({"courseId":course,"name":name}))
        .map_err(|_| Error::invalid("Invalid student project identity"))?
        .to_string();
    let base = requested.trim_end_matches('-');
    let keep = base.len().min(63 - 9);
    let base = base[..keep].trim_end_matches('-');
    Ok(format!("{base}-{}", &digest[..8]))
}
/// Trim, validate and case-insensitively de-duplicate requested usernames while
/// keeping the first spelling the caller used.
fn unique_usernames(raw: &[String]) -> Result<Vec<String>, Error> {
    if raw.is_empty() || raw.len() > MAX_RESOLVE_USERNAMES {
        return Err(Error::invalid(format!(
            "usernames must contain 1–{MAX_RESOLVE_USERNAMES} entries"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut usernames = Vec::with_capacity(raw.len());
    for username in raw {
        let username = username.trim();
        if username.is_empty() || username.len() > 255 || username.chars().any(char::is_control) {
            return Err(Error::invalid("Invalid username"));
        }
        if seen.insert(username.to_lowercase()) {
            usernames.push(username.to_owned());
        }
    }
    Ok(usernames)
}
fn project_id(body: &Value) -> Result<Uuid, Error> {
    body["projectId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| Error::unavailable("Project response lost its identifier"))
}
fn result(project: Uuid) -> Result<InternalProject, Error> {
    Ok(InternalProject {
        project_id: store::project_id_from_uuid(project)?,
    })
}
/// `GET /internal/v1/organizations/{id}/members?issuer=&subjectId=` — the same
/// verdict `organizations::require_project_organization` applies to an ordinary
/// project create, so a teacher may place a course where a project could go.
pub async fn organization_member(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    Path(organization): Path<Uuid>,
    Query(query): Query<MembershipQuery>,
) -> Result<Json<OrganizationMembership>, Error> {
    experiment_service(&s, &h).await?;
    store::valid_subject(&query.issuer)?;
    store::valid_subject(&query.subject_id)?;
    let row = sqlx::query(
        "SELECT EXISTS(SELECT 1 FROM platform.organization_members m \
         WHERE m.org_id=$1 AND m.issuer=$2 AND m.subject=$3) AS member, \
         EXISTS(SELECT 1 FROM platform.organizations o JOIN platform.organization_admins a \
         ON a.org_id IN (o.id,o.parent_id) WHERE o.id=$1 AND a.issuer=$2 AND a.subject=$3) AS admin",
    )
    .bind(organization)
    .bind(&query.issuer)
    .bind(&query.subject_id)
    .fetch_one(&s.store.pool)
    .await?;
    let (member, role) = membership_answer(row.try_get("member")?, row.try_get("admin")?);
    Ok(Json(OrganizationMembership {
        member,
        role: role.map(str::to_owned),
    }))
}
/// `POST /internal/v1/courses/payer-project` — creates the hidden project that
/// pays for one course. The caller's `Idempotency-Key` decides whether a retry
/// creates or replays it; the default project quota is reserved afterwards, so a
/// retry that previously failed on the pool is attempted again.
pub async fn create_payer_project(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateCoursePayerProject>,
) -> Result<Response, Error> {
    let actor = service_actor(&experiment_service(&s, &h).await?);
    let payer = s
        .store
        .change(
            &actor,
            key(&h)?,
            Change::CreateCoursePayerProject {
                organization: body.organization_id,
                name: body.name,
            },
            &raw,
        )
        .await?;
    let project = project_id(&payer.body)?;
    s.resource
        .reserve_project_quota(project, Some(body.organization_id))
        .await?;
    crate::api::response(payer)
}
/// `POST /internal/v1/courses/student-project` — creates the hidden project one
/// student or group runs a course's experiments in. It is idempotent by course
/// and student/group. Only an actual assignment confers access.
pub async fn create_student_project(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<CreateCourseStudentProject>,
) -> Result<Response, Error> {
    let actor = service_actor(&experiment_service(&s, &h).await?);
    // A DNS label collision must not change the identity of a retry.
    let billing = body.billing_project_id.as_uuid();
    let identity = json!({
        "courseId": body.course_id,
        "organizationId": body.organization_id,
        "billingProjectId": body.billing_project_id,
        "name": body.name,
    });
    let key = student_project_key(body.course_id, &body.name)?;
    let created = s
        .store
        .change(
            &actor,
            &key,
            Change::CreateCourseStudentProject(body),
            &identity,
        )
        .await?;
    let project = project_id(&created.body)?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM platform.projects WHERE id=$1 AND hidden AND deleted_at IS NULL
           AND billing_project_id=$2 AND id<>billing_project_id)",
    )
    .bind(project)
    .bind(billing)
    .fetch_one(&s.store.pool)
    .await?;
    if !live {
        return Err(Error::not_found());
    }
    crate::api::response(created)
}
/// `POST /internal/v1/directory/resolve` — resolve roster usernames against the
/// durable account mirror. Only active accounts with a realm subject resolve; a
/// missing name stays pending on the experiment side.
pub async fn resolve_directory(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<ResolveDirectoryUsers>,
) -> Result<Json<ResolvedDirectoryUsers>, Error> {
    experiment_service(&s, &h).await?;
    let usernames = unique_usernames(&body.usernames)?;
    let lowered: Vec<String> = usernames.iter().map(|name| name.to_lowercase()).collect();
    let rows = sqlx::query(
        "SELECT username,issuer,subject,display_name,email FROM platform.accounts \
         WHERE issuer=$1 AND status='active' AND subject IS NOT NULL AND lower(username)=ANY($2)",
    )
    .bind(&s.directory.issuer)
    .bind(&lowered)
    .fetch_all(&s.store.pool)
    .await?;
    let mut found = BTreeMap::new();
    for row in &rows {
        let username: String = row.try_get("username")?;
        found.insert(
            username.to_lowercase(),
            DirectoryUser {
                issuer: row.try_get("issuer")?,
                subject_id: row.try_get("subject")?,
                username,
                display_name: row.try_get("display_name")?,
                email: row.try_get("email")?,
            },
        );
    }
    let users = usernames
        .iter()
        .filter_map(|name| found.remove(&name.to_lowercase()))
        .collect();
    Ok(Json(ResolvedDirectoryUsers { users }))
}
/// `POST /internal/v1/projects/{id}/purge` — removes one of a course's hidden
/// projects. Resource purges the project's environments first (idempotent per
/// project); only then does Supervisor forget the project, so a Resource failure
/// leaves the project visible to a retry. A project that is already gone answers
/// 404, which the archive worker treats as done.
pub async fn purge_project(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    Path(value): Path<Uuid>,
) -> Result<Response, Error> {
    let actor = service_actor(&experiment_service(&s, &h).await?);
    let project = crate::api::id(value)?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM platform.projects WHERE id=$1 AND hidden AND billing_project_id<>id AND deleted_at IS NULL)",
    )
    .bind(project)
    .fetch_one(&s.store.pool)
    .await?;
    if !live {
        return Err(Error::not_found());
    }
    match s.resource.purge(project).await {
        // Resource never saw the project; there is nothing to cascade.
        Ok(_)
        | Err(Error {
            status: StatusCode::NOT_FOUND,
            ..
        }) => {}
        Err(error) => return Err(error),
    }
    let mut tx = s.store.pool.begin().await?;
    crate::mutations::soft_delete_project(&mut tx, project).await?;
    record_operation(
        &mut tx,
        &actor,
        project,
        "purgeProject",
        json!({"projectId": project}),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(result(project)?)).into_response())
}
/// Reconcile only hidden student projects. The membership trigger advances
/// the Gateway feed for both additions and removals, including role changes.
pub async fn sync_projects(
    State(s): State<Arc<ApiState>>,
    h: HeaderMap,
    MutationJson { typed: body, .. }: MutationJson<CourseProjectSync>,
) -> Result<Json<CourseProjectSync>, Error> {
    experiment_service(&s, &h).await?;
    if body.project_ids.is_empty() || body.project_ids.len() > 100 {
        return Err(Error::invalid("Expected 1 to 100 course projects"));
    }
    let mut tx = s.store.pool.begin().await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM platform.projects WHERE id=ANY($1) AND hidden AND id<>billing_project_id
         AND deleted_at IS NULL ORDER BY id FOR UPDATE",
    ).bind(&body.project_ids).fetch_all(&mut *tx).await?;
    let rows: Vec<(Uuid,String,String,String)> = sqlx::query_as(
        "SELECT v.project_id,v.issuer,v.subject_id,
                CASE WHEN bool_and(v.role='teacher') THEN 'owner' ELSE 'editor' END
         FROM experiment.course_project_access v JOIN platform.accounts a
           ON a.issuer=v.issuer AND a.subject=v.subject_id AND a.status='active'
         WHERE v.project_id=ANY($1) GROUP BY v.project_id,v.issuer,v.subject_id",
    ).bind(&ids).fetch_all(&mut *tx).await?;
    let mut members = Vec::with_capacity(rows.len());
    for (project, issuer, subject, role) in rows {
        members.push(json!({"id":Uuid::now_v7(),"project_id":project,"issuer":issuer,"subject_id":subject,"role":role}));
    }
    sqlx::query(
        "WITH desired AS (SELECT * FROM jsonb_to_recordset($2) AS m(id uuid,project_id uuid,issuer text,subject_id text,role text)),
         removed AS (DELETE FROM platform.memberships p WHERE project_id=ANY($1)
            AND NOT EXISTS (SELECT 1 FROM desired d WHERE d.project_id=p.project_id AND d.issuer=p.issuer AND d.subject_id=p.subject_id))
         INSERT INTO platform.memberships(id,project_id,issuer,subject_id,role)
         SELECT id,project_id,issuer,subject_id,role FROM desired
         ON CONFLICT(project_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role
         WHERE platform.memberships.role<>EXCLUDED.role",
    ).bind(&ids).bind(sqlx::types::Json(members)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(body))
}
/// Project the purge into Supervisor's own operation log, which the platform
/// administrator sees; the authority is recorded as `service`.
async fn record_operation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &Actor,
    project: Uuid,
    action: &str,
    result: Value,
) -> Result<(), Error> {
    let operation = OperationId::new();
    sqlx::query(
        "INSERT INTO platform.operations(operation_id,project_id,actor,client_id,object_id,action,status,result,sync_pending,actor_issuer) \
         VALUES($1,$2,$3,$4,$5,$6,'succeeded',$7,false,$8)",
    )
    .bind(operation.as_uuid())
    .bind(project)
    .bind(&actor.subject)
    .bind(&actor.client_id)
    .bind(project)
    .bind(action)
    .bind(&result)
    .bind(&actor.issuer)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.user_operations(source_service,source_operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer) \
         SELECT 'supervisor',operation_id,project_id,actor,client_id,object_id,action,status,created_at,actor_issuer FROM platform.operations WHERE operation_id=$1",
    )
    .bind(operation.as_uuid())
    .execute(&mut **tx)
    .await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn student_project_keys_are_stable_and_identity_scoped() {
        let course = Uuid::from_u128(7);
        let other = Uuid::from_u128(8);
        let alice = "Algebra - https://id.example alice";
        let bob = "Algebra - https://id.example bob";
        let first = student_project_key(course, alice).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(first, student_project_key(course, alice).unwrap());
        assert_ne!(first, student_project_key(other, alice).unwrap());
        assert_ne!(first, student_project_key(course, bob).unwrap());
    }
    #[test]
    fn colliding_labels_gain_a_stable_identity_suffix() {
        let course = Uuid::from_u128(7);
        let label = derived_dns_label("c-algebra-httpskey", course, "Algebra - alice").unwrap();
        assert!(contracts::names::dns_label(&label));
        assert_ne!(label, "c-algebra-httpskey");
        assert_eq!(
            label,
            derived_dns_label("c-algebra-httpskey", course, "Algebra - alice").unwrap()
        );
        assert_ne!(
            label,
            derived_dns_label("c-algebra-httpskey", course, "Algebra - bob").unwrap()
        );
        let long = derived_dns_label(&format!("c-{}", "a".repeat(61)), course, "long");
        assert!(contracts::names::dns_label(&long.unwrap()));
    }
    #[test]
    fn directory_usernames_are_trimmed_and_case_insensitively_deduplicated() {
        let raw = vec![
            " s01 ".to_owned(),
            "S01".to_owned(),
            "s02".to_owned(),
            "S02".to_owned(),
            "s03".to_owned(),
        ];
        assert_eq!(
            unique_usernames(&raw).unwrap(),
            vec!["s01".to_owned(), "s02".to_owned(), "s03".to_owned()]
        );
        assert!(unique_usernames(&[]).is_err());
        assert!(unique_usernames(&["bad\nname".to_owned()]).is_err());
    }
    #[test]
    fn organization_administrators_count_as_members() {
        assert_eq!(membership_answer(false, false), (false, None));
        assert_eq!(membership_answer(true, false), (true, Some("member")));
        assert_eq!(membership_answer(false, true), (true, Some("admin")));
        assert_eq!(membership_answer(true, true), (true, Some("admin")));
    }
}
