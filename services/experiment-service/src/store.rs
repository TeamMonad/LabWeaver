use crate::{Error, validation};
use contracts::{
    experiment::{
        AdjustGrade, AssignmentMode, CourseRole, CreateAppeal, CreateAssignment, CreateCourse,
        CreateEvaluation, CreateExperiment, CreateGroup, CreateSubmission, EvaluationResult,
        PreviewExperiment, PublishRelease, Regrade, ResolveAppeal, SetCourseMember, Subject,
    },
    platform::{ListQuery, Page, PagePosition},
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse, MutationScope},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;
#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
}
#[derive(Clone)]
pub struct Actor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub admin: bool,
    pub visible_projects: Vec<Uuid>,
    pub writable_projects: Vec<Uuid>,
    pub owned_projects: Vec<Uuid>,
    pub project_billings: std::collections::BTreeMap<Uuid, Uuid>,
}
impl Actor {
    fn scope(&self) -> MutationScope {
        MutationScope::User {
            issuer: self.issuer.clone(),
            client_id: self.client_id.clone(),
            subject: self.subject.clone(),
        }
    }
    fn project(&self, id: Uuid, owner: bool) -> Result<(), Error> {
        if self.admin
            || (if owner {
                &self.owned_projects
            } else {
                &self.writable_projects
            })
            .contains(&id)
        {
            Ok(())
        } else if self.visible_projects.contains(&id) {
            Err(Error::forbidden())
        } else {
            Err(Error::not_found())
        }
    }
}
pub(crate) fn wire(value: Value) -> Value {
    match value {
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(key, v)| {
                    let mut name = String::new();
                    let mut upper = false;
                    for ch in key.chars() {
                        if ch == '_' {
                            upper = true;
                        } else if upper {
                            name.extend(ch.to_uppercase());
                            upper = false;
                        } else {
                            name.push(ch);
                        }
                    }
                    let v = if name.ends_with("At") {
                        match v {
                            Value::String(s) => time::OffsetDateTime::parse(
                                &s,
                                &time::format_description::well_known::Rfc3339,
                            )
                            .ok()
                            .and_then(|t| {
                                contracts::UtcTimestamp::from_utc(t.to_offset(time::UtcOffset::UTC))
                                    .ok()
                            })
                            .map_or(Value::String(s), |t| json!(t)),
                            v => v,
                        }
                    } else {
                        v
                    };
                    (name, v)
                })
                .collect(),
        ),
        v => v,
    }
}
const COURSE_VISIBLE: &str = "($1 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$2 AND m.subject_id=$3))";
const LAB_VISIBLE: &str = "($1 OR (l.course_id IS NULL AND l.project_id=ANY($4)) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=l.course_id AND m.issuer=$2 AND m.subject_id=$3))";
const ASSIGNMENT_VISIBLE: &str = "($1 OR (l.course_id IS NULL AND a.project_id=ANY($4)) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=l.course_id AND m.issuer=$2 AND m.subject_id=$3 AND (m.role IN ('teacher','assistant') OR (NOT a.preview AND a.project_id=ANY($4) AND ((a.subject_issuer=$2 AND a.subject_id=$3) OR EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=a.group_id AND gm.issuer=$2 AND gm.subject_id=$3))))))";
impl Store {
    pub async fn read(
        &self,
        actor: &Actor,
        kind: &str,
        id: Option<Uuid>,
        parent: Option<Uuid>,
        q: &ListQuery,
    ) -> Result<Value, Error> {
        let limit = q.limit.unwrap_or(50);
        if limit == 0 || limit > 200 {
            return Err(Error::invalid("limit must be 1..200"));
        }
        let position = q
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()
            .map_err(|_| Error::invalid("Invalid cursor"))?;
        let (from, select, pk, created, scope, visibility) = match kind {
            "courses" => (
                "experiment.courses c",
                "to_jsonb(c)",
                "c.id",
                "c.created_at",
                "NULL::uuid",
                COURSE_VISIBLE,
            ),
            "members" => (
                "experiment.course_memberships t JOIN experiment.courses c ON c.id=t.course_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "c.id",
                COURSE_VISIBLE,
            ),
            "groups" => (
                "experiment.groups t JOIN experiment.courses c ON c.id=t.course_id",
                "to_jsonb(t)||jsonb_build_object('members',(SELECT COALESCE(jsonb_agg(jsonb_build_object('issuer',gm.issuer,'subjectId',gm.subject_id)),'[]') FROM experiment.group_members gm WHERE gm.group_id=t.id))",
                "t.id",
                "t.created_at",
                "c.id",
                "($1 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$2 AND m.subject_id=$3 AND (m.role IN ('teacher','assistant') OR EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=t.id AND gm.issuer=$2 AND gm.subject_id=$3))))",
            ),
            "experiments" => (
                "experiment.labs l",
                "to_jsonb(l)",
                "l.id",
                "l.created_at",
                "NULL::uuid",
                LAB_VISIBLE,
            ),
            "releases" => (
                "experiment.releases t JOIN experiment.labs l ON l.id=t.lab_id",
                "(to_jsonb(t)-'lab_id')||jsonb_build_object('experimentId',t.lab_id)",
                "t.id",
                "t.created_at",
                "l.id",
                LAB_VISIBLE,
            ),
            "assignments" => (
                "experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(a)-'request'-'subject_id'-'subject_issuer'",
                "a.id",
                "a.created_at",
                "l.id",
                ASSIGNMENT_VISIBLE,
            ),
            "submissions" => (
                "experiment.submissions t JOIN experiment.assignments a ON a.id=t.assignment_id JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)-'paths'",
                "t.id",
                "t.created_at",
                "l.id",
                ASSIGNMENT_VISIBLE,
            ),
            "evaluations" => (
                "experiment.evaluation_attempts t JOIN experiment.submissions s ON s.id=t.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "l.id",
                ASSIGNMENT_VISIBLE,
            ),
            "appeals" => (
                "experiment.appeals t JOIN experiment.submissions s ON s.id=t.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "s.id",
                ASSIGNMENT_VISIBLE,
            ),
            "grades" => (
                "experiment.latest_grades t JOIN experiment.assignments a ON a.id=t.assignment_id JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)",
                "a.id",
                "a.created_at",
                "l.id",
                ASSIGNMENT_VISIBLE,
            ),
            _ => return Err(Error::invalid("Unknown collection")),
        };
        let sql = format!(
            "SELECT {select} AS body,{pk} AS id,{created} AS created_at FROM {from} WHERE {visibility} AND $4::uuid[] IS NOT NULL AND ($5::uuid IS NULL OR {pk}=$5) AND ($6::uuid IS NULL OR {scope}=$6) AND ($7::timestamptz IS NULL OR ({created},{pk})<($7,$8)) ORDER BY {created} DESC,{pk} DESC LIMIT $9"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(&*sql))
            .bind(actor.admin)
            .bind(&actor.issuer)
            .bind(&actor.subject)
            .bind(&actor.visible_projects)
            .bind(id)
            .bind(parent)
            .bind(position.as_ref().map(|p| p.created_at.get()))
            .bind(position.as_ref().map(|p| p.id))
            .bind(i64::from(limit) + 1)
            .fetch_all(&self.pool)
            .await?;
        if id.is_some() {
            return rows.first().map_or_else(
                || Err(Error::not_found()),
                |r| r.try_get("body").map(wire).map_err(Error::from),
            );
        }
        let mut items = Vec::new();
        let mut next_cursor = None;
        for (i, row) in rows.iter().enumerate() {
            if i >= usize::from(limit) {
                break;
            }
            items.push(wire(row.try_get("body")?));
        }
        if rows.len() > usize::from(limit) {
            let row = &rows[usize::from(limit) - 1];
            next_cursor = Some(mutation::encode_position(&PagePosition {
                created_at: contracts::UtcTimestamp::from_utc(row.try_get("created_at")?)
                    .map_err(|_| crate::downstream())?,
                id: row.try_get("id")?,
            })?);
        }
        Ok(json!(Page { items, next_cursor }))
    }
    pub async fn operation(&self, actor: Option<&Actor>, id: Uuid) -> Result<Value, Error> {
        let row=sqlx::query("SELECT to_jsonb(o)||jsonb_build_object('intent',c.payload) AS body FROM experiment.operations o LEFT JOIN experiment.commands c ON c.operation_id=o.operation_id WHERE o.operation_id=$1 AND ($2 OR (o.actor_issuer=$3 AND o.actor=$4))").bind(id).bind(actor.is_none_or(|a|a.admin)).bind(actor.map_or("",|a|a.issuer.as_str())).bind(actor.map_or("",|a|a.subject.as_str())).fetch_optional(&self.pool).await?.ok_or_else(Error::not_found)?;
        Ok(wire(row.try_get("body")?))
    }
    pub async fn change(
        &self,
        actor: &Actor,
        route: &contracts::experiment_catalog::Route,
        id: Option<Uuid>,
        attempt: Option<Uuid>,
        key: &str,
        body: &Value,
    ) -> Result<MutationResponse, Error> {
        let mut tx = self.pool.begin().await?;
        authorize_route(&mut tx, actor, route.id, id, body).await?;
        let params = json!({"id":id,"attemptId":attempt});
        let digest = MutationRequest {
            method: "POST",
            route_template: route.path,
            path_parameters: &params,
            body,
            byte_sha256: None,
        }
        .digest()?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Experiment,
            &actor.scope(),
            route.id,
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(r) => return Ok(r),
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Idempotency key was used with another request",
                ));
            }
            MutationDecision::Reserved => {}
        }
        let op = Uuid::now_v7();
        let result = apply(&mut tx, actor, route.id, id, attempt, body, op).await?;
        let accepted = result.command.is_some();
        let billing = result
            .command
            .as_ref()
            .and_then(|(_, p)| p["billingProjectId"].as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            .or_else(|| {
                result
                    .project
                    .and_then(|p| actor.project_billings.get(&p).copied())
            });
        if accepted && billing.is_none() {
            return Err(Error::conflict(
                "Accepted continuation requires an authorized billing snapshot",
            ));
        }
        let response = MutationResponse {
            status: if accepted {
                202
            } else if route.id == "experimentCancelEvaluation" {
                200
            } else {
                route.status
            },
            body: if accepted {
                json!({"operationId":op,"status":"accepted","statusUrl":format!("/api/v1/experiments/operations/{op}"),"objectId":result.id})
            } else {
                result.body
            },
        };
        sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,result,scope,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)").bind(op).bind(result.project).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id).bind(result.id).bind(route.id).bind(if accepted{"accepted"}else{"succeeded"}).bind(if accepted{Value::Null}else{response.body.clone()}).bind(json!(actor.scope())).bind(billing).execute(&mut *tx).await?;
        if let Some((kind, payload)) = result.command {
            sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,$2,$3,$4)").bind(op).bind(kind).bind(result.id).bind(payload).execute(&mut *tx).await?;
        }
        mutation::complete_mutation(
            &mut tx,
            Domain::Experiment,
            &actor.scope(),
            route.id,
            key,
            result.id,
            op,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
}
async fn course(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
    teacher: bool,
) -> Result<(), Error> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.courses WHERE id=$1)")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if !exists {
        return Err(Error::not_found());
    }
    if actor.admin {
        return Ok(());
    }
    let role:Option<String>=sqlx::query_scalar("SELECT role FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 FOR SHARE").bind(id).bind(&actor.issuer).bind(&actor.subject).fetch_optional(&mut **tx).await?;
    match role.as_deref() {
        None => Err(Error::not_found()),
        Some("student") if staff => Err(Error::forbidden()),
        Some("assistant") if teacher => Err(Error::forbidden()),
        _ => Ok(()),
    }
}
async fn lab(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
    teacher: bool,
) -> Result<(Option<Uuid>, Uuid), Error> {
    let row = sqlx::query("SELECT course_id,project_id FROM experiment.labs WHERE id=$1 FOR SHARE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::not_found)?;
    let c: Option<Uuid> = row.try_get("course_id")?;
    let project: Uuid = row.try_get("project_id")?;
    if let Some(c) = c {
        course(tx, actor, c, staff, teacher).await?;
    } else if staff {
        actor.project(project, teacher)?;
    } else if !actor.admin && !actor.visible_projects.contains(&project) {
        return Err(Error::not_found());
    }
    Ok((c, project))
}
async fn assignment(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
) -> Result<sqlx::postgres::PgRow, Error> {
    let row=sqlx::query("SELECT a.*,r.lab_id,r.snapshot FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id WHERE a.id=$1 FOR SHARE OF a").bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    let lab_id = row.try_get("lab_id")?;
    let (c, _) = lab(tx, actor, lab_id, false, false).await?;
    let is_staff = if let Some(c) = c {
        sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role IN ('teacher','assistant'))").bind(c).bind(&actor.issuer).bind(&actor.subject).fetch_one(&mut **tx).await?
    } else {
        actor
            .writable_projects
            .contains(&row.try_get("project_id")?)
    };
    if actor.admin || is_staff {
        return Ok(row);
    }
    if staff {
        return Err(Error::forbidden());
    }
    let own:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.assignments a WHERE a.id=$1 AND NOT a.preview AND ((a.subject_issuer=$2 AND a.subject_id=$3) OR EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=a.group_id AND gm.issuer=$2 AND gm.subject_id=$3)))").bind(id).bind(&actor.issuer).bind(&actor.subject).fetch_one(&mut **tx).await?;
    if !own {
        return Err(Error::not_found());
    }
    actor.project(row.try_get("project_id")?, false)?;
    Ok(row)
}
async fn submission_assignment(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
) -> Result<sqlx::postgres::PgRow, Error> {
    let assignment_id: Uuid =
        sqlx::query_scalar("SELECT assignment_id FROM experiment.submissions WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
    assignment(tx, actor, assignment_id, staff).await
}
async fn authorize_route(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    route: &str,
    id: Option<Uuid>,
    b: &Value,
) -> Result<(), Error> {
    let id = id.unwrap_or(Uuid::nil());
    match route {
        "experimentCreateCourse" => {
            let b: CreateCourse = parse(b)?;
            if let Some(project) = b.billing_project_id {
                a.project(project, true)?;
            } else if b.organization_id.is_none() {
                return Err(Error::invalid("billingProjectId or organizationId is required"));
            }
        }
        "experimentSetMember" | "experimentCreateGroup" => course(tx, a, id, true, true).await?,
        "experimentCreate" => {
            let b: CreateExperiment = parse(b)?;
            a.project(b.project_id, false)?;
            if let Some(c) = b.course_id {
                course(tx, a, c, true, true).await?;
            }
        }
        "experimentPublishRelease" => {
            lab(tx, a, id, true, true).await?;
        }
        "experimentPreview" | "experimentAdjustGrade" => {
            lab(tx, a, id, true, false).await?;
        }
        "experimentCreateAssignment" => {
            lab(tx, a, id, false, false).await?;
        }
        "experimentSubmit" => {
            let b: CreateSubmission = parse(b)?;
            let row = assignment(tx, a, b.assignment_id, false).await?;
            if row.try_get::<Uuid, _>("lab_id")? != id {
                return Err(Error::not_found());
            }
        }
        "experimentEvaluate" => {
            submission_assignment(tx, a, parse::<CreateEvaluation>(b)?.submission_id, false)
                .await?;
        }
        "experimentCancelEvaluation" | "experimentRegrade" => {
            let s: Uuid = sqlx::query_scalar(
                "SELECT submission_id FROM experiment.evaluation_attempts WHERE id=$1",
            )
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
            submission_assignment(tx, a, s, route == "experimentRegrade").await?;
        }
        "experimentAppeal" => {
            submission_assignment(tx, a, id, false).await?;
        }
        "experimentResolveAppeal" => {
            let s: Uuid =
                sqlx::query_scalar("SELECT submission_id FROM experiment.appeals WHERE id=$1")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .ok_or_else(Error::not_found)?;
            submission_assignment(tx, a, s, true).await?;
        }
        _ => return Err(Error::invalid("Unknown mutation")),
    }
    Ok(())
}
fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, Error> {
    Ok(T::deserialize(v)?)
}
struct Applied {
    id: Uuid,
    project: Option<Uuid>,
    body: Value,
    command: Option<(&'static str, Value)>,
}
fn immediate(id: Uuid, project: Option<Uuid>, body: Value) -> Applied {
    Applied {
        id,
        project,
        body,
        command: None,
    }
}
fn command(id: Uuid, project: Uuid, kind: &'static str, payload: Value) -> Applied {
    Applied {
        id,
        project: Some(project),
        body: Value::Null,
        command: Some((kind, payload)),
    }
}
async fn inserted(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
    id: Uuid,
) -> Result<Value, Error> {
    let projection = if table == "grade_adjustments" {
        "to_jsonb(t)||jsonb_build_object('earned',t.earned::text)"
    } else {
        "to_jsonb(t)"
    };
    let sql = format!("SELECT {projection} AS body FROM experiment.{table} t WHERE id=$1");
    let v: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql))
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(wire(v))
}
async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    action: &str,
    parent: Option<Uuid>,
    attempt: Option<Uuid>,
    b: &Value,
    op: Uuid,
) -> Result<Applied, Error> {
    let id = Uuid::now_v7();
    let parent = parent.unwrap_or(Uuid::nil());
    match action {
        "experimentCreateCourse" => {
            let b: CreateCourse = parse(b)?;
            validation::text(&b.name, 200)?;
            let billing = b
                .billing_project_id
                .ok_or_else(|| Error::invalid("billingProjectId is required"))?;
            sqlx::query(
                "INSERT INTO experiment.courses(id,name,billing_project_id,organization_id,term,concurrency_cap,group_min,group_max,group_lock_at) VALUES($1,$2,$3,$4,$5,COALESCE($6,100),$7,$8,$9)",
            )
            .bind(id)
            .bind(&b.name)
            .bind(billing)
            .bind(b.organization_id)
            .bind(&b.term)
            .bind(b.concurrency_cap)
            .bind(b.group_min)
            .bind(b.group_max)
            .bind(b.group_lock_at.map(|t| t.get()))
            .execute(&mut **tx)
            .await?;
            sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'teacher')").bind(Uuid::now_v7()).bind(id).bind(&a.issuer).bind(&a.subject).execute(&mut **tx).await?;
            Ok(immediate(
                id,
                Some(billing),
                inserted(tx, "courses", id).await?,
            ))
        }
        "experimentSetMember" => {
            let b: SetCourseMember = parse(b)?;
            validation::text(&b.issuer, 2000)?;
            validation::text(&b.subject_id, 200)?;
            sqlx::query("SELECT id FROM experiment.courses WHERE id=$1 FOR UPDATE")
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            if b.role != CourseRole::Teacher {
                let teachers:i64=sqlx::query_scalar("SELECT count(*) FROM experiment.course_memberships WHERE course_id=$1 AND role='teacher' AND NOT(issuer=$2 AND subject_id=$3)").bind(parent).bind(&b.issuer).bind(&b.subject_id).fetch_one(&mut **tx).await?;
                if teachers == 0 {
                    return Err(Error::conflict("Cannot remove the last course teacher"));
                }
            }
            let role = serde_json::to_value(b.role)?
                .as_str()
                .ok_or_else(crate::downstream)?
                .to_owned();
            let member_id:Uuid=sqlx::query_scalar("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,$5) ON CONFLICT(course_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role RETURNING id").bind(id).bind(parent).bind(b.issuer).bind(b.subject_id).bind(role).fetch_one(&mut **tx).await?;
            Ok(immediate(
                member_id,
                None,
                inserted(tx, "course_memberships", member_id).await?,
            ))
        }
        "experimentCreateGroup" => {
            let b: CreateGroup = parse(b)?;
            validation::text(&b.name, 200)?;
            a.project(b.project_id, true)?;
            if b.members.is_empty() || b.members.len() > 100 {
                return Err(Error::invalid("Group needs 1..100 members"));
            }
            let mut unique = std::collections::BTreeSet::new();
            for member in &b.members {
                if !unique.insert((&member.issuer, &member.subject_id)) {
                    return Err(Error::invalid("Duplicate group member"));
                }
                let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role='student')").bind(parent).bind(&member.issuer).bind(&member.subject_id).fetch_one(&mut **tx).await?;
                if !active {
                    return Err(Error::invalid("Group member is not a current student"));
                }
            }
            sqlx::query(
                "INSERT INTO experiment.groups(id,course_id,name,project_id) VALUES($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(parent)
            .bind(b.name)
            .bind(b.project_id)
            .execute(&mut **tx)
            .await?;
            for m in &b.members {
                sqlx::query("INSERT INTO experiment.group_members(group_id,issuer,subject_id) VALUES($1,$2,$3)").bind(id).bind(&m.issuer).bind(&m.subject_id).execute(&mut **tx).await?;
            }
            let mut body = inserted(tx, "groups", id).await?;
            body["members"] = json!(b.members);
            Ok(immediate(id, Some(b.project_id), body))
        }
        "experimentCreate" => {
            let b: CreateExperiment = parse(b)?;
            validation::text(&b.title, 200)?;
            sqlx::query(
                "INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(b.course_id)
            .bind(b.project_id)
            .bind(b.title)
            .execute(&mut **tx)
            .await?;
            Ok(immediate(
                id,
                Some(b.project_id),
                inserted(tx, "labs", id).await?,
            ))
        }
        "experimentPublishRelease" => {
            let b: PublishRelease = parse(b)?;
            validation::release(&b)?;
            let (_, project) = lab(tx, a, parent, true, true).await?;
            sqlx::query("SELECT id FROM experiment.labs WHERE id=$1 FOR UPDATE")
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            let version: i64 = sqlx::query_scalar(
                "SELECT COALESCE(max(version),0)+1 FROM experiment.releases WHERE lab_id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            sqlx::query(
                "INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(parent)
            .bind(version)
            .bind(json!(b))
            .execute(&mut **tx)
            .await?;
            let mut value = inserted(tx, "releases", id).await?;
            value["experimentId"] = json!(parent);
            value.as_object_mut().map(|m| m.remove("labId"));
            Ok(immediate(id, Some(project), value))
        }
        "experimentCreateAssignment" | "experimentPreview" => {
            let preview = action == "experimentPreview";
            let mut b: CreateAssignment = if preview {
                let p: PreviewExperiment = parse(b)?;
                let (_, project) = lab(tx, a, parent, true, false).await?;
                CreateAssignment {
                    release_id: p.release_id,
                    project_id: Some(project),
                    cluster_id: p.cluster_id,
                    subject: Some(Subject {
                        issuer: a.issuer.clone(),
                        subject_id: a.subject.clone(),
                    }),
                    group_id: None,
                    parameters: p.parameters,
                }
            } else {
                parse(b)?
            };
            let project_id = b
                .project_id
                .ok_or_else(|| Error::invalid("projectId is required outside a course"))?;
            let row=sqlx::query("SELECT r.snapshot,l.course_id,c.billing_project_id FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id LEFT JOIN experiment.courses c ON c.id=l.course_id WHERE r.id=$1 AND r.lab_id=$2").bind(b.release_id).bind(parent).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
            let release: PublishRelease = parse(&row.try_get::<Value, _>("snapshot")?)?;
            let c: Option<Uuid> = row.try_get("course_id")?;
            if !preview {
                a.project(project_id, false)?;
                if let Some(c) = c {
                    course(tx, a, c, false, false).await?;
                }
                match release.assignment_mode {
                    AssignmentMode::Individual => {
                        if b.group_id.is_some() {
                            return Err(Error::invalid(
                                "Individual assignment cannot have a group",
                            ));
                        }
                        let subject = b.subject.get_or_insert_with(|| Subject {
                            issuer: a.issuer.clone(),
                            subject_id: a.subject.clone(),
                        });
                        if subject.issuer != a.issuer || subject.subject_id != a.subject {
                            lab(tx, a, parent, true, false).await?;
                        }
                        if let Some(c) = c {
                            let enrolled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role='student')").bind(c).bind(&subject.issuer).bind(&subject.subject_id).fetch_one(&mut **tx).await?;
                            if !enrolled {
                                return Err(Error::invalid(
                                    "Assignment subject must be a course student",
                                ));
                            }
                        }
                    }
                    AssignmentMode::Group => {
                        if b.subject.is_some() {
                            return Err(Error::invalid(
                                "Group assignment cannot have a personal subject",
                            ));
                        }
                        let group = b
                            .group_id
                            .ok_or_else(|| Error::invalid("groupId is required"))?;
                        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.groups g WHERE g.id=$1 AND g.course_id=$2 AND g.project_id=$3 AND ($4 OR EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=g.id AND gm.issuer=$5 AND gm.subject_id=$6) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=g.course_id AND m.issuer=$5 AND m.subject_id=$6 AND m.role IN ('teacher','assistant'))))").bind(group).bind(c).bind(project_id).bind(a.admin).bind(&a.issuer).bind(&a.subject).fetch_one(&mut **tx).await?;
                        if !valid {
                            return Err(Error::not_found());
                        }
                    }
                }
            }
            let billing: Option<Uuid> = row.try_get("billing_project_id")?;
            let project_billing = a
                .project_billings
                .get(&project_id)
                .copied()
                .ok_or_else(Error::not_found)?;
            if billing.is_some_and(|billing| billing != project_billing) {
                return Err(Error::conflict(
                    "Assignment project must have an authorized course billing binding before Workspace creation",
                ));
            }
            let subject = b.subject.as_ref();
            let workspace = contracts::workspace::CreateWorkspace {
                project_id,
                cluster_id: b.cluster_id,
                name: if preview {
                    format!("Preview {id}")
                } else {
                    format!("Assignment {id}")
                },
                template_version_id: Some(release.template_version_id),
                parameters: b.parameters.clone(),
                ssh_endpoints: Vec::new(),
            };
            let payload = json!({"workspaceRequest":workspace,"billingProjectId":project_billing,"preview":preview,"workspaceId":null});
            sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,cluster_id,subject_issuer,subject_id,group_id,preview,expires_at,request,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,CASE WHEN $8 THEN now()+interval '1 hour' END,$9,$10)").bind(id).bind(b.release_id).bind(project_id).bind(b.cluster_id).bind(subject.map(|s|s.issuer.as_str())).bind(subject.map(|s|s.subject_id.as_str())).bind(b.group_id).bind(preview).bind(&payload).bind(project_billing).execute(&mut **tx).await?;
            Ok(command(id, project_id, "workspace", payload))
        }
        "experimentSubmit" => {
            let b: CreateSubmission = parse(b)?;
            validation::paths(&b.paths)?;
            let assignment = assignment(tx, a, b.assignment_id, false).await?;
            if assignment.try_get::<bool, _>("preview")? {
                return Err(Error::conflict(
                    "Preview environments do not accept student submissions",
                ));
            }
            if assignment.try_get::<String, _>("status")? != "ready" {
                return Err(Error::conflict("Assignment Workspace is not ready"));
            }
            let r: PublishRelease = parse(&assignment.try_get::<Value, _>("snapshot")?)?;
            let now: time::OffsetDateTime =
                sqlx::query_scalar("SELECT date_trunc('milliseconds',clock_timestamp())")
                    .fetch_one(&mut **tx)
                    .await?;
            let late = validation::late(
                &r,
                contracts::UtcTimestamp::from_utc(now).map_err(|_| crate::downstream())?,
            )?;
            let release: Uuid = assignment.try_get("release_id")?;
            let project: Uuid = assignment.try_get("project_id")?;
            sqlx::query("INSERT INTO experiment.submissions(id,assignment_id,release_id,manifest,late,resource_id,paths) VALUES($1,$2,$3,'[]',$4,$5,$6)").bind(id).bind(b.assignment_id).bind(release).bind(late).bind(b.resource_id).bind(json!(b.paths)).execute(&mut **tx).await?;
            let publish = json!({"paths":b.paths,"retentionSeconds":null});
            let intent = json!({"resourceRequests":[{"method":"POST","routeTemplate":"/api/v1/resources/{id}/artifacts","pathParameters":{"id":b.resource_id},"body":publish}],"resourceId":b.resource_id,"workspaceId":assignment.try_get::<Uuid,_>("workspace_id")?,"projectId":project,"billingProjectId":assignment.try_get::<Uuid,_>("billing_project_id")?});
            Ok(command(id, project, "freeze", intent))
        }
        "experimentEvaluate" => {
            let b: CreateEvaluation = parse(b)?;
            create_attempt(tx, b.submission_id, None, id, op).await
        }
        "experimentRegrade" => {
            let b: Regrade = parse(b)?;
            let submission_id: Uuid = sqlx::query_scalar(
                "SELECT submission_id FROM experiment.evaluation_attempts WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            create_attempt(tx, submission_id, b.target_release_id, id, op).await
        }
        "experimentCancelEvaluation" => {
            let row=sqlx::query("SELECT e.status,a.project_id,a.billing_project_id FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id WHERE e.id=$1 FOR UPDATE OF e").bind(parent).fetch_one(&mut **tx).await?;
            let status: String = row.try_get("status")?;
            let project: Uuid = row.try_get("project_id")?;
            if !["accepted", "queued", "running", "cancelling"].contains(&status.as_str()) {
                return Ok(immediate(
                    parent,
                    Some(project),
                    inserted(tx, "evaluation_attempts", parent).await?,
                ));
            }
            sqlx::query(
                "UPDATE experiment.evaluation_attempts SET cancel_requested=true WHERE id=$1",
            )
            .bind(parent)
            .execute(&mut **tx)
            .await?;
            Ok(command(
                parent,
                project,
                "cancel",
                json!({"attemptId":parent,"billingProjectId":row.try_get::<Uuid,_>("billing_project_id")?}),
            ))
        }
        "experimentAdjustGrade" => {
            let b: AdjustGrade = parse(b)?;
            validation::text(&b.reason, 4000)?;
            let earned = validation::decimal(&b.earned)?;
            let attempt = attempt.ok_or_else(|| Error::invalid("attemptId required"))?;
            let row=sqlx::query("SELECT e.result,a.project_id FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=a.release_id WHERE e.id=$1 AND e.status='valid' AND r.lab_id=$2 FOR UPDATE OF e").bind(attempt).bind(parent).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
            let result: EvaluationResult = parse(&row.try_get::<Value, _>("result")?)?;
            if earned < rust_decimal::Decimal::ZERO
                || earned > validation::decimal(&result.score.max)?
            {
                return Err(Error::invalid("Adjustment outside score bounds"));
            }
            let previous:Value=sqlx::query_scalar("SELECT COALESCE((SELECT jsonb_build_object('earned',earned::text,'max',$2::text) FROM experiment.grade_adjustments WHERE attempt_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1),$3::jsonb)").bind(attempt).bind(&result.score.max).bind(json!(result.score)).fetch_one(&mut **tx).await?;
            sqlx::query("INSERT INTO experiment.grade_adjustments(id,attempt_id,earned,reason,actor,actor_issuer,previous_grade) VALUES($1,$2,$3::numeric,$4,$5,$6,$7)").bind(id).bind(attempt).bind(b.earned).bind(b.reason).bind(&a.subject).bind(&a.issuer).bind(previous).execute(&mut **tx).await?;
            Ok(immediate(
                id,
                Some(row.try_get("project_id")?),
                inserted(tx, "grade_adjustments", id).await?,
            ))
        }
        "experimentAppeal" => {
            let b: CreateAppeal = parse(b)?;
            validation::text(&b.request, 16000)?;
            let ass = submission_assignment(tx, a, parent, false).await?;
            sqlx::query("INSERT INTO experiment.appeals(id,submission_id,actor,actor_issuer,status,request) VALUES($1,$2,$3,$4,'open',$5)").bind(id).bind(parent).bind(&a.subject).bind(&a.issuer).bind(b.request).execute(&mut **tx).await?;
            Ok(immediate(
                id,
                Some(ass.try_get("project_id")?),
                inserted(tx, "appeals", id).await?,
            ))
        }
        "experimentResolveAppeal" => {
            let b: ResolveAppeal = parse(b)?;
            validation::text(&b.response, 16000)?;
            let row = sqlx::query(
                "SELECT submission_id,status FROM experiment.appeals WHERE id=$1 FOR UPDATE",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            if row.try_get::<String, _>("status")? != "open" {
                return Err(Error::conflict("Appeal is already resolved"));
            }
            let sub: Uuid = row.try_get("submission_id")?;
            let ass = submission_assignment(tx, a, sub, true).await?;
            let regrade = if b.regrade {
                let regrade_op = Uuid::now_v7();
                let attempt = create_attempt(tx, sub, b.target_release_id, id, regrade_op).await?;
                sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,'experimentRegrade','accepted',$7,$8)").bind(regrade_op).bind(attempt.project).bind(&a.subject).bind(&a.issuer).bind(&a.client_id).bind(id).bind(json!(a.scope())).bind(ass.try_get::<Uuid,_>("billing_project_id")?).execute(&mut **tx).await?;
                sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'evaluate',$2,$3)").bind(regrade_op).bind(id).bind(attempt.command.ok_or_else(crate::downstream)?.1).execute(&mut **tx).await?;
                Some(id)
            } else {
                if b.target_release_id.is_some() {
                    return Err(Error::invalid("targetReleaseId requires regrade=true"));
                }
                None
            };
            sqlx::query("UPDATE experiment.appeals SET status='resolved',response=$2,regrade_attempt_id=$3,resolved_by=$4,resolved_issuer=$5,resolved_at=now() WHERE id=$1").bind(parent).bind(b.response).bind(regrade).bind(&a.subject).bind(&a.issuer).execute(&mut **tx).await?;
            Ok(immediate(
                parent,
                Some(ass.try_get("project_id")?),
                inserted(tx, "appeals", parent).await?,
            ))
        }
        _ => Err(Error::invalid("Unknown mutation")),
    }
}
async fn create_attempt(
    tx: &mut Transaction<'_, Postgres>,
    submission: Uuid,
    target: Option<Uuid>,
    id: Uuid,
    _op: Uuid,
) -> Result<Applied, Error> {
    let row=sqlx::query("SELECT s.release_id,s.manifest,s.status,a.project_id,a.cluster_id,a.billing_project_id,a.id AS assignment_id,r.lab_id FROM experiment.submissions s JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=s.release_id WHERE s.id=$1 FOR SHARE OF s").bind(submission).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    if row.try_get::<String, _>("status")? != "frozen" {
        return Err(Error::conflict("Submission is not frozen"));
    }
    let source: Uuid = row.try_get("release_id")?;
    let target = target.unwrap_or(source);
    let target_row =
        sqlx::query("SELECT snapshot FROM experiment.releases WHERE id=$1 AND lab_id=$2")
            .bind(target)
            .bind(row.try_get::<Uuid, _>("lab_id")?)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
    let release: PublishRelease = parse(&target_row.try_get::<Value, _>("snapshot")?)?;
    let project: Uuid = row.try_get("project_id")?;
    let request = crate::worker::task_request(
        id,
        project,
        row.try_get("cluster_id")?,
        &row.try_get("manifest")?,
        &release,
    )?;
    sqlx::query("INSERT INTO experiment.evaluation_attempts(id,submission_id,source_release_id,target_release_id,status) VALUES($1,$2,$3,$4,'accepted')").bind(id).bind(submission).bind(source).bind(target).execute(&mut **tx).await?;
    Ok(command(
        id,
        project,
        "evaluate",
        json!({"resourceRequests":[{"method":"POST","routeTemplate":"/api/v1/resources","pathParameters":{},"body":request}],"resourceRequest":request,"assignmentId":row.try_get::<Uuid,_>("assignment_id")?,"billingProjectId":row.try_get::<Uuid,_>("billing_project_id")?,"resourceOperationId":null}),
    ))
}
impl Store {
    pub(crate) async fn complete_freeze(
        &self,
        submission: Uuid,
        artifact: Uuid,
        manifest: Value,
        source_operation: Uuid,
    ) -> Result<Uuid, Error> {
        let mut tx = self.pool.begin().await?;
        let changed=sqlx::query("UPDATE experiment.submissions SET artifact_id=$2,manifest=$3,status='frozen' WHERE id=$1 AND status='freezing'").bind(submission).bind(artifact).bind(manifest).execute(&mut *tx).await?.rows_affected();
        let attempt = if changed == 1 {
            let attempt = Uuid::now_v7();
            let op = Uuid::now_v7();
            let accepted = create_attempt(&mut tx, submission, None, attempt, op).await?;
            sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id) SELECT $1,$2,actor,actor_issuer,client_id,$3,'experimentEvaluate','accepted',scope,billing_project_id FROM experiment.operations WHERE operation_id=$4").bind(op).bind(accepted.project).bind(attempt).bind(source_operation).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'evaluate',$2,$3)").bind(op).bind(attempt).bind(accepted.command.ok_or_else(crate::downstream)?.1).execute(&mut *tx).await?;
            attempt
        } else {
            sqlx::query_scalar("SELECT id FROM experiment.evaluation_attempts WHERE submission_id=$1 ORDER BY created_at,id LIMIT 1").bind(submission).fetch_one(&mut *tx).await?
        };
        tx.commit().await?;
        Ok(attempt)
    }
}
