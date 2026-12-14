use crate::{Error, enrollment, lifecycle, validation};
use contracts::{
    experiment::{
        AdjustGrade, AssignmentMode, CopyCourse, CourseRole, CreateAppeal, CreateAssignment,
        CreateCourse, CreateEvaluation, CreateExperiment, CreateExtension, CreateGroup,
        CreateSection, CreateSubmission, EvaluationResult, ForceUpgrade, ForceUpgradeResult,
        GradeRelease, GraderTemplate, InviteState, PreviewExperiment, PublishRelease, Regrade, ResetAssignment,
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
mod auth;
mod course_mutations;
mod grading_mutations;
mod mutations;
mod roster;
use auth::*;
use grading_mutations::create_attempt;
use mutations::*;
use roster::*;
pub use roster::{RosterRow, roster_rows};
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
const LAB_VISIBLE: &str = "($1 OR (l.course_id IS NULL AND l.project_id=ANY($4)) OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=l.course_id AND m.issuer=$2 AND m.subject_id=$3))";
const ASSIGNMENT_VISIBLE: &str = "($1 OR (l.course_id IS NULL AND a.project_id=ANY($4))
    OR experiment.teaches(l.course_id,$2,$3,a.subject_issuer,a.subject_id,a.group_id,a.preview)
    OR (NOT a.preview AND a.project_id=ANY($4)
        AND experiment.owns_submission(l.course_id,$2,$3,a.subject_issuer,a.subject_id,a.group_id)))";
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
                "experiment.courses c LEFT JOIN experiment.course_memberships viewer
                    ON viewer.course_id=c.id AND viewer.issuer=$2 AND viewer.subject_id=$3",
                "(to_jsonb(c)-'invite_code_sha256')||jsonb_build_object('viewerRole',viewer.role)",
                "c.id",
                "c.created_at",
                "NULL::uuid",
                "($1 OR viewer.id IS NOT NULL)",
            ),
            "members" => (
                "experiment.course_memberships t LEFT JOIN experiment.roster ro USING(course_id,issuer,subject_id)
                 JOIN experiment.courses c ON c.id=t.course_id",
                enrollment::MEMBER_BODY,
                "t.id",
                "t.created_at",
                "c.id",
                "($1 OR (t.issuer=$2 AND t.subject_id=$3) OR experiment.teaches(c.id,$2,$3,t.issuer,t.subject_id,NULL,false))",
            ),
            "groups" => (
                "experiment.groups t JOIN experiment.courses c ON c.id=t.course_id",
                "to_jsonb(t)||jsonb_build_object('members',(SELECT COALESCE(jsonb_agg(jsonb_build_object('issuer',gm.issuer,'subjectId',gm.subject_id)),'[]') FROM experiment.group_members gm WHERE gm.group_id=t.id))",
                "t.id",
                "t.created_at",
                "c.id",
                "($1 OR experiment.teaches(c.id,$2,$3,NULL,NULL,t.id,false)
                    OR experiment.owns_submission(c.id,$2,$3,NULL,NULL,t.id))",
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
                "(to_jsonb(t)-'lab_id'-'routing_approved')||jsonb_build_object('experimentId',t.lab_id)",
                "t.id",
                "t.created_at",
                "l.id",
                LAB_VISIBLE,
            ),
            "assignments" => (
                lifecycle::FROM,
                "(to_jsonb(a)-'request'-'subject_id'-'subject_issuer') || COALESCE((SELECT jsonb_build_object('diagnostic_code',p.diagnostic_code) FROM workspace.classroom_progress p WHERE p.workspace_id=w.workspace_id AND p.project_id=w.project_id),'{}'::jsonb)",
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
                "experiment.evaluation_attempts t JOIN experiment.submissions s ON s.id=t.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=t.source_release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "(to_jsonb(t)-'published_at')||jsonb_build_object('experimentId',l.id)",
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
                "experiment.latest_grades t JOIN experiment.assignments a ON a.id=t.assignment_id
                 LEFT JOIN experiment.evaluation_attempts e ON e.id=t.attempt_id
                 JOIN experiment.releases r ON r.id=COALESCE(e.source_release_id,a.release_id)
                 JOIN experiment.labs l ON l.id=r.lab_id
                 LEFT JOIN experiment.releases target ON target.id=e.target_release_id
                 CROSS JOIN LATERAL (SELECT sum(rs.score) AS manual FROM experiment.rubric_scores rs WHERE rs.attempt_id=t.attempt_id) m
                 CROSS JOIN LATERAL (SELECT sum((item->>'max')::numeric) AS maximum FROM jsonb_array_elements(NULLIF(target.rubric,'null'::jsonb)) item) rubric",
                "to_jsonb(t)||jsonb_build_object('manual',trim_scale(m.manual)::text)||
                 CASE WHEN t.score IS NOT NULL AND rubric.maximum IS NOT NULL THEN jsonb_build_object('score',jsonb_build_object(
                    'earned',trim_scale((t.score->>'earned')::numeric+COALESCE(m.manual,0))::text,
                    'max',trim_scale((t.score->>'max')::numeric+rubric.maximum)::text))
                 ELSE '{}'::jsonb END",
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
                "($1 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id
                  AND m.issuer=$2 AND m.subject_id=$3 AND (m.role='teacher' OR t.id=ANY(experiment.member_sections(c.id,$2,$3)))))",
            ),
            "extensions" => (
                "experiment.extensions t JOIN experiment.releases r ON r.id=t.release_id JOIN experiment.labs l ON l.id=r.lab_id",
                "to_jsonb(t)",
                "t.id",
                "t.created_at",
                "l.id",
                "($1 OR (l.course_id IS NULL AND l.project_id=ANY($4))
                   OR experiment.teaches(l.course_id,$2,$3,t.issuer,t.subject_id,t.group_id,false)
                   OR experiment.owns_submission(l.course_id,$2,$3,t.issuer,t.subject_id,t.group_id))",
            ),
            _ => return Err(Error::invalid("Unknown collection")),
        };
        // Read the policy in the same snapshot as the data, including single
        // evaluation reads. A publication only covers the attempts it marked.
        let graded = matches!(kind, "grades" | "evaluations");
        let staff = if graded {
            ", ($1 OR l.course_id IS NULL OR experiment.teaches(l.course_id,$2,$3,a.subject_issuer,a.subject_id,a.group_id,a.preview)) AS staff"
        } else if kind == "releases" {
            ", ($1 OR l.course_id IS NULL OR experiment.teaches(l.course_id,$2,$3,NULL,NULL,NULL,true)) AS staff"
        } else {
            ""
        };
        let policy = match kind {
            "assignments" => lifecycle::FIELDS,
            "grades" => ", r.grade_visibility, e.published_at IS NOT NULL AS released",
            "evaluations" => ", r.grade_visibility, t.published_at IS NOT NULL AS released",
            _ => "",
        };
        let sql = format!(
            "SELECT {select} AS body,{pk} AS id,{created} AS created_at {staff} {policy} FROM {from} WHERE {visibility} AND $4::uuid[] IS NOT NULL AND ($5::uuid IS NULL OR {pk}=$5) AND ($6::uuid IS NULL OR {scope}=$6) AND ($7::timestamptz IS NULL OR ({created},{pk})<($7,$8)) ORDER BY {created} DESC,{pk} DESC LIMIT $9"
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
        let project = |row: &sqlx::postgres::PgRow| -> Result<Value, Error> {
            let mut item = wire(row.try_get("body")?);
            if kind == "assignments" {
                let state = lifecycle::Lifecycle::from_row(row, &actor.owned_projects, &actor.writable_projects)?;
                item["status"] = Value::String(state.status);
                item["canRestore"] = Value::Bool(state.can_restore);
            }
            if kind == "releases" && !row.try_get::<bool, _>("staff")? {
                item["snapshot"]["materials"] = json!([]);
                item["snapshot"]["grader"]["argv"] = json!([]);
                item["snapshot"]["piModelSettings"] = Value::Null;
            }
            if graded {
                let visibility: &str = row.try_get("grade_visibility")?;
                let released: bool = row.try_get("released")?;
                let staff: bool = row.try_get("staff")?;
                if kind == "grades" {
                    item["released"] = json!(score_visible(visibility, released, false));
                    if !score_visible(visibility, released, staff) {
                        item["score"] = Value::Null;
                        item["manual"] = Value::Null;
                        item["adjustmentId"] = Value::Null;
                        item["supersededAdjustmentIds"] = json!([]);
                    }
                } else if !score_visible(visibility, released, staff) {
                    item["result"] = Value::Null;
                    item["resourceId"] = Value::Null;
                }
            }
            Ok(item)
        };
        if id.is_some() {
            return project(rows.first().ok_or_else(Error::not_found)?);
        }
        let items = rows.iter().take(usize::from(limit)).map(project).collect::<Result<Vec<_>, _>>()?;
        let mut next_cursor = None;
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
    pub async fn invite_state(&self, actor: &Actor, course: Uuid) -> Result<InviteState, Error> {
        let row = sqlx::query(
            "SELECT c.invite_enabled,c.invite_code_sha256 FROM experiment.courses c WHERE c.id=$1 AND ($2 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$3 AND m.subject_id=$4 AND m.role='teacher'))",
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
        let mut operation = wire(row.try_get("body")?);
        if let Some(actor) = actor {
            if !actor.admin {
                // A previous operation is not a durable grant to the student
                // data it once referenced, including manually awarded scores.
                let assignment: Option<Uuid> = sqlx::query_scalar(
                    "SELECT a.id FROM experiment.operations o
                     LEFT JOIN experiment.grade_adjustments adj ON o.action='experimentAdjustGrade' AND adj.id=o.object_id
                     LEFT JOIN experiment.evaluation_attempts e ON e.id=COALESCE(adj.attempt_id,o.object_id)
                     LEFT JOIN experiment.appeals ap ON ap.id=o.object_id
                     LEFT JOIN experiment.submissions s ON s.id=COALESCE(e.submission_id,ap.submission_id,o.object_id)
                     JOIN experiment.assignments a ON a.id=COALESCE(s.assignment_id,o.object_id)
                     WHERE o.operation_id=$1",
                ).bind(id).fetch_optional(&self.pool).await?;
                if let Some(assignment) = assignment {
                    self.read(actor, "assignments", Some(assignment), None, &ListQuery::default()).await?;
                }
                if matches!(operation["action"].as_str(), Some("experimentAdjustGrade" | "experimentSetRubricScores"
                    | "experimentGrantExtension" | "experimentResolveAppeal" | "experimentPublishRelease"
                    | "experimentRemoveMember" | "experimentSetMember" | "experimentCreateGroup"))
                {
                    operation["result"] = Value::Null;
                }
            }
            // Only verified continuation services need the command body.
            // Results are available via the policy-checked Evaluation endpoint.
            operation["intent"] = Value::Null;
            if matches!(operation["action"].as_str(), Some("experimentEvaluate" | "experimentRegrade" | "experimentCancelEvaluation")) {
                operation["result"] = Value::Null;
            }
        }
        Ok(operation)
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
        self.commit_change(actor, route, id, attempt, key, body, None).await
    }
    pub(crate) async fn commit_change(
        &self,
        actor: &Actor,
        route: &contracts::experiment_catalog::Route,
        id: Option<Uuid>,
        attempt: Option<Uuid>,
        key: &str,
        body: &Value,
        approved_project: Option<Uuid>,
    ) -> Result<MutationResponse, Error> {
        let mut tx = self.pool.begin().await?;
        let enrollment_change = matches!(route.id, "experimentSetMember" | "experimentRemoveMember" | "experimentImportRoster");
        if enrollment_change {
            sqlx::query("SELECT id FROM experiment.courses WHERE id=$1 AND archived_at IS NULL FOR UPDATE")
                .bind(id).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
        }
        if route.id == "experimentResetAssignment" {
            // Take the exclusive lock before assignment() takes its shared
            // lock. Concurrent resets then see either a replay or an active
            // operation, never two replacements or a lock-upgrade deadlock.
            sqlx::query("SELECT id FROM experiment.assignments WHERE id=$1 FOR UPDATE")
                .bind(id).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
        }
        authorize_route(&mut tx, actor, route.id, id, attempt, body).await?;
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
        let result = apply(&mut tx, actor, route.id, id, attempt, body, approved_project).await?;
        if enrollment_change {
            let course = id.ok_or_else(Error::not_found)?;
            let has_teacher: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM experiment.course_memberships WHERE course_id=$1 AND role='teacher')",
            ).bind(course).fetch_one(&mut *tx).await?;
            if !has_teacher {
                return Err(Error::conflict("Cannot remove the last course teacher"));
            }
            enrollment::queue_course(&mut tx, course).await?;
        } else if route.id == "experimentArchiveCourse" {
            enrollment::queue_course(&mut tx, id.ok_or_else(Error::not_found)?).await?;
        }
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
        let mut response = MutationResponse {
            status: if accepted { 202 } else { route.status },
            body: if accepted {
                json!({"operationId":op,"status":"accepted","statusUrl":format!("/api/v1/experiments/operations/{op}"),"objectId":result.id})
            } else {
                result.body
            },
        };
        // An invite is shown once. Do not retain it in operation history or
        // the idempotency receipt (which may outlive the invite).
        let invite = if route.id == "experimentSetInvite" {
            response.body.as_object_mut().and_then(|body| body.remove("code"))
        } else {
            None
        };
        sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,result,scope,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)").bind(op).bind(result.project).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id).bind(result.id).bind(route.id).bind(if accepted{"accepted"}else{"succeeded"}).bind(if accepted{Value::Null}else{response.body.clone()}).bind(json!(actor.scope())).bind(billing).execute(&mut *tx).await?;
        if let Some((kind, payload)) = result.command {
            sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,$2,$3,$4)").bind(op).bind(kind).bind(result.id).bind(payload).execute(&mut *tx).await?;
            persistence::wake::notify_tx(&mut tx, "lw_experiment").await;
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
        if let Some(code) = invite {
            response.body["code"] = code;
        }
        Ok(response)
    }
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
            persistence::wake::notify_tx(&mut tx, "lw_experiment").await;
            attempt
        } else {
            sqlx::query_scalar("SELECT id FROM experiment.evaluation_attempts WHERE submission_id=$1 ORDER BY created_at,id LIMIT 1").bind(submission).fetch_one(&mut *tx).await?
        };
        tx.commit().await?;
        Ok(attempt)
    }
}
impl Store {
    pub(crate) async fn publish_project(&self, actor: &Actor, experiment: Uuid) -> Result<Uuid, Error> {
        let mut tx = self.pool.begin().await?;
        let (_, project) = lab(&mut tx, actor, experiment, true, true).await?;
        actor.project(project, false)?;
        tx.commit().await?;
        Ok(project)
    }
    /// Pre-flight check used before a dispatch reads another service's directory.
    pub async fn course_staff(&self, actor: &Actor, course: Uuid) -> Result<(), Error> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM experiment.courses c WHERE c.id=$1 AND c.archived_at IS NULL AND ($4 OR EXISTS(SELECT 1 FROM experiment.course_memberships m WHERE m.course_id=c.id AND m.issuer=$2 AND m.subject_id=$3 AND m.role='teacher')))",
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
        experiment: Uuid,
        release: Uuid,
        subject: Option<&Subject>,
        group: Option<Uuid>,
    ) -> Result<Value, Error> {
        let row = sqlx::query(
            "SELECT l.course_id,c.organization_id,c.billing_project_id,c.name AS course_name,r.snapshot FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id JOIN experiment.courses c ON c.id=l.course_id WHERE r.id=$1 AND l.id=$2 AND c.archived_at IS NULL",
        )
        .bind(release)
        .bind(experiment)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(Error::not_found)?;
        let snapshot: PublishRelease = parse(&row.try_get("snapshot")?)?;
        if group.is_some() != (snapshot.assignment_mode == AssignmentMode::Group)
            || group.is_some() == subject.is_some()
        {
            return Err(Error::invalid("Assignment must match the release's individual or group mode"));
        }
        let course: Uuid = row.try_get("course_id")?;
        assignment_target(&self.pool, actor, course, subject, group).await?;
        let key = if let Some(group) = group {
            group.to_string()
        } else {
            let subject = subject.ok_or_else(|| Error::invalid("subjectId is required"))?;
            persistence::Sha256Digest::of_canonical(&(course, &subject.issuer, &subject.subject_id))
                .map_err(|_| Error::invalid("Invalid course subject"))?.to_string()
        };
        let course_name: String = row.try_get("course_name")?;
        Ok(json!({
            "courseId": course,
            "organizationId": row.try_get::<Option<Uuid>, _>("organization_id")?,
            "billingProjectId": row.try_get::<Uuid, _>("billing_project_id")?,
            "name": format!("Course {course} - {key}"),
            "dnsLabel": dns_label(&course_name, &key),
        }))
    }
}
