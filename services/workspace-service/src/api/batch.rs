use super::*;
pub(super) async fn batch(
    state: &ApiState,
    context: &Context,
    id: Uuid,
    headers: &HeaderMap,
    action: &str,
    only: Option<Uuid>,
    body: Value,
    method: &str,
    route: &str,
) -> Result<Response, Error> {
    let current = workspace(state, context, id, true).await?;
    let payer = billing(state, context, current.project_id).await?;
    if let Some(resource) = only {
        if action == "delete" && current.status == "deleted" {
            // A successful reclaim removes its binding. Resolve the receipt
            // after authorization but before requiring that binding again.
            let (mut tx, replay) = state.store.begin(
                &context.actor, key(headers)?, method, route,
                &json!({"id":id,"resourceId":resource}), &body,
            ).await?;
            if let Some(replay) = replay {
                return response(replay);
            }
            let binding = current.resources.iter()
                .find(|binding| binding.resource_id == resource)
                .ok_or_else(Error::not_found)?;
            if !binding.shared || binding.logical_name != "project-work"
                || binding.delete_policy != DeletePolicy::Retain
            {
                return Err(Error::conflict("Workspace deleted"));
            }
            if headers.contains_key("if-match") && revision(headers)? != current.revision {
                return Err(Error::conflict("Workspace revision changed"));
            }
            let owner = Store::lock_reclaim(&mut tx, &current, resource, None).await?;
            let operation = Store::accept(
                &mut tx, &context.actor, id, Some(current.project_id), Some(payer),
                "reclaim_volume",
                &[Step {
                    name: binding.logical_name.clone(),
                    action: "reclaimVolume".into(),
                    resource_id: Some(resource),
                    request: json!({"ownerWorkspaceId":owner,"clusterId":current.cluster_id}),
                    before: None,
                }],
            ).await?;
            let result = accepted(id, operation)?;
            Store::receipt(
                &mut tx, &context.actor, key(headers)?, method, route, id, operation, &result,
            ).await?;
            tx.commit().await?;
            return response(result);
        }
        let binding = current
            .resources
            .iter()
            .find(|binding| binding.resource_id == resource)
            .ok_or_else(Error::not_found)?;
        if action == "delete" && binding.shared {
            return Err(Error::conflict(
                "Delete all attached Workspaces before reclaiming the retained project directory",
            ));
        }
        if action == "delete"
            && current
                .resources
                .iter()
                .any(|other| other.depends_on.contains(&binding.logical_name))
        {
            return Err(Error::conflict(
                "Remove dependent resources before deleting this binding",
            ));
        }
    }
    let mut order = binding_order(&current)?;
    if matches!(action, "delete" | "stop") {
        order.reverse();
    }
    let mut steps = Vec::new();
    let mut step_request = if action == "manifest" {
        json!({"body":body})
    } else {
        body.clone()
    };
    if let Some(version) = headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
    {
        step_request["ifMatch"] = json!(version);
    }
    for binding in order {
        if only.is_some_and(|resource| resource != binding.resource_id) {
            continue;
        }
        if matches!(action, "start" | "stop") {
            let resource = state
                .resource
                .get(binding.resource_id, Authorization::Caller(caller(context)?))
                .await?;
            if matches!(
                resource.kind,
                contracts::resource::ResourceKind::Volume
                    | contracts::resource::ResourceKind::Network
            ) {
                continue;
            }
        }
        if only.is_none() && action == "delete" && binding.delete_policy == DeletePolicy::Retain {
            continue;
        }
        steps.push(Step {
            name: binding.logical_name.clone(),
            action: action.into(),
            resource_id: Some(binding.resource_id),
            request: step_request.clone(),
            before: None,
        });
    }
    let (mut tx, replay) = state.store.begin(
        &context.actor, key(headers)?, method, route,
        &json!({"id":id,"resourceId":only}), &body,
    ).await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let status: String =
        sqlx::query_scalar("SELECT status FROM workspace.workspaces WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if only.is_none() && matches!(action, "stop" | "delete") && matches!(status.as_str(), "creating" | "updating") {
        // Only supersede a bound, still waiting classroom operation. Serialize
        // with Resource admission, not with arbitrary in-flight provisioning.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text,25))")
            .bind(id).execute(&mut *tx).await?;
        let cancelled = sqlx::query(
            "UPDATE workspace.operations o SET status='cancelled',lease_token=NULL,lease_until=NULL,
                sync_pending=true,updated_at=now()
             WHERE o.object_id=$1 AND o.project_id=$2 AND o.action IN ('create','start','resource_action')
               AND o.status='running' AND EXISTS(
                 SELECT FROM workspace.operation_steps s JOIN resource.classroom_machines m
                 ON m.waiting_operation_id=s.resource_operation_id AND m.resource_id=s.resource_id
                 WHERE s.operation_id=o.operation_id AND m.workspace_id=o.object_id AND m.project_id=o.project_id
                   AND s.status='running' AND s.action IN ('create','start') AND s.resource_id=ANY($3))",
        ).bind(id).bind(current.project_id)
            .bind(steps.iter().filter_map(|s|s.resource_id).collect::<Vec<_>>())
            .execute(&mut *tx).await?;
        if cancelled.rows_affected()!=1 {
            return Err(Error::conflict("Workspace is not waiting for classroom capacity"));
        }
    } else if matches!(status.as_str(), "creating" | "upgrading" | "deleting" | "updating" | "deleted") {
        return Err(Error::conflict("Another Workspace operation is active or Workspace deleted"));
    }
    let mut private_volume: Option<Uuid> = None;
    if only.is_none() {
        // Serialize the cleanup snapshot with Pi acceptance and retries.
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace.operations WHERE object_id=$1 \
             AND action IN ('pi_create','pi_stop','pi_resume') AND status IN ('accepted','running'))",
        ).bind(id).fetch_one(&mut *tx).await?;
        if active {
            return Err(Error::conflict("A native pi operation is active"));
        }
        let agent = sqlx::query(
            "SELECT resource_id,private_volume_id,client_id,EXISTS(SELECT 1 FROM workspace.operation_steps \
             WHERE operation_id=creation_operation_id AND action='agentCredentials' \
             AND request->>'credentialAttempted'='true') AS attempted \
             FROM workspace.agent_bindings WHERE workspace_id=$1",
        ).bind(id).fetch_optional(&mut *tx).await?;
        if let Some(agent) = agent {
            if action == "delete" {
                // Pod deletion reaps every process even if PID1 is unreachable.
                let mut cleanup = Vec::new();
                if agent.try_get::<bool, _>("attempted")? || agent.try_get::<Option<String>, _>("client_id")?.is_some() {
                    cleanup.push(Step {
                        name: "$agent-disable".into(),
                        action: "clientDisable".into(),
                        resource_id: None,
                        request: json!({}),
                        before: None,
                    });
                }
                if let Some(resource) = agent.try_get::<Option<Uuid>, _>("resource_id")? {
                    cleanup.push(Step {
                        name: "$agent-delete".into(),
                        action: "agentDelete".into(),
                        resource_id: Some(resource),
                        request: json!({}),
                        before: None,
                    });
                }
                // An Agent create reply may have been lost before the resource
                // ID was bound. Discover and reclaim it before removing its PVC.
                private_volume = agent.try_get("private_volume_id")?;
                cleanup.extend(steps);
                steps = cleanup;
            } else if let Some(resource) = agent.try_get::<Option<Uuid>, _>("resource_id")? {
                steps.push(Step {
                    name: "$agent".into(),
                    action: action.into(),
                    resource_id: Some(resource),
                    request: json!({}),
                    before: None,
                });
            }
        }
    }
    if action == "delete" && only.is_none() {
        steps.push(Step {
            name: "$discover-delete".into(),
            action: "discoverDelete".into(),
            resource_id: None,
            request: json!({"privateVolumeId":private_volume}),
            before: None,
        });
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(current.project_id),
        Some(payer),
        if only.is_none() {
            action
        } else {
            "resource_action"
        },
        &steps,
    )
    .await?;
    if only.is_none() && action == "start" {
        // Continue untouched template members after a stopped initial create.
        // The first (already bound) member is resumed by the normal start step.
        sqlx::query(
            "WITH moved AS (
               UPDATE workspace.creation_progress p SET operation_id=$2
               FROM workspace.operation_steps s JOIN workspace.operations o USING(operation_id)
               WHERE o.object_id=$1 AND o.status='cancelled' AND p.workspace_id=$1
               AND p.operation_id=o.operation_id AND p.logical_name=s.logical_name
               AND s.action='create' AND s.status='pending'
               RETURNING s.logical_name,s.action,s.request,s.ordinal)
             INSERT INTO workspace.operation_steps(operation_id,ordinal,logical_name,action,request,status)
             SELECT $2,$3::int+ordinal,logical_name,action,request,'pending' FROM moved",
        ).bind(id).bind(operation).bind(i32::try_from(steps.len()).map_err(|_|Error::invalid("Too many machines"))?)
            .execute(&mut *tx).await?;
    }
    if only.is_none() {
        sqlx::query("UPDATE workspace.workspaces SET status=$2 WHERE id=$1")
            .bind(id)
            .bind(if action == "delete" {
                "deleting"
            } else {
                "updating"
            })
            .execute(&mut *tx)
            .await?;
    }
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(headers)?,
        method,
        route,
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
macro_rules! batch_handler {
    ($name:ident,$action:literal,$method:literal,$route:literal) => {
        pub(super) async fn $name(
            State(state): State<Arc<ApiState>>,
            Extension(context): Extension<Context>,
            Path(id): Path<Uuid>,
            headers: HeaderMap,
            _body: EmptyMutation,
        ) -> Result<Response, Error> {
            batch(
                &state,
                &context,
                id,
                &headers,
                $action,
                None,
                Value::Null,
                $method,
                $route,
            )
            .await
        }
    };
}
batch_handler!(
    start_workspace,
    "start",
    "POST",
    "/api/v1/workspaces/{id}/start"
);
batch_handler!(
    stop_workspace,
    "stop",
    "POST",
    "/api/v1/workspaces/{id}/stop"
);
#[derive(serde::Deserialize)]
pub(super) struct DeleteWorkspaceQuery {
    #[serde(rename = "confirmName")]
    confirm_name: Option<String>,
}
pub(super) async fn delete_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteWorkspaceQuery>,
    headers: HeaderMap,
    _body: EmptyMutation,
) -> Result<Response, Error> {
    let current = workspace(&state, &context, id, true).await?;
    if query.confirm_name.as_deref() != Some(current.name.as_str()) {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            format!(
                "Deleting a Workspace requires ?confirmName={}",
                current.name
            ),
        ));
    }
    batch(
        &state,
        &context,
        id,
        &headers,
        "delete",
        None,
        Value::Null,
        "DELETE",
        "/api/v1/workspaces/{id}",
    )
    .await
}
macro_rules! resource_handler {
    ($name:ident,$action:literal,$method:literal,$route:literal) => {
        pub(super) async fn $name(
            State(state): State<Arc<ApiState>>,
            Extension(context): Extension<Context>,
            Path((id, resource)): Path<(Uuid, Uuid)>,
            headers: HeaderMap,
            _body: EmptyMutation,
        ) -> Result<Response, Error> {
            batch(
                &state,
                &context,
                id,
                &headers,
                $action,
                Some(resource),
                Value::Null,
                $method,
                $route,
            )
            .await
        }
    };
}
resource_handler!(
    start_resource,
    "start",
    "POST",
    "/api/v1/workspaces/{id}/resources/{resourceId}/start"
);
resource_handler!(
    stop_resource,
    "stop",
    "POST",
    "/api/v1/workspaces/{id}/resources/{resourceId}/stop"
);
resource_handler!(
    delete_resource,
    "delete",
    "DELETE",
    "/api/v1/workspaces/{id}/resources/{resourceId}"
);
