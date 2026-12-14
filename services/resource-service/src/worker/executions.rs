use super::*;
impl Worker {
    pub async fn target(&self, id: Uuid) -> Result<ExecutionTarget, Error> {
        let r = self.scoped_resource(id).await?;
        if r.kind != ResourceKind::Container {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "execution_unsupported",
                "Files, terminals and executions are available only in containers",
            ));
        }
        let ns = network::namespace_name(self.stage, r.project_id);
        let api: Api<Pod> = Api::namespaced(self.kube.clone(), &ns);
        let pod = api
            .get_opt(&format!("r-{}-0", id.simple()))
            .await
            .map_err(container::CoreError::from)?
            .ok_or_else(|| Error::conflict("Resource container is not running"))?;
        if crate::pi::is_agent(&r) {
            crate::pi::verify_pod(&r, &pod)?;
        }
        let status = pod
            .status
            .as_ref()
            .and_then(|s| s.container_statuses.as_ref())
            .and_then(|s| s.iter().find(|s| s.name == "runtime"))
            .ok_or_else(|| Error::conflict("Runtime container unavailable"))?;
        if status
            .state
            .as_ref()
            .and_then(|s| s.running.as_ref())
            .is_none()
        {
            return Err(Error::conflict("Runtime container is not running"));
        }
        Ok(ExecutionTarget {
            namespace: ns,
            pod_name: pod.name_any(),
            pod_uid: pod
                .uid()
                .ok_or_else(|| Error::conflict("Pod UID missing"))?,
            container_id: status
                .container_id
                .clone()
                .ok_or_else(|| Error::conflict("Container ID missing"))?,
            restart_count: status.restart_count,
        })
    }
    pub(super) async fn execution_tick(&self) -> Result<(), Error> {
        let ids=sqlx::query("SELECT DISTINCT e.resource_id FROM resource.executions e JOIN resource.resource_locations l USING(resource_id) WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND e.status IN ('queued','running')").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in ids {
            if let Err(error) = self.reconcile_execution(row.try_get("resource_id")?).await {
                tracing::error!(
                    event = "resource.execution.reconcile.failed",
                    diagnostic_code = error.code
                );
            }
        }
        Ok(())
    }
    async fn reconcile_execution(&self, id: Uuid) -> Result<(), Error> {
        let Some(row) = self.claim_execution(id).await? else {
            return Ok(());
        };
        let execution_id: Uuid = row.try_get("id")?;
        let old_target: Option<Value> = row.try_get("target")?;
        let target = match self.target(id).await {
            Ok(target) => target,
            Err(error) => {
                if old_target.is_some() && !error.status.is_server_error() {
                    self.interrupted(execution_id).await?;
                }
                return Ok(());
            }
        };
        if let Some(old) = &old_target {
            let old: ExecutionTarget = serde_json::from_value(old.clone())?;
            if old.pod_uid != target.pod_uid
                || old.container_id != target.container_id
                || old.restart_count != target.restart_count
            {
                self.interrupted(execution_id).await?;
                return Ok(());
            }
        } else {
            sqlx::query("UPDATE resource.executions SET target=$2 WHERE id=$1 AND target IS NULL")
                .bind(execution_id)
                .bind(serde_json::to_value(&target)?)
                .execute(&self.store.pool)
                .await?;
        }
        let request: Value = row.try_get("request")?;
        let create: CreateExecution = serde_json::from_value(request["execution"].clone())?;
        let response = if row.try_get::<bool, _>("cancel_requested")? {
            self.transport
                .request::<protocol::ExecutionStatus>(
                    &target,
                    &Request::Cancel {
                        execution_id,
                        cancel_reason: row
                            .try_get::<Option<String>, _>("cancel_reason")?
                            .map(|v| serde_json::from_value(json!(v)))
                            .transpose()?,
                    },
                )
                .await
        } else if old_target.is_none() || row.try_get::<Option<Value>, _>("receipt")?.is_none() {
            self.transport
                .request(
                    &target,
                    &Request::Start {
                        execution: protocol::Start {
                            execution_id,
                            argv: create.argv,
                            shell: create.shell,
                            cwd: create.cwd,
                            timeout_seconds: create.timeout_seconds,
                        },
                    },
                )
                .await
        } else {
            self.transport
                .request(&target, &Request::Status { execution_id })
                .await
        };
        match response {
            Ok(response) => {
                if response.error.as_ref().is_some_and(|e| e.status == 404)
                    && row.try_get::<bool, _>("cancel_requested")?
                {
                    sqlx::query("UPDATE resource.executions SET status='cancelled',finished_at=now() WHERE id=$1 AND status='running'").bind(execution_id).execute(&self.store.pool).await?;
                    return Ok(());
                }
                if let Some(error) = &response.error {
                    if error.status >= 500 {
                        return Err(Error::unavailable("Runtime execution status unavailable"));
                    }
                    let state = if error.status == 404
                        && row.try_get::<Option<Value>, _>("receipt")?.is_some()
                    {
                        "interrupted"
                    } else {
                        "failed"
                    };
                    sqlx::query("UPDATE resource.executions SET status=$2,diagnostic_code=$3,finished_at=now() WHERE id=$1 AND status='running'").bind(execution_id).bind(state).bind(&error.diagnostic_code).execute(&self.store.pool).await?;
                    return Ok(());
                }
                let status = crate::data::runtime_result(response)?;
                self.receipt(execution_id, id, status).await?;
            }
            Err(
                crate::execution::TransportError::GenerationChanged
                | crate::execution::TransportError::ContainerGone,
            ) => self.interrupted(execution_id).await?,
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
    async fn interrupted(&self, id: Uuid) -> Result<(), Error> {
        sqlx::query("UPDATE resource.executions SET status='interrupted',diagnostic_code='execution_interrupted',finished_at=now() WHERE id=$1 AND status='running'").bind(id).execute(&self.store.pool).await?;
        Ok(())
    }
    async fn receipt(
        &self,
        id: Uuid,
        resource: Uuid,
        status: protocol::ExecutionStatus,
    ) -> Result<(), Error> {
        let started = status
            .record
            .started_at
            .as_deref()
            .map(crate::parse_time)
            .transpose()?
            .map(contracts::UtcTimestamp::get);
        let finished = status
            .record
            .finished_at
            .as_deref()
            .map(crate::parse_time)
            .transpose()?
            .map(contracts::UtcTimestamp::get);
        let terminal = status.record.terminal();
        sqlx::query("UPDATE resource.executions SET status=$2,receipt=$3,generation=$4,started_at=$5,finished_at=$6,diagnostic_code=$7 WHERE id=$1 AND status='running'").bind(id).bind(&status.record.state).bind(serde_json::to_value(&status)?).bind(serde_json::to_value(&status.record.generation)?).bind(started).bind(finished).bind(&status.record.diagnostic_code).execute(&self.store.pool).await?;
        if terminal || started.is_some() {
            self.store.activity(resource).await?;
        }
        Ok(())
    }
    pub(super) async fn expire_artifacts(&self) -> Result<(), Error> {
        use artifact_store::ImmutableObjectStore;
        let rows=sqlx::query("SELECT a.id,a.object_key,a.object_version FROM resource.artifacts a JOIN resource.resource_locations l ON l.resource_id=a.source_resource_id WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND a.expires_at<=now() AND (a.state='ready' OR (a.state='expired' AND a.object_version IS NOT NULL)) LIMIT 20").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in rows {
            sqlx::query(
                "UPDATE resource.artifacts SET state='expired' WHERE id=$1 AND state<>'deleted'",
            )
            .bind(row.try_get::<Uuid, _>("id")?)
            .execute(&self.store.pool)
            .await?;
            let version: Option<String> = row.try_get("object_version")?;
            if let Some(version) = version {
                self.artifacts
                    .delete_orphan(&row.try_get::<String, _>("object_key")?, &version)
                    .await
                    .map_err(crate::object_store)?;
            }
            sqlx::query("UPDATE resource.artifacts SET object_version=NULL WHERE id=$1")
                .bind(row.try_get::<Uuid, _>("id")?)
                .execute(&self.store.pool)
                .await?;
        }
        let deleted=sqlx::query("SELECT a.id,a.object_key FROM resource.artifacts a JOIN resource.resource_locations l ON l.resource_id=a.source_resource_id WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) AND a.state='deleted' AND a.object_version IS NOT NULL LIMIT 20").bind(self.cluster_id).bind(self.project_scope).fetch_all(&self.store.pool).await?;
        for row in deleted {
            crate::data::remove_deleted_object(
                self,
                row.try_get("id")?,
                &row.try_get::<String, _>("object_key")?,
            )
            .await?;
        }
        Ok(())
    }
    async fn claim_execution(&self, id: Uuid) -> Result<Option<sqlx::postgres::PgRow>, Error> {
        if let Some(row)=sqlx::query("SELECT * FROM resource.executions WHERE resource_id=$1 AND status='running' ORDER BY created_at,id LIMIT 1").bind(id).fetch_optional(&self.store.pool).await?{return Ok(Some(row));}
        let mut tx = self.store.pool.begin().await?;
        let lifecycle: String = sqlx::query_scalar(
            "SELECT lifecycle FROM resource.resource_locations WHERE resource_id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if lifecycle != "ready" {
            return Ok(None);
        }
        let row=sqlx::query("UPDATE resource.executions SET status='running' WHERE id=(SELECT id FROM resource.executions WHERE resource_id=$1 AND status='queued' AND NOT cancel_requested AND NOT EXISTS(SELECT 1 FROM resource.executions active WHERE active.resource_id=$1 AND active.status='running') ORDER BY created_at,id LIMIT 1) RETURNING *").bind(id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(row)
    }
}
