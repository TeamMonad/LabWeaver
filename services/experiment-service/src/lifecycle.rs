use crate::{Error, store::Actor};
use sqlx::{Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

// A project may contain several workspaces. Only the Workspace created by
// this assignment's own durable command is an edit or deletion target.
pub(crate) const FROM: &str = "experiment.assignments a
    JOIN experiment.releases r ON r.id=a.release_id
    JOIN experiment.labs l ON l.id=r.lab_id
    LEFT JOIN experiment.courses course ON course.id=l.course_id
    LEFT JOIN workspace.classroom_lifecycle w ON w.workspace_id=a.workspace_id AND w.project_id=a.project_id
        AND EXISTS (SELECT 1 FROM experiment.commands origin JOIN experiment.operations o USING(operation_id)
                    WHERE origin.operation_id=w.origin_operation_id AND origin.object_id=a.id
                      AND o.object_id=a.id AND o.project_id=a.project_id AND origin.kind IN ('workspace','reset')
                      AND origin.payload->>'workspaceId'=a.workspace_id::text)";

// The same projection drives the GET affordance and the POST decision. The
// latter runs under the assignment row lock after the idempotency check.
pub(crate) const FIELDS: &str = ", a.status AS assignment_status,a.preview,a.project_id,
    l.project_id AS lab_project,l.course_id,w.status AS workspace_status,
    ($1 OR experiment.teaches(l.course_id,$2,$3,a.subject_issuer,a.subject_id,a.group_id,a.preview)) AS staff,
    (a.group_id IS NULL AND a.subject_issuer=$2 AND a.subject_id=$3 AND
        (l.course_id IS NULL OR experiment.owns_submission(l.course_id,$2,$3,a.subject_issuer,a.subject_id,NULL))) AS personal,
    (course.archived_at IS NULL AND statement_timestamp()>=(r.snapshot->>'opensAt')::timestamptz
        AND statement_timestamp()<GREATEST((r.snapshot->>'dueAt')::timestamptz,(r.snapshot->>'lateUntil')::timestamptz,
           (SELECT x.due_at FROM experiment.extensions x WHERE x.release_id=r.id AND
               ((x.issuer=a.subject_issuer AND x.subject_id=a.subject_id) OR x.group_id=a.group_id)))) AS open,
    (EXISTS(SELECT 1 FROM experiment.commands pending WHERE pending.object_id=a.id
            AND pending.kind IN ('workspace','reset') AND pending.completed_at IS NULL)
     OR EXISTS(SELECT 1 FROM experiment.submissions s WHERE s.assignment_id=a.id AND s.status='freezing')) AS busy,
    (a.workspace_id IS NULL AND a.status='failed' AND EXISTS(
        SELECT 1 FROM experiment.commands failed JOIN experiment.operations o USING(operation_id)
        WHERE failed.object_id=a.id AND o.object_id=a.id AND o.project_id=a.project_id
          AND failed.kind IN ('workspace','reset') AND o.status='failed')
     AND NOT EXISTS(
        SELECT 1 FROM experiment.commands prior JOIN workspace.classroom_lifecycle live ON live.origin_operation_id=prior.operation_id
        WHERE prior.object_id=a.id AND prior.kind IN ('workspace','reset') AND live.status<>'deleted')) AS unprovisioned,
    (l.course_id IS NULL OR EXISTS(SELECT 1 FROM experiment.course_memberships student
        WHERE student.course_id=l.course_id AND student.role='student'
          AND ((a.group_id IS NULL AND student.issuer=a.subject_issuer AND student.subject_id=a.subject_id)
               OR EXISTS(SELECT 1 FROM experiment.group_members gm WHERE gm.group_id=a.group_id
                 AND gm.issuer=student.issuer AND gm.subject_id=student.subject_id)))) AS enrolled";

pub(crate) struct Lifecycle {
    pub status: String,
    pub can_restore: bool,
    pub may_manage: bool,
    pub open: bool,
}

impl Lifecycle {
    pub(crate) fn from_row(row: &PgRow, owned: &[Uuid], writable: &[Uuid]) -> Result<Self, Error> {
        let stored: &str = row.try_get("assignment_status")?;
        let workspace: Option<&str> = row.try_get("workspace_status")?;
        let unprovisioned: bool = row.try_get("unprovisioned")?;
        let status = match (stored, workspace) {
            ("creating" | "deleting" | "expired", _) => stored,
            (_, Some("deleted")) => "workspace_deleted",
            (_, Some("deleting")) => "workspace_deleting",
            (_, Some("stopped")) => "workspace_stopped",
            (_, Some("creating" | "updating" | "upgrading")) => "workspace_updating",
            (_, Some("failed" | "upgrade_failed")) => "workspace_failed",
            (_, Some("ready")) => stored,
            ("failed", None) if unprovisioned => "failed",
            _ => "workspace_unavailable",
        };
        let project: Uuid = row.try_get("project_id")?;
        let standalone = row.try_get::<Option<Uuid>, _>("course_id")?.is_none();
        let staff = row.try_get::<bool, _>("staff")?
            || (standalone && owned.contains(&project) && owned.contains(&row.try_get("lab_project")?));
        let personal = row.try_get::<Option<bool>, _>("personal")?.unwrap_or(false)
            && writable.contains(&project);
        let may_manage = !row.try_get::<bool, _>("preview")? && (staff || personal);
        let open = row.try_get::<Option<bool>, _>("open")?.unwrap_or(false);
        let can_restore = may_manage && open && row.try_get::<bool, _>("enrolled")?
            && !row.try_get::<bool, _>("busy")?
            && (staff || status == "workspace_deleted" || unprovisioned)
            && matches!(status, "ready" | "failed" | "workspace_deleted" | "workspace_stopped" | "workspace_failed");
        Ok(Self { status: status.to_owned(), may_manage, open, can_restore })
    }
}

pub(crate) async fn current(
    tx: &mut Transaction<'_, Postgres>, actor: &Actor, id: Uuid,
) -> Result<Lifecycle, Error> {
    let sql = format!("SELECT a.id {FIELDS} FROM {FROM} WHERE a.id=$4");
    let row = sqlx::query(sqlx::AssertSqlSafe(&*sql))
        .bind(actor.admin).bind(&actor.issuer).bind(&actor.subject).bind(id)
        .fetch_optional(&mut **tx).await?.ok_or_else(Error::not_found)?;
    Lifecycle::from_row(&row, &actor.owned_projects, &actor.writable_projects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use test_support::{TestResult, postgres};

    async fn observation(
        pool: &PgPool, assignment: Uuid, project: Uuid, subject: &str,
    ) -> Result<Lifecycle, Error> {
        let sql = format!("SELECT a.id {FIELDS} FROM {FROM} WHERE a.id=$4");
        let row = sqlx::query(sqlx::AssertSqlSafe(&*sql))
            .bind(false).bind("roster").bind(subject).bind(assignment)
            .fetch_one(pool).await?;
        Lifecycle::from_row(&row, &[], &[project])
    }

    #[tokio::test]
    async fn workspace_origin_and_enrollment_gate_recovery() -> TestResult {
        postgres::run(|pool| async move {
            let [project, course, lab, release, assignment, workspace, operation, cluster, team] =
                std::array::from_fn(|_| Uuid::now_v7());
            sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'course test',$1)")
                .bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'course',$2)")
                .bind(course).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.course_memberships(id,course_id,issuer,subject_id,role)
                VALUES($1,$2,'roster','learner','student'),($3,$2,'roster','staff','teacher')")
                .bind(Uuid::now_v7()).bind(course).bind(Uuid::now_v7()).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,'lab')")
                .bind(lab).bind(course).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot)
                VALUES($1,$2,1,jsonb_build_object('opensAt',now()-interval '1 day','dueAt',now()+interval '1 day'))")
                .bind(release).bind(lab).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,cluster_id,workspace_id,subject_issuer,subject_id,status,billing_project_id)
                VALUES($1,$2,$3,$4,$5,'roster','learner','ready',$3)")
                .bind(assignment).bind(release).bind(project).bind(cluster).bind(workspace).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status)
                VALUES($1,$2,'learner','roster','test',$3,'experimentCreateAssignment','succeeded')")
                .bind(operation).bind(project).bind(assignment).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload,completed_at)
                VALUES($1,'workspace',$2,jsonb_build_object('workspaceId',$3::uuid),now())")
                .bind(operation).bind(assignment).bind(workspace).execute(&pool).await?;
            sqlx::query("INSERT INTO workspace.workspaces(id,project_id,cluster_id,name,parameters,status,origin_service_client,origin_operation_id)
                VALUES($1,$2,$3,'exercise','{}','deleted','labweaver-experiment',$4)")
                .bind(workspace).bind(project).bind(cluster).bind(Uuid::now_v7()).execute(&pool).await?;
            let learner = || observation(&pool,assignment,project,"learner");
            let teacher = || observation(&pool,assignment,project,"staff");
            assert_eq!(learner().await?.status, "workspace_unavailable");
            assert!(!teacher().await?.can_restore);
            sqlx::query("UPDATE workspace.workspaces SET origin_operation_id=$2 WHERE id=$1")
                .bind(workspace).bind(operation).execute(&pool).await?;
            sqlx::query("UPDATE experiment.assignments SET status='failed',workspace_id=NULL WHERE id=$1")
                .bind(assignment).execute(&pool).await?;
            assert!(!learner().await?.can_restore);
            sqlx::query("UPDATE experiment.operations SET status='failed' WHERE operation_id=$1")
                .bind(operation).execute(&pool).await?;
            assert!(learner().await?.can_restore);
            sqlx::query("UPDATE workspace.workspaces SET status='ready' WHERE id=$1")
                .bind(workspace).execute(&pool).await?;
            assert!(!learner().await?.can_restore);
            sqlx::query("UPDATE experiment.operations SET status='succeeded' WHERE operation_id=$1")
                .bind(operation).execute(&pool).await?;
            sqlx::query("UPDATE experiment.assignments SET status='ready',workspace_id=$2 WHERE id=$1")
                .bind(assignment).bind(workspace).execute(&pool).await?;
            for (stored, public, manageable) in [
                ("ready","ready",true),
                ("stopped","workspace_stopped",true),
                ("upgrading","workspace_updating",false),
                ("deleting","workspace_deleting",false),
                ("deleted","workspace_deleted",true),
            ] {
                sqlx::query("UPDATE workspace.workspaces SET status=$2 WHERE id=$1")
                    .bind(workspace).bind(stored).execute(&pool).await?;
                let state = learner().await?;
                assert_eq!(state.status, public);
                assert_eq!(state.can_restore, stored == "deleted");
                assert_eq!(teacher().await?.can_restore, manageable);
            }
            sqlx::query("UPDATE experiment.releases SET snapshot=jsonb_set(snapshot,'{dueAt}',to_jsonb(now()-interval '1 hour')) WHERE id=$1")
                .bind(release).execute(&pool).await?;
            assert!(!learner().await?.can_restore);
            sqlx::query("INSERT INTO experiment.extensions(id,release_id,issuer,subject_id,due_at,reason,granted_by)
                VALUES($1,$2,'roster','learner',now()+interval '1 day','test','staff')")
                .bind(Uuid::now_v7()).bind(release).execute(&pool).await?;
            assert!(learner().await?.can_restore);
            sqlx::query("INSERT INTO experiment.submissions(id,assignment_id,release_id,manifest,status)
                VALUES($1,$2,$3,'[]','freezing')")
                .bind(Uuid::now_v7()).bind(assignment).bind(release).execute(&pool).await?;
            assert!(!learner().await?.can_restore && !teacher().await?.can_restore);
            sqlx::query("UPDATE experiment.submissions SET status='freeze_failed' WHERE assignment_id=$1")
                .bind(assignment).execute(&pool).await?;
            sqlx::query("UPDATE experiment.assignments SET preview=true WHERE id=$1")
                .bind(assignment).execute(&pool).await?;
            assert!(!teacher().await?.can_restore);
            sqlx::query("INSERT INTO experiment.groups(id,course_id,name,project_id) VALUES($1,$2,'team',$3)")
                .bind(team).bind(course).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO experiment.group_members(group_id,issuer,subject_id) VALUES($1,'roster','learner')")
                .bind(team).execute(&pool).await?;
            sqlx::query("UPDATE experiment.assignments SET preview=false,subject_issuer=NULL,subject_id=NULL,group_id=$2 WHERE id=$1")
                .bind(assignment).bind(team).execute(&pool).await?;
            sqlx::query("UPDATE experiment.extensions SET subject_id=NULL,group_id=$2 WHERE release_id=$1")
                .bind(release).bind(team).execute(&pool).await?;
            assert!(!learner().await?.can_restore && teacher().await?.can_restore);
            sqlx::query("UPDATE experiment.courses SET archived_at=now() WHERE id=$1")
                .bind(course).execute(&pool).await?;
            assert!(!teacher().await?.can_restore);
            Ok(())
        }).await
    }
}
