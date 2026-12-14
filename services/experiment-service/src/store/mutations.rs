use super::*;
use super::grading_mutations::{check_allowance, create_attempt, unpublish};
pub(super) fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, Error> {
    Ok(T::deserialize(v)?)
}
pub(super) struct Applied {
    pub(super) id: Uuid,
    pub(super) project: Option<Uuid>,
    pub(super) body: Value,
    pub(super) command: Option<(&'static str, Value)>,
}
pub(super) fn immediate(id: Uuid, project: Option<Uuid>, body: Value) -> Applied {
    Applied {
        id,
        project,
        body,
        command: None,
    }
}
pub(super) fn command(id: Uuid, project: Uuid, kind: &'static str, payload: Value) -> Applied {
    Applied {
        id,
        project: Some(project),
        body: Value::Null,
        command: Some((kind, payload)),
    }
}
pub(super) async fn inserted(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
    id: Uuid,
) -> Result<Value, Error> {
    let projection = match table {
        "grade_adjustments" => "to_jsonb(t)||jsonb_build_object('earned',trim_scale(t.earned)::text,'max',trim_scale(t.max)::text)",
        "releases" => "to_jsonb(t)-'routing_approved'",
        "courses" => "to_jsonb(t)-'invite_code_sha256'",
        _ => "to_jsonb(t)",
    };
    let sql = format!("SELECT {projection} AS body FROM experiment.{table} t WHERE id=$1");
    let v: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql))
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    Ok(wire(v))
}
pub(super) async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    action: &str,
    parent: Option<Uuid>,
    attempt: Option<Uuid>,
    b: &Value,
    approved_project: Option<Uuid>,
) -> Result<Applied, Error> {
    let id = Uuid::now_v7();
    let parent = parent.unwrap_or(Uuid::nil());
    match action {
        "experimentCreateCourse" => {
            let b: CreateCourse = parse(b)?;
            validation::course(&b)?;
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
        "experimentSetMember" | "experimentRemoveMember" => {
            let (member, value) = if action == "experimentSetMember" {
                enrollment::set_member(tx, parent, parse(b)?).await?
            } else {
                enrollment::remove_member(tx, parent, parse(b)?).await?
            };
            Ok(immediate(member, None, value))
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
            a.project(project, false)?;
            if approved_project != Some(project) {
                return Err(Error::forbidden());
            }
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
            let rubric = (!b.rubric.is_empty()).then(|| json!(&b.rubric));
            sqlx::query(
                "INSERT INTO experiment.releases(id,lab_id,version,snapshot,rubric,grade_visibility,eval_limit,grader_template,routing_approved) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(id)
            .bind(parent)
            .bind(version)
            .bind(json!(b))
            .bind(rubric)
            .bind(visibility)
            .bind(b.eval_limit)
            .bind(template)
            .bind(b.grader_template == GraderTemplate::VmProbe)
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
            let row=sqlx::query("SELECT r.snapshot,r.routing_approved,l.course_id,l.project_id,c.billing_project_id FROM experiment.releases r JOIN experiment.labs l ON l.id=r.lab_id LEFT JOIN experiment.courses c ON c.id=l.course_id WHERE r.id=$1 AND r.lab_id=$2").bind(b.release_id).bind(parent).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
            let release: PublishRelease = parse(&row.try_get::<Value, _>("snapshot")?)?;
            let c: Option<Uuid> = row.try_get("course_id")?;
            if !preview {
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
                    }
                    AssignmentMode::Group => {
                        if b.subject.is_some() {
                            return Err(Error::invalid(
                                "Group assignment cannot have a personal subject",
                            ));
                        }
                        if b.group_id.is_none() || c.is_none() {
                            return Err(Error::invalid("A group assignment requires a course group"));
                        }
                    }
                }
            }
            let project_billing = if c.is_some() && !preview {
                // The public API rejects course project IDs and reserves one
                // through Supervisor. Membership follows the assignment, not
                // the other way around. The lab's payer is authoritative.
                let payer = row.try_get::<Uuid,_>("billing_project_id")?;
                if project_id == payer {
                    return Err(Error::conflict("A student project cannot be the course payer"));
                }
                sqlx::query("INSERT INTO experiment.project_sync(project_id) VALUES($1)
                    ON CONFLICT(project_id) DO UPDATE SET generation=experiment.project_sync.generation+1")
                    .bind(project_id).execute(&mut **tx).await?;
                payer
            } else {
                a.project(project_id, false)?;
                a.project_billings.get(&project_id).copied().ok_or_else(Error::not_found)?
            };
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
            let payload = json!({"workspaceRequest":workspace,"billingProjectId":project_billing,"preview":preview,"workspaceId":null,
                "courseId":c,"templateProjectId":row.try_get::<Uuid,_>("project_id")?,
                "routingSample":row.try_get::<bool,_>("routing_approved")?,"piEnabled":release.pi_enabled});
            sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,cluster_id,subject_issuer,subject_id,group_id,preview,expires_at,request,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,CASE WHEN $8 THEN now()+interval '1 hour' END,$9,$10)").bind(id).bind(b.release_id).bind(project_id).bind(b.cluster_id).bind(subject.map(|s|s.issuer.as_str())).bind(subject.map(|s|s.subject_id.as_str())).bind(b.group_id).bind(preview).bind(&payload).bind(project_billing).execute(&mut **tx).await?;
            Ok(command(id, project_id, "workspace", payload))
        }
        "experimentSubmit" => {
            let b: CreateSubmission = parse(b)?;
            let assignment = assignment(tx, a, b.assignment_id, false).await?;
            if assignment.try_get::<bool, _>("preview")? {
                return Err(Error::conflict(
                    "Preview environments do not accept student submissions",
                ));
            }
            if lifecycle::current(tx, a, b.assignment_id).await?.status != "ready" {
                return Err(Error::conflict("Assignment Workspace is not ready"));
            }
            let mut r: PublishRelease = parse(&assignment.try_get::<Value, _>("snapshot")?)?;
            validation::selected(&b.paths, &r.grader.input_paths)?;
            let release_id: Uuid = assignment.try_get("release_id")?;
            check_allowance(tx, b.assignment_id, r.eval_limit).await?;
            let extension: Option<time::OffsetDateTime> = sqlx::query_scalar(
                "SELECT x.due_at FROM experiment.extensions x JOIN experiment.assignments a ON a.release_id=x.release_id
                 WHERE a.id=$1 AND ((a.subject_issuer=x.issuer AND a.subject_id=x.subject_id) OR a.group_id=x.group_id)",
            ).bind(b.assignment_id).fetch_optional(&mut **tx).await?;
            if let Some(due) = extension.filter(|due| *due > r.due_at.get()) {
                r.due_at = contracts::UtcTimestamp::from_utc(due).map_err(|_| crate::downstream())?;
            }
            let now: time::OffsetDateTime =
                sqlx::query_scalar("SELECT date_trunc('milliseconds',clock_timestamp())")
                    .fetch_one(&mut **tx)
                    .await?;
            let late = validation::late(
                &r,
                contracts::UtcTimestamp::from_utc(now).map_err(|_| crate::downstream())?,
            )?;
            let project: Uuid = assignment.try_get("project_id")?;
            sqlx::query("INSERT INTO experiment.submissions(id,assignment_id,release_id,manifest,late,resource_id,paths) VALUES($1,$2,$3,'[]',$4,$5,$6)").bind(id).bind(b.assignment_id).bind(release_id).bind(late).bind(b.resource_id).bind(json!(b.paths)).execute(&mut **tx).await?;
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
                return Err(Error::conflict("Only a pending evaluation can be cancelled"));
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
            let attempt = attempt.ok_or_else(|| Error::invalid("attemptId required"))?;
            let row = sqlx::query(
                "SELECT e.status,e.result,a.project_id FROM experiment.evaluation_attempts e
                 JOIN experiment.submissions s ON s.id=e.submission_id
                 JOIN experiment.assignments a ON a.id=s.assignment_id
                 JOIN experiment.releases r ON r.id=e.source_release_id
                 WHERE e.id=$1 AND e.status IN ('valid','manual_review','manually_graded')
                   AND r.lab_id=$2 FOR UPDATE OF e",
            ).bind(attempt).bind(parent).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
            let status: &str = row.try_get("status")?;
            let previous = if status == "manual_review" {
                // Any older awards predate isolation of the bad evidence. Keep
                // the audit rows, but do not inherit their score or maximum.
                None
            } else {
                let grade: Option<Value> = sqlx::query_scalar(
                    "SELECT jsonb_build_object('earned',trim_scale(earned)::text,
                       'max',COALESCE(trim_scale(max)::text,previous_grade->>'max'))
                     FROM experiment.grade_adjustments WHERE attempt_id=$1
                       AND ($2 OR max IS NOT NULL) ORDER BY created_at DESC,id DESC LIMIT 1",
                ).bind(attempt).bind(status == "valid").fetch_optional(&mut **tx).await?;
                let score = match grade {
                    Some(value) => parse(&value)?,
                    None if status == "valid" => parse::<EvaluationResult>(&row.try_get::<Value, _>("result")?)?.score,
                    None => return Err(Error::conflict("Missing prior manual review")),
                };
                Some(score)
            };
            let max = validation::adjustment(&b, previous.as_ref().map(|score| score.max.as_str()))?;
            sqlx::query("INSERT INTO experiment.grade_adjustments(id,attempt_id,earned,reason,actor,actor_issuer,previous_grade,max)
                VALUES($1,$2,$3::text::numeric,$4,$5,$6,$7,$8::text::numeric)")
                .bind(id).bind(attempt).bind(b.earned).bind(b.reason).bind(&a.subject).bind(&a.issuer)
                .bind(json!(previous)).bind(max).execute(&mut **tx).await?;
            if status == "manual_review" {
                sqlx::query("UPDATE experiment.evaluation_attempts SET status='manually_graded',published_at=NULL WHERE id=$1")
                    .bind(attempt).execute(&mut **tx).await?;
            } else {
                unpublish(tx, attempt).await?;
            }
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
                persistence::wake::notify_tx(tx, "lw_experiment").await;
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
        "experimentCopyCourse"
        | "experimentArchiveCourse"
        | "experimentImportRoster"
        | "experimentSetInvite"
        | "experimentCreateSection" => {
            course_mutations::apply_course(tx, a, action, id, parent, b).await
        }
        "experimentReleaseGrades"
        | "experimentSetRubricScores"
        | "experimentGrantExtension"
        | "experimentResetAssignment"
        | "experimentForceUpgrade" => {
            grading_mutations::apply_grading(tx, a, action, id, parent, b).await
        }
        _ => Err(Error::invalid("Unknown mutation")),
    }
}
