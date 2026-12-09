use crate::{Error, validation};
use contracts::{
    experiment::{
        AdjustGrade, AssignmentMode, CopyCourse, CourseRole, CreateAppeal, CreateAssignment,
        CreateCourse, CreateEvaluation, CreateExperiment, CreateExtension, CreateGroup,
        CreateSection, CreateSubmission, EvaluationResult, ForceUpgrade, ForceUpgradeResult,
        GradeRelease, InviteState, PreviewExperiment, PublishRelease, Regrade, ResetAssignment,
        ResolveAppeal, RosterImportResult, RubricItem, RubricScore, RubricScoreSet, SetCourseMember,
        SetInvite, SetRubricScores, Subject,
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
/// A student sees an attempt's score when grading is immediate, when the teacher
/// has released the experiment's grades, or when the viewer is course staff.
#[must_use]
pub fn score_visible(grade_visibility: &str, grades_released: bool, staff: bool) -> bool {
    staff || grades_released || grade_visibility == "immediate"
}
/// `eval_limit` counts automatic and student-triggered attempts. Staff regrades
/// are always admitted and never consume the student's allowance.
#[must_use]
pub fn evaluation_admitted(eval_limit: i64, attempts: i64, staff: bool) -> bool {
    staff || eval_limit <= 0 || attempts < eval_limit
}
/// A forced upgrade must announce itself at least a day ahead.
#[must_use]
pub fn upgrade_horizon(now: time::OffsetDateTime, execute_at: time::OffsetDateTime) -> bool {
    execute_at >= now + time::Duration::hours(24)
}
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
                "experiment.latest_grades t JOIN experiment.assignments a ON a.id=t.assignment_id JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id CROSS JOIN LATERAL (SELECT COALESCE((SELECT sum(rs.score) FROM experiment.rubric_scores rs WHERE rs.attempt_id=t.attempt_id),0) AS manual) m",
                "to_jsonb(t)||jsonb_build_object('manual',CASE WHEN m.manual>0 THEN m.manual::text END)||CASE WHEN m.manual>0 AND t.score IS NOT NULL AND t.score ? 'earned' THEN jsonb_build_object('score',t.score||jsonb_build_object('earned',((t.score->>'earned')::numeric+m.manual)::text)) ELSE '{}'::jsonb END",
                "a.id",
                "a.created_at",
                "l.id",
                ASSIGNMENT_VISIBLE,
            ),
            "sections" => (
                "experiment.sections t JOIN experiment.courses c ON c.id=t.course_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "c.id",
                COURSE_VISIBLE,
            ),
            "extensions" => (
                "experiment.extensions t JOIN experiment.releases r ON r.id=t.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "l.id",
                "($1 OR (l.course_id IS NULL AND l.project_id=ANY($4)) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=l.course_id AND m.issuer=$2 AND m.subject_id=$3 AND (m.role IN ('teacher','assistant') OR (t.subject_id IS NOT NULL AND t.issuer=$2 AND t.subject_id=$3) OR (t.group_id IS NOT NULL AND EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=t.group_id AND gm.issuer=$2 AND gm.subject_id=$3)))))",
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
        if kind == "grades" {
            self.mask_grades(actor, &mut items).await?;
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
    /// Students see an attempt's score only when the release policy allows it.
    /// The release policy is read with the page so one extra query masks a page.
    async fn mask_grades(&self, actor: &Actor, items: &mut [Value]) -> Result<(), Error> {
        let ids: Vec<Uuid> = items
            .iter()
            .filter_map(|item| item["assignmentId"].as_str())
            .filter_map(|value| Uuid::parse_str(value).ok())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let rows = sqlx::query(
            "SELECT a.id,r.grade_visibility,(l.grades_released_at IS NOT NULL) AS released,($1 OR (l.course_id IS NOT NULL AND EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=l.course_id AND m.issuer=$2 AND m.subject_id=$3 AND m.role IN ('teacher','assistant'))) OR (l.course_id IS NULL AND a.project_id=ANY($4))) AS staff FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id WHERE a.id=ANY($5)",
        )
        .bind(actor.admin)
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .bind(&actor.visible_projects)
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?;
        let mut state = std::collections::BTreeMap::new();
        for row in rows {
            state.insert(
                row.try_get::<Uuid, _>("id")?,
                (
                    row.try_get::<String, _>("grade_visibility")?,
                    row.try_get::<bool, _>("released")?,
                    row.try_get::<bool, _>("staff")?,
                ),
            );
        }
        for item in items {
            let id = item["assignmentId"]
                .as_str()
                .and_then(|value| Uuid::parse_str(value).ok());
            let (visibility, released, staff) = id
                .and_then(|id| state.get(&id).cloned())
                .unwrap_or_default();
            item["released"] = json!(released);
            if !score_visible(&visibility, released, staff) {
                item["score"] = Value::Null;
                item["manual"] = Value::Null;
            }
        }
        Ok(())
    }
    pub async fn invite_state(&self, actor: &Actor, course: Uuid) -> Result<InviteState, Error> {
        let row = sqlx::query(
            "SELECT c.invite_enabled,c.invite_code_sha256 FROM experiment.courses c WHERE c.id=$1 AND ($2 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$3 AND m.subject_id=$4 AND m.role IN ('teacher','assistant')))",
        )
        .bind(course)
        .bind(actor.admin)
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(Error::not_found)?;
        Ok(InviteState {
            enabled: row.try_get("invite_enabled")?,
            has_code: row
                .try_get::<Option<String>, _>("invite_code_sha256")?
                .is_some(),
            code: None,
        })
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
    allow_archived: bool,
) -> Result<(), Error> {
    let archived: Option<Option<time::OffsetDateTime>> =
        sqlx::query_scalar("SELECT archived_at FROM experiment.courses WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(archived) = archived else {
        return Err(Error::not_found());
    };
    if archived.is_some() && !allow_archived {
        return Err(Error::conflict("Course is archived and read-only"));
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
        course(tx, actor, c, staff, teacher, false).await?;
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
            if b.organization_id.is_none() {
                match b.billing_project_id {
                    Some(project) => a.project(project, true)?,
                    None => {
                        return Err(Error::invalid(
                            "billingProjectId or organizationId is required",
                        ))
                    }
                }
            }
        }
        "experimentCreateGroup" => course(tx, a, id, true, true, false).await?,
        "experimentSetMember" => {
            let b: SetCourseMember = parse(b)?;
            let self_join = b.role == CourseRole::Student
                && b.issuer == a.issuer
                && b.subject_id == a.subject;
            if self_join {
                let code = b.invite_code.as_deref().ok_or_else(Error::forbidden)?;
                let hash = persistence::Sha256Digest::of_bytes(code.as_bytes()).to_string();
                let enabled: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM experiment.courses WHERE id=$1 AND invite_enabled AND invite_code_sha256=$2 AND archived_at IS NULL)",
                )
                .bind(id)
                .bind(hash)
                .fetch_one(&mut **tx)
                .await?;
                if !enabled {
                    return Err(Error::forbidden());
                }
            } else {
                course(tx, a, id, true, true, false).await?;
            }
        }
        "experimentCreate" => {
            let b: CreateExperiment = parse(b)?;
            a.project(b.project_id, false)?;
            if let Some(c) = b.course_id {
                course(tx, a, c, true, true, false).await?;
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
        "experimentCopyCourse" | "experimentArchiveCourse" => {
            course(tx, a, id, true, true, true).await?;
        }
        "experimentImportRoster" | "experimentSetInvite" | "experimentCreateSection"
        | "experimentForceUpgrade" => {
            course(tx, a, id, true, true, false).await?;
        }
        "experimentReleaseGrades" | "experimentGrantExtension" => {
            lab(tx, a, id, true, true).await?;
        }
        "experimentSetRubricScores" => {
            submission_assignment(tx, a, parse::<SetRubricScores>(b)?.attempt_id, true).await?;
        }
        "experimentResetAssignment" => {
            let row = assignment(tx, a, id, false).await?;
            if row.try_get::<bool, _>("preview")? {
                return Err(Error::conflict(
                    "Preview environments cannot be reset",
                ));
            }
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
    _op: Uuid,
) -> Result<Applied, Error> {
    let id = Uuid::now_v7();
    let parent = parent.unwrap_or(Uuid::nil());
    match action {
        "experimentCreateCourse" => {
            let b: CreateCourse = parse(b)?;
            validation::text(&b.name, 200)?;
            if b.concurrency_cap.is_some_and(|value| !(0..=1000).contains(&value)) {
                return Err(Error::invalid("concurrencyCap must be 0..1000"));
            }
            match (b.group_min, b.group_max) {
                (Some(min), Some(max)) if min < 1 || max < min => {
                    return Err(Error::invalid("groupMin must be 1..groupMax"));
                }
                (Some(min), None) if min < 1 => {
                    return Err(Error::invalid("groupMin must be at least 1"));
                }
                (None, Some(max)) if max < 1 => {
                    return Err(Error::invalid("groupMax must be at least 1"));
                }
                _ => {}
            }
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
            let limits = sqlx::query(
                "SELECT group_min,group_max FROM experiment.courses WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let size = i32::try_from(b.members.len()).unwrap_or(i32::MAX);
            if limits
                .try_get::<Option<i32>, _>("group_min")?
                .is_some_and(|min| size < min)
                || limits
                    .try_get::<Option<i32>, _>("group_max")?
                    .is_some_and(|max| size > max)
            {
                return Err(Error::invalid(
                    "Group size is outside the course's required range",
                ));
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
            let visibility: String = serde_json::to_value(b.grade_visibility)?
                .as_str()
                .unwrap_or("after_release")
                .to_owned();
            let template: Option<String> = serde_json::to_value(b.grader_template)?
                .as_str()
                .map(str::to_owned);
            let rubric = if b.rubric.is_empty() {
                Value::Null
            } else {
                json!(&b.rubric)
            };
            sqlx::query(
                "INSERT INTO experiment.releases(id,lab_id,version,snapshot,rubric,grade_visibility,eval_limit,grader_template) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(id)
            .bind(parent)
            .bind(version)
            .bind(json!(b))
            .bind(rubric)
            .bind(visibility)
            .bind(b.eval_limit)
            .bind(template)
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
                    course(tx, a, c, false, false, false).await?;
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
            let release_id: Uuid = assignment.try_get("release_id")?;
            let eval_limit: i32 =
                sqlx::query_scalar("SELECT eval_limit FROM experiment.releases WHERE id=$1")
                    .bind(release_id)
                    .fetch_one(&mut **tx)
                    .await?;
            let used: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id WHERE s.assignment_id=$1 AND e.origin IN ('automatic','student')",
            )
            .bind(b.assignment_id)
            .fetch_one(&mut **tx)
            .await?;
            if !evaluation_admitted(i64::from(eval_limit), used, false) {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "eval_limit_reached",
                    "This experiment's evaluation limit is reached",
                ));
            }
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
            create_attempt(tx, b.submission_id, None, id, "student").await
        }
        "experimentRegrade" => {
            let b: Regrade = parse(b)?;
            let submission_id: Uuid = sqlx::query_scalar(
                "SELECT submission_id FROM experiment.evaluation_attempts WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            create_attempt(tx, submission_id, b.target_release_id, id, "staff").await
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
                let attempt =
                    create_attempt(tx, sub, b.target_release_id, id, "staff").await?;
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
        "experimentCopyCourse" => {
            let b: CopyCourse = parse(b)?;
            let source = sqlx::query(
                "SELECT name,billing_project_id,organization_id,term,concurrency_cap,group_min,group_max FROM experiment.courses WHERE id=$1",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let name = b.name.unwrap_or_else(|| {
                format!(
                    "{} (copy)",
                    source.try_get::<String, _>("name").unwrap_or_default()
                )
            });
            validation::text(&name, 200)?;
            let billing: Uuid = source.try_get("billing_project_id")?;
            sqlx::query(
                "INSERT INTO experiment.courses(id,name,billing_project_id,organization_id,term,concurrency_cap,group_min,group_max) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(id)
            .bind(&name)
            .bind(billing)
            .bind(source.try_get::<Option<Uuid>, _>("organization_id")?)
            .bind(
                b.term
                    .or_else(|| source.try_get::<Option<String>, _>("term").ok().flatten()),
            )
            .bind(source.try_get::<i32, _>("concurrency_cap")?)
            .bind(source.try_get::<Option<i32>, _>("group_min")?)
            .bind(source.try_get::<Option<i32>, _>("group_max")?)
            .execute(&mut **tx)
            .await?;
            sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,'teacher')")
                .bind(Uuid::now_v7())
                .bind(id)
                .bind(&a.issuer)
                .bind(&a.subject)
                .execute(&mut **tx)
                .await?;
            let sections = sqlx::query("SELECT name FROM experiment.sections WHERE course_id=$1")
                .bind(parent)
                .fetch_all(&mut **tx)
                .await?;
            for section in sections {
                sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3)")
                    .bind(Uuid::now_v7())
                    .bind(id)
                    .bind(section.try_get::<String, _>("name")?)
                    .execute(&mut **tx)
                    .await?;
            }
            let labs = sqlx::query(
                "SELECT id,project_id,title FROM experiment.labs WHERE course_id=$1 ORDER BY created_at,id",
            )
            .bind(parent)
            .fetch_all(&mut **tx)
            .await?;
            for lab in labs {
                let source_lab: Uuid = lab.try_get("id")?;
                let new_lab = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,$4)",
                )
                .bind(new_lab)
                .bind(id)
                .bind(lab.try_get::<Uuid, _>("project_id")?)
                .bind(lab.try_get::<String, _>("title")?)
                .execute(&mut **tx)
                .await?;
                let releases = sqlx::query(
                    "SELECT version,snapshot,rubric,grade_visibility,eval_limit,grader_template FROM experiment.releases WHERE lab_id=$1 ORDER BY version,id",
                )
                .bind(source_lab)
                .fetch_all(&mut **tx)
                .await?;
                for release in releases {
                    sqlx::query(
                        "INSERT INTO experiment.releases(id,lab_id,version,snapshot,rubric,grade_visibility,eval_limit,grader_template) VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
                    )
                    .bind(Uuid::now_v7())
                    .bind(new_lab)
                    .bind(release.try_get::<i64, _>("version")?)
                    .bind(release.try_get::<Value, _>("snapshot")?)
                    .bind(release.try_get::<Option<Value>, _>("rubric")?)
                    .bind(release.try_get::<String, _>("grade_visibility")?)
                    .bind(release.try_get::<i32, _>("eval_limit")?)
                    .bind(release.try_get::<Option<String>, _>("grader_template")?)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            Ok(immediate(id, Some(billing), inserted(tx, "courses", id).await?))
        }
        "experimentArchiveCourse" => {
            sqlx::query("SELECT id FROM experiment.courses WHERE id=$1 FOR UPDATE")
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            sqlx::query(
                "UPDATE experiment.courses SET archived_at=COALESCE(archived_at,now()) WHERE id=$1",
            )
            .bind(parent)
            .execute(&mut **tx)
            .await?;
            let projects: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT a.project_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id WHERE l.course_id=$1 AND NOT a.preview",
            )
            .bind(parent)
            .fetch_all(&mut **tx)
            .await?;
            if !projects.is_empty() {
                let op = Uuid::now_v7();
                let billing: Option<Uuid> =
                    sqlx::query_scalar("SELECT billing_project_id FROM experiment.courses WHERE id=$1")
                        .bind(parent)
                        .fetch_one(&mut **tx)
                        .await?;
                sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id,sync_pending) VALUES($1,NULL,$2,$3,$4,$5,'experimentArchiveCleanup','accepted',$6,$7,false)")
                    .bind(op)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .bind(&a.client_id)
                    .bind(parent)
                    .bind(json!(a.scope()))
                    .bind(billing)
                    .execute(&mut **tx)
                    .await?;
                sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'archive',$2,$3)")
                    .bind(op)
                    .bind(parent)
                    .bind(json!({"courseId":parent,"projects":projects}))
                    .execute(&mut **tx)
                    .await?;
            }
            Ok(immediate(parent, None, inserted(tx, "courses", parent).await?))
        }
        "experimentImportRoster" => {
            let payload: RosterPayload = parse(b)?;
            let rows = roster_rows(&payload.csv)?;
            let mut directory = std::collections::BTreeMap::new();
            for entry in payload.directory {
                directory.insert(entry.username.clone(), entry);
            }
            let mut imported = 0_u32;
            let mut pending = 0_u32;
            let mut section_names = std::collections::BTreeSet::new();
            for row in rows {
                if let Some(entry) = directory.get(&row.student_number) {
                    let existing: Option<Uuid> = sqlx::query_scalar(
                        "SELECT id FROM experiment.roster WHERE course_id=$1 AND issuer=$2 AND subject_id=$3",
                    )
                    .bind(parent)
                    .bind(&entry.issuer)
                    .bind(&entry.subject_id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    match existing {
                        Some(roster) => {
                            sqlx::query("UPDATE experiment.roster SET student_number=$2,name=$3,section=$4,updated_at=now() WHERE id=$1")
                                .bind(roster)
                                .bind(&row.student_number)
                                .bind(&entry.name)
                                .bind(&row.section)
                                .execute(&mut **tx)
                                .await?;
                        }
                        None => {
                            sqlx::query("INSERT INTO experiment.roster(id,course_id,issuer,subject_id,student_number,name,section) VALUES($1,$2,$3,$4,$5,$6,$7)")
                                .bind(Uuid::now_v7())
                                .bind(parent)
                                .bind(&entry.issuer)
                                .bind(&entry.subject_id)
                                .bind(&row.student_number)
                                .bind(&entry.name)
                                .bind(&row.section)
                                .execute(&mut **tx)
                                .await?;
                        }
                    }
                    sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role) VALUES($1,$2,$3,$4,$5) ON CONFLICT(course_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role")
                        .bind(Uuid::now_v7())
                        .bind(parent)
                        .bind(&entry.issuer)
                        .bind(&entry.subject_id)
                        .bind(&row.role)
                        .execute(&mut **tx)
                        .await?;
                    if let Some(section) = &row.section {
                        let section_id: Uuid = sqlx::query_scalar(
                            "INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3) ON CONFLICT(course_id,name) DO UPDATE SET name=EXCLUDED.name RETURNING id",
                        )
                        .bind(Uuid::now_v7())
                        .bind(parent)
                        .bind(section)
                        .fetch_one(&mut **tx)
                        .await?;
                        match row.role.as_str() {
                            "assistant" => {
                                sqlx::query("INSERT INTO experiment.section_assistants(section_id,issuer,subject_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                                    .bind(section_id)
                                    .bind(&entry.issuer)
                                    .bind(&entry.subject_id)
                                    .execute(&mut **tx)
                                    .await?;
                            }
                            "teacher" => {}
                            _ => {
                                sqlx::query("INSERT INTO experiment.section_members(section_id,issuer,subject_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                                    .bind(section_id)
                                    .bind(&entry.issuer)
                                    .bind(&entry.subject_id)
                                    .execute(&mut **tx)
                                    .await?;
                            }
                        }
                        section_names.insert(section.clone());
                    }
                    imported += 1;
                } else {
                    sqlx::query("INSERT INTO experiment.pending_members(id,course_id,student_number,name,role,section) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(course_id,student_number) DO UPDATE SET name=EXCLUDED.name,role=EXCLUDED.role,section=EXCLUDED.section")
                        .bind(Uuid::now_v7())
                        .bind(parent)
                        .bind(&row.student_number)
                        .bind(&row.name)
                        .bind(&row.role)
                        .bind(&row.section)
                        .execute(&mut **tx)
                        .await?;
                    pending += 1;
                }
            }
            Ok(immediate(
                parent,
                None,
                json!(RosterImportResult {
                    imported,
                    pending,
                    sections: u32::try_from(section_names.len()).unwrap_or(u32::MAX),
                }),
            ))
        }
        "experimentSetInvite" => {
            let b: SetInvite = parse(b)?;
            let current: Option<String> = sqlx::query_scalar(
                "SELECT invite_code_sha256 FROM experiment.courses WHERE id=$1 FOR UPDATE",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            let generate = b.enabled && (b.reset || current.is_none());
            let (plain, hash) = if generate {
                let code = new_invite_code();
                (
                    Some(code.clone()),
                    Some(persistence::Sha256Digest::of_bytes(code.as_bytes()).to_string()),
                )
            } else {
                (None, current)
            };
            sqlx::query("UPDATE experiment.courses SET invite_enabled=$2,invite_code_sha256=$3 WHERE id=$1")
                .bind(parent)
                .bind(b.enabled)
                .bind(&hash)
                .execute(&mut **tx)
                .await?;
            Ok(immediate(
                parent,
                None,
                json!(InviteState {
                    enabled: b.enabled,
                    has_code: hash.is_some(),
                    code: plain,
                }),
            ))
        }
        "experimentCreateSection" => {
            let b: CreateSection = parse(b)?;
            validation::text(&b.name, 120)?;
            let created = sqlx::query("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3)")
                .bind(id)
                .bind(parent)
                .bind(b.name.trim())
                .execute(&mut **tx)
                .await;
            if let Err(error) = created {
                if error
                    .as_database_error()
                    .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
                {
                    return Err(Error::conflict("A section with this name already exists"));
                }
                return Err(error.into());
            }
            Ok(immediate(id, None, inserted(tx, "sections", id).await?))
        }
        "experimentReleaseGrades" => {
            let at: time::OffsetDateTime = sqlx::query_scalar(
                "UPDATE experiment.labs SET grades_released_at=COALESCE(grades_released_at,date_trunc('milliseconds',clock_timestamp())) WHERE id=$1 RETURNING grades_released_at",
            )
            .bind(parent)
            .fetch_one(&mut **tx)
            .await?;
            Ok(immediate(
                parent,
                None,
                json!(GradeRelease {
                    experiment_id: parent,
                    released_at: contracts::UtcTimestamp::from_utc(at)
                        .map_err(|_| crate::downstream())?,
                }),
            ))
        }
        "experimentSetRubricScores" => {
            let b: SetRubricScores = parse(b)?;
            if b.items.is_empty() || b.items.len() > 100 {
                return Err(Error::invalid("Set 1 to 100 rubric items"));
            }
            let mut unique = std::collections::BTreeSet::new();
            for item in &b.items {
                if !unique.insert(item.rubric_item_id.as_str()) {
                    return Err(Error::invalid("Duplicate rubric item"));
                }
                if item.comment.as_ref().is_some_and(|value| value.len() > 4000) {
                    return Err(Error::invalid("Rubric comment is too long"));
                }
            }
            let row = sqlx::query(
                "SELECT e.status,r.rubric,a.project_id FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=e.target_release_id WHERE e.id=$1 FOR UPDATE OF e",
            )
            .bind(b.attempt_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
            if row.try_get::<String, _>("status")? != "valid" {
                return Err(Error::conflict("Only a valid attempt can be scored manually"));
            }
            let rubric: Vec<RubricItem> = row
                .try_get::<Option<Value>, _>("rubric")?
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            if rubric.is_empty() {
                return Err(Error::invalid("This release has no rubric items"));
            }
            let mut manual = rust_decimal::Decimal::ZERO;
            for item in &b.items {
                let definition = rubric
                    .iter()
                    .find(|definition| definition.id == item.rubric_item_id)
                    .ok_or_else(|| Error::invalid("Unknown rubric item"))?;
                let score = validation::decimal(&item.score)?;
                if score > validation::decimal(&definition.max)? {
                    return Err(Error::invalid("Rubric score exceeds its maximum"));
                }
                sqlx::query("INSERT INTO experiment.rubric_scores(id,attempt_id,rubric_item_id,score,comment,grader,grader_issuer) VALUES($1,$2,$3,$4::numeric,$5,$6,$7) ON CONFLICT(attempt_id,rubric_item_id) DO UPDATE SET score=EXCLUDED.score,comment=EXCLUDED.comment,grader=EXCLUDED.grader,grader_issuer=EXCLUDED.grader_issuer,at=now()")
                    .bind(Uuid::now_v7())
                    .bind(b.attempt_id)
                    .bind(&item.rubric_item_id)
                    .bind(score.normalize().to_string())
                    .bind(&item.comment)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .execute(&mut **tx)
                    .await?;
                manual += score;
            }
            let rows = sqlx::query(
                "SELECT id,attempt_id,rubric_item_id,score::text AS score,comment,grader,grader_issuer,at FROM experiment.rubric_scores WHERE attempt_id=$1 ORDER BY rubric_item_id",
            )
            .bind(b.attempt_id)
            .fetch_all(&mut **tx)
            .await?;
            let mut items = Vec::new();
            for row in rows {
                let at: time::OffsetDateTime = row.try_get("at")?;
                items.push(RubricScore {
                    id: row.try_get("id")?,
                    attempt_id: row.try_get("attempt_id")?,
                    rubric_item_id: row.try_get("rubric_item_id")?,
                    score: row.try_get("score")?,
                    comment: row.try_get("comment")?,
                    grader: row.try_get("grader")?,
                    grader_issuer: row.try_get("grader_issuer")?,
                    at: contracts::UtcTimestamp::from_utc(at).map_err(|_| crate::downstream())?,
                });
            }
            Ok(immediate(
                b.attempt_id,
                Some(row.try_get("project_id")?),
                json!(RubricScoreSet {
                    attempt_id: b.attempt_id,
                    items,
                    manual: manual.normalize().to_string(),
                }),
            ))
        }
        "experimentGrantExtension" => {
            let b: CreateExtension = parse(b)?;
            validation::text(&b.reason, 4000)?;
            let release: Uuid = match b.release_id {
                Some(release) => release,
                None => sqlx::query_scalar(
                    "SELECT id FROM experiment.releases WHERE lab_id=$1 ORDER BY version DESC,id DESC LIMIT 1",
                )
                .bind(parent)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(Error::not_found)?,
            };
            let lab_id: Uuid = sqlx::query_scalar("SELECT lab_id FROM experiment.releases WHERE id=$1")
                .bind(release)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(Error::not_found)?;
            if lab_id != parent {
                return Err(Error::not_found());
            }
            let (issuer, subject, group) = match (&b.subject_id, b.group_id) {
                (Some(subject), None) => {
                    let issuer = b
                        .issuer
                        .clone()
                        .ok_or_else(|| Error::invalid("issuer is required for a personal extension"))?;
                    let enrolled: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM experiment.course_memberships m JOIN experiment.labs l ON l.id=$3 WHERE m.course_id=l.course_id AND m.issuer=$1 AND m.subject_id=$2 AND m.role='student')",
                    )
                    .bind(&issuer)
                    .bind(subject)
                    .bind(parent)
                    .fetch_one(&mut **tx)
                    .await?;
                    if !enrolled {
                        return Err(Error::invalid("Extension subject is not a course student"));
                    }
                    (issuer, Some(subject.clone()), None)
                }
                (None, Some(group)) => {
                    lab(tx, a, parent, true, true).await?;
                    let valid: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM experiment.groups g JOIN experiment.labs l ON l.course_id=g.course_id WHERE g.id=$1 AND l.id=$2)",
                    )
                    .bind(group)
                    .bind(parent)
                    .fetch_one(&mut **tx)
                    .await?;
                    if !valid {
                        return Err(Error::not_found());
                    }
                    (String::new(), None, Some(group))
                }
                _ => {
                    return Err(Error::invalid(
                        "Exactly one of subjectId or groupId is required",
                    ))
                }
            };
            let extension: Uuid = if let Some(subject) = &subject {
                sqlx::query_scalar("INSERT INTO experiment.extensions(id,release_id,issuer,subject_id,due_at,reason,granted_by,granted_by_issuer) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(release_id,issuer,subject_id) WHERE subject_id IS NOT NULL DO UPDATE SET due_at=EXCLUDED.due_at,reason=EXCLUDED.reason,granted_by=EXCLUDED.granted_by,granted_by_issuer=EXCLUDED.granted_by_issuer RETURNING id")
                    .bind(Uuid::now_v7())
                    .bind(release)
                    .bind(&issuer)
                    .bind(subject)
                    .bind(b.due_at.get())
                    .bind(&b.reason)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .fetch_one(&mut **tx)
                    .await?
            } else {
                sqlx::query_scalar("INSERT INTO experiment.extensions(id,release_id,issuer,group_id,due_at,reason,granted_by,granted_by_issuer) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(release_id,group_id) WHERE group_id IS NOT NULL DO UPDATE SET due_at=EXCLUDED.due_at,reason=EXCLUDED.reason,granted_by=EXCLUDED.granted_by,granted_by_issuer=EXCLUDED.granted_by_issuer RETURNING id")
                    .bind(Uuid::now_v7())
                    .bind(release)
                    .bind(&issuer)
                    .bind(group)
                    .bind(b.due_at.get())
                    .bind(&b.reason)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .fetch_one(&mut **tx)
                    .await?
            };
            Ok(immediate(extension, None, inserted(tx, "extensions", extension).await?))
        }
        "experimentResetAssignment" => {
            let b: ResetAssignment = parse(b)?;
            if !b.confirm {
                return Err(Error::unprocessable(
                    "invalid_argument",
                    "Reset requires confirm=true",
                ));
            }
            let row = assignment(tx, a, parent, false).await?;
            if row.try_get::<bool, _>("preview")? {
                return Err(Error::conflict("Preview environments cannot be reset"));
            }
            let target = b.release_id.unwrap_or(row.try_get("release_id")?);
            let lab_id: Uuid = sqlx::query_scalar("SELECT lab_id FROM experiment.releases WHERE id=$1")
                .bind(target)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(Error::not_found)?;
            if lab_id != row.try_get::<Uuid, _>("lab_id")? {
                return Err(Error::not_found());
            }
            let snapshot: Value =
                sqlx::query_scalar("SELECT snapshot FROM experiment.releases WHERE id=$1")
                    .bind(target)
                    .fetch_one(&mut **tx)
                    .await?;
            let release: PublishRelease = parse(&snapshot)?;
            let parameters = row
                .try_get::<Value, _>("request")?
                .get("workspaceRequest")
                .and_then(|request| request.get("parameters"))
                .cloned()
                .map(|value| serde_json::from_value(value).unwrap_or_default())
                .unwrap_or_default();
            let project: Uuid = row.try_get("project_id")?;
            let billing: Uuid = row
                .try_get::<Option<Uuid>, _>("billing_project_id")?
                .ok_or_else(|| Error::conflict("Assignment has no billing binding"))?;
            let workspace = contracts::workspace::CreateWorkspace {
                project_id: project,
                cluster_id: row.try_get("cluster_id")?,
                name: format!("Assignment {parent}"),
                template_version_id: Some(release.template_version_id),
                parameters,
                ssh_endpoints: Vec::new(),
            };
            let payload = json!({
                "workspaceRequest": workspace,
                "workspaceId": null,
                "oldWorkspaceId": row.try_get::<Option<Uuid>, _>("workspace_id")?,
                "deleteOperationId": null,
                "billingProjectId": billing,
                "preview": false,
            });
            sqlx::query("UPDATE experiment.assignments SET status='creating',workspace_id=NULL WHERE id=$1")
                .bind(parent)
                .execute(&mut **tx)
                .await?;
            Ok(command(parent, project, "reset", payload))
        }
        "experimentForceUpgrade" => {
            let b: ForceUpgrade = parse(b)?;
            let now: time::OffsetDateTime =
                sqlx::query_scalar("SELECT date_trunc('milliseconds',clock_timestamp())")
                    .fetch_one(&mut **tx)
                    .await?;
            if !upgrade_horizon(now, b.execute_at.get()) {
                return Err(Error::unprocessable(
                    "invalid_argument",
                    "executeAt must be at least 24 hours after now",
                ));
            }
            let target = sqlx::query(
                "SELECT r.version,r.snapshot,l.title FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id WHERE r.id=$1 AND l.course_id=$2",
            )
            .bind(b.release_id)
            .bind(parent)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
            let release: PublishRelease = parse(&target.try_get::<Value, _>("snapshot")?)?;
            let title: String = target.try_get("title")?;
            let assignments = sqlx::query(
                "SELECT a.id,a.project_id,a.workspace_id,a.cluster_id,a.request,a.billing_project_id,a.subject_issuer,a.subject_id,a.group_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id JOIN experiment.labs l ON l.id=r.lab_id WHERE l.course_id=$1 AND NOT a.preview AND a.release_id<>$2",
            )
            .bind(parent)
            .bind(b.release_id)
            .fetch_all(&mut **tx)
            .await?;
            let mut scheduled = 0_u32;
            for assignment in assignments {
                let assignment_id: Uuid = assignment.try_get("id")?;
                let project: Uuid = assignment.try_get("project_id")?;
                let billing: Uuid = assignment
                    .try_get::<Option<Uuid>, _>("billing_project_id")?
                    .ok_or_else(|| Error::conflict("Assignment has no billing binding"))?;
                let parameters = assignment
                    .try_get::<Value, _>("request")?
                    .get("workspaceRequest")
                    .and_then(|request| request.get("parameters"))
                    .cloned()
                    .map(|value| serde_json::from_value(value).unwrap_or_default())
                    .unwrap_or_default();
                let workspace = contracts::workspace::CreateWorkspace {
                    project_id: project,
                    cluster_id: assignment.try_get("cluster_id")?,
                    name: format!("Assignment {assignment_id}"),
                    template_version_id: Some(release.template_version_id),
                    parameters,
                    ssh_endpoints: Vec::new(),
                };
                let mut notify = Vec::new();
                let mut recipients: Vec<(String, String)> = Vec::new();
                if let Some(group) = assignment.try_get::<Option<Uuid>, _>("group_id")? {
                    let members = sqlx::query(
                        "SELECT issuer,subject_id FROM experiment.group_members WHERE group_id=$1",
                    )
                    .bind(group)
                    .fetch_all(&mut **tx)
                    .await?;
                    for member in members {
                        recipients.push((
                            member.try_get("issuer")?,
                            member.try_get("subject_id")?,
                        ));
                    }
                } else if let (Some(issuer), Some(subject)) = (
                    assignment.try_get::<Option<String>, _>("subject_issuer")?,
                    assignment.try_get::<Option<String>, _>("subject_id")?,
                ) {
                    recipients.push((issuer, subject));
                }
                for (issuer, subject) in recipients {
                    notify.push(json!({
                        "issuer": issuer,
                        "subject": subject,
                        "kind": "experiment.force_upgrade",
                        "title": "实验环境将升级",
                        "body": format!("「{title}」将在 {} 切换到新版本，环境会被重建。", b.execute_at),
                        "link": null,
                        "dedupeKey": format!("experiment.force_upgrade:{assignment_id}"),
                        "email": false,
                    }));
                }
                let payload = json!({
                    "workspaceRequest": workspace,
                    "workspaceId": null,
                    "oldWorkspaceId": assignment.try_get::<Option<Uuid>, _>("workspace_id")?,
                    "deleteOperationId": null,
                    "billingProjectId": billing,
                    "preview": false,
                    "notify": notify,
                    "notified": false,
                });
                let op = Uuid::now_v7();
                sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id,sync_pending) VALUES($1,$2,$3,$4,$5,$6,'experimentForceUpgrade','accepted',$7,$8,false)")
                    .bind(op)
                    .bind(project)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .bind(&a.client_id)
                    .bind(assignment_id)
                    .bind(json!(a.scope()))
                    .bind(billing)
                    .execute(&mut **tx)
                    .await?;
                sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload,next_attempt_at) VALUES($1,'reset',$2,$3,$4)")
                    .bind(op)
                    .bind(assignment_id)
                    .bind(&payload)
                    .bind(b.execute_at.get())
                    .execute(&mut **tx)
                    .await?;
                scheduled += 1;
            }
            Ok(immediate(
                parent,
                None,
                json!(ForceUpgradeResult {
                    course_id: parent,
                    release_id: b.release_id,
                    execute_at: b.execute_at,
                    assignments: scheduled,
                }),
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
    origin: &'static str,
) -> Result<Applied, Error> {
    let row=sqlx::query("SELECT s.release_id,s.manifest,s.status,a.project_id,a.cluster_id,a.billing_project_id,a.id AS assignment_id,r.lab_id FROM experiment.submissions s JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=s.release_id WHERE s.id=$1 FOR SHARE OF s").bind(submission).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    if row.try_get::<String, _>("status")? != "frozen" {
        return Err(Error::conflict("Submission is not frozen"));
    }
    let source: Uuid = row.try_get("release_id")?;
    let target = target.unwrap_or(source);
    let target_row =
        sqlx::query("SELECT snapshot,eval_limit FROM experiment.releases WHERE id=$1 AND lab_id=$2")
            .bind(target)
            .bind(row.try_get::<Uuid, _>("lab_id")?)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
    let release: PublishRelease = parse(&target_row.try_get::<Value, _>("snapshot")?)?;
    let eval_limit: i32 = target_row.try_get("eval_limit")?;
    if origin != "staff" {
        let used: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id WHERE s.assignment_id=$1 AND e.origin IN ('automatic','student')",
        )
        .bind(row.try_get::<Uuid, _>("assignment_id")?)
        .fetch_one(&mut **tx)
        .await?;
        if !evaluation_admitted(i64::from(eval_limit), used, false) {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "eval_limit_reached",
                "This experiment's evaluation limit is reached",
            ));
        }
    }
    let project: Uuid = row.try_get("project_id")?;
    let request = crate::worker::task_request(
        id,
        project,
        row.try_get("cluster_id")?,
        &row.try_get("manifest")?,
        &release,
    )?;
    sqlx::query("INSERT INTO experiment.evaluation_attempts(id,submission_id,source_release_id,target_release_id,status,origin) VALUES($1,$2,$3,$4,'accepted',$5)").bind(id).bind(submission).bind(source).bind(target).bind(origin).execute(&mut **tx).await?;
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
            let accepted = create_attempt(&mut tx, submission, None, attempt, "automatic").await?;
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
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RosterPayload {
    csv: String,
    #[serde(default)]
    directory: Vec<RosterDirectoryEntry>,
}
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RosterDirectoryEntry {
    username: String,
    issuer: String,
    subject_id: String,
    #[serde(default)]
    name: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RosterRow {
    pub student_number: String,
    pub name: String,
    pub section: Option<String>,
    pub role: String,
}
/// Parse `studentNumber,name,section,role` rows. A header row is optional and both
/// the English role names and 学生/助教/教师 are accepted.
pub fn roster_rows(csv: &str) -> Result<Vec<RosterRow>, Error> {
    let invalid =
        |detail: &str| Error::new(http::StatusCode::BAD_REQUEST, "csv_invalid", detail);
    if csv.len() > 512 * 1024 {
        return Err(invalid("Roster CSV exceeds 512 KiB"));
    }
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut header = true;
    for line in csv.lines() {
        let fields = split_csv(line).ok_or_else(|| invalid("Unbalanced quotes in roster CSV"))?;
        if fields.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        if header {
            header = false;
            let head = fields[0].trim().to_lowercase();
            if ["studentnumber", "student_number", "student number", "学号"]
                .contains(&head.as_str())
            {
                continue;
            }
        }
        if fields.len() < 3 || fields.len() > 4 {
            return Err(invalid(
                "Each roster row needs studentNumber,name,section[,role]",
            ));
        }
        let student_number = fields[0].trim();
        if student_number.is_empty()
            || student_number.len() > 64
            || student_number.contains('\0')
        {
            return Err(invalid("Invalid student number"));
        }
        let name = fields[1].trim();
        if name.len() > 200 || name.contains('\0') {
            return Err(invalid("Invalid student name"));
        }
        let section = fields[2].trim();
        let section = if section.is_empty() {
            None
        } else {
            Some(section.to_owned())
        };
        if section.as_ref().is_some_and(|value| value.len() > 120) {
            return Err(invalid("Section name is too long"));
        }
        let role = match fields.get(3).map(|value| value.trim()).unwrap_or("student") {
            "" | "student" | "学生" => "student",
            "assistant" | "助教" => "assistant",
            "teacher" | "教师" => "teacher",
            _ => return Err(invalid("Role must be student, assistant or teacher")),
        };
        if !seen.insert(student_number.to_owned()) {
            return Err(invalid("Duplicate student number"));
        }
        rows.push(RosterRow {
            student_number: student_number.to_owned(),
            name: name.to_owned(),
            section,
            role: role.to_owned(),
        });
        if rows.len() > 2000 {
            return Err(invalid("Roster exceeds 2000 students"));
        }
    }
    if rows.is_empty() {
        return Err(invalid("Roster CSV has no student rows"));
    }
    Ok(rows)
}
fn split_csv(line: &str) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            ch => field.push(ch),
        }
    }
    if quoted {
        return None;
    }
    fields.push(field);
    Some(fields)
}
fn new_invite_code() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple())
}
/// A deterministic label inside the platform's DNS rules: at most 63 lowercase
/// characters, no leading or trailing dash.
fn dns_label(course: &str, key: &str) -> String {
    let base: String = course
        .chars()
        .flat_map(char::to_lowercase)
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let base = base.trim_matches('-');
    let mut label = format!("c-{}", &base[..base.len().min(30)]);
    label = label.trim_end_matches('-').to_owned();
    // The key is "<issuer>:<subject>" (or a group id). Its issuer is the same
    // for every user of a realm, so the suffix has to hash the whole key or
    // every student's project collides on one label. FNV-1a keeps it stable
    // without a new dependency.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let label = format!("{label}-{hash:016x}");
    label[..label.len().min(63)].trim_end_matches('-').to_owned()
}
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}
impl Store {
    /// Pre-flight check used before a dispatch reads another service's directory.
    pub async fn course_staff(&self, actor: &Actor, course: Uuid) -> Result<(), Error> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM experiment.courses c WHERE c.id=$1 AND c.archived_at IS NULL AND ($4 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$2 AND m.subject_id=$3 AND m.role IN ('teacher','assistant'))))",
        )
        .bind(course)
        .bind(&actor.issuer)
        .bind(&actor.subject)
        .bind(actor.admin)
        .fetch_one(&self.pool)
        .await?;
        if allowed {
            Ok(())
        } else {
            Err(Error::forbidden())
        }
    }
    /// Resolve the hidden project a course assignment runs in. Supervisor creates
    /// it on first use; the body is deterministic for the same subject or group so
    /// a retry cannot create a second project.
    pub async fn student_project_request(
        &self,
        actor: &Actor,
        release: Uuid,
        subject: Option<&Subject>,
        group: Option<Uuid>,
    ) -> Result<Value, Error> {
        let row = sqlx::query(
            "SELECT l.course_id,c.organization_id,c.billing_project_id,c.name AS course_name FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id JOIN experiment.courses c ON c.id=l.course_id WHERE r.id=$1 AND c.archived_at IS NULL",
        )
        .bind(release)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(Error::not_found)?;
        let course: Uuid = row.try_get("course_id")?;
        let staff: bool = actor.admin
            || sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role IN ('teacher','assistant'))",
            )
            .bind(course)
            .bind(&actor.issuer)
            .bind(&actor.subject)
            .fetch_one(&self.pool)
            .await?;
        let mut members: Vec<Value> = Vec::new();
        let mut keys = std::collections::BTreeSet::new();
        let teachers = sqlx::query(
            "SELECT issuer,subject_id FROM experiment.course_memberships WHERE course_id=$1 AND role='teacher' ORDER BY created_at,id",
        )
        .bind(course)
        .fetch_all(&self.pool)
        .await?;
        for (index, teacher) in teachers.iter().enumerate() {
            let issuer: String = teacher.try_get("issuer")?;
            let id: String = teacher.try_get("subject_id")?;
            if keys.insert((issuer.clone(), id.clone())) {
                members.push(json!({"issuer":issuer,"subjectId":id,"role":if index==0{"owner"}else{"editor"}}));
            }
        }
        let assistants = sqlx::query(
            "SELECT issuer,subject_id FROM experiment.course_memberships WHERE course_id=$1 AND role='assistant'",
        )
        .bind(course)
        .fetch_all(&self.pool)
        .await?;
        for assistant in assistants {
            let issuer: String = assistant.try_get("issuer")?;
            let id: String = assistant.try_get("subject_id")?;
            if keys.insert((issuer.clone(), id.clone())) {
                members.push(json!({"issuer":issuer,"subjectId":id,"role":"editor"}));
            }
        }
        let (key, name) = if let Some(group) = group {
            let valid: bool = actor.admin
                || sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM experiment.groups g WHERE g.id=$1 AND g.course_id=$2 AND (EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=g.id AND gm.issuer=$3 AND gm.subject_id=$4) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=g.course_id AND m.issuer=$3 AND m.subject_id=$4 AND m.role IN ('teacher','assistant'))))",
                )
                .bind(group)
                .bind(course)
                .bind(&actor.issuer)
                .bind(&actor.subject)
                .fetch_one(&self.pool)
                .await?;
            if !valid {
                return Err(Error::not_found());
            }
            let group_members = sqlx::query(
                "SELECT issuer,subject_id FROM experiment.group_members WHERE group_id=$1 ORDER BY issuer,subject_id",
            )
            .bind(group)
            .fetch_all(&self.pool)
            .await?;
            for member in group_members {
                let issuer: String = member.try_get("issuer")?;
                let id: String = member.try_get("subject_id")?;
                if keys.insert((issuer.clone(), id.clone())) {
                    members.push(json!({"issuer":issuer,"subjectId":id,"role":"editor"}));
                }
            }
            (group.to_string(), format!("Group {group}"))
        } else {
            let subject = subject.ok_or_else(|| Error::invalid("subjectId is required"))?;
            let own = subject.issuer == actor.issuer && subject.subject_id == actor.subject;
            let enrolled: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role='student')",
            )
            .bind(course)
            .bind(&subject.issuer)
            .bind(&subject.subject_id)
            .fetch_one(&self.pool)
            .await?;
            if (!own && !staff) || !enrolled {
                return Err(Error::not_found());
            }
            if keys.insert((subject.issuer.clone(), subject.subject_id.clone())) {
                members.push(
                    json!({"issuer":subject.issuer,"subjectId":subject.subject_id,"role":"editor"}),
                );
            }
            (
                format!("{}:{}", subject.issuer, subject.subject_id),
                format!("{} {}", subject.issuer, subject.subject_id),
            )
        };
        let course_name: String = row.try_get("course_name")?;
        Ok(json!({
            "courseId": course,
            "organizationId": row.try_get::<Option<Uuid>, _>("organization_id")?,
            "billingProjectId": row.try_get::<Uuid, _>("billing_project_id")?,
            "name": format!("{course_name} - {name}"),
            "dnsLabel": dns_label(&course_name, &key),
            "members": members,
        }))
    }
    /// UTF-8 (with BOM) gradebook for one experiment of a course: the roster with
    /// each experiment's automatic score, the experiment's rubric items, the total,
    /// lateness and any extension. Every formula here is staff-visible only.
    pub async fn gradebook_csv(&self, actor: &Actor, experiment: Uuid) -> Result<String, Error> {
        let lab = sqlx::query("SELECT course_id FROM experiment.labs WHERE id=$1")
            .bind(experiment)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        let course: Uuid = lab
            .try_get::<Option<Uuid>, _>("course_id")?
            .ok_or_else(|| Error::conflict("The gradebook export requires a course experiment"))?;
        let staff: bool = actor.admin
            || sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 AND role IN ('teacher','assistant'))")
                .bind(course)
                .bind(&actor.issuer)
                .bind(&actor.subject)
                .fetch_one(&self.pool)
                .await?;
        if !staff {
            return Err(Error::forbidden());
        }
        let labs = sqlx::query(
            "SELECT id,title FROM experiment.labs WHERE course_id=$1 ORDER BY created_at,id",
        )
        .bind(course)
        .fetch_all(&self.pool)
        .await?;
        let titles = labs
            .iter()
            .map(|row| Ok((row.try_get::<Uuid, _>("id")?, row.try_get::<String, _>("title")?)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        let rubric: Vec<RubricItem> = sqlx::query_scalar::<_, Option<Value>>(
            "SELECT rubric FROM experiment.releases WHERE lab_id=$1 ORDER BY version DESC,id DESC LIMIT 1",
        )
        .bind(experiment)
        .fetch_optional(&self.pool)
        .await?
        .flatten()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
        let rows = sqlx::query(
            "SELECT m.issuer,m.subject_id,COALESCE(ro.student_number,'') AS student_number,COALESCE(ro.name,'') AS student_name,COALESCE(ro.section,'') AS section,(SELECT COALESCE(jsonb_agg(jsonb_build_object('labId',l.id,'earned',(SELECT g.score->>'earned' FROM experiment.latest_grades g JOIN experiment.assignments a2 ON a2.id=g.assignment_id WHERE a2.subject_issuer=m.issuer AND a2.subject_id=m.subject_id AND NOT a2.preview AND a2.release_id IN (SELECT id FROM experiment.releases WHERE lab_id=l.id) ORDER BY a2.created_at DESC,a2.id DESC LIMIT 1),'manual',(SELECT COALESCE(sum(rs.score),0)::text FROM experiment.rubric_scores rs WHERE rs.attempt_id=(SELECT g2.attempt_id FROM experiment.latest_grades g2 JOIN experiment.assignments a3 ON a3.id=g2.assignment_id WHERE a3.subject_issuer=m.issuer AND a3.subject_id=m.subject_id AND NOT a3.preview AND a3.release_id IN (SELECT id FROM experiment.releases WHERE lab_id=l.id) ORDER BY a3.created_at DESC,a3.id DESC LIMIT 1)),'late',(SELECT s.late FROM experiment.submissions s JOIN experiment.assignments a4 ON a4.id=s.assignment_id WHERE a4.subject_issuer=m.issuer AND a4.subject_id=m.subject_id AND NOT a4.preview AND a4.release_id IN (SELECT id FROM experiment.releases WHERE lab_id=l.id) ORDER BY s.created_at DESC,s.id DESC LIMIT 1),'dueAt',(SELECT x.due_at FROM experiment.extensions x WHERE x.release_id=(SELECT id FROM experiment.releases WHERE lab_id=l.id ORDER BY version DESC,id DESC LIMIT 1) AND x.issuer=m.issuer AND x.subject_id=m.subject_id ORDER BY x.due_at DESC LIMIT 1)) ORDER BY l.created_at,l.id),'[]'::jsonb) FROM experiment.labs l WHERE l.course_id=$1) AS experiments FROM experiment.course_memberships m LEFT JOIN experiment.roster ro ON ro.course_id=m.course_id AND ro.issuer=m.issuer AND ro.subject_id=m.subject_id WHERE m.course_id=$1 AND m.role='student' ORDER BY COALESCE(ro.student_number,''),m.subject_id",
        )
        .bind(course)
        .fetch_all(&self.pool)
        .await?;
        let scores = sqlx::query(
            "SELECT DISTINCT ON (m.issuer,m.subject_id,rs.rubric_item_id) m.issuer,m.subject_id,rs.rubric_item_id,rs.score::text AS score FROM experiment.course_memberships m JOIN experiment.assignments a ON a.subject_issuer=m.issuer AND a.subject_id=m.subject_id AND NOT a.preview JOIN experiment.latest_grades g ON g.assignment_id=a.id JOIN experiment.rubric_scores rs ON rs.attempt_id=g.attempt_id WHERE m.course_id=$1 AND m.role='student' AND a.release_id IN (SELECT id FROM experiment.releases WHERE lab_id=$2) ORDER BY m.issuer,m.subject_id,rs.rubric_item_id,a.created_at DESC,a.id DESC",
        )
        .bind(course)
        .bind(experiment)
        .fetch_all(&self.pool)
        .await?;
        let mut manual = std::collections::BTreeMap::new();
        for row in scores {
            manual.insert(
                (
                    row.try_get::<String, _>("issuer")?,
                    row.try_get::<String, _>("subject_id")?,
                    row.try_get::<String, _>("rubric_item_id")?,
                ),
                row.try_get::<String, _>("score")?,
            );
        }
        let mut csv = String::from('\u{feff}');
        let mut header = vec!["学号".to_owned(), "姓名".to_owned(), "班级".to_owned()];
        for (_, title) in &titles {
            header.push(format!("自动分:{title}"));
        }
        for item in &rubric {
            header.push(format!("评分项:{}", item.label));
        }
        header.extend(["总分".to_owned(), "迟交".to_owned(), "延期".to_owned()]);
        csv.push_str(
            &header
                .iter()
                .map(|field| csv_field(field))
                .collect::<Vec<_>>()
                .join(","),
        );
        csv.push_str("\r\n");
        for row in rows {
            let issuer: String = row.try_get("issuer")?;
            let subject: String = row.try_get("subject_id")?;
            let experiments: Vec<Value> = row.try_get("experiments")?;
            let mut fields = vec![
                row.try_get::<String, _>("student_number")?,
                row.try_get::<String, _>("student_name")?,
                row.try_get::<String, _>("section")?,
            ];
            let mut requested_earned = None;
            let mut requested_manual = rust_decimal::Decimal::ZERO;
            let mut requested_late = false;
            let mut requested_due = String::new();
            for (lab, _) in &titles {
                let entry = experiments
                    .iter()
                    .find(|entry| entry["labId"].as_str() == Some(&lab.to_string()));
                if lab == &experiment {
                    requested_earned =
                        entry.and_then(|entry| entry["earned"].as_str()).map(str::to_owned);
                    requested_manual = entry
                        .and_then(|entry| entry["manual"].as_str())
                        .and_then(|value| rust_decimal::Decimal::from_str_exact(value).ok())
                        .unwrap_or(rust_decimal::Decimal::ZERO);
                    requested_late = entry.and_then(|entry| entry["late"].as_bool()).unwrap_or(false);
                    requested_due = entry
                        .and_then(|entry| entry["dueAt"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_default();
                }
                fields.push(
                    entry
                        .and_then(|entry| entry["earned"].as_str())
                        .unwrap_or("")
                        .to_owned(),
                );
            }
            for item in &rubric {
                fields.push(
                    manual
                        .get(&(issuer.clone(), subject.clone(), item.id.clone()))
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            let total = requested_earned
                .as_deref()
                .and_then(|value| rust_decimal::Decimal::from_str_exact(value).ok());
            fields.push(match (total, requested_manual) {
                (Some(earned), manual) => (earned + manual).normalize().to_string(),
                (None, manual) if manual > rust_decimal::Decimal::ZERO => {
                    manual.normalize().to_string()
                }
                _ => String::new(),
            });
            fields.push(if requested_late {
                "true".to_owned()
            } else {
                "false".to_owned()
            });
            fields.push(requested_due);
            csv.push_str(
                &fields
                    .iter()
                    .map(|field| csv_field(field))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            csv.push_str("\r\n");
        }
        Ok(csv)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> time::OffsetDateTime {
        value.parse::<contracts::UtcTimestamp>().unwrap().get()
    }

    #[test]
    fn after_release_hides_scores_until_the_teacher_releases_them() {
        // Students: hidden before release, visible after, visible when immediate.
        assert!(!score_visible("after_release", false, false));
        assert!(score_visible("after_release", true, false));
        assert!(score_visible("immediate", false, false));
        // Course staff always see the score.
        assert!(score_visible("after_release", false, true));
    }

    #[test]
    fn eval_limit_counts_student_attempts_and_never_staff_regrades() {
        assert!(evaluation_admitted(0, 1000, false), "0 means unlimited");
        assert!(evaluation_admitted(2, 1, false));
        assert!(!evaluation_admitted(2, 2, false));
        assert!(!evaluation_admitted(1, 1, false));
        assert!(evaluation_admitted(1, 1000, true), "staff regrades are free");
    }

    #[test]
    fn force_upgrade_needs_a_full_day_of_notice() {
        let now = at("2026-01-01T00:00:00.000Z");
        assert!(upgrade_horizon(now, at("2026-01-02T00:00:00.000Z")));
        assert!(!upgrade_horizon(now, at("2026-01-01T23:59:59.999Z")));
    }

    #[test]
    fn roster_csv_accepts_a_header_quotes_and_both_role_spellings() {
        let rows = roster_rows(
            "学号,姓名,班级,角色\n2024001,张三,1班,学生\n2024002,\"李,四\",2班,助教\n2024003,王五,,\n",
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].role, "student");
        assert_eq!(rows[0].section.as_deref(), Some("1班"));
        assert_eq!(rows[1].name, "李,四");
        assert_eq!(rows[1].role, "assistant");
        assert_eq!(rows[2].section, None);
        assert_eq!(rows[2].role, "student");
        assert!(roster_rows("2024001,a,1班\n2024001,b,1班\n").is_err());
        assert!(roster_rows("2024001,a,1班,校长\n").is_err());
        assert!(roster_rows("2024001,a\n").is_err());
    }

    #[test]
    fn project_dns_labels_are_deterministic_and_platform_safe() {
        let label = dns_label("Algorithms & Data  Structures", "issuer:abc-123");
        assert_eq!(
            label,
            dns_label("Algorithms & Data  Structures", "issuer:abc-123")
        );
        assert_ne!(
            dns_label("Algorithms & Data  Structures", "issuer:subject-a"),
            dns_label("Algorithms & Data  Structures", "issuer:subject-b"),
            "students of one issuer must not share a project label"
        );
        assert!(label.len() <= 63);
        assert!(label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
        assert!(!label.starts_with('-') && !label.ends_with('-'));
    }
}
