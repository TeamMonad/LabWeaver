use super::*;
pub(super) async fn patch_resource(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    MutationJson(body): MutationJson,
) -> Result<Response, Error> {
    let _: contracts::resource::UpdateResource = serde_json::from_value(body.clone())?;
    revision(&headers)?;
    batch(
        &state,
        &context,
        id,
        &headers,
        "patch",
        Some(resource),
        body,
        "PATCH",
        "/api/v1/workspaces/{id}/resources/{resourceId}",
    )
    .await
}
pub(super) async fn get_manifest(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
) -> Result<Json<contracts::resource::ResourceManifest>, Error> {
    let workspace = workspace(&state, &context, id, false).await?;
    if !workspace
        .resources
        .iter()
        .any(|binding| binding.resource_id == resource)
    {
        return Err(Error::not_found());
    }
    Ok(Json(
        state
            .resource
            .manifest(resource, Authorization::Caller(caller(&context)?))
            .await?,
    ))
}
pub(super) async fn put_manifest(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    MutationJson(body): MutationJson,
) -> Result<Response, Error> {
    let _: contracts::resource::ResourceManifest = serde_json::from_value(body.clone())?;
    let _version = headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| Error::invalid("If-Match resourceVersion is required"))?;
    batch(
        &state,
        &context,
        id,
        &headers,
        "manifest",
        Some(resource),
        body,
        "PUT",
        "/api/v1/workspaces/{id}/resources/{resourceId}/manifest",
    )
    .await
}
pub(super) async fn add_resource(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let workspace = workspace(&state, &context, id, true).await?;
    let body: TemplateResource = serde_json::from_value(raw.clone())?;
    if context.restricted_workspace.is_some()
        && (body.kind != ResourceKind::Task
            || body.spec.get("class").is_some_and(|class| class != "batch"))
    {
        // Image builds publish project-wide catalog entries, beyond the
        // non-delegating Agent's authority to run a batch in this Workspace.
        return Err(Error::forbidden());
    }
    if !matches!(workspace.status.as_str(), "ready" | "stopped") {
        return Err(Error::conflict(
            "Workspace must be ready or stopped before adding resources",
        ));
    }
    let payer = billing(&state, &context, workspace.project_id).await?;
    let all = workspace
        .resources
        .iter()
        .filter(|binding| !binding.shared)
        .map(|binding| TemplateResource {
            name: binding.logical_name.clone(),
            kind: ResourceKind::Container,
            spec: json!({}),
            depends_on: binding.depends_on.clone(),
            delete_policy: binding.delete_policy,
            guest_supports_virtiofs: true,
        })
        .chain(std::iter::once(body.clone()))
        .collect();
    template::validate_graph(&TemplateInput {
        name: "binding-validation".into(),
        version: "1".into(),
        visibility: TemplateVisibility::Platform,
        owner_id: None,
        parameters: BTreeMap::new(),
        shared_directory: None,
        resources: all,
    }, true)?;
    if let Some(backing) = workspace.shared_directory_backing {
        if backing == VolumeBacking::Network && body.kind == ResourceKind::Container {
            return Err(Error::placement_conflict(
                format!(
                    "A network shared directory requires every member to be a virtual machine, but {} is a container",
                    body.name
                ),
                &[body.name.clone()],
            ));
        }
        if backing == VolumeBacking::Local
            && let Some(group) = member_node_group(&body)
        {
            let mut conflicts = Vec::new();
            for binding in workspace
                .resources
                .iter()
                .filter(|binding| !binding.shared)
            {
                let existing = state
                    .resource
                    .get(
                        binding.resource_id,
                        Authorization::Caller(caller(&context)?),
                    )
                    .await?;
                let existing_group = match existing.kind {
                    ResourceKind::Container => existing
                        .spec
                        .pointer("/profile/nodeGroup")
                        .and_then(Value::as_str),
                    ResourceKind::Vm => existing.spec.get("nodeGroup").and_then(Value::as_str),
                    _ => None,
                };
                if existing_group.is_some_and(|existing_group| existing_group != group) {
                    conflicts.push(binding.logical_name.clone());
                }
            }
            if !conflicts.is_empty() {
                conflicts.push(body.name.clone());
                return Err(Error::placement_conflict(
                    format!(
                        "A local shared directory requires every member on one node, but members declare different node groups: {}",
                        conflicts.join(", ")
                    ),
                    &conflicts,
                ));
            }
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/resources",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(workspace.project_id),
        Some(payer),
        "add_resource",
        &[create_step(
            id,
            workspace.project_id,
            workspace.cluster_id,
            &body,
        )?],
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/{id}/resources",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub(super) async fn get_operation(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<WorkspaceOperation>, Error> {
    let (authorization, operation) = state.store.operation(id).await?;
    workspace(&state, &context, authorization.workspace_id, false).await?;
    Ok(Json(operation))
}
pub(super) async fn internal_pi_binding(
    State(state): State<Arc<ApiState>>,
    Path((workspace, session)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let identity = state.services.authenticate_with_permission(&headers, "invoke")
        .await.map_err(|_| unauthenticated())?;
    if identity.client_id != state.resource_client_id {
        return Err(Error::forbidden());
    }
    let binding = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('sessionId',s.id,'mode',s.mode,'workspaceId',w.id,\
             'projectId',w.project_id,'resourceId',a.resource_id,'privateVolumeId',a.private_volume_id) \
         FROM workspace.pi_sessions s JOIN workspace.workspaces w ON w.id=s.workspace_id \
         JOIN workspace.agent_bindings a ON a.workspace_id=w.id AND a.resource_id=s.resource_id \
         WHERE w.id=$1 AND s.id=$2 AND w.pi_enabled AND w.status='ready' AND s.status='running' \
         AND (s.mode='rpc' OR s.terminal_id=s.id) AND a.credential_delivered AND a.private_volume_id IS NOT NULL",
    ).bind(workspace).bind(session).fetch_optional(&state.store.pool).await?
        .ok_or_else(Error::forbidden)?;
    Ok(Json(binding))
}
pub(super) async fn internal_operation(
    State(state): State<Arc<ApiState>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let identity = state
        .services
        .authenticate_with_permission(&headers, "invoke")
        .await
        .map_err(|_| unauthenticated())?;
    if identity.client_id != state.resource_client_id {
        return Err(Error::forbidden());
    }
    let (authorization, _) = state.store.operation(id).await?;
    let pi = matches!(authorization.action.as_str(), "pi_create" | "pi_resume" | "pi_stop");
    let reclaim = authorization.action == "reclaim_volume";
    let mut result = serde_json::to_value(authorization)?;
    if reclaim {
        result["intent"] = sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object('resourceRequests',jsonb_build_array(s.request->'resourceRequest'),
                 'ownerWorkspaceId',s.request->'ownerWorkspaceId','sharedVolumeId',s.resource_id,
                 'clusterId',s.request->'clusterId',
                 'resourceOperationId',s.resource_operation_id)
             FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
             WHERE s.operation_id=$1 AND o.status='running' AND s.action='reclaimVolume'
               AND s.status IN ('pending','running')",
        ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::forbidden)?;
        return Ok(Json(result));
    }
    if pi {
        // Issue only the current step's capability. Never expose previous
        // credentials (not even their digest) to a later step or completed job.
        result["intent"] = sqlx::query_scalar::<_, Value>(
            "SELECT jsonb_build_object('step',st.action,'resourceOperationId',st.resource_operation_id,\
                 'resourceRequests',jsonb_build_array(st.request->'resourceRequest'),\
                 'piEnabled',w.pi_enabled,'agentResourceId',a.resource_id,'privateVolumeId',a.private_volume_id,\
                 'sharedVolumeId',(SELECT resource_id FROM workspace.resource_bindings \
                     WHERE workspace_id=w.id AND shared),\
                 'creationOperationId',a.creation_operation_id,'credentialDelivered',a.credential_delivered,\
                 'sessionId',s.id,'mode',s.mode) \
             FROM workspace.operations o JOIN workspace.workspaces w ON w.id=o.object_id \
             JOIN workspace.pi_sessions s ON s.operation_id=o.operation_id AND s.workspace_id=w.id \
             JOIN workspace.agent_bindings a ON a.workspace_id=w.id \
             JOIN workspace.operation_steps st ON st.operation_id=o.operation_id \
             WHERE o.operation_id=$1 AND o.status='running' AND w.status='ready' \
             AND st.status IN ('pending','running') ORDER BY st.ordinal LIMIT 1",
        ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::forbidden)?;
        return Ok(Json(result));
    }
    if result["action"] == "create" && result["status"] == "running" {
        let routing: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('routingSample',s.request->'routingSample',
                   'resourceRequests',jsonb_build_array(s.request->'resourceRequest'))
             FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
             JOIN workspace.workspaces w ON w.id=o.object_id
             WHERE s.operation_id=$1 AND s.action='create' AND s.status='running'
               AND s.request ? 'routingSample' AND w.origin_service_client='labweaver-experiment'
               AND w.template_version_id::text=s.request->'routingSample'->>'templateVersionId'
               AND w.status NOT IN ('deleted','deleting')
             ORDER BY s.ordinal LIMIT 1",
        ).bind(id).fetch_optional(&state.store.pool).await?;
        if let Some(intent) = routing {
            result["intent"] = intent;
            return Ok(Json(result));
        }
    }
    let rows = sqlx::query("SELECT request FROM workspace.operation_steps WHERE operation_id=$1")
        .bind(id)
        .fetch_all(&state.store.pool)
        .await?;
    let requests = rows
        .iter()
        .filter_map(|row| row.try_get::<Value, _>("request").ok())
        .filter(|request| request.get("routingSample").is_none())
        .filter_map(|request| request.get("resourceRequest").cloned())
        .collect::<Vec<_>>();
    result["intent"] = json!({"resourceRequests":requests});
    Ok(Json(result))
}
pub(super) async fn retry_operation(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let (authorization, _) = state.store.operation(id).await?;
    let workspace = workspace(&state, &context, authorization.workspace_id, true).await?;
    if matches!(authorization.action.as_str(), "pi_create" | "pi_resume") {
        require_pi_enabled(&workspace)?;
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/operations/{id}/retry",
            &json!({"id":id}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let status: String = sqlx::query_scalar(
        "SELECT status FROM workspace.operations WHERE operation_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if status != "failed" {
        return Err(Error::conflict("Only a failed operation can be retried"));
    }
    let steps=sqlx::query("SELECT resource_id,before_fingerprint FROM workspace.operation_steps WHERE operation_id=$1 AND status='failed' AND resource_operation_id IS NULL").bind(id).fetch_all(&mut *tx).await?;
    // Read-only native observations happen without business row locks.
    tx.rollback().await?;
    for step in steps {
        if let (Some(resource), Some(before)) = (
            step.try_get::<Option<Uuid>, _>("resource_id")?,
            step.try_get::<Option<Value>, _>("before_fingerprint")?,
        ) {
            let manifest = state
                .resource
                .manifest(resource, Authorization::Caller(caller(&context)?))
                .await?;
            if json!(template::fingerprint(&manifest.manifest).map_err(|error| vec![error])?)
                != before
            {
                return Err(Error::conflict(
                    "Failed resource spec changed; create a new upgrade preview",
                ));
            }
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/operations/{id}/retry",
            &json!({"id":id}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let pi = matches!(authorization.action.as_str(), "pi_create" | "pi_resume" | "pi_stop");
    if pi {
        lock_ready(&mut tx, workspace.id, authorization.action != "pi_stop").await?;
    } else if authorization.action == "reclaim_volume" {
        let resource: Uuid = sqlx::query_scalar(
            "SELECT resource_id FROM workspace.operation_steps
             WHERE operation_id=$1 AND action='reclaimVolume' AND status='failed'",
        ).bind(id).fetch_one(&mut *tx).await?;
        Store::lock_reclaim(&mut tx, &workspace, resource, Some(id)).await?;
    } else {
        let status: String = sqlx::query_scalar(
            "SELECT status FROM workspace.workspaces WHERE id=$1 FOR UPDATE",
        ).bind(workspace.id).fetch_one(&mut *tx).await?;
        if matches!(status.as_str(), "deleted" | "deleting") {
            return Err(Error::conflict("Workspace is deleting or deleted"));
        }
    }
    let claimed = sqlx::query("UPDATE workspace.operations SET status='accepted',lease_token=NULL,lease_until=NULL WHERE operation_id=$1 AND status='failed'")
        .bind(id).execute(&mut *tx).await?.rows_affected();
    if claimed != 1 {
        return Err(Error::conflict("Only a failed operation can be retried"));
    }
    let session_id = if pi {
        Some(sqlx::query_scalar::<_, Uuid>(
            "UPDATE workspace.pi_sessions SET status=$3,terminal_id=NULL \
             WHERE workspace_id=$1 AND operation_id=$2 AND status='failed' RETURNING id",
        ).bind(workspace.id).bind(id)
            .bind(if authorization.action == "pi_stop" { "stopping" } else { "creating" })
            .fetch_optional(&mut *tx).await?.ok_or_else(|| Error::conflict("Pi operation superseded"))?)
    } else {
        None
    };
    sqlx::query("UPDATE workspace.operation_steps SET status='pending',diagnostic=NULL,request=jsonb_set(jsonb_set(request,'{retryResource}','true'),'{retryAttempt}',to_jsonb(COALESCE((request->>'retryAttempt')::bigint,0)+1)) WHERE operation_id=$1 AND status='failed'").bind(id).execute(&mut *tx).await?;
    let receipt_operation = Store::accept(
        &mut tx,
        &context.actor,
        authorization.workspace_id,
        Some(authorization.project_id),
        Some(authorization.billing_project_id),
        "retry",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(receipt_operation)
        .execute(&mut *tx)
        .await?;
    let mut result = accepted(authorization.workspace_id, id)?;
    if let Some(session_id) = session_id {
        result.body["piSessionId"] = json!(session_id);
    }
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/operations/{id}/retry",
        authorization.workspace_id,
        receipt_operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}

pub(super) async fn cancel_task(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, resource)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let current = workspace(&state, &context, id, true).await?;
    if !current
        .resources
        .iter()
        .any(|binding| binding.resource_id == resource)
    {
        return Err(Error::not_found());
    }
    let observed = state
        .resource
        .get(resource, Authorization::Caller(caller(&context)?))
        .await?;
    if observed.kind != contracts::resource::ResourceKind::Task {
        return Err(Error::invalid(
            "Only Task resources have a cancellation operation; use start/stop for containers and VMs",
        ));
    }
    if observed.project_id != current.project_id
        || observed.owner.owner_service != OwnerService::Workspace || observed.owner.owner_id != id
    {
        return Err(Error::not_found());
    }
    let payer = billing(&state, &context, current.project_id).await?;
    let route = "/api/v1/workspaces/{id}/resources/{resourceId}/cancel";
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            route,
            &json!({"id":id,"resourceId":resource}),
            &Value::Null,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let step = Step {
        name: current
            .resources
            .iter()
            .find(|binding| binding.resource_id == resource)
            .ok_or_else(Error::not_found)?
            .logical_name
            .clone(),
        // A Task's creation operation completed when its Job was accepted.
        // Resource stop cancels the live Job and waits for its Pods to leave.
        action: "stop".into(),
        resource_id: Some(resource),
        request: json!({}),
        before: None,
    };
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(current.project_id),
        Some(payer),
        "cancel_task",
        &[step],
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        route,
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
