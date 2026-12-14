use super::*;
pub(super) async fn course(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
    teacher: bool,
    allow_archived: bool,
) -> Result<(), Error> {
    let archived: Option<Option<time::OffsetDateTime>> =
        sqlx::query_scalar("SELECT archived_at FROM experiment.courses WHERE id=$1 FOR SHARE")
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
pub(super) async fn lab(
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
pub(super) async fn assignment(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    staff: bool,
) -> Result<sqlx::postgres::PgRow, Error> {
    let row=sqlx::query("SELECT a.*,r.lab_id,r.snapshot FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id WHERE a.id=$1 FOR SHARE OF a").bind(id).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    let lab_id = row.try_get("lab_id")?;
    let (c, _) = lab(tx, actor, lab_id, false, false).await?;
    let is_staff = if let Some(c) = c {
        sqlx::query_scalar::<_,bool>("SELECT experiment.teaches($1,$2,$3,subject_issuer,subject_id,group_id,preview)
            FROM experiment.assignments WHERE id=$4")
            .bind(c).bind(&actor.issuer).bind(&actor.subject).bind(id).fetch_one(&mut **tx).await?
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
    let own: bool = sqlx::query_scalar("SELECT NOT preview AND experiment.owns_submission($4,$2,$3,subject_issuer,subject_id,group_id)
        FROM experiment.assignments WHERE id=$1")
        .bind(id).bind(&actor.issuer).bind(&actor.subject).bind(c).fetch_one(&mut **tx).await?;
    if !own {
        return Err(Error::not_found());
    }
    actor.project(row.try_get("project_id")?, false)?;
    Ok(row)
}
pub(super) async fn submission_assignment(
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
pub(super) async fn require_submitter(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    assignment: &sqlx::postgres::PgRow,
) -> Result<(), Error> {
    let personal: bool = sqlx::query_scalar(
        "SELECT l.course_id IS NULL OR (NOT a.preview AND
            experiment.owns_submission(l.course_id,$2,$3,a.subject_issuer,a.subject_id,a.group_id))
         FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id
         JOIN experiment.labs l ON l.id=r.lab_id WHERE a.id=$1",
    ).bind(assignment.try_get::<Uuid,_>("id")?).bind(&actor.issuer).bind(&actor.subject)
        .fetch_one(&mut **tx).await?;
    if !personal {
        return Err(Error::forbidden());
    }
    Ok(())
}
pub(super) async fn assignment_target<'e>(
    db: impl sqlx::Executor<'e, Database = Postgres>,
    actor: &Actor,
    course: Uuid,
    subject: Option<&Subject>,
    group: Option<Uuid>,
) -> Result<(), Error> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT ($1 OR experiment.teaches($2,$3,$4,$5,$6,$7,false)
            OR experiment.owns_submission($2,$3,$4,$5,$6,$7))
         AND CASE WHEN $7::uuid IS NULL THEN EXISTS(
             SELECT 1 FROM experiment.course_memberships WHERE course_id=$2 AND role='student'
             AND issuer=$5 AND subject_id=$6)
         ELSE EXISTS(SELECT 1 FROM experiment.groups g JOIN experiment.group_members gm ON gm.group_id=g.id
             JOIN experiment.course_memberships m ON m.course_id=g.course_id AND m.issuer=gm.issuer
               AND m.subject_id=gm.subject_id AND m.role='student'
             WHERE g.id=$7 AND g.course_id=$2) END",
    )
    .bind(actor.admin).bind(course).bind(&actor.issuer).bind(&actor.subject)
    .bind(subject.map_or(actor.issuer.as_str(), |s| s.issuer.as_str()))
    .bind(subject.map_or(actor.subject.as_str(), |s| s.subject_id.as_str()))
    .bind(group).fetch_one(db).await?;
    if !allowed {
        return Err(Error::not_found());
    }
    Ok(())
}
pub(super) async fn authorize_route(
    tx: &mut Transaction<'_, Postgres>,
    a: &Actor,
    route: &str,
    id: Option<Uuid>,
    attempt: Option<Uuid>,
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
        "experimentCreateGroup" | "experimentRemoveMember" => course(tx, a, id, true, true, false).await?,
        "experimentSetMember" => {
            let b: SetCourseMember = parse(b)?;
            if let Some(code) = b.invite_code.as_deref() {
                if b.role != CourseRole::Student || b.issuer != a.issuer
                    || b.subject_id != a.subject || b.section_ids.is_some()
                {
                    return Err(Error::forbidden());
                }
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
        "experimentPreview" => {
            lab(tx, a, id, true, true).await?;
        }
        "experimentCreateAssignment" => {
            let (course, _) = lab(tx, a, id, false, false).await?;
            if let Some(course) = course {
                let request: CreateAssignment = parse(b)?;
                assignment_target(&mut **tx, a, course, request.subject.as_ref(), request.group_id).await?;
            }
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
        "experimentSetRubricScores" | "experimentAdjustGrade" => {
            let target = if route == "experimentSetRubricScores" {
                parse::<SetRubricScores>(b)?.attempt_id
            } else {
                attempt.ok_or_else(|| Error::invalid("attemptId required"))?
            };
            let submission = sqlx::query_scalar("SELECT submission_id FROM experiment.evaluation_attempts WHERE id=$1")
                .bind(target).fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
            let assignment = submission_assignment(tx, a, submission, true).await?;
            if assignment.try_get::<Uuid,_>("lab_id")? != id {
                return Err(Error::not_found());
            }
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
            require_submitter(tx, a, &row).await?;
        }
        "experimentEvaluate" => {
            let row = submission_assignment(tx, a, parse::<CreateEvaluation>(b)?.submission_id, false)
                .await?;
            require_submitter(tx, a, &row).await?;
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
            let row = submission_assignment(tx, a, id, false).await?;
            require_submitter(tx, a, &row).await?;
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
