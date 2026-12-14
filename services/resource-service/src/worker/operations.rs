use super::*;
impl Worker {
    pub(super) async fn operation_tick(
        &self,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let rows = self.store.claim_operations(self.cluster_id, self.project_scope, &self.holder).await?;
        let mut sessions = FuturesUnordered::new();
        let mut failure = None;
        for row in rows {
            let parallel = row.try_get::<bool, _>("session_work")?;
            let attempt = self.attempt(row, namespaces);
            let outcome = if parallel {
                sessions.push(attempt);
                if sessions.len() < 8 {
                    continue;
                }
                sessions.next().await
            } else {
                Some(attempt.await)
            };
            if let Some(Err(error)) = outcome {
                failure.get_or_insert(error);
            }
        }
        while let Some(result) = sessions.next().await {
            if let Err(error) = result {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }
    async fn attempt(
        &self,
        row: sqlx::postgres::PgRow,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let operation: Uuid = row.try_get("operation_id")?;
        let id: Uuid = row.try_get("object_id")?;
        let action: String = row.try_get("action")?;
        let request: Value = row.try_get("request")?;
        let action = if action == "start" && request["resumeCreate"] == true { "create" } else { &action };
        if let Err(error) = self.advance(operation, id, action, &request, namespaces).await {
            let created: time::OffsetDateTime = row.try_get("created_at")?;
            let age = time::OffsetDateTime::now_utc() - created;
            let error = crate::for_operation(error, action, age);
            tracing::warn!(
                event = "resource.operation.attempt_failed",
                operation = %operation,
                action = %action,
                diagnostic_code = %error.code
            );
            let expired = DATA_ACTIONS.contains(&action) && age > DATA_OPERATION_DEADLINE;
            if error.status.is_server_error() && !expired {
                sqlx::query("UPDATE resource.operations SET diagnostic_code=$2,detail=$3,claim_until=NULL WHERE operation_id=$1 AND claim_owner=$4 AND status='running'").bind(operation).bind(error.code).bind(&error.detail).bind(&self.holder).execute(&self.store.pool).await?;
            } else {
                self.fail(operation, id, action, &error).await?;
            }
        }
        Ok(())
    }
    async fn advance(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        request: &Value,
        namespaces: &watch::Sender<controllers::NamespaceSet>,
    ) -> Result<(), Error> {
        let resource = self.scoped_resource(id).await?;
        if action == "export" {
            return crate::tasks::export::advance(self, operation, &resource, request).await;
        }
        if action == "stop" && resource.status == contracts::resource::ResourceStatus::Stopped
            && resource.references.is_empty()
        {
            let mut tx = self.store.pool.begin().await?;
            finish(&mut tx, operation, &json!({"resourceId":id,"stopped":true})).await?;
            tx.commit().await?;
            return Ok(());
        }
        if matches!(action, "stop" | "delete") && resource.kind != ResourceKind::Network {
            crate::billing::before_release(self, id).await;
        }
        if action == "create" {
            if resource.status != contracts::resource::ResourceStatus::Creating {
                sqlx::query("UPDATE resource.operations SET status='cancelled',claim_until=NULL,sync_pending=true WHERE operation_id=$1").bind(operation).execute(&self.store.pool).await?;
                return Ok(());
            }
            let client = ContainerClient::new(self.kube.clone());
            if resource.owner.owner_service == OwnerService::Sandbox
                && resource.kind == ResourceKind::Container
                && !resource.references.is_empty()
            {
                // Persisted native references prove namespace provisioning completed.
                return self.create_container(operation, id, &client).await;
            }
            let (limits, _) = crate::limits::effective(
                &self.store.pool,
                &self.platform.project_defaults,
                resource.project_id,
            )
            .await?;
            let objects = network::project_objects(
                self.stage,
                resource.project_id,
                &limits,
                &self.worker_service_account,
            )?;
            client.provision_project(&objects[..1]).await?;
            namespaces.send_if_modified(|owned| owned.provisioned(resource.project_id));
            client.provision_project(&objects[1..]).await?;
            match resource.kind {
                ResourceKind::Volume => return self.create_volume(operation, id, request).await,
                ResourceKind::Vm => return crate::vm::create(self, operation, id).await,
                ResourceKind::Task => return crate::tasks::create(self, operation, id).await,
                ResourceKind::Network => {
                    return crate::networks::create(self, operation, &resource).await;
                }
                ResourceKind::Container => {
                    return self.create_container(operation, id, &client).await;
                }
            }
        }
        if action == "delete" {
            return self.delete(operation, id, request).await;
        }
        if action == "cancelOperation" {
            return Err(Error::conflict(
                "Only Task and import operations support cancellation",
            ));
        }
        if ["fileWrite", "artifactPublish", "terminal", "pi"].contains(&action) {
            return crate::data::advance(self, operation, &resource, action, request).await;
        }
        if resource.kind == ResourceKind::Task {
            return match action {
                "stop" => crate::tasks::cancel(self, operation, id).await,
                _ => Err(Error::invalid("Unsupported task operation action")),
            };
        }
        if resource.kind == ResourceKind::Vm {
            return match action {
                "start" | "stop" => {
                    crate::vm::run_state(self, operation, id, action == "start").await
                }
                _ => Err(Error::invalid("Unsupported VM operation action")),
            };
        }
        let row =
            sqlx::query("SELECT plan,refs FROM resource.resource_locations WHERE resource_id=$1")
                .bind(id)
                .fetch_one(&self.store.pool)
                .await?;
        let mut plan: ContainerPlan = serde_json::from_value(row.try_get("plan")?)?;
        let refs: Vec<ResourceRef> = serde_json::from_value(row.try_get("refs")?)?;
        let target = refs
            .iter()
            .find(|r| r.kind == "StatefulSet")
            .ok_or_else(|| Error::conflict("Compute reference missing"))?;
        let client = ContainerClient::new(self.kube.clone());
        let actual = match action {
            "start" | "stop" => {
                if action == "start" {
                    let Some(annotations) =
                        crate::networks::container_annotations(self, &plan).await?
                    else {
                        return Ok(());
                    };
                    let current = client.observe(target).await?
                        .ok_or_else(|| Error::conflict("Compute disappeared"))?;
                    let priority = container::priority_class(plan.stage, plan.in_course_window);
                    if annotations != plan.network_annotations || !plan.access_machine()
                        || current.data["spec"]["template"]["spec"]["priorityClassName"] != priority {
                        plan.network_annotations = annotations;
                        let mut rendered = container::render_container(&plan)?;
                        rendered.data["spec"]["replicas"] =
                            current.data["spec"]["replicas"].clone();
                        client.reapply_owned(&plan, rendered).await?;
                        sqlx::query(
                            "UPDATE resource.resource_locations SET plan=$2 WHERE resource_id=$1",
                        )
                        .bind(id)
                        .bind(serde_json::to_value(&plan)?)
                        .execute(&self.store.pool)
                        .await?;
                    }
                }
                let actual = client.set_running(target, action == "start").await?;
                let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &target.namespace);
                if action == "stop"
                    && !pods
                        .list(
                            &ListParams::default()
                                .labels(&format!("labweaver.io/resource-id={id}")),
                        )
                        .await
                        .map_err(container::CoreError::from)?
                        .items
                        .is_empty()
                {
                    return Ok(());
                }
                if action == "start"
                    && actual.data["status"]["readyReplicas"].as_i64().unwrap_or(0) < 1
                {
                    self.check_pod_admission(target).await?;
                    return Ok(());
                }
                actual
            }
            "update" | "manifest" => {
                return self
                    .apply_native(operation, id, action, request, &mut plan, target)
                    .await;
            }
            _ => return Err(Error::invalid("Unsupported operation action")),
        };
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle=$2,revision=revision+1,plan=$3,spec=CASE WHEN $4::jsonb IS NULL THEN spec ELSE $4 END WHERE resource_id=$1").bind(id).bind(if action=="stop"{"stopped"}else{"ready"}).bind(serde_json::to_value(plan)?).bind(request.get("spec")).execute(&mut *tx).await?;
        finish(&mut tx, operation, &serde_json::to_value(actual)?).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn create_volume(&self, operation: Uuid, id: Uuid, request: &Value) -> Result<(), Error> {
        let resource = self.scoped_resource(id).await?;
        let spec: contracts::resource::VolumeResourceSpec = serde_json::from_value(resource.spec)?;
        let name = format!("r-{}", id.simple());
        let ns = network::namespace_name(self.stage, resource.project_id);
        let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
            self.kube.clone(),
            &ns,
            &network::api_resource("v1", "PersistentVolumeClaim"),
        );
        let existing = api
            .get_opt(&name)
            .await
            .map_err(container::CoreError::from)?;
        let object = if let Some(object) = existing {
            if object.labels().get("labweaver.io/resource-id") != Some(&id.to_string()) {
                return Err(Error::conflict("Volume owner changed"));
            }
            object
        } else {
            let labels = json!({"labweaver.io/stage":self.stage.as_str(),"labweaver.io/project-id":resource.project_id,"labweaver.io/resource-id":id,"labweaver.io/owner-id":resource.owner.owner_id,"labweaver.io/owner-service":crate::store::enum_text(&resource.owner.owner_service)?,"labweaver.io/volume-backing":crate::store::enum_text(&spec.backing)?});
            let object = network::dynamic(
                "v1",
                "PersistentVolumeClaim",
                json!({"metadata":{"name":name,"namespace":ns,"labels":labels},"spec":{"accessModes":[request["accessMode"]],"storageClassName":request["storageClass"],"resources":{"requests":{"storage":format!("{}Gi",spec.disk_gib)}}}}),
            )?;
            api.create(&PostParams::default(), &object)
                .await
                .map_err(container::CoreError::from)?
        };
        if resource.references.iter().any(|reference| {
            reference.kind == "PersistentVolumeClaim"
                && object.metadata.uid.as_deref() != Some(reference.uid.as_str())
        }) {
            return Err(Error::conflict("Observed volume UID changed"));
        }
        let target = ResourceRef {
            resource_id: id,
            cluster_id: self.cluster_id,
            api_version: "v1".into(),
            kind: "PersistentVolumeClaim".into(),
            namespace: ns,
            name,
            uid: object
                .uid()
                .ok_or_else(|| Error::conflict("Volume UID missing"))?,
        };
        self.save_refs(id, std::slice::from_ref(&target)).await?;
        if spec.backing == contracts::resource::VolumeBacking::Network
            && object.data["status"]["phase"] != "Bound"
        {
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='ready',uid=$2,name=$3,namespace=$4,api_version='v1' WHERE resource_id=$1").bind(id).bind(target.uid).bind(target.name).bind(target.namespace).execute(&mut *tx).await?;
        sqlx::query("UPDATE resource.resource_projection SET status='ready',last_observed_at=now() WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        finish(&mut tx, operation, &json!({"resourceId":id})).await?;
        tx.commit().await?;
        Ok(())
    }
    pub(crate) async fn save_refs(&self, id: Uuid, refs: &[ResourceRef]) -> Result<(), Error> {
        sqlx::query("UPDATE resource.resource_locations SET refs=$2 WHERE resource_id=$1")
            .bind(id)
            .bind(serde_json::to_value(refs)?)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }
    async fn ensure_volume_unbound(&self, id: Uuid) -> Result<(), Error> {
        let refs=sqlx::query("SELECT resource_id,kind,plan FROM resource.resource_locations WHERE cluster_id=$1 AND lifecycle NOT IN ('deleted','failed') AND kind IN ('container','vm')").bind(self.cluster_id).fetch_all(&self.store.pool).await?;
        for row in refs {
            let plan: Value = row.try_get("plan")?;
            let bound = if row.try_get::<String, _>("kind")? == "vm" {
                let record: crate::vm::VmRecord = serde_json::from_value(plan)?;
                record.plan.bindings.claims.contains_key(&id)
            } else {
                let plan: ContainerPlan = serde_json::from_value(plan)?;
                plan.mounts.iter().any(|m| m.resource_id == id)
            };
            if bound {
                return Err(Error::conflict(
                    "Volume is still bound to a container or VM",
                ));
            }
        }
        Ok(())
    }
    async fn delete(&self, operation: Uuid, id: Uuid, request: &Value) -> Result<(), Error> {
        let mut resource = self.scoped_resource(id).await?;
        if resource.kind == ResourceKind::Volume {
            self.ensure_volume_unbound(id).await?;
            crate::backup::remove(self, resource.resource_id, resource.project_id).await?;
        }
        sqlx::query("UPDATE resource.executions SET cancel_requested=true,cancel_reason=COALESCE(cancel_reason,$2),status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,finished_at=CASE WHEN status='queued' THEN now() ELSE finished_at END WHERE resource_id=$1 AND status IN ('queued','running')").bind(id).bind(request["cancelReason"].as_str().unwrap_or("session_deleted")).execute(&self.store.pool).await?;
        let client = ContainerClient::new(self.kube.clone());
        let mut refs = std::mem::take(&mut resource.references);
        let delegated = match resource.kind {
            ResourceKind::Task => Some(crate::tasks::delete(self, &resource, &mut refs).await?),
            ResourceKind::Network => {
                Some(crate::networks::delete(self, operation, &resource).await?)
            }
            ResourceKind::Vm => Some(crate::vm::delete(self, &resource, &mut refs).await?),
            _ => None,
        };
        if let Some(done) = delegated {
            return if done {
                self.finish_delete(operation, id).await
            } else {
                Ok(())
            };
        }
        if !self.project_namespace_exists(resource.project_id).await? {
            return self.finish_delete(operation, id).await;
        }
        self.capture_cleanup_targets(&resource, &mut refs).await?;
        for kind in [
            "Service",
            "StatefulSet",
            "Pod",
            "Secret",
            "PersistentVolumeClaim",
            "CiliumNetworkPolicy",
        ] {
            if kind == "Pod" {
                if resource.kind == ResourceKind::Container {
                    // Even when the controller vanished before we recorded its UID,
                    // a terminating Pod can still own the address and mount the PVC.
                    let namespace = network::namespace_name(self.stage, resource.project_id);
                    let pods: Api<Pod> = Api::namespaced(self.kube.clone(), &namespace);
                    if !pods
                        .list(
                            &ListParams::default()
                                .labels(&format!("labweaver.io/resource-id={id}")),
                        )
                        .await
                        .map_err(container::CoreError::from)?
                        .items
                        .is_empty()
                    {
                        return Ok(());
                    }
                }
                continue;
            }
            if let Some(target) = refs.iter().find(|r| r.kind == kind)
                && let Some(actual) = client.observe(target).await?
            {
                let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
                    self.kube.clone(),
                    &target.namespace,
                    &network::api_resource(&target.api_version, &target.kind),
                );
                let params = DeleteParams {
                    preconditions: Some(Preconditions {
                        uid: Some(target.uid.clone()),
                        resource_version: actual.resource_version(),
                    }),
                    propagation_policy: Some(PropagationPolicy::Foreground),
                    ..DeleteParams::default()
                };
                match api.delete(&target.name, &params).await {
                    Ok(_) => {}
                    Err(kube::Error::Api(e)) if e.code == 404 => {}
                    Err(e) => return Err(container::CoreError::from(e).into()),
                }
                return Ok(());
            }
        }
        self.finish_delete(operation, id).await
    }
    async fn project_namespace_exists(&self, project: Uuid) -> Result<bool, Error> {
        let namespaces: Api<Namespace> = Api::all(self.kube.clone());
        Ok(namespaces
            .get_opt(&network::namespace_name(self.stage, project))
            .await
            .map_err(container::CoreError::from)?
            .is_some())
    }
    async fn finish_delete(&self, operation: Uuid, id: Uuid) -> Result<(), Error> {
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("UPDATE resource.executions SET status=CASE WHEN status IN ('queued','running') THEN 'cancelled' ELSE status END,finished_at=CASE WHEN status IN ('queued','running') THEN now() ELSE finished_at END,output_available=false WHERE resource_id=$1").bind(id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        crate::pools::course_limits::release_execution(&mut tx, id).await?;
        sqlx::query("DELETE FROM resource.start_queue WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM resource.secret_env WHERE resource_id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let released = crate::attached_network::release_access(&mut tx, id).await?;
        sqlx::query("UPDATE resource.mutation_receipts SET object_deleted_at=now() WHERE object_id=$1 AND object_deleted_at IS NULL").bind(id).execute(&mut *tx).await?;
        finish(&mut tx, operation, &json!({"resourceId":id,"deleted":true})).await?;
        tx.commit().await?;
        if let Some((project, _cidr)) = released
            && let Err(error) =
                crate::attached_network::delete_access_objects(self.kube.clone(), self.stage, project)
                    .await
        {
            tracing::warn!(
                event = "resource.access.release_objects_failed",
                %project,
                error = %error
            );
        }
        Ok(())
    }
    async fn fail(
        &self,
        operation: Uuid,
        id: Uuid,
        action: &str,
        error: &Error,
    ) -> Result<(), Error> {
        if action == "export" && !crate::tasks::export::abort(self, id, operation, error).await? {
            return Ok(());
        }
        let mut tx = self.store.pool.begin().await?;
        if matches!(action, "create" | "export") {
            // Match DELETE's lock order. A late failure must not reopen a cancelled
            // create or release a machine's /27 while a native object is still live.
            let owner: Option<String> = sqlx::query_scalar(
                "UPDATE resource.resource_locations SET lifecycle='failed',diagnostic_code=$2 \
                 WHERE resource_id=$1 AND lifecycle='creating' RETURNING owner_service",
            )
            .bind(id)
            .bind(&error.code)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(owner) = owner else { return Ok(()) };
            crate::pools::course_limits::release_execution(&mut tx, id).await?;
            sqlx::query("UPDATE resource.executions SET status='failed',diagnostic_code='resource_creation_failed',finished_at=now() WHERE resource_id=$1 AND status='queued'").bind(id).execute(&mut *tx).await?;
            if owner == OwnerService::Sandbox.as_str() {
                // Sessions cannot retry a failed container in place. Reclaim even if
                // the user never calls DELETE, preserving the failure for observers.
                sqlx::query(
                    "INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,request) \
                     SELECT $2,project_id,actor,actor_issuer,client_id,object_id,'delete','accepted',\
                       '{\"cancelReason\":\"session_deleted\"}'::jsonb \
                     FROM resource.operations WHERE operation_id=$1",
                )
                .bind(operation)
                .bind(Uuid::now_v7())
                .execute(&mut *tx)
                .await?;
                persistence::wake::notify_tx(&mut tx, "lw_resource").await;
            }
        }
        let updated = sqlx::query("UPDATE resource.operations SET status='failed',diagnostic_code=$2,detail=$3,claim_until=NULL,sync_pending=true,updated_at=clock_timestamp() WHERE operation_id=$1 AND claim_owner=$4 AND status='running'").bind(operation).bind(&error.code).bind(&error.detail).bind(&self.holder).execute(&mut *tx).await?;
        if updated.rows_affected() != 0 {
            tx.commit().await?;
        }
        Ok(())
    }
    async fn capture_cleanup_targets(
        &self,
        resource: &contracts::resource::Resource,
        refs: &mut Vec<ResourceRef>,
    ) -> Result<(), Error> {
        // A crash can occur after K8s accepts CREATE but before save_refs. Recover
        // by immutable identity, never by re-rendering a possibly invalid profile.
        let id = resource.resource_id;
        let name = format!("r-{}", id.simple());
        let namespace = network::namespace_name(self.stage, resource.project_id);
        let mut labels = network::project_labels(self.stage, resource.project_id);
        labels.extend([
            ("labweaver.io/resource-id".into(), id.to_string()),
            ("labweaver.io/owner-id".into(), resource.owner.owner_id.to_string()),
            ("labweaver.io/owner-service".into(), resource.owner.owner_service.as_str().into()),
        ]);
        let before = refs.len();
        for (version, kind) in [
            ("v1", "PersistentVolumeClaim"),
            ("apps/v1", "StatefulSet"),
            ("v1", "Secret"),
            ("v1", "Service"),
            ("cilium.io/v2", "CiliumNetworkPolicy"),
        ] {
            if resource.kind == ResourceKind::Volume && kind != "PersistentVolumeClaim" {
                break;
            }
            if refs.iter().any(|r| r.kind == kind) {
                continue;
            }
            let target = if kind == "Secret" { format!("{name}-env") } else { name.clone() };
            let api: Api<kube::core::DynamicObject> = Api::namespaced_with(
                self.kube.clone(),
                &namespace,
                &network::api_resource(version, kind),
            );
            if let Some(actual) = api.get_opt(&target).await.map_err(container::CoreError::from)? {
                if !labels.iter().all(|(k, v)| actual.labels().get(k) == Some(v)) {
                    return Err(Error::conflict("Cleanup owner changed"));
                }
                refs.push(ResourceRef {
                    resource_id: id,
                    cluster_id: self.cluster_id,
                    api_version: version.into(),
                    kind: kind.into(),
                    namespace: namespace.clone(),
                    name: target,
                    uid: actual.uid().ok_or_else(|| Error::conflict("UID missing"))?,
                });
            }
        }
        if refs.len() != before {
            self.save_refs(id, refs).await?;
        }
        Ok(())
    }
}
