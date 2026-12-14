use super::*;
pub(super) async fn apply_grading(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    action: &str,
    _id: Uuid,
    parent: Uuid,
    b: &Value,
) -> Result<Applied, Error> {
    match action {
        "experimentReleaseGrades" => {
            // Publish all completed test runs for each finalized assignment,
            // not a permanent switch that future submissions can inherit.
            let at: time::OffsetDateTime = sqlx::query_scalar(
                "WITH published AS (
                   UPDATE experiment.evaluation_attempts e SET published_at=statement_timestamp()
                   FROM experiment.submissions s
                   JOIN experiment.assignments a ON a.id=s.assignment_id
                   JOIN experiment.releases r ON r.id=s.release_id
                   JOIN experiment.latest_grades g ON g.assignment_id=a.id
                   WHERE e.submission_id=s.id AND r.lab_id=$1 AND r.grade_visibility='after_release'
                     AND NOT a.preview AND NOT g.pending AND g.score IS NOT NULL
                     AND ((e.status='valid' AND e.result IS NOT NULL) OR e.status='manually_graded')
                     AND e.published_at IS NULL
                   RETURNING e.published_at
                 )
                 UPDATE experiment.labs SET grades_released_at=(SELECT max(published_at) FROM published)
                 WHERE id=$1 AND EXISTS(SELECT 1 FROM published) RETURNING grades_released_at",
            )
            .bind(parent)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| Error::conflict("No completed grades are awaiting publication"))?;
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
                "SELECT e.status,NULLIF(r.rubric,'null'::jsonb) AS rubric,a.project_id FROM experiment.evaluation_attempts e JOIN experiment.submissions s ON s.id=e.submission_id JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=e.target_release_id WHERE e.id=$1 AND r.lab_id=$2 FOR UPDATE OF e",
            )
            .bind(b.attempt_id)
            .bind(parent)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
            if !matches!(row.try_get::<&str, _>("status")?, "valid" | "manually_graded") {
                return Err(Error::conflict("Resolve the base score before recording rubric scores"));
            }
            let rubric: Vec<RubricItem> = row
                .try_get::<Option<Value>, _>("rubric")?
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            if rubric.is_empty() {
                return Err(Error::invalid("This release has no rubric items"));
            }
            for item in &b.items {
                let definition = rubric
                    .iter()
                    .find(|definition| definition.id == item.rubric_item_id)
                    .ok_or_else(|| Error::invalid("Unknown rubric item"))?;
                let score = validation::decimal(&item.score)?;
                if score > validation::decimal(&definition.max)? {
                    return Err(Error::invalid("Rubric score exceeds its maximum"));
                }
                sqlx::query("INSERT INTO experiment.rubric_scores(id,attempt_id,rubric_item_id,score,comment,grader,grader_issuer) VALUES($1,$2,$3,$4::text::numeric,$5,$6,$7) ON CONFLICT(attempt_id,rubric_item_id) DO UPDATE SET score=EXCLUDED.score,comment=EXCLUDED.comment,grader=EXCLUDED.grader,grader_issuer=EXCLUDED.grader_issuer,at=now()")
                    .bind(Uuid::now_v7())
                    .bind(b.attempt_id)
                    .bind(&item.rubric_item_id)
                    .bind(score.normalize().to_string())
                    .bind(&item.comment)
                    .bind(&a.subject)
                    .bind(&a.issuer)
                    .execute(&mut **tx)
                    .await?;
            }
            unpublish(tx, b.attempt_id).await?;
            let rows = sqlx::query(
                "SELECT id,attempt_id,rubric_item_id,score::text AS score,comment,grader,grader_issuer,at FROM experiment.rubric_scores WHERE attempt_id=$1 ORDER BY rubric_item_id",
            )
            .bind(b.attempt_id)
            .fetch_all(&mut **tx)
            .await?;
            let mut items = Vec::with_capacity(rows.len());
            let mut manual = rust_decimal::Decimal::ZERO;
            for row in rows {
                let at: time::OffsetDateTime = row.try_get("at")?;
                let score: String = row.try_get("score")?;
                manual = manual.checked_add(validation::decimal(&score)?)
                    .ok_or_else(|| Error::invalid("Rubric total exceeds supported precision"))?;
                items.push(RubricScore {
                    id: row.try_get("id")?,
                    attempt_id: row.try_get("attempt_id")?,
                    rubric_item_id: row.try_get("rubric_item_id")?,
                    score,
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
            let target: Uuid = row.try_get("release_id")?;
            if b.release_id.is_some_and(|requested| requested != target) {
                return Err(Error::conflict("A reset cannot change the assignment release"));
            }
            let state = lifecycle::current(tx, a, parent).await?;
            if !state.may_manage {
                return Err(Error::forbidden());
            }
            if !state.open {
                return Err(Error::conflict("The assignment window is not open"));
            }
            if !state.can_restore {
                return Err(Error::conflict("Assignment cannot be rebuilt in its current state"));
            }
            let lab_id: Uuid = row.try_get("lab_id")?;
            let (snapshot, routing): (Value, bool) =
                sqlx::query_as("SELECT snapshot,routing_approved FROM experiment.releases WHERE id=$1")
                    .bind(target)
                    .fetch_one(&mut **tx)
                    .await?;
            let release: PublishRelease = parse(&snapshot)?;
            let request: Value = row.try_get("request")?;
            let parameters = request["workspaceRequest"].get("parameters")
                .map(serde::Deserialize::deserialize).transpose()?.unwrap_or_default();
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
            let (course, template_project) = lab(tx, a, lab_id, false, false).await?;
            let payload = json!({
                "workspaceRequest": workspace,
                "courseId": course,
                "templateProjectId": template_project,
                "routingSample": routing,
                "piEnabled": release.pi_enabled,
                "workspaceId": null,
                "oldWorkspaceId": if state.status == "workspace_deleted" { None } else {
                    row.try_get::<Option<Uuid>, _>("workspace_id")?
                },
                "deleteOperationId": null,
                "billingProjectId": billing,
                "preview": false,
            });
            // Retain the original binding until the replacement is verified.
            // A failed deletion must not orphan a still-live environment.
            sqlx::query("UPDATE experiment.assignments SET status='creating' WHERE id=$1")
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
                "SELECT r.version,r.snapshot,r.routing_approved,l.title,l.id,l.project_id FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id WHERE r.id=$1 AND l.course_id=$2",
            )
            .bind(b.release_id)
            .bind(parent)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
            let release: PublishRelease = parse(&target.try_get::<Value, _>("snapshot")?)?;
            let title: String = target.try_get("title")?;
            let assignments = sqlx::query(
                "SELECT a.id,a.project_id,a.workspace_id,a.cluster_id,a.request,a.billing_project_id,a.subject_issuer,a.subject_id,a.group_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id WHERE r.lab_id=$1 AND NOT a.preview AND a.release_id<>$2 ORDER BY a.id FOR UPDATE OF a",
            )
            .bind(target.try_get::<Uuid,_>("id")?)
            .bind(b.release_id)
            .fetch_all(&mut **tx)
            .await?;
            let mut scheduled = 0_u32;
            for assignment in assignments {
                let assignment_id: Uuid = assignment.try_get("id")?;
                let busy: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM experiment.commands WHERE object_id=$1
                     AND kind IN ('workspace','reset') AND completed_at IS NULL)",
                ).bind(assignment_id).fetch_one(&mut **tx).await?;
                if busy {
                    return Err(Error::conflict("Assignment already has a pending environment operation"));
                }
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
                    "courseId": parent,
                    "templateProjectId": target.try_get::<Uuid,_>("project_id")?,
                    "routingSample": target.try_get::<bool,_>("routing_approved")?,
                    "piEnabled": release.pi_enabled,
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
                persistence::wake::notify_tx(tx, "lw_experiment").await;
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
pub(super) async fn unpublish(tx: &mut Transaction<'_, Postgres>, attempt: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE experiment.evaluation_attempts SET published_at=NULL WHERE id=$1 AND published_at IS NOT NULL")
        .bind(attempt).execute(&mut **tx).await?;
    Ok(())
}
// A freezing submission reserves its automatic attempt. Serialize competing
// requests without upgrading the shared assignment lock held by authorization.
pub(super) async fn check_allowance(
    tx: &mut Transaction<'_, Postgres>,
    assignment: Uuid,
    limit: i32,
) -> Result<(), Error> {
    if limit == 0 {
        return Ok(());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text,0))")
        .bind(assignment.to_string()).execute(&mut **tx).await?;
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM experiment.submissions s LEFT JOIN experiment.evaluation_attempts e
         ON e.submission_id=s.id WHERE s.assignment_id=$1 AND (s.status='freezing' OR e.origin IN ('automatic','student'))",
    ).bind(assignment).fetch_one(&mut **tx).await?;
    if !evaluation_admitted(i64::from(limit), used, false) {
        return Err(Error::new(http::StatusCode::CONFLICT, "eval_limit_reached",
            "This experiment's evaluation limit is reached"));
    }
    Ok(())
}
pub(super) async fn create_attempt(
    tx: &mut Transaction<'_, Postgres>,
    submission: Uuid,
    target: Option<Uuid>,
    id: Uuid,
    origin: &'static str,
) -> Result<Applied, Error> {
    let row=sqlx::query("SELECT s.release_id,s.resource_id,s.manifest,s.status,a.project_id,a.workspace_id,a.cluster_id,a.billing_project_id,a.id AS assignment_id,r.lab_id,l.project_id AS material_project_id FROM experiment.submissions s JOIN experiment.assignments a ON a.id=s.assignment_id JOIN experiment.releases r ON r.id=s.release_id JOIN experiment.labs l ON l.id=r.lab_id WHERE s.id=$1 FOR SHARE OF s").bind(submission).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    if row.try_get::<String, _>("status")? != "frozen" {
        return Err(Error::conflict("Submission is not frozen"));
    }
    let source: Uuid = row.try_get("release_id")?;
    let target = target.unwrap_or(source);
    let target_row =
        sqlx::query("SELECT snapshot,eval_limit,routing_approved FROM experiment.releases WHERE id=$1 AND lab_id=$2")
            .bind(target)
            .bind(row.try_get::<Uuid, _>("lab_id")?)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(Error::not_found)?;
    let release: PublishRelease = parse(&target_row.try_get::<Value, _>("snapshot")?)?;
    let eval_limit: i32 = target_row.try_get("eval_limit")?;
    if origin == "student" {
        check_allowance(tx, row.try_get("assignment_id")?, eval_limit).await?;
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
        json!({"resourceRequests":[{"method":"POST","routeTemplate":"/api/v1/resources","pathParameters":{},"body":request}],
            "assignmentId":row.try_get::<Uuid,_>("assignment_id")?,"submissionId":submission,
            "materialProjectId":row.try_get::<Uuid,_>("material_project_id")?,
            "graderTemplate":release.grader_template,
            "routingSample":target_row.try_get::<bool,_>("routing_approved")?,
            "workspaceId":row.try_get::<Option<Uuid>,_>("workspace_id")?,
            "templateVersionId":release.template_version_id,
            "resourceId":row.try_get::<Uuid,_>("resource_id")?,
            "billingProjectId":row.try_get::<Uuid,_>("billing_project_id")?,"resourceOperationId":null}),
    ))
}
