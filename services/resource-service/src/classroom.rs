use crate::{Error, container, network, worker::Worker};
use k8s_openapi::api::core::v1::{ResourceQuota, ResourceQuotaStatus};
use kube::Api;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

// No course identifier from a resource request participates in this join. The
// immutable origin also works before Experiment receives the Workspace reply.
const BIND: &str = "UPDATE resource.resource_locations l SET course_id=e.course_id
    FROM workspace.classroom_origins w JOIN experiment.classroom_origins e
      ON e.operation_id=w.origin_operation_id AND e.project_id=w.project_id AND e.cluster_id=w.cluster_id
    WHERE l.owner_service='workspace' AND l.kind IN ('container','vm') AND l.owner_id=w.workspace_id
      AND l.project_id=w.project_id AND l.cluster_id=w.cluster_id AND l.billing_project_id=e.billing_project_id
      AND l.course_id IS NULL AND l.lifecycle NOT IN ('deleted','deleting')
      AND ($1::uuid IS NULL OR l.resource_id=$1) AND ($2::uuid IS NULL OR l.cluster_id=$2)
      AND ($3::uuid IS NULL OR l.project_id=$3)";

pub(crate) async fn enqueue(tx: &mut Transaction<'_, Postgres>, id: Uuid, op: Uuid, action: &str) -> Result<(), Error> {
    if !matches!(action, "create" | "start") { return Ok(()); }
    let Some(row) = sqlx::query("SELECT lifecycle,plan->>'start' AS boot FROM resource.resource_locations
        WHERE resource_id=$1 AND owner_service='workspace' AND kind IN ('container','vm') FOR UPDATE")
        .bind(id).fetch_optional(&mut **tx).await? else { return Ok(()) };
    sqlx::query(BIND).bind(id).bind(None::<Uuid>).bind(None::<Uuid>).execute(&mut **tx).await?;
    let Some(course) = sqlx::query_scalar::<_,Option<Uuid>>("SELECT course_id FROM resource.resource_locations WHERE resource_id=$1")
        .bind(id).fetch_one(&mut **tx).await? else { return Ok(()) };
    serialize(tx, course).await?;
    crate::pools::course_limits::reserve_execution(tx, id).await?;
    if action == "create" && row.try_get::<Option<&str>,_>("boot")? == Some("false") { return Ok(()); }
    if action == "start" && row.try_get::<&str,_>("lifecycle")? != "stopped" {
        return Err(Error::conflict("Only a stopped classroom machine can start"));
    }
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM resource.operations WHERE object_id=$1
          AND operation_id<>$2 AND status IN ('accepted','running') AND action IN ('start','stop','create','delete'))")
        .bind(id).bind(op).fetch_one(&mut **tx).await? {
        return Err(Error::conflict("Classroom machine has an active operation"));
    }
    sqlx::query("INSERT INTO resource.start_queue(resource_id,operation_id,reason,actor)
        SELECT $1,operation_id,'course_pool_full',jsonb_build_object('issuer',actor_issuer,'subject',actor) FROM resource.operations WHERE operation_id=$2")
        .bind(id).bind(op).execute(&mut **tx).await?;
    sqlx::query("UPDATE resource.operations SET diagnostic_code='course_pool_full' WHERE operation_id=$1")
        .bind(op).execute(&mut **tx).await?;
    Ok(())
}

async fn serialize(tx: &mut Transaction<'_, Postgres>, course: Uuid) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,23))").bind(course).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn cancel_waiting(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<(), Error> {
    let action = sqlx::query_scalar::<_,String>("UPDATE resource.operations o SET status='cancelled',sync_pending=true,
        diagnostic_code=NULL,updated_at=now() FROM resource.start_queue q WHERE q.resource_id=$1 AND q.admitted_at IS NULL
        AND o.operation_id=q.operation_id AND o.status='accepted' RETURNING o.action")
        .bind(id).fetch_optional(&mut **tx).await?;
    if action.as_deref()==Some("create") {
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='stopped' WHERE resource_id=$1 AND lifecycle='creating'")
            .bind(id).execute(&mut **tx).await?;
        sqlx::query("UPDATE resource.resource_projection SET status='stopped' WHERE resource_id=$1")
            .bind(id).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(crate) async fn heartbeat(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO resource.activity(resource_id,last_interactive_at)
        SELECT resource_id,now() FROM resource.resource_locations WHERE resource_id=$1 AND course_id IS NOT NULL
        ON CONFLICT(resource_id) DO UPDATE SET last_interactive_at=now()")
        .bind(id).execute(pool).await?;
    Ok(())
}

pub(crate) async fn idle_recipients(
    pool: &PgPool,
    machine: Uuid,
) -> Result<Vec<(String, String, Uuid)>, Error> {
    let rows = sqlx::query(
        "SELECT DISTINCT s.issuer,s.subject_id,l.owner_id FROM resource.resource_locations l
         JOIN experiment.classroom_students s ON s.workspace_id=l.owner_id AND s.project_id=l.project_id
         WHERE l.resource_id=$1 AND l.course_id IS NOT NULL AND l.lifecycle<>'deleted'",
    ).bind(machine).fetch_all(pool).await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("issuer")?, row.try_get("subject_id")?, row.try_get("owner_id")?)))
        .collect()
}
fn idle_dedupe_key(operation: Uuid, issuer: &str, subject: &str) -> String {
    format!("classroom.idle:{operation}:{issuer}:{subject}")
}
struct PreparedAdmission {
    project_id: Uuid,
    billing_project_id: Uuid,
    kind: String,
    plan: Value,
    spec: Value,
    owner_id: Uuid,
    action: String,
    unprovisioned: bool,
    live_quota: Result<Option<ResourceQuota>, Error>,
    credits: crate::api::PreparedCredits,
}
impl PreparedAdmission {
    fn matches(&self, row: &sqlx::postgres::PgRow) -> Result<bool, Error> {
        Ok(self.project_id == row.try_get::<Uuid, _>("project_id")?
            && self.billing_project_id == row.try_get::<Uuid, _>("billing_project_id")?
            && self.kind == row.try_get::<String, _>("kind")?
            && self.plan == row.try_get::<Value, _>("plan")?
            && self.spec == row.try_get::<Value, _>("spec")?
            && self.owner_id == row.try_get::<Uuid, _>("owner_id")?
            && self.action == row.try_get::<String, _>("action")?
            && self.unprovisioned == row.try_get::<bool, _>("unprovisioned")?)
    }
}
impl Worker {
    pub(crate) async fn notify_idle(&self, operation: Uuid, machine: Uuid) -> Result<(), Error> {
        let students = idle_recipients(&self.store.pool, machine).await?;
        for (issuer, subject, workspace) in students {
            let mut headers = http::HeaderMap::new();
            self.outbound_tokens.bearer_auth_for(&mut headers,"labweaver-supervisor",
                &std::collections::BTreeSet::from(["invoke".into()])).await
                .map_err(|_| Error::unavailable("Notification authentication unavailable"))?;
            let target = self.supervisor_base.join("/internal/v1/notifications")
                .map_err(|_| Error::invalid("Invalid notification endpoint"))?;
            let response = self.outbound_http.post(target).headers(headers)
                .json(&contracts::platform::CreateNotification {
                    dedupe_key: idle_dedupe_key(operation, &issuer, &subject),
                    issuer,subject,kind:"classroom.idle".into(),title:"实验机器因空闲已停止".into(),
                    body:format!("实验环境 {workspace} 中的机器 {machine} 已自动停止。需要使用时可重新启动。"),
                    link:None,email:false,
                }).send().await?;
            if !response.status().is_success() {
                return Err(Error::unavailable("Classroom idle notification refused"));
            }
        }
        Ok(())
    }

    pub(crate) async fn bind_existing_classrooms(&self) -> Result<(), Error> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query(BIND).bind(None::<Uuid>).bind(self.cluster_id).bind(self.project_scope)
            .execute(&mut *tx).await?;
        // Preserve legacy in-flight claims: running operations may already own
        // native objects, so only untouched requests wait for admission.
        sqlx::query(
            "INSERT INTO resource.start_queue(resource_id,operation_id,reason,actor,admitted_at)
             SELECT l.resource_id,o.operation_id,'course_pool_full',l.actor,
                    CASE WHEN o.status='running' THEN o.updated_at END
             FROM resource.resource_locations l JOIN resource.operations o ON o.object_id=l.resource_id
             WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2)
               AND l.course_id IS NOT NULL AND o.status IN ('accepted','running')
               AND ((o.action='start' AND l.lifecycle='stopped')
                 OR (o.action='create' AND l.lifecycle='creating' AND
                     (l.kind='container' OR l.plan->>'start'='true')))
               AND NOT EXISTS(SELECT FROM resource.start_queue q WHERE q.resource_id=l.resource_id)
             ORDER BY o.created_at,o.operation_id ON CONFLICT (resource_id) DO NOTHING",
        ).bind(self.cluster_id).bind(self.project_scope).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn course_queue_tick(&self) -> Result<(), Error> {
        // Avoid locking every waiter each tick on a full course. This is only
        // a candidate filter; admission rechecks capacity under the course lock.
        let rows = sqlx::query(
            "WITH active AS (
               SELECT DISTINCT l.course_id,l.owner_id FROM resource.resource_locations l
               LEFT JOIN resource.start_queue q USING(resource_id) WHERE l.course_id IS NOT NULL
                 AND (l.lifecycle IN ('ready','deleting') OR q.admitted_at IS NOT NULL)
             ), capacity AS (
               SELECT c.id FROM experiment.courses c LEFT JOIN active a ON a.course_id=c.id
               WHERE c.archived_at IS NULL GROUP BY c.id HAVING count(a.owner_id)<c.concurrency_cap
             )
             SELECT q.resource_id,q.operation_id,l.course_id FROM resource.start_queue q
             JOIN resource.resource_locations l USING(resource_id)
             WHERE q.admitted_at IS NULL AND l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2)
               AND (l.course_id IN (SELECT id FROM capacity)
                    OR EXISTS(SELECT FROM active a WHERE a.course_id=l.course_id AND a.owner_id=l.owner_id)
                    OR EXISTS(SELECT FROM workspace.cancelled_classroom_steps s WHERE s.workspace_id=l.owner_id
                              AND s.resource_operation_id=q.operation_id))
             ORDER BY q.ticket")
            .bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        let mut changed = false;
        for row in rows {
            let op = row.try_get("operation_id")?;
            match self.admit_machine(row.try_get("resource_id")?, op, row.try_get("course_id")?).await {
                Ok(admitted) => changed |= admitted,
                Err(error) => {
                    tracing::warn!(event="resource.course_queue.blocked",operation_id=%op,diagnostic_code=error.code);
                    sqlx::query("UPDATE resource.operations SET diagnostic_code=$2,detail=$3 WHERE operation_id=$1 AND status='accepted'
                        AND EXISTS(SELECT FROM resource.start_queue WHERE operation_id=$1 AND admitted_at IS NULL)")
                        .bind(op).bind(error.code).bind(error.detail).execute(&self.store.pool).await?;
                }
            }
        }
        if changed { persistence::wake::notify(&self.store.pool, "lw_reservations").await; }
        Ok(())
    }

    // Network reads happen before the admission transaction; the locked row is
    // rechecked against this snapshot before any write so the transaction stays
    // internally consistent and never borrows a second pool connection.
    async fn prepare_admission(&self, id: Uuid, op: Uuid) -> Result<Option<PreparedAdmission>, Error> {
        let row = sqlx::query(
            "SELECT l.project_id,l.kind,l.plan,l.spec,l.billing_project_id,l.owner_id,l.refs='[]'::jsonb AS unprovisioned,o.action
             FROM resource.resource_locations l JOIN resource.start_queue q USING(resource_id)
             JOIN resource.operations o ON o.operation_id=q.operation_id
             WHERE l.resource_id=$1 AND o.operation_id=$2 AND o.status='accepted'
               AND q.admitted_at IS NULL AND l.lifecycle IN ('creating','stopped')",
        ).bind(id).bind(op).fetch_optional(&self.store.pool).await?;
        let Some(row) = row else { return Ok(None) };
        let project_id: Uuid = row.try_get("project_id")?;
        let billing_project_id: Uuid = row.try_get("billing_project_id")?;
        let kind: String = row.try_get("kind")?;
        let plan: Value = row.try_get("plan")?;
        let spec: Value = row.try_get("spec")?;
        let owner_id: Uuid = row.try_get("owner_id")?;
        let action: String = row.try_get("action")?;
        let unprovisioned: bool = row.try_get("unprovisioned")?;
        let namespace = network::namespace_name(self.stage, project_id);
        let live_quota = Api::<ResourceQuota>::namespaced(self.kube.clone(), &namespace)
            .get_opt("project")
            .await
            .map_err(|error| Error::from(container::CoreError::from(error)));
        let creating = action == "create" || unprovisioned;
        let placement = if creating {
            crate::billing::gpu::Placement::New(&plan)
        } else {
            crate::billing::gpu::Placement::Existing(id)
        };
        let credits = crate::api::prepare_credits(self, &kind, &spec, placement).await;
        Ok(Some(PreparedAdmission {
            project_id,
            billing_project_id,
            kind,
            plan,
            spec,
            owner_id,
            action,
            unprovisioned,
            live_quota,
            credits,
        }))
    }

    async fn admit_machine(&self, id: Uuid, op: Uuid, course: Uuid) -> Result<bool, Error> {
        for _ in 0..2 {
            let Some(prepared) = self.prepare_admission(id, op).await? else { return Ok(false); };
            if let Some(admitted) = admit_prepared(
                &self.store.pool,
                &self.platform.project_defaults,
                self.stage,
                &self.worker_service_account,
                id,
                op,
                course,
                prepared,
            ).await? {
                return Ok(admitted);
            }
        }
        Ok(false)
    }
}
async fn admit_prepared(
    pool: &PgPool,
    defaults: &network::ProjectLimits,
    stage: container::Stage,
    worker_service_account: &str,
    id: Uuid,
    op: Uuid,
    course: Uuid,
    prepared: PreparedAdmission,
) -> Result<Option<bool>, Error> {
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT l.project_id,l.kind,l.plan,l.spec,l.billing_project_id,l.owner_id,l.refs='[]'::jsonb AS unprovisioned,o.action,q.ticket
         FROM resource.resource_locations l JOIN resource.start_queue q USING(resource_id)
         JOIN resource.operations o ON o.operation_id=q.operation_id WHERE l.resource_id=$1 AND o.operation_id=$2
         AND o.status='accepted' AND q.admitted_at IS NULL AND l.lifecycle IN ('creating','stopped') FOR UPDATE OF l,q",
    ).bind(id).bind(op).fetch_optional(&mut *tx).await? else { return Ok(Some(false)) };
    if !prepared.matches(&row)? { return Ok(None); }
    serialize(&mut tx,course).await?;
    let workspace: Uuid = row.try_get("owner_id")?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,25))")
        .bind(workspace).execute(&mut *tx).await?;
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM workspace.cancelled_classroom_steps
        WHERE workspace_id=$1 AND resource_operation_id=$2)")
        .bind(workspace).bind(op).fetch_one(&mut *tx).await? {
        cancel_waiting(&mut tx,id).await?;
        tx.commit().await?;
        return Ok(Some(false));
    }
    // An already admitted environment must be able to finish booting its
    // other members even when the next new environment cannot fit.
    let available: bool = sqlx::query_scalar("WITH active AS (
        SELECT DISTINCT l.owner_id FROM resource.resource_locations l LEFT JOIN resource.start_queue q USING(resource_id)
        WHERE l.course_id=$1 AND (l.lifecycle IN ('ready','deleting') OR q.admitted_at IS NOT NULL))
        SELECT archived_at IS NULL AND (EXISTS(SELECT FROM active WHERE owner_id=$2) OR
          ((SELECT count(*) FROM active)<concurrency_cap AND NOT EXISTS(
            SELECT FROM resource.start_queue q JOIN resource.resource_locations l USING(resource_id)
            WHERE l.course_id=$1 AND q.admitted_at IS NULL AND q.ticket<$3 AND l.owner_id<>$2
            AND NOT EXISTS(SELECT FROM active WHERE owner_id=l.owner_id)))) FROM experiment.courses WHERE id=$1")
        .bind(course).bind(row.try_get::<Uuid,_>("owner_id")?).bind(row.try_get::<i64,_>("ticket")?).fetch_one(&mut *tx).await?;
    if !available { return Ok(Some(false)); }
    crate::pools::course_limits::reserve_execution(&mut tx, id).await?;
    let project_id: Uuid = row.try_get("project_id")?;
    let kind: String = row.try_get("kind")?;
    let plan: Value = row.try_get("plan")?;
    let creating = row.try_get::<&str,_>("action")? == "create" || row.try_get::<bool,_>("unprovisioned")?;
    let PreparedAdmission { billing_project_id, live_quota, credits, .. } = prepared;
    crate::api::admit_credits_in_tx(&mut tx, billing_project_id, credits).await?;
    classroom_quota_in_tx(&mut tx, defaults, stage, worker_service_account, live_quota, project_id, &kind, plan, creating).await?;
    let priority = crate::pools::in_course_window(&mut tx, course, workspace, time::OffsetDateTime::now_utc()).await?;
    sqlx::query("UPDATE resource.resource_locations SET plan=jsonb_set(plan,CASE WHEN kind='vm'
        THEN '{plan,context,in_course_window}'::text[] ELSE '{in_course_window}'::text[] END,to_jsonb($2::boolean)) WHERE resource_id=$1")
        .bind(id).bind(priority).execute(&mut *tx).await?;
    if creating && row.try_get::<&str,_>("action")?=="start" {
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='creating' WHERE resource_id=$1")
            .bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE resource.operations SET request=jsonb_set(request,'{resumeCreate}','true') WHERE operation_id=$1")
            .bind(op).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE resource.start_queue SET admitted_at=now() WHERE operation_id=$1").bind(op).execute(&mut *tx).await?;
    sqlx::query("UPDATE resource.operations SET diagnostic_code=NULL,detail=NULL,updated_at=now() WHERE operation_id=$1")
        .bind(op).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(true))
}
async fn classroom_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    defaults: &network::ProjectLimits,
    stage: container::Stage,
    worker_service_account: &str,
    live: Result<Option<ResourceQuota>, Error>,
    project: Uuid,
    kind: &str,
    plan: Value,
    creating: bool,
) -> Result<(), Error> {
    let (limits,_) = crate::limits::effective_in_tx(tx, defaults, project).await?;
    let live = live?;
    let objects = network::project_objects(stage, project, &limits, worker_service_account)?;
    let desired = objects.iter().find(|o| o.types.as_ref().is_some_and(|t|t.kind=="ResourceQuota")).ok_or_else(||Error::invalid("Project quota absent"))?;
    let mut quota = ResourceQuota::default();
    quota.status = Some(ResourceQuotaStatus {
        hard: Some(serde::Deserialize::deserialize(&desired.data["spec"]["hard"])?),
        used: Some(live.and_then(|q| q.status).and_then(|s|s.used).unwrap_or_default()),
    });
    if kind == "vm" {
        let record: crate::vm::VmRecord = serde_json::from_value(plan)?;
        let spec = record.plan.spec;
        let (vms,gpus): (i64,i64) = sqlx::query_as("SELECT count(*),coalesce(sum((spec->'gpu'->>'count')::int),0) FROM resource.resource_locations
            WHERE project_id=$1 AND resource_id<>$2 AND kind='vm' AND lifecycle NOT IN ('deleted','failed')")
            .bind(project).bind(record.plan.context.resource_id).fetch_one(&mut **tx).await?;
        crate::vm::check_quota(
            &limits,
            u32::try_from(vms).map_err(|_| Error::invalid("Invalid VM allocation"))?,
            u32::try_from(gpus).map_err(|_| Error::invalid("Invalid GPU allocation"))?,
            spec.gpu.map_or(0,|g|g.count),
        )?;
        crate::vm::check_namespace_quota(&quota,spec.cpu,&spec.memory,if creating {spec.system_disk.size_gi_b} else {0})
    } else {
        let plan: container::ContainerPlan = serde_json::from_value(plan)?;
        let rendered = container::render_container(&plan)?;
        crate::worker::check_quota(&quota,&rendered.data["spec"]["template"]["spec"],if creating {plan.profile.disk_gib} else {0})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn idle_recipients_are_empty_when_environment_is_reclaimed() -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let project = Uuid::now_v7();
            sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'classroom-idle',$1)")
                .bind(project)
                .execute(&pool)
                .await?;
            let cluster = Uuid::now_v7();
            sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,'primary','https://api.invalid','credential','ca','https://access.invalid')")
                .bind(cluster)
                .execute(&pool)
                .await?;
            let course = Uuid::now_v7();
            sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id) VALUES($1,'course',$2)")
                .bind(course)
                .bind(project)
                .execute(&pool)
                .await?;
            let lab = Uuid::now_v7();
            sqlx::query("INSERT INTO experiment.labs(id,course_id,project_id,title) VALUES($1,$2,$3,'lab')")
                .bind(lab)
                .bind(course)
                .bind(project)
                .execute(&pool)
                .await?;
            let release = Uuid::now_v7();
            sqlx::query("INSERT INTO experiment.releases(id,lab_id,version,snapshot) VALUES($1,$2,1,'{}')")
                .bind(release)
                .bind(lab)
                .execute(&pool)
                .await?;
            let owner = Uuid::now_v7();
            sqlx::query("INSERT INTO experiment.assignments(id,release_id,project_id,workspace_id,subject_issuer,subject_id,status) VALUES($1,$2,$3,$4,'issuer','student','ready')")
                .bind(Uuid::now_v7())
                .bind(release)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;
            let machine = Uuid::now_v7();
            sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle,course_id) VALUES($1,$2,$2,$3,'workspace',$4,'container','stopped',$5)")
                .bind(machine)
                .bind(project)
                .bind(cluster)
                .bind(owner)
                .bind(course)
                .execute(&pool)
                .await?;
            assert_eq!(
                idle_recipients(&pool, machine).await?,
                vec![("issuer".into(), "student".into(), owner)]
            );
            sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1")
                .bind(machine)
                .execute(&pool)
                .await?;
            assert!(idle_recipients(&pool, machine).await?.is_empty());
            sqlx::query("DELETE FROM resource.resource_locations WHERE resource_id=$1")
                .bind(machine)
                .execute(&pool)
                .await?;
            assert!(idle_recipients(&pool, machine).await?.is_empty());
            Ok(())
        })
        .await
    }
    #[test]
    fn idle_dedupe_key_uses_public_operation_identity() {
        let operation = Uuid::now_v7();
        assert_eq!(
            idle_dedupe_key(operation, "issuer", "student"),
            format!("classroom.idle:{operation}:issuer:student")
        );
    }
    fn classroom_plan(
        resource_id: Uuid,
        cluster_id: Uuid,
        project_id: Uuid,
        owner_id: Uuid,
    ) -> container::ContainerPlan {
        container::ContainerPlan {
            resource_id,
            cluster_id,
            stage: container::Stage::Test,
            owner: container::ResourceOwner {
                project_id,
                owner_service: contracts::resource::OwnerService::Workspace,
                owner_id,
            },
            profile: container::AuthorizedProfile {
                name: "default".into(),
                image_id: Uuid::nil(),
                image: format!("registry.example/ubuntu@sha256:{}", "a".repeat(64)),
                cpu: "100m".into(),
                memory: "128Mi".into(),
                disk_gib: 1,
                storage_class: "local".into(),
                sudo: false,
                docker_mode: contracts::resource::DockerMode::None,
                gpu: None,
                node_group: None,
                egress_policy: "offline".into(),
                egress_direct: false,
                runtime_node_selector: std::collections::BTreeMap::from([(
                    "labweaver.io/runtime".into(),
                    "true".into(),
                )]),
                max_timeout_seconds: 3600,
                toolbox_image: format!("registry.example/toolbox@sha256:{}", "b".repeat(64)),
                docker_mirror: "registry.example".into(),
            },
            spec: container::ContainerSpec::default(),
            max_expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
            mounts: Vec::new(),
            env_revision: 0,
            interfaces: Vec::new(),
            network_annotations: std::collections::BTreeMap::new(),
            in_course_window: false,
        }
    }
    async fn exercise_low_pool_admissions(capacity: u32) -> test_support::TestResult {
        test_support::postgres::run(|pool| async move {
            let project = Uuid::now_v7();
            let cluster = Uuid::now_v7();
            sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'classroom-pool',$1)")
                .bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,$2,'https://api.invalid','credential','ca','https://access.invalid')")
                .bind(cluster).bind(cluster.to_string()).execute(&pool).await?;
            let defaults = network::ProjectLimits {
                cpu: "4".into(),
                memory: "8Gi".into(),
                storage_gib: 50,
                gpu: 0,
                vm_count: 1,
                privileged_containers: false,
            };
            sqlx::query("INSERT INTO resource.project_limits(project_id,cpu,memory,storage_gib,gpu,vm_count,privileged_containers) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(project).bind(&defaults.cpu).bind(&defaults.memory)
                .bind(i32::try_from(defaults.storage_gib)?)
                .bind(i32::try_from(defaults.gpu)?)
                .bind(i32::try_from(defaults.vm_count)?)
                .bind(defaults.privileged_containers)
                .execute(&pool).await?;
            let tasks = usize::try_from(capacity * 2)?;
            let mut prepared = Vec::with_capacity(tasks);
            for _ in 0..tasks {
                let id = Uuid::now_v7();
                let op = Uuid::now_v7();
                let workspace = Uuid::now_v7();
                let course = Uuid::now_v7();
                sqlx::query("INSERT INTO experiment.courses(id,name,billing_project_id,concurrency_cap) VALUES($1,'classroom-pool',$2,100)")
                    .bind(course).bind(project).execute(&pool).await?;
                let plan = serde_json::to_value(classroom_plan(id, cluster, project, workspace))?;
                sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle,course_id,plan,spec) VALUES($1,$2,$2,$3,'workspace',$4,'container','stopped',$5,$6,'{}'::jsonb)")
                    .bind(id).bind(project).bind(cluster).bind(workspace).bind(course).bind(&plan)
                    .execute(&pool).await?;
                sqlx::query("INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status) VALUES($1,$2,'test','test','test',$3,'start','accepted')")
                    .bind(op).bind(project).bind(id).execute(&pool).await?;
                sqlx::query("INSERT INTO resource.start_queue(resource_id,operation_id,reason,actor) VALUES($1,$2,'course_pool_full','{}'::jsonb)")
                    .bind(id).bind(op).execute(&pool).await?;
                let spec = serde_json::json!({});
                prepared.push((
                    id,
                    op,
                    course,
                    PreparedAdmission {
                        project_id: project,
                        billing_project_id: project,
                        kind: "container".into(),
                        plan,
                        spec: spec.clone(),
                        owner_id: workspace,
                        action: "start".into(),
                        unprovisioned: true,
                        live_quota: Ok(None),
                        credits: crate::api::PreparedCredits::base("container", &spec),
                    },
                ));
            }
            let low = sqlx::postgres::PgPoolOptions::new()
                .max_connections(capacity)
                .connect_with(pool.connect_options().as_ref().clone())
                .await?;
            let outcomes = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                futures_util::future::join_all(prepared.into_iter().map(|(id, op, course, prepared)| {
                    let low = low.clone();
                    let defaults = defaults.clone();
                    async move {
                        admit_prepared(
                            &low, &defaults, container::Stage::Test, "resource-worker",
                            id, op, course, prepared,
                        ).await
                    }
                })).await
            }).await.map_err(|_| "classroom admission deadlocked on its low-capacity pool")?;
            for outcome in outcomes {
                assert_eq!(outcome?, Some(true));
            }
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM resource.start_queue WHERE admitted_at IS NULL",
            ).fetch_one(&pool).await?;
            assert_eq!(waiting, 0);
            Ok(())
        }).await
    }
    #[tokio::test]
    async fn admissions_use_the_existing_transaction_at_api_pool_depth() -> test_support::TestResult {
        exercise_low_pool_admissions(4).await
    }
    #[tokio::test]
    async fn admissions_use_the_existing_transaction_at_worker_pool_depth() -> test_support::TestResult {
        exercise_low_pool_admissions(6).await
    }
}
