use crate::{Error, client::Clients, store::{Actor, Store, wire}, validation};
use contracts::experiment::{CourseRole, SetCourseMember, Subject};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

pub(crate) const MEMBER_BODY: &str = "to_jsonb(t)||jsonb_build_object(
    'sectionIds',experiment.member_sections(t.course_id,t.issuer,t.subject_id),
    'studentNumber',ro.student_number,'displayName',ro.name)";

async fn membership(tx: &mut Transaction<'_, Postgres>, course: Uuid, issuer: &str, subject: &str) -> Result<Value, Error> {
    let sql = format!("SELECT {MEMBER_BODY} FROM experiment.course_memberships t
        LEFT JOIN experiment.roster ro USING(course_id,issuer,subject_id)
        WHERE t.course_id=$1 AND t.issuer=$2 AND t.subject_id=$3");
    let value = sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql)).bind(course).bind(issuer).bind(subject)
        .fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    Ok(wire(value))
}

/// Never leave an old class or group link behind on a transfer or promotion.
pub(crate) async fn replace_sections(
    tx: &mut Transaction<'_, Postgres>, course: Uuid, issuer: &str, subject: &str,
    role: &str, sections: &[Uuid],
) -> Result<(), Error> {
    if (role == "teacher" && !sections.is_empty()) || (role == "student" && sections.len() > 1) {
        return Err(Error::invalid("Only assistants may be assigned multiple sections; teachers manage the course"));
    }
    let found: Vec<String> = sqlx::query_scalar("SELECT name FROM experiment.sections WHERE course_id=$1 AND id=ANY($2) ORDER BY id")
        .bind(course).bind(sections).fetch_all(&mut **tx).await?;
    if found.len() != sections.len() {
        return Err(Error::invalid("Sections must be distinct and belong to this course"));
    }
    sqlx::query("DELETE FROM experiment.section_members sm USING experiment.sections s
        WHERE sm.section_id=s.id AND s.course_id=$1 AND sm.issuer=$2 AND sm.subject_id=$3")
        .bind(course).bind(issuer).bind(subject).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM experiment.section_assistants sa USING experiment.sections s
        WHERE sa.section_id=s.id AND s.course_id=$1 AND sa.issuer=$2 AND sa.subject_id=$3")
        .bind(course).bind(issuer).bind(subject).execute(&mut **tx).await?;
    if role != "student" {
        sqlx::query("DELETE FROM experiment.group_members gm USING experiment.groups g
            WHERE gm.group_id=g.id AND g.course_id=$1 AND gm.issuer=$2 AND gm.subject_id=$3")
            .bind(course).bind(issuer).bind(subject).execute(&mut **tx).await?;
    }
    if !sections.is_empty() {
        let insert = if role == "assistant" {
            "INSERT INTO experiment.section_assistants(section_id,issuer,subject_id) SELECT unnest($1::uuid[]),$2,$3"
        } else {
            "INSERT INTO experiment.section_members(section_id,issuer,subject_id) SELECT unnest($1::uuid[]),$2,$3"
        };
        sqlx::query(insert).bind(sections).bind(issuer).bind(subject).execute(&mut **tx).await?;
    }
    sqlx::query("UPDATE experiment.roster SET section=$4,updated_at=now() WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
        .bind(course).bind(issuer).bind(subject).bind(found.first()).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn set_member(tx: &mut Transaction<'_, Postgres>, course: Uuid, b: SetCourseMember) -> Result<(Uuid,Value), Error> {
    validation::text(&b.issuer, 2048)?;
    validation::text(&b.subject_id, 2048)?;
    let role = match b.role {
        CourseRole::Teacher => "teacher",
        CourseRole::Assistant => "assistant",
        CourseRole::Student => "student",
    };
    let previous: Option<String> = sqlx::query_scalar("SELECT role FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
        .bind(course).bind(&b.issuer).bind(&b.subject_id).fetch_optional(&mut **tx).await?;
    if b.invite_code.is_some() && previous.as_deref().is_some_and(|old| old != "student") {
        return Err(Error::conflict("An invitation cannot change a staff role"));
    }
    let id = sqlx::query_scalar("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
        VALUES($1,$2,$3,$4,$5) ON CONFLICT(course_id,issuer,subject_id) DO UPDATE SET role=EXCLUDED.role RETURNING id")
        .bind(Uuid::now_v7()).bind(course).bind(&b.issuer).bind(&b.subject_id).bind(role).fetch_one(&mut **tx).await?;
    if b.section_ids.is_some() || previous.as_deref() != Some(role) {
        replace_sections(tx, course, &b.issuer, &b.subject_id, role, b.section_ids.as_deref().unwrap_or_default()).await?;
    }
    Ok((id,membership(tx,course,&b.issuer,&b.subject_id).await?))
}

pub(crate) async fn remove_member(tx: &mut Transaction<'_, Postgres>, course: Uuid, b: Subject) -> Result<(Uuid,Value), Error> {
    let value = membership(tx,course,&b.issuer,&b.subject_id).await?;
    replace_sections(tx,course,&b.issuer,&b.subject_id,"removed",&[]).await?;
    sqlx::query("DELETE FROM experiment.pending_members p USING experiment.roster ro
        WHERE p.course_id=ro.course_id AND lower(p.student_number)=lower(ro.student_number)
        AND ro.course_id=$1 AND ro.issuer=$2 AND ro.subject_id=$3")
        .bind(course).bind(&b.issuer).bind(&b.subject_id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM experiment.roster WHERE course_id=$1 AND issuer=$2 AND subject_id=$3")
        .bind(course).bind(&b.issuer).bind(&b.subject_id).execute(&mut **tx).await?;
    let id = sqlx::query_scalar("DELETE FROM experiment.course_memberships WHERE course_id=$1 AND issuer=$2 AND subject_id=$3 RETURNING id")
        .bind(course).bind(b.issuer).bind(b.subject_id).fetch_one(&mut **tx).await?;
    Ok((id,value))
}

pub(crate) async fn queue_course(tx: &mut Transaction<'_, Postgres>, course: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO experiment.project_sync(project_id)
        SELECT DISTINCT a.project_id FROM experiment.assignments a JOIN experiment.releases r ON r.id=a.release_id
        JOIN experiment.labs l ON l.id=r.lab_id WHERE l.course_id=$1 AND NOT a.preview ORDER BY a.project_id
        ON CONFLICT(project_id) DO UPDATE SET generation=experiment.project_sync.generation+1")
        .bind(course).execute(&mut **tx).await?;
    Ok(())
}

impl Store {
    pub(crate) async fn sync_projects(&self, clients: &Clients, project: Option<Uuid>) -> Result<(), Error> {
        let pending: Vec<(Uuid,i64,time::OffsetDateTime)> = sqlx::query_as(
            "SELECT project_id,generation,queued_at FROM experiment.project_sync WHERE $1::uuid IS NULL OR project_id=$1
             ORDER BY queued_at,project_id LIMIT 100")
            .bind(project).fetch_all(&self.pool).await?;
        if pending.is_empty() {
            return Ok(());
        }
        let body = contracts::platform::CourseProjectSync { project_ids: pending.iter().map(|row| row.0).collect() };
        clients.supervisor_json(http::Method::POST,"/internal/v1/courses/sync-projects",Some(&body),None).await?;
        // A concurrent transfer must enqueue another sync even when this
        // request was already in flight, or another worker just finished it.
        let generations: Vec<_> = pending.iter().map(|row| row.1).collect();
        let times: Vec<_> = pending.iter().map(|row| row.2).collect();
        sqlx::query("DELETE FROM experiment.project_sync q USING unnest($1::uuid[],$2::bigint[],$3::timestamptz[]) p(id,generation,queued_at)
            WHERE q.project_id=p.id AND q.generation=p.generation AND q.queued_at=p.queued_at")
            .bind(body.project_ids).bind(generations).bind(times).execute(&self.pool).await?;
        Ok(())
    }

    /// Claim pending enrollment only after Supervisor has matched the verified
    /// realm subject, not just a username asserted by the browser.
    pub(crate) async fn claim_pending(&self, actor: &Actor, username: &str, clients: &Clients) -> Result<(), Error> {
        let courses: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT course_id FROM experiment.pending_members
            WHERE lower(student_number)=lower($1) ORDER BY course_id")
            .bind(username).fetch_all(&self.pool).await?;
        if courses.is_empty() { return Ok(()); }
        let users = clients.directory_resolve(&[username.to_owned()]).await?;
        if !users.iter().any(|u| u.issuer==actor.issuer && u.subject_id==actor.subject) { return Ok(()); }
        for course in courses {
            let mut tx = self.pool.begin().await?;
            if sqlx::query("SELECT id FROM experiment.courses WHERE id=$1 AND archived_at IS NULL FOR UPDATE")
                .bind(course).fetch_optional(&mut *tx).await?.is_none() { continue; }
            let rows = sqlx::query("DELETE FROM experiment.pending_members WHERE course_id=$1 AND lower(student_number)=lower($2) RETURNING *")
                .bind(course).bind(username).fetch_all(&mut *tx).await?;
            if let [row] = rows.as_slice() {
                let role: String = row.try_get("role")?;
                let inserted = sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
                    VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                    .bind(Uuid::now_v7()).bind(course).bind(&actor.issuer).bind(&actor.subject).bind(&role).execute(&mut *tx).await?;
                if inserted.rows_affected() == 1 {
                    let section: Option<String> = row.try_get("section")?;
                    sqlx::query("INSERT INTO experiment.roster(id,course_id,issuer,subject_id,student_number,name,section)
                        VALUES($1,$2,$3,$4,$5,$6,$7)")
                        .bind(Uuid::now_v7()).bind(course).bind(&actor.issuer).bind(&actor.subject)
                        .bind(row.try_get::<String,_>("student_number")?).bind(row.try_get::<String,_>("name")?).bind(&section)
                        .execute(&mut *tx).await?;
                    let section_id = section_for(&mut tx,course,section.as_deref()).await?;
                    replace_sections(&mut tx,course,&actor.issuer,&actor.subject,&role,section_id.as_slice()).await?;
                    queue_course(&mut tx,course).await?;
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }
}

pub(crate) async fn section_for(tx: &mut Transaction<'_, Postgres>, course: Uuid, name: Option<&str>) -> Result<Option<Uuid>, Error> {
    let Some(name) = name else { return Ok(None); };
    Ok(Some(sqlx::query_scalar("INSERT INTO experiment.sections(id,course_id,name) VALUES($1,$2,$3)
        ON CONFLICT(course_id,name) DO UPDATE SET name=EXCLUDED.name RETURNING id")
        .bind(Uuid::now_v7()).bind(course).bind(name).fetch_one(&mut **tx).await?))
}
