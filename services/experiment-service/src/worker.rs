use crate::{Error, client::Clients, store::Store, validation};
use contracts::{
    experiment::{EvaluationResult, PublishRelease, TestStatus, Verdict},
    resource::{Artifact, CreateResource, OwnerService, Page, ResourceKind, ResourceOwner},
};
use http::Method;
use resource_client::Authorization;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
pub fn task_request(
    attempt: Uuid,
    project: Uuid,
    cluster: Uuid,
    inputs: &Value,
    release: &PublishRelease,
) -> Result<CreateResource, Error> {
    let files = inputs.as_array().ok_or_else(|| Error::conflict("Missing frozen manifest"))?;
    let mut expected = release.grader.input_paths.iter().map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    if files.is_empty() || files.len() != expected.len() || files.iter().any(|file| {
        !file["path"].as_str().is_some_and(|path| expected.remove(path))
            || file["size"].as_u64().is_none_or(|size| size == 0)
            || uuid(&file["artifactId"]).is_err()
            || file["sha256"].as_str().is_none_or(|digest| digest.parse::<persistence::Sha256Digest>().is_err())
    }) {
        return Err(Error::conflict("Frozen files do not match the release's required inputs"));
    }
    Ok(CreateResource {
        project_id: project,
        cluster_id: cluster,
        owner: ResourceOwner {
            project_id: project,
            owner_service: OwnerService::Experiment,
            owner_id: attempt,
        },
        kind: ResourceKind::Task,
        spec: json!({"image":release.grader.image,"argv":release.grader.argv,"env":{},
            "resources":{"cpu":release.grader.resources.cpu,"memory":release.grader.resources.memory},
            "timeoutSeconds":release.grader.timeout_seconds,"inputArtifacts":inputs,
            "outputPaths":[release.grader.result_path],"queue":"evaluation",
            "evaluation":{"attemptId":attempt,"materials":release.materials,
                "resultPath":release.grader.result_path,"studentUid":1000,"backoffLimit":0}}),
    })
}
fn protocol_failed(detail: &'static str) -> Error {
    Error::new(http::StatusCode::CONFLICT, "protocol_failed", detail)
}
fn failure_status(reason: &str) -> &'static str {
    match reason {
        "Cancelled" => "cancelled",
        "DeadlineExceeded" => "timed_out",
        "OOMKilled" | "NonZeroExit" => "runtime_failed",
        _ => "infrastructure_failed",
    }
}
#[derive(Debug)]
enum VerifiedResult {
    Grade(EvaluationResult),
    Review(EvaluationResult),
}
fn evidence_marker(text: &str) -> bool {
    text == "invalidEvidence" || text.starts_with("invalidEvidence:")
}
fn route_outcome(result: &EvaluationResult) -> bool {
    let [test] = result.tests.as_slice() else {
        return false;
    };
    test.name == "static_route"
        && result.score.max == "100"
        && matches!(
            (&result.verdict, &test.status, result.score.earned.as_str()),
            (&Verdict::Accepted, &TestStatus::Passed, "100")
                | (&Verdict::WrongAnswer, &TestStatus::Failed, "0")
        )
}
fn verified_result(artifact: &Artifact, bytes: &[u8], probe: bool) -> Result<VerifiedResult, Error> {
    if bytes.len() as u64 != artifact.size
        || persistence::Sha256Digest::of_bytes(bytes).to_string() != artifact.sha256
    {
        return Err(protocol_failed("Grader result size or checksum mismatch"));
    }
    let result: EvaluationResult = contracts::parse_strict_json(bytes)
        .map_err(|_| protocol_failed("Missing or malformed result JSON"))?;
    if evidence_marker(&result.feedback)
        || result.tests.is_empty()
        || result.tests.iter().any(|test| test.feedback.as_deref().is_some_and(evidence_marker))
        || (probe && !route_outcome(&result))
        || validation::decimal(&result.score.max).is_ok_and(|max| max.is_zero())
    {
        return Ok(VerifiedResult::Review(result));
    }
    validation::result(&result).map_err(|_| protocol_failed("Invalid grader result"))?;
    Ok(VerifiedResult::Grade(result))
}
struct Claimed {
    op: Uuid,
    id: Uuid,
    lease: Uuid,
    kind: String,
    payload: Value,
}
impl Store {
    pub async fn tick(&self, c: &Clients) -> Result<(), Error> {
        self.tick_batch(c, 1).await
    }
    pub async fn tick_batch(&self, c: &Clients, max_commands: usize) -> Result<(), Error> {
        if let Err(e) = self.sync_operations(c).await {
            tracing::error!(
                event = "experiment.operation_projection.pending",
                diagnostic_code = e.code
            );
        }
        if let Err(error) = self.sync_projects(c, None).await {
            tracing::error!(event = "experiment.membership_sync.pending", diagnostic_code = error.code);
        }
        if let Err(error) = self.notify_reviews(c).await {
            tracing::error!(event = "experiment.review_notification.pending", diagnostic_code = error.code);
        }
        self.expire_previews().await?;
        let batch_limit = i64::try_from(max_commands.max(1)).unwrap_or(1);
        let lease = Uuid::now_v7();
        let rows = sqlx::query(
            "UPDATE experiment.commands SET lease_token=$1,lease_until=now()+interval '90 seconds'
             WHERE operation_id IN (
               SELECT operation_id FROM experiment.commands
               WHERE completed_at IS NULL AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<now())
               ORDER BY next_attempt_at,operation_id FOR UPDATE SKIP LOCKED LIMIT $2
             ) RETURNING *",
        )
        .bind(lease)
        .bind(batch_limit)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        if rows.len() == 1 {
            return self.run_claimed(c, &rows[0], lease).await;
        }
        let mut tasks = tokio::task::JoinSet::new();
        for row in rows {
            let store = self.clone();
            let clients = c.clone();
            tasks.spawn(async move { store.run_claimed(&clients, &row, lease).await });
        }
        let mut first_error = None;
        while let Some(joined) = tasks.join_next().await {
            if let Ok(Err(error)) = joined && first_error.is_none() {
                first_error = Some(error);
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }
    async fn run_claimed(
        &self,
        c: &Clients,
        row: &sqlx::postgres::PgRow,
        lease: Uuid,
    ) -> Result<(), Error> {
        let mut work = Claimed {
            op: row.try_get("operation_id")?,
            id: row.try_get("object_id")?,
            lease,
            kind: row.try_get("kind")?,
            payload: row.try_get("payload")?,
        };
        sqlx::query("UPDATE experiment.operations SET status='running',sync_pending=true,updated_at=now() WHERE operation_id=$1 AND status='accepted'").bind(work.op).execute(&self.pool).await?;
        let result = tokio::time::timeout(std::time::Duration::from_mins(1), async {
            match work.kind.as_str() {
                "workspace" => self.workspace_tick(c, &mut work).await,
                "freeze" => self.freeze_tick(c, &mut work).await,
                "evaluate" => self.evaluation_tick(c, &mut work).await,
                "cancel" => self.cancel_tick(c, &mut work).await,
                "expire_preview" => self.delete_preview_tick(c, &mut work).await,
                "reset" => self.reset_tick(c, &mut work).await,
                "archive" => self.archive_tick(c, &mut work).await,
                _ => Err(Error::invalid("Unknown durable command")),
            }
        })
        .await
        .unwrap_or_else(|_| {
            Err(Error::new(
                http::StatusCode::SERVICE_UNAVAILABLE,
                "cluster_unavailable",
                "Downstream operation observation timed out",
            ))
        });
        match result {
            Ok(Some(value)) => {
                let status = if work.kind == "evaluate" {
                    match value["status"].as_str() {
                        Some("cancelled") => "cancelled",
                        Some("infrastructure_failed" | "runtime_failed" | "timed_out" | "manual_review") => "failed",
                        _ => "succeeded",
                    }
                } else {
                    "succeeded"
                };
                self.finish(&work, status, value).await?;
            }
            Ok(None) => self.release(&work).await?,
            Err(e) if work.kind == "evaluate"
                && (matches!(e.code.as_str(), "invalid_evidence" | "protocol_failed")
                    || (work.payload["graderTemplate"] == "vm_probe"
                        && (!e.status.is_server_error() || e.code == "capability_unavailable"))) =>
            {
                let result = self.require_review(work.id, None).await?;
                self.finish(&work, "failed", result).await?;
            }
            Err(e) if e.status.is_server_error() && e.code != "capability_unavailable" => {
                self.release(&work).await?;
                return Err(e);
            }
            Err(e) => {
                let body = json!({"diagnosticCode":e.code,"detail":e.detail});
                let mut tx = self.pool.begin().await?;
                if work.kind == "evaluate" {
                    sqlx::query("UPDATE experiment.evaluation_attempts SET status='infrastructure_failed',diagnostic_code=$2 WHERE id=$1 AND status IN ('accepted','queued','running')").bind(work.id).bind(&e.code).execute(&mut *tx).await?;
                } else if work.kind == "freeze" {
                    sqlx::query(
                        "UPDATE experiment.submissions SET status='freeze_failed' WHERE id=$1",
                    )
                    .bind(work.id)
                    .execute(&mut *tx)
                    .await?;
                } else if matches!(work.kind.as_str(), "workspace" | "reset") {
                    sqlx::query("UPDATE experiment.assignments SET status='failed' WHERE id=$1 AND status='creating'")
                        .bind(work.id)
                        .execute(&mut *tx)
                        .await?;
                }
                tx.commit().await?;
                self.finish(&work, "failed", body).await?;
            }
        }
        Ok(())
    }
    async fn release(&self, w: &Claimed) -> Result<(), Error> {
        sqlx::query("UPDATE experiment.commands SET payload=$3,lease_until=NULL,lease_token=NULL,next_attempt_at=now()+interval '2 seconds' WHERE operation_id=$1 AND lease_token=$2").bind(w.op).bind(w.lease).bind(&w.payload).execute(&self.pool).await?;
        Ok(())
    }
    async fn finish(&self, w: &Claimed, status: &str, result: Value) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        let changed=sqlx::query("UPDATE experiment.commands SET completed_at=now(),payload=$3,lease_until=NULL WHERE operation_id=$1 AND lease_token=$2 AND completed_at IS NULL").bind(w.op).bind(w.lease).bind(&w.payload).execute(&mut *tx).await?.rows_affected();
        if changed == 1 {
            sqlx::query("UPDATE experiment.operations SET status=$2,result=$3,sync_pending=true,updated_at=now() WHERE operation_id=$1").bind(w.op).bind(status).bind(result).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn ensure_enrollment(&self, c: &Clients, w: &Claimed, project: Uuid) -> Result<(), Error> {
        if w.payload["courseId"].is_null() || w.payload["preview"] == true {
            return Ok(());
        }
        self.sync_projects(c, Some(project)).await?;
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM experiment.course_project_access ca
             WHERE ca.project_id=$1 AND ca.course_id=$2 AND ca.role='student')",
        ).bind(project).bind(uuid(&w.payload["courseId"])?).fetch_one(&self.pool).await?;
        if !live {
            return Err(Error::conflict("Assignment no longer has an enrolled student"));
        }
        Ok(())
    }
    async fn workspace_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        if w.payload["workspaceId"].is_null() {
            let request: contracts::workspace::CreateWorkspace =
                serde_json::from_value(w.payload["workspaceRequest"].clone())?;
            self.ensure_enrollment(c, w, request.project_id).await?;
            let response = c
                .workspace(
                    Method::POST,
                    "/api/v1/workspaces",
                    Some(&request),
                    w.op,
                    Some(&w.op.to_string()),
                )
                .await?;
            let id = uuid(&response["workspaceId"])?;
            // A caller can also create a Workspace in this project. A replay
            // on that caller's idempotency scope is not proof of origin.
            let attached = sqlx::query(
                "WITH bound AS (
                    UPDATE experiment.commands c SET payload=jsonb_set(c.payload,'{workspaceId}',to_jsonb($4::uuid))
                    FROM workspace.classroom_lifecycle origin
                    WHERE c.operation_id=$1 AND c.lease_token=$2 AND c.completed_at IS NULL
                      AND c.lease_until>now() AND c.object_id=$3 AND origin.origin_operation_id=c.operation_id
                      AND origin.workspace_id=$4 AND origin.project_id=$5
                    RETURNING c.object_id
                 )
                 UPDATE experiment.assignments a SET workspace_id=$4 FROM bound
                 WHERE a.id=bound.object_id AND a.project_id=$5 AND a.status='creating'",
            ).bind(w.op).bind(w.lease).bind(w.id).bind(id).bind(request.project_id)
                .execute(&self.pool).await?;
            if attached.rows_affected() != 1 {
                return Err(Error::conflict("Workspace did not match the active assignment operation"));
            }
            w.payload["workspaceId"] = json!(id);
        }
        let id = uuid(&w.payload["workspaceId"])?;
        let response = c
            .workspace::<()>(
                Method::GET,
                &format!("/api/v1/workspaces/{id}"),
                None,
                w.op,
                None,
            )
            .await?;
        match response["status"].as_str() {
            Some("ready" | "running" | "stopped") => {
                let changed = sqlx::query("UPDATE experiment.assignments SET status='ready'
                    WHERE id=$1 AND workspace_id=$2 AND status IN ('creating','ready')")
                    .bind(w.id).bind(id).execute(&self.pool).await?;
                if changed.rows_affected() != 1 {
                    return Err(Error::conflict("Assignment no longer owns this Workspace"));
                }
                let mut result = json!({"assignmentId":w.id,"workspaceId":id});
                if w.kind == "reset" {
                    result["reset"] = Value::Bool(true);
                }
                Ok(Some(result))
            }
            Some("failed" | "creation_failed" | "deleted" | "upgrade_failed") => Err(Error::new(
                http::StatusCode::CONFLICT,
                "resource_creation_failed",
                "Assignment Workspace failed to create",
            )),
            _ => Ok(None),
        }
    }
    async fn freeze_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        let resource = uuid(&w.payload["resourceId"])?;
        let observed = c
            .resources
            .get(resource, Authorization::Continuation(w.op))
            .await?;
        if observed.owner.owner_service != OwnerService::Workspace
            || observed.owner.owner_id != uuid(&w.payload["workspaceId"])?
            || observed.project_id != uuid(&w.payload["projectId"])?
        {
            return Err(Error::not_found());
        }
        let request: contracts::resource::PublishArtifacts =
            serde_json::from_value(w.payload["resourceRequests"][0]["body"].clone())?;
        let frozen = c
            .resources
            .publish_artifacts(
                resource,
                &request,
                &w.op.to_string(),
                Authorization::Continuation(w.op),
            )
            .await?;
        if frozen.items.len() != request.paths.len() {
            return Err(Error::conflict(
                "Resource did not freeze every selected file",
            ));
        }
        let mut manifest = Vec::new();
        let mut selected: std::collections::BTreeSet<_> =
            request.paths.iter().map(String::as_str).collect();
        for item in frozen.items {
            if item.resource_id != resource
                || item.project_id != observed.project_id
                || item.size == 0
                || !selected.remove(item.name.as_str())
                || item.sha256.parse::<persistence::Sha256Digest>().is_err()
            {
                return Err(Error::conflict("Frozen file is empty or its identity does not match"));
            }
            manifest.push(json!({"artifactId":item.artifact_id,"path":item.name,"size":item.size,"sha256":item.sha256}));
        }
        let first = manifest
            .first()
            .ok_or_else(|| Error::conflict("Empty frozen submission"))?;
        let artifact = uuid(&first["artifactId"])?;
        let evaluation = self
            .complete_freeze(w.id, artifact, json!(manifest), w.op)
            .await?;
        Ok(Some(
            json!({"submissionId":w.id,"artifactId":artifact,"manifest":manifest,"evaluationId":evaluation}),
        ))
    }
    async fn evaluation_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        let row = sqlx::query(
            "SELECT e.cancel_requested,e.status,e.diagnostic_code,r.routing_approved,
                    COALESCE(r.snapshot->>'graderTemplate',r.grader_template) AS grader_template
             FROM experiment.evaluation_attempts e JOIN experiment.releases r ON r.id=e.target_release_id
             WHERE e.id=$1",
        )
        .bind(w.id)
        .fetch_one(&self.pool)
        .await?;
        let status: String = row.try_get("status")?;
        if !["accepted", "queued", "running", "cancelling"].contains(&status.as_str()) {
            return Ok(Some(
                json!({"attemptId":w.id,"status":status,"diagnosticCode":row.try_get::<Option<String>,_>("diagnostic_code")?}),
            ));
        }
        if row.try_get::<bool, _>("cancel_requested")? && w.payload["resourceOperationId"].is_null()
        {
            sqlx::query("UPDATE experiment.evaluation_attempts SET status='cancelled',diagnostic_code='cancelled' WHERE id=$1").bind(w.id).execute(&self.pool).await?;
            return Ok(Some(json!({"attemptId":w.id,"status":"cancelled"})));
        }
        let template: Option<&str> = row.try_get("grader_template")?;
        let probe = template == Some("vm_probe");
        if w.payload["graderTemplate"].as_str().is_some_and(|requested| Some(requested) != template) {
            return Ok(Some(self.require_review(w.id, None).await?));
        }
        if probe && (!row.try_get::<bool, _>("routing_approved")?
            || w.payload["routingSample"] != true
            || w.payload["workspaceId"].is_null())
        {
            return Ok(Some(self.require_review(w.id, None).await?));
        }
        // In-flight commands created before the release preflight have no
        // template discriminator. Recover it from the immutable target release.
        if w.payload["graderTemplate"].is_null() {
            w.payload["graderTemplate"] = json!(template);
            self.save_payload(w).await?;
        }
        if w.payload["resourceOperationId"].is_null() {
            let request: CreateResource =
                serde_json::from_value(w.payload["resourceRequests"][0]["body"].clone())?;
            let accepted = c
                .resources
                .create(
                    &request,
                    &w.id.to_string(),
                    Authorization::Continuation(w.op),
                )
                .await?;
            w.payload["resourceOperationId"] = json!(accepted.operation_id);
            self.save_payload(w).await?;
        }
        let resource_op = c
            .resources
            .operation(
                uuid(&w.payload["resourceOperationId"])?,
                Authorization::Continuation(w.op),
            )
            .await?;
        if matches!(
            resource_op.status,
            contracts::platform::OperationStatus::Failed
        ) {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                resource_op
                    .diagnostic_code
                    .unwrap_or_else(|| "resource_creation_failed".into()),
                resource_op
                    .detail
                    .unwrap_or_else(|| "Evaluation Task creation failed".into()),
            ));
        }
        let resource_id = resource_op.resource_id;
        sqlx::query("UPDATE experiment.evaluation_attempts SET resource_id=$2,status=CASE WHEN status='accepted' THEN 'queued' ELSE status END WHERE id=$1").bind(w.id).bind(resource_id).execute(&self.pool).await?;
        let resource = c
            .resources
            .get(resource_id, Authorization::Continuation(w.op))
            .await?;
        if resource.resource_id != resource_id
            || resource.kind != ResourceKind::Task
            || resource.owner.owner_service != OwnerService::Experiment
            || resource.owner.owner_id != w.id
            || resource.project_id != uuid(&w.payload["resourceRequests"][0]["body"]["projectId"])?
        {
            return Err(Error::not_found());
        }
        let observation = resource.observation.as_ref();
        let phase = observation.and_then(|task| task.phase.as_deref());
        match phase {
            Some("succeeded") => {
                if probe && observation.and_then(|o| o.reason.as_deref()) != Some("VerifiedEvidence") {
                    return Ok(Some(self.require_review(w.id, None).await?));
                }
            }
            Some("failed" | "cancelled") => {
                let reason = if phase == Some("cancelled") {
                    "Cancelled"
                } else {
                    observation.and_then(|task| task.reason.as_deref()).unwrap_or("JobFailed")
                };
                if matches!(reason, "invalid_evidence" | "protocol_failed")
                    || (probe && reason != "Cancelled")
                {
                    return Ok(Some(self.require_review(w.id, None).await?));
                }
                let status = failure_status(reason);
                sqlx::query("UPDATE experiment.evaluation_attempts SET status=$2,diagnostic_code=$3 WHERE id=$1")
                    .bind(w.id).bind(status).bind(reason).execute(&self.pool).await?;
                return Ok(Some(json!({"attemptId":w.id,"status":status,"diagnosticCode":reason})));
            }
            _ => {
                sqlx::query("UPDATE experiment.evaluation_attempts SET status=CASE WHEN $2 THEN 'running' ELSE 'queued' END WHERE id=$1 AND status IN ('accepted','queued','running')")
                    .bind(w.id).bind(phase == Some("running")).execute(&self.pool).await?;
                return Ok(None);
            }
        }

        // Resource publishes outputs after observing Job completion. Never trust
        // annotations or search by name outside this attempt's own Task.
        let auth = Authorization::Continuation(w.op);
        let response = c.resources.request(Method::GET,
            &format!("/api/v1/resources/{resource_id}/artifacts"), auth)
            .await?.send().await.map_err(|_| crate::downstream())?;
        let page: Page<Artifact> = resource_client::ResourceClient::decode(response).await?;
        if page.items.is_empty() {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            if let Some(start) = w.payload["awaitingOutputSince"].as_i64() {
                if now - start >= 120 {
                    return Err(protocol_failed("Completed grader did not publish a result"));
                }
            } else {
                w.payload["awaitingOutputSince"] = json!(now);
            }
            return Ok(None);
        }
        let [artifact] = page.items.as_slice() else {
            return Err(protocol_failed("Expected exactly one grader result"));
        };
        let expected = &w.payload["resourceRequests"][0]["body"]["spec"]["evaluation"]["resultPath"];
        const MAX_RESULT: u64 = 2 * 1024 * 1024;
        if page.next_cursor.is_some() || artifact.resource_id != resource_id
            || artifact.project_id != resource.project_id
            || expected.as_str() != Some(artifact.name.as_str())
            || !(1..=MAX_RESULT).contains(&artifact.size)
        {
            return Err(protocol_failed("Unexpected grader result identity or size"));
        }
        let mut response = c.resources.request(Method::GET,
            &format!("/api/v1/artifacts/{}/download", artifact.artifact_id), auth)
            .await?.send().await.map_err(|_| crate::downstream())?;
        if response.status() != http::StatusCode::OK {
            if response.status().is_server_error() {
                return Err(crate::downstream());
            }
            return Err(protocol_failed("Grader result download was not authorized"));
        }
        let mut bytes = Vec::with_capacity(artifact.size as usize);
        while let Some(chunk) = response.chunk().await.map_err(|_| crate::downstream())? {
            if bytes.len() + chunk.len() > artifact.size as usize {
                return Err(protocol_failed("Grader result exceeds declared size"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let result = match verified_result(artifact, &bytes, probe)? {
            VerifiedResult::Review(report) => {
                return Ok(Some(self.require_review(w.id, Some(report)).await?));
            }
            VerifiedResult::Grade(result) => result,
        };
        sqlx::query("UPDATE experiment.evaluation_attempts SET status='valid',result=$2,diagnostic_code=NULL WHERE id=$1 AND status IN ('accepted','queued','running','cancelling')")
            .bind(w.id).bind(sqlx::types::Json(result)).execute(&self.pool).await?;
        Ok(Some(json!({"attemptId":w.id,"status":"valid"})))
    }
    async fn require_review(&self, attempt: Uuid, report: Option<EvaluationResult>) -> Result<Value, Error> {
        // Keep the untrusted report outside the public result. One statement
        // also durably queues notifications for both migrated and new attempts.
        sqlx::query(
            "WITH rejected AS (
                UPDATE experiment.evaluation_attempts SET status='manual_review',result=NULL,
                    diagnostic_code='invalid_evidence',published_at=NULL
                WHERE id=$1 AND status IN ('accepted','queued','running','cancelling') RETURNING id
             ) INSERT INTO experiment.evidence_reviews(attempt_id,original_result)
               SELECT id,$2 FROM rejected",
        ).bind(attempt).bind(report.map(sqlx::types::Json)).execute(&self.pool).await?;
        Ok(json!({"attemptId":attempt,"status":"manual_review","diagnosticCode":"invalid_evidence"}))
    }
    async fn notify_reviews(&self, clients: &Clients) -> Result<(), Error> {
        // Resolve current membership and section coverage at delivery, not from
        // the original command. No grade or private evidence belongs in a notice.
        let pending: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT e.id,r.lab_id,e.status FROM experiment.evidence_reviews v
             JOIN experiment.evaluation_attempts e ON e.id=v.attempt_id
             JOIN experiment.releases r ON r.id=e.source_release_id
             WHERE v.notified_status IS DISTINCT FROM e.status
               AND e.status IN ('manual_review','manually_graded')
             ORDER BY v.recorded_at,e.id LIMIT 5",
        ).fetch_all(&self.pool).await?;
        for (id, lab, status) in pending {
            let recipients: Vec<(String,String)> = sqlx::query_as(
                "SELECT m.issuer,m.subject_id FROM experiment.evaluation_attempts e
                 JOIN experiment.submissions s ON s.id=e.submission_id
                 JOIN experiment.assignments a ON a.id=s.assignment_id
                 JOIN experiment.releases r ON r.id=e.source_release_id
                 JOIN experiment.labs l ON l.id=r.lab_id
                 JOIN experiment.courses c ON c.id=l.course_id AND c.archived_at IS NULL
                 JOIN experiment.course_memberships m ON m.course_id=c.id
                 WHERE e.id=$1 AND e.status=$2 AND NOT a.preview AND
                    (experiment.teaches(c.id,m.issuer,m.subject_id,a.subject_issuer,a.subject_id,a.group_id,false)
                    OR experiment.owns_submission(c.id,m.issuer,m.subject_id,a.subject_issuer,a.subject_id,a.group_id))",
            ).bind(id).bind(&status).fetch_all(&self.pool).await?;
            let (title, body) = if status == "manual_review" {
                ("实验评测待人工复核", "评测证据无效，未计入自动成绩。请由负责教师或助教复核，无需重复提交。")
            } else {
                ("实验评测已人工复核", "教师或助教已完成复核，成绩按课程发布规则显示。")
            };
            for (issuer, subject) in recipients {
                let recipient = persistence::Sha256Digest::of_canonical(&(&issuer, &subject))
                    .map_err(|_| Error::invalid("Invalid notification identity"))?;
                clients.notify(&json!({
                    "issuer":issuer,"subject":subject,"kind":"experiment.evidence_review",
                    "title":title,"body":body,"email":false,
                    "link":format!("/experiments/evaluations/{id}?experimentId={lab}"),
                    "dedupeKey":format!("experiment.review:{id}:{status}:{recipient}")
                })).await?;
            }
            sqlx::query(
                "UPDATE experiment.evidence_reviews v SET notified_status=$2
                 FROM experiment.evaluation_attempts e WHERE v.attempt_id=$1 AND e.id=v.attempt_id AND e.status=$2",
            ).bind(id).bind(status).execute(&self.pool).await?;
        }
        Ok(())
    }
    async fn save_payload(&self, w: &Claimed) -> Result<(), Error> {
        let n=sqlx::query("UPDATE experiment.commands SET payload=$3 WHERE operation_id=$1 AND lease_token=$2 AND lease_until>now()").bind(w.op).bind(w.lease).bind(&w.payload).execute(&self.pool).await?.rows_affected();
        if n != 1 {
            return Err(Error::conflict("Command lease changed"));
        }
        Ok(())
    }
    async fn cancel_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        let row = sqlx::query("SELECT status,resource_id FROM experiment.evaluation_attempts WHERE id=$1")
            .bind(w.id).fetch_one(&self.pool).await?;
        let status: String = row.try_get("status")?;
        if !["accepted", "queued", "running", "cancelling"].contains(&status.as_str()) {
            return Ok(Some(json!({"attemptId":w.id,"status":status})));
        }
        let Some(resource) = row.try_get::<Option<Uuid>, _>("resource_id")? else {
            return Ok(None);
        };
        if w.payload["stopOperationId"].is_null() {
            w.payload["resourceId"] = json!(resource);
            w.payload["resourceRequests"] = json!([{"method":"POST","routeTemplate":"/api/v1/resources/{id}/stop","pathParameters":{"id":resource},"body":null}]);
            self.save_payload(w).await?;
            let response = c.resources.request(Method::POST,
                &format!("/api/v1/resources/{resource}/stop"), Authorization::Continuation(w.op))
                .await?.header("Idempotency-Key", w.op.to_string()).send().await
                .map_err(|_| crate::downstream())?;
            let stop: contracts::resource::AcceptedOperation =
                resource_client::ResourceClient::decode(response).await?;
            w.payload["stopOperationId"] = json!(stop.operation_id);
            self.save_payload(w).await?;
        }
        let stop = c.resources.operation(uuid(&w.payload["stopOperationId"])?,
            Authorization::Continuation(w.op)).await?;
        if stop.status == contracts::platform::OperationStatus::Failed {
            return Err(Error::conflict("Evaluation task could not be stopped"));
        }
        // evaluation_tick observes the Task's actual terminal phase. A task
        // that completed before the stop won the race must keep its result.
        Ok(None)
    }
    async fn expire_previews(&self) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE experiment.assignments SET status='expired' WHERE preview AND expires_at<=now() AND status='failed' AND workspace_id IS NULL").execute(&mut *tx).await?;
        let row=sqlx::query("SELECT a.id,a.workspace_id,o.actor,o.actor_issuer,o.client_id,o.scope,o.billing_project_id,a.project_id FROM experiment.assignments a JOIN experiment.operations o ON o.object_id=a.id AND o.action='experimentPreview' WHERE a.preview AND a.expires_at<=now() AND a.status IN ('ready','creating','failed') AND a.workspace_id IS NOT NULL FOR UPDATE OF a SKIP LOCKED LIMIT 1").fetch_optional(&mut *tx).await?;
        if let Some(row) = row {
            let id: Uuid = row.try_get("id")?;
            sqlx::query("UPDATE experiment.commands SET completed_at=now() WHERE object_id=$1 AND kind='workspace' AND completed_at IS NULL").bind(id).execute(&mut *tx).await?;
            sqlx::query("UPDATE experiment.operations SET status='cancelled',result=jsonb_build_object('reason','preview_expired'),sync_pending=true WHERE object_id=$1 AND action='experimentPreview' AND status IN ('accepted','running')").bind(id).execute(&mut *tx).await?;
            let op = Uuid::now_v7();
            sqlx::query("INSERT INTO experiment.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,scope,billing_project_id) VALUES($1,$2,$3,$4,$5,$6,'expirePreview','accepted',$7,$8)").bind(op).bind(row.try_get::<Uuid,_>("project_id")?).bind(row.try_get::<String,_>("actor")?).bind(row.try_get::<String,_>("actor_issuer")?).bind(row.try_get::<String,_>("client_id")?).bind(id).bind(row.try_get::<Value,_>("scope")?).bind(row.try_get::<Uuid,_>("billing_project_id")?).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO experiment.commands(operation_id,kind,object_id,payload) VALUES($1,'expire_preview',$2,$3)").bind(op).bind(id).bind(json!({"workspaceId":row.try_get::<Uuid,_>("workspace_id")?})).execute(&mut *tx).await?;
            sqlx::query("UPDATE experiment.assignments SET status='deleting' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn delete_preview_tick(
        &self,
        c: &Clients,
        w: &mut Claimed,
    ) -> Result<Option<Value>, Error> {
        let id = uuid(&w.payload["workspaceId"])?;
        if w.payload["deleteOperationId"].is_null() {
            let result = c.delete_workspace(id, w.op).await?;
            w.payload["deleteOperationId"] = result["operationId"].clone();
            self.save_payload(w).await?;
            return Ok(None);
        }
        let op = uuid(&w.payload["deleteOperationId"])?;
        let result = c
            .workspace::<()>(
                Method::GET,
                &format!("/api/v1/workspaces/operations/{op}"),
                None,
                w.op,
                None,
            )
            .await?;
        match result["status"].as_str() {
            Some("succeeded") => {
                sqlx::query("UPDATE experiment.assignments SET status='expired' WHERE id=$1")
                    .bind(w.id)
                    .execute(&self.pool)
                    .await?;
                Ok(Some(json!({"assignmentId":w.id,"deleted":true})))
            }
            Some("failed") => Err(Error::conflict("Preview cleanup failed")),
            _ => Ok(None),
        }
    }
    /// Delete the old Workspace, then create and wait for the replacement. Used by
    /// the teacher's reset and by a scheduled forced upgrade.
    async fn reset_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        if w.payload["notified"] != true {
            let project = uuid(&w.payload["workspaceRequest"]["projectId"])?;
            self.ensure_enrollment(c, w, project).await?;
            // Scheduled upgrades may start long after admission. Serialize
            // with submission admission and wait for an in-flight freeze.
            let mut tx = self.pool.begin().await?;
            sqlx::query("SELECT id FROM experiment.assignments WHERE id=$1 AND project_id=$2 AND NOT preview FOR UPDATE")
                .bind(w.id).bind(project).fetch_optional(&mut *tx).await?.ok_or_else(Error::not_found)?;
            let freezing: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM experiment.submissions WHERE assignment_id=$1 AND status='freezing')",
            ).bind(w.id).fetch_one(&mut *tx).await?;
            if freezing {
                return Ok(None);
            }
            sqlx::query("UPDATE experiment.assignments SET status='creating' WHERE id=$1 AND status<>'creating'")
                .bind(w.id).execute(&mut *tx).await?;
            tx.commit().await?;
            if let Some(list) = w.payload["notify"].as_array() {
                for notification in list {
                    c.notify(notification).await?;
                }
            }
            w.payload["notified"] = Value::Bool(true);
            self.save_payload(w).await?;
        }
        if !w.payload["oldWorkspaceId"].is_null() {
            let id = uuid(&w.payload["oldWorkspaceId"])?;
            let sql = format!(
                "SELECT w.status FROM {} WHERE a.id=$1 AND a.workspace_id=$2 AND a.project_id=$3
                 AND NOT a.preview AND course.archived_at IS NULL", crate::lifecycle::FROM
            );
            let observed: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(&*sql))
                .bind(w.id).bind(id).bind(uuid(&w.payload["workspaceRequest"]["projectId"])?)
                .fetch_optional(&self.pool).await?.flatten();
            match observed.as_deref() {
                Some("deleted") => {
                    w.payload["oldWorkspaceId"] = Value::Null;
                    w.payload["deleteOperationId"] = Value::Null;
                    self.save_payload(w).await?;
                }
                Some("deleting") => return Ok(None),
                Some("ready" | "stopped" | "failed" | "upgrade_failed") => {
                    if !w.payload["deleteOperationId"].is_null() {
                        return Err(Error::conflict("Old Workspace deletion did not complete"));
                    }
                    let deleted = c.delete_workspace(id, w.op).await?;
                    w.payload["deleteOperationId"] = json!(uuid(&deleted["operationId"])?);
                    self.save_payload(w).await?;
                    return Ok(None);
                }
                _ => return Err(Error::conflict("Old Workspace identity or state changed")),
            }
        }
        self.workspace_tick(c, w).await
    }
    /// Purge the hidden student projects of an archived course, twenty per tick so
    /// the command stays inside its lease.
    async fn archive_tick(&self, c: &Clients, w: &mut Claimed) -> Result<Option<Value>, Error> {
        let mut remaining: Vec<Value> = w.payload["projects"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut purged = 0;
        while let Some(project) = remaining.first().cloned() {
            c.purge_project(uuid(&project)?).await?;
            remaining.remove(0);
            purged += 1;
            if purged >= 20 {
                break;
            }
        }
        w.payload["projects"] = json!(remaining);
        if remaining.is_empty() {
            Ok(Some(json!({"courseId":w.id,"projects":purged})))
        } else {
            self.save_payload(w).await?;
            Ok(None)
        }
    }
    async fn sync_operations(&self, c: &Clients) -> Result<(), Error> {
        let rows = sqlx::query(
            "SELECT * FROM experiment.operations WHERE sync_pending ORDER BY created_at LIMIT 20",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut first_error = None;
        for row in rows {
            let id: Uuid = row.try_get("operation_id")?;
            let status: String = row.try_get("status")?;
            match self.project_operation(&row, id, &status, c).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        event = "experiment.operation_projection.failed",
                        operation_id = %id,
                        status = %status,
                        diagnostic_code = %error.code,
                        http_status = error.status.as_u16(),
                        sync_pending = true,
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
    async fn project_operation(
        &self,
        row: &sqlx::postgres::PgRow,
        id: Uuid,
        status: &str,
        c: &Clients,
    ) -> Result<(), Error> {
        let at: time::OffsetDateTime = row.try_get("created_at")?;
        let event = json!({"sourceService":"experiment","sourceOperationId":id,"projectId":row.try_get::<Option<Uuid>,_>("project_id")?,"actor":row.try_get::<String,_>("actor")?,"actorIssuer":row.try_get::<String,_>("actor_issuer")?,"clientId":row.try_get::<String,_>("client_id")?,"objectId":row.try_get::<Uuid,_>("object_id")?,"action":row.try_get::<String,_>("action")?,"status":status,"createdAt":contracts::UtcTimestamp::from_utc(at).map_err(|_|crate::downstream())?});
        let response = c
            .request(
                &c.supervisor,
                "labweaver-supervisor",
                Method::POST,
                "/internal/v1/user-operations",
                None,
                None,
            )
            .await?
            .json(&event)
            .send()
            .await
            .map_err(|_| crate::downstream())?;
        let http_status = response.status();
        if !http_status.is_success() {
            let problem: Value = response.json().await.unwrap_or(Value::Null);
            let code = problem["diagnosticCode"]
                .as_str()
                .filter(|code| contracts::diagnostic::PLATFORM_DIAGNOSTICS.contains(code))
                .unwrap_or("cluster_unavailable");
            return Err(Error::new(
                http_status,
                code,
                problem["detail"]
                    .as_str()
                    .unwrap_or("Supervisor rejected operation projection"),
            ));
        }
        sqlx::query("UPDATE experiment.operations SET sync_pending=false WHERE operation_id=$1 AND status=$2")
            .bind(id)
            .bind(status)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
fn uuid(v: &Value) -> Result<Uuid, Error> {
    v.as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| Error::conflict("Downstream identity is missing"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_requires_frozen_bytes_and_a_valid_protocol() -> test_support::TestResult {
        let now = "2026-01-01T00:00:00.000Z".parse()?;
        let bytes = br#"{"version":"1","verdict":"wrong_answer","score":{"earned":"0","max":"10"},"tests":[{"name":"sum","status":"failed"}],"artifacts":[],"feedback":"Output differs"}"#;
        let mut artifact = Artifact {
            artifact_id: Uuid::now_v7(),
            project_id: Uuid::now_v7(),
            resource_id: Uuid::now_v7(),
            name: "result.json".into(),
            size: bytes.len() as u64,
            sha256: persistence::Sha256Digest::of_bytes(bytes).to_string(),
            media_type: "application/json".into(),
            created_at: now,
            expires_at: "2026-01-08T00:00:00.000Z".parse()?,
            download_url: String::new(),
        };
        assert!(matches!(verified_result(&artifact, bytes, false)?, VerifiedResult::Grade(r) if r.score.earned=="0"));
        for (feedback, test_feedback, outcome, valid) in [
            ("route observed", "", "passed", true),
            ("invalidEvidence: no key", "", "passed", false),
            ("seems valid", "invalidEvidence: unavailable", "passed", false),
            ("route observed", "", "skipped", false),
            ("route observed", "", "failed", false),
        ] {
            let report = serde_json::to_vec(&json!({"version":"1","verdict":"accepted",
                "score":{"earned":"100","max":"100"},"tests":[{"name":"static_route","status":outcome,"feedback":test_feedback}],
                "artifacts":[],"feedback":feedback}))?;
            let mut checked = artifact.clone();
            checked.size = report.len() as u64;
            checked.sha256 = persistence::Sha256Digest::of_bytes(&report).to_string();
            assert_eq!(matches!(verified_result(&checked, &report, true)?, VerifiedResult::Grade(_)), valid);
        }
        let mut tampered = *bytes;
        let at = tampered.iter().position(|c| *c == b'0').unwrap();
        tampered[at] = b'9';
        assert_eq!(verified_result(&artifact, &tampered, false).unwrap_err().code, "protocol_failed");
        let invalid = b"{}";
        artifact.size = invalid.len() as u64;
        artifact.sha256 = persistence::Sha256Digest::of_bytes(invalid).to_string();
        assert_eq!(verified_result(&artifact, invalid, false).unwrap_err().code, "protocol_failed");
        assert_eq!(failure_status("DeadlineExceeded"), "timed_out");
        assert_eq!(failure_status("OOMKilled"), "runtime_failed");
        Ok(())
    }
}
