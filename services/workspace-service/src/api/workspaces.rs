use super::*;
pub(super) async fn list_workspaces(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<Workspace>>, Error> {
    let projects = state.supervisor.projects(caller(&context)?).await?;
    Ok(Json(state.store.list(&projects, context.restricted_workspace, &query).await?))
}
pub(super) async fn get_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
) -> Result<Json<Workspace>, Error> {
    Ok(Json(workspace(&state, &context, id, false).await?))
}
pub(super) fn resource_kind(kind: ResourceKind) -> contracts::resource::ResourceKind {
    match kind {
        ResourceKind::Container => contracts::resource::ResourceKind::Container,
        ResourceKind::Vm => contracts::resource::ResourceKind::Vm,
        ResourceKind::Task => contracts::resource::ResourceKind::Task,
        ResourceKind::Volume => contracts::resource::ResourceKind::Volume,
        ResourceKind::Network => contracts::resource::ResourceKind::Network,
    }
}
pub(crate) fn create_step(
    workspace: Uuid,
    project: Uuid,
    cluster: Uuid,
    resource: &TemplateResource,
) -> Result<Step, Error> {
    if resource.name.starts_with('$') {
        return Err(Error::invalid("Names starting with $ are reserved for Workspace operations"));
    }
    Ok(Step {
        name: resource.name.clone(),
        action: "create".into(),
        resource_id: None,
        before: None,
        request: json!({"resource":CreateResource{project_id:project,cluster_id:cluster,owner:ResourceOwner{project_id:project,owner_service:OwnerService::Workspace,owner_id:workspace},kind:resource_kind(resource.kind),spec:resource.spec.clone()},"dependsOn":resource.depends_on,"deletePolicy":resource.delete_policy,"guestSupportsVirtiofs":resource.guest_supports_virtiofs}),
    })
}
// Only the authenticated Experiment operation may grant access to a release's
// source project or course. None of these grants come from CreateWorkspace.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspacePolicy {
    template_project_id: Option<Uuid>,
    course_id: Option<Uuid>,
    #[serde(default)]
    pi_enabled: bool,
}
fn release_policy(intent: &Value, request: &Value, payer: Uuid) -> Result<WorkspacePolicy, Error> {
    if &intent["workspaceRequest"] != request || intent["billingProjectId"] != json!(payer) {
        return Err(Error::forbidden());
    }
    serde::Deserialize::deserialize(intent).map_err(|_| Error::forbidden())
}

#[cfg(test)]
#[test]
fn release_grants_are_bound_to_the_exact_create_and_payer() -> Result<(), Error> {
    let payer = Uuid::now_v7();
    let project = Uuid::now_v7();
    let course = Uuid::now_v7();
    let mut request = json!({
        "projectId": Uuid::now_v7(), "templateVersionId": Uuid::now_v7(),
        "parameters": {"piEnabled":true,"courseId":Uuid::now_v7()}
    });
    let mut intent = json!({
        "workspaceRequest":request, "billingProjectId":payer,
        "courseId":course, "templateProjectId":project
    });
    let policy = release_policy(&intent, &request, payer)?;
    assert_eq!(policy.course_id, Some(course));
    assert_eq!(policy.template_project_id, Some(project));
    assert!(!policy.pi_enabled);
    intent["piEnabled"] = json!(true);
    assert!(release_policy(&intent, &request, payer)?.pi_enabled);
    assert!(release_policy(&intent, &request, project).is_err());
    request["templateVersionId"] = json!(Uuid::now_v7());
    assert!(release_policy(&intent, &request, payer).is_err());
    Ok(())
}
pub(super) async fn create_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let body: CreateWorkspace = serde_json::from_value(raw.clone())?;
    authorize(&state, &context, body.project_id, true).await?;
    let payer = billing(&state, &context, body.project_id).await?;
    if context.restricted_workspace.is_some() {
        return Err(Error::forbidden());
    }
    let policy = if let Some(operation) = context.source_operation {
        if key(&headers)? != operation.to_string() {
            return Err(Error::forbidden());
        }
        release_policy(&context.continuation["intent"], &raw, payer)?
    } else {
        WorkspacePolicy {
            template_project_id: Some(body.project_id),
            course_id: None,
            pi_enabled: true,
        }
    };
    validate_name(&body.name)?;
    verify_ssh(&body.ssh_endpoints).await?;
    let (resources, directory, routing) = if let Some(id) = body.template_version_id {
        let version = state
            .store
            .template(id, policy.template_project_id, policy.course_id)
            .await?;
        let grant = crate::routing_sample::creation_grant(&version, &context.continuation, &body)?;
        (
            template::instantiate(&version.template, &body.parameters)?,
            version.template.shared_directory,
            grant,
        )
    } else {
        if !body.parameters.is_empty() {
            return Err(Error::invalid("Parameters require a template version"));
        }
        (Vec::new(), None, None)
    };
    let size = directory.as_ref().map_or(5, |directory| directory.size_gi_b);
    let backing = directory.as_ref().map_or(VolumeBacking::Local, |directory| directory.backing);
    check_placement(&resources, backing)?;
    if let Some(caller) = &context.caller {
        let response = state
            .resource
            .request(
                http::Method::GET,
                &format!("/api/v1/clusters/{}", body.cluster_id),
                Authorization::Caller(caller),
            )
            .await?
            .send()
            .await
            .map_err(resource_client::Error::from)?;
        let cluster: Value = ResourceClient::decode(response).await?;
        if cluster["id"] != json!(body.cluster_id) {
            return Err(Error::not_found());
        }
    }
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces",
            &json!({}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO workspace.workspaces
         (id,project_id,cluster_id,name,template_version_id,parameters,status,ssh_endpoints,
          shared_directory_backing,origin_service_client,origin_operation_id,pi_enabled)
         VALUES($1,$2,$3,$4,$5,$6,'creating',$7,$8,$9,$10,$11)",
    )
    .bind(id)
    .bind(body.project_id)
    .bind(body.cluster_id)
    .bind(body.name)
    .bind(body.template_version_id)
    .bind(sqlx::types::Json(&body.parameters))
    .bind(sqlx::types::Json(&body.ssh_endpoints))
    .bind(match backing {
        VolumeBacking::Local => "local",
        VolumeBacking::Network => "network",
    })
    .bind(&context.source_client)
    .bind(context.source_operation)
    .bind(policy.pi_enabled)
    .execute(&mut *tx)
    .await?;
    let mut steps = vec![Step {
        name: "$cluster".into(),
        action: "validateCluster".into(),
        resource_id: None,
        request: json!({}),
        before: None,
    }];
    steps.push(Step {
        name: "project-work".into(),
        action: "sharedVolume".into(),
        resource_id: None,
        before: None,
        request: json!({"sizeGiB":size,"backing":backing}),
    });
    for resource in resources {
        let mut step = create_step(id, body.project_id, body.cluster_id, &resource)?;
        if resource.kind == ResourceKind::Vm && let Some(grant) = &routing {
            step.request["routingSample"] = grant.clone();
            step.request["routingSample"]["role"] = json!(resource.name);
            step.request["routingPreview"] = json!(context.continuation["action"] == "experimentPreview");
        }
        steps.push(step);
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(body.project_id),
        Some(payer),
        "create",
        &steps,
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
fn validate_name(name: &str) -> Result<(), Error> {
    if name.trim().is_empty() || name.len() > 120 {
        Err(Error::invalid("Name must contain 1..120 bytes"))
    } else {
        Ok(())
    }
}
pub(super) fn member_node_group(resource: &TemplateResource) -> Option<&str> {
    match resource.kind {
        ResourceKind::Container => resource
            .spec
            .pointer("/profile/nodeGroup")
            .and_then(Value::as_str),
        ResourceKind::Vm => resource.spec.get("nodeGroup").and_then(Value::as_str),
        _ => None,
    }
}
/// Local directories pin every member to the first member's node; declared
/// constraints that can never share one node fail before any resource is created.
pub(crate) fn check_placement(resources: &[TemplateResource], backing: VolumeBacking) -> Result<(), Error> {
    if backing == VolumeBacking::Network {
        let containers = resources
            .iter()
            .filter(|resource| resource.kind == ResourceKind::Container)
            .map(|resource| resource.name.clone())
            .collect::<Vec<_>>();
        if !containers.is_empty() {
            return Err(Error::placement_conflict(
                format!(
                    "A network shared directory requires every member to be a virtual machine, but {} is a container",
                    containers.join(", ")
                ),
                &containers,
            ));
        }
        return Ok(());
    }
    let mut groups = BTreeMap::<&str, Vec<String>>::new();
    for resource in resources
        .iter()
        .filter(|resource| matches!(resource.kind, ResourceKind::Container | ResourceKind::Vm))
    {
        if let Some(group) = member_node_group(resource) {
            groups.entry(group).or_default().push(resource.name.clone());
        }
    }
    if groups.len() > 1 {
        let members = groups
            .values()
            .flatten()
            .cloned()
            .collect::<Vec<String>>();
        return Err(Error::placement_conflict(
            format!(
                "A local shared directory requires every member on one node, but members declare different node groups: {}",
                members.join(", ")
            ),
            &members,
        ));
    }
    Ok(())
}
async fn verify_ssh(endpoints: &[SshEndpoint]) -> Result<(), Error> {
    let mut names = std::collections::BTreeSet::new();
    for endpoint in endpoints {
        if !names.insert(&endpoint.name)
            || endpoint.port == 0
            || endpoint.user.is_empty()
            || endpoint.credential_secret_ref.is_empty()
            || endpoint.host.is_empty()
            || endpoint.host.starts_with('-')
            || !endpoint
                .host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
        {
            return Err(Error::invalid("Invalid or duplicate SSH endpoint"));
        }
        let key = ssh_key::PublicKey::from_openssh(&endpoint.host_key)
            .map_err(|_| Error::invalid("Invalid SSH host key"))?;
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio::process::Command::new("ssh-keyscan")
                .args(["-T", "10", "-p", &endpoint.port.to_string(), &endpoint.host])
                .output(),
        )
        .await
        .map_err(|_| Error::unavailable("SSH host key verification timed out"))?
        .map_err(|_| Error::unavailable("ssh-keyscan is unavailable"))?;
        let matched = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, key)| key))
            .filter_map(|line| ssh_key::PublicKey::from_openssh(line).ok())
            .any(|observed| observed.key_data() == key.key_data());
        if !output.status.success() || !matched {
            return Err(Error::conflict(
                "Remote SSH host key does not match the pinned key",
            ));
        }
    }
    Ok(())
}
pub(super) async fn update_workspace(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<Response, Error> {
    let previous = workspace(&state, &context, id, true).await?;
    let body: UpdateWorkspace = serde_json::from_value(raw.clone())?;
    validate_name(&body.name)?;
    verify_ssh(&body.ssh_endpoints).await?;
    let payer = billing(&state, &context, previous.project_id).await?;
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "PATCH",
            "/api/v1/workspaces/{id}",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let updated=sqlx::query("UPDATE workspace.workspaces SET name=$2,ssh_endpoints=$3,revision=revision+1 WHERE id=$1 AND revision=$4").bind(id).bind(&body.name).bind(json!(body.ssh_endpoints)).bind(i64::try_from(revision(&headers)?).map_err(|_|Error::invalid("Invalid revision"))?).execute(&mut *tx).await?.rows_affected();
    if updated != 1 {
        return Err(Error::conflict("Workspace revision changed"));
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(previous.project_id),
        Some(payer),
        "update",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    let mut updated = previous;
    updated.name = body.name;
    updated.ssh_endpoints = body.ssh_endpoints;
    updated.revision += 1;
    let result = MutationResponse {
        status: 200,
        body: json!(updated),
    };
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "PATCH",
        "/api/v1/workspaces/{id}",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub(crate) fn binding_order(workspace: &Workspace) -> Result<Vec<&ResourceBinding>, Error> {
    let bindings = workspace.resources.iter().filter(|binding| !binding.shared).collect::<Vec<_>>();
    let graph = TemplateInput {
        name: "bindings".into(),
        version: "1".into(),
        visibility: TemplateVisibility::Platform,
        owner_id: None,
        parameters: BTreeMap::new(),
        shared_directory: None,
        resources: bindings.iter().map(|binding| TemplateResource {
            name: binding.logical_name.clone(),
            kind: ResourceKind::Container,
            spec: json!({}),
            depends_on: binding.depends_on.clone(),
            delete_policy: binding.delete_policy,
            guest_supports_virtiofs: true,
        }).collect(),
    };
    let order = template::validate(&graph)?;
    Ok(order.into_iter().map(|index| bindings[index]).collect())
}
