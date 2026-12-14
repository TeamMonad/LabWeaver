use super::{*, files::*, worker_ops::{validate_pi_start, validate_terminal_attach}};
pub async fn terminal(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: _, raw }: MutationJson<CreateTerminal>,
) -> Result<Response, Error> {
    let resource = authorized(&s, &a, id, Access::Operate, false).await?;
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/terminals",
        &json!({"id":id}),
        &raw,
        resource.owner.owner_id,
    )?;
    let terminal_id = Uuid::now_v7();
    let terminal = Terminal {
        terminal_id,
        resource_id: id,
        project_id: resource.project_id,
        session: format!("t-{}", terminal_id.simple()),
        created_at: now()?,
    };
    let accepted = s
        .store
        .accept(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources/{id}/terminals",
            &json!({"id":id}),
            &raw,
            id,
            resource.project_id,
            "terminal",
            &json!({"terminalId":terminal_id}),
            201,
            serde_json::to_value(terminal)?,
        )
        .await?;
    wait_operation(&s, accepted.operation_id).await?;
    response(accepted)
}
pub async fn get_terminal(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Terminal>, Error> {
    let terminal = s.store.terminal(id).await?;
    authorized(&s, &a, terminal.resource_id, Access::View, false).await?;
    Ok(Json(terminal))
}
async fn terminal_access(
    state: &ApiState,
    actor: &Actor,
    terminal: &Terminal,
) -> Result<(Resource, Option<contracts::platform::EffectiveProjectRole>), Error> {
    let (resource, role) = api::checked_resource(
        state, actor, terminal.resource_id, Access::Operate, false,
    ).await?;
    if matches!(resource.status, ResourceStatus::Deleting | ResourceStatus::Deleted) {
        return Err(Error::not_found());
    }
    if crate::pi::is_agent(&resource) {
        if !actor.service.as_ref().is_some_and(|service| state.gateway_clients.contains(service))
            || actor.caller.is_none() || terminal.project_id != resource.project_id
        {
            return Err(Error::forbidden());
        }
        crate::identity::permits(role.ok_or_else(Error::forbidden)?, Access::Mutate)?;
        crate::pi::live_session(&state.identity, &resource, terminal.terminal_id, "interactive").await?;
    }
    Ok((resource, role))
}
pub async fn terminal_authorize(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<contracts::resource::AuthorizedEndpoint>, Error> {
    if a.caller.is_none() {
        return Err(Error::forbidden());
    }
    let terminal = s.store.terminal(id).await?;
    let (resource, role) = terminal_access(&s, &a, &terminal).await?;
    crate::console::authorized_endpoint(&resource, role)
}
pub async fn terminal_stream(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    if a.caller.is_none() {
        return Err(Error::forbidden());
    }
    let terminal = s.store.terminal(id).await?;
    let (resource, _) = terminal_access(&s, &a, &terminal).await?;
    let target = s.worker.target(terminal.resource_id).await?;
    let runtime: Option<Value> =
        sqlx::query_scalar("SELECT runtime FROM resource.terminals WHERE id=$1")
            .bind(id)
            .fetch_one(&s.store.pool)
            .await?;
    let runtime = runtime.as_ref().ok_or_else(|| Error::conflict("Terminal is not open"))?;
    validate_terminal_attach(runtime, id)?;
    if crate::pi::is_agent(&resource) {
        validate_pi_start(runtime, id, "interactive")?;
        let status: Value = runtime_result(s.worker.transport.request_json(
            &target, &json!({"op":"piStatus","sessionId":id}),
        ).await?)?;
        validate_pi_start(&status, id, "interactive")?;
        if status["incarnation"] != runtime["incarnation"] {
            return Err(Error::conflict("Native pi incarnation changed"));
        }
    } else if runtime.get("sessionId").is_some() {
        return Err(Error::forbidden());
    }
    Ok(ws
        .max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| async move {
            if let Err(error) = bridge_terminal(s, h, socket, terminal, resource, target).await {
                tracing::warn!(
                    event = "resource.terminal.closed",
                    diagnostic_code = error.code
                );
            }
        }))
}
async fn bridge_terminal(
    s: Arc<ApiState>,
    headers: HeaderMap,
    socket: WebSocket,
    terminal: Terminal,
    resource: Resource,
    target: crate::execution::ExecutionTarget,
) -> Result<(), Error> {
    use kube::api::{AttachParams, TerminalSize};
    let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
        kube::Api::namespaced(s.worker.stream_kube.clone(), &target.namespace);
    let mut process = pods
        .exec(
            &target.pod_name,
            [
                crate::container::RUNTIME_BINARY,
                "terminal-attach",
                &terminal.terminal_id.to_string(),
            ],
            &AttachParams::default()
                .container("runtime")
                .stdin(true)
                .stdout(true)
                .stderr(false)
                .tty(true),
        )
        .await
        .map_err(crate::container::CoreError::from)?;
    let mut stdin = process
        .stdin()
        .ok_or_else(|| Error::unavailable("Terminal stdin missing"))?;
    let mut stdout = process
        .stdout()
        .ok_or_else(|| Error::unavailable("Terminal stdout missing"))?;
    let mut resize = process
        .terminal_size()
        .ok_or_else(|| Error::unavailable("Terminal resize missing"))?;
    let (mut sink, mut source) = socket.split();
    let mut timer = tokio::time::interval(Duration::from_secs(15));
    let mut buffer = [0u8; 8 * 1024];
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    let mut forwarded_valid = true;
    const ACTIVITY_FLUSH_INTERVAL: Duration = Duration::from_secs(15);
    let mut last_activity_flush: Option<tokio::time::Instant> = None;
    let mut activity_dirty = false;
    let result=async {
        loop {tokio::select!{
            message=source.next()=>{match message{Some(Ok(Message::Binary(bytes)))=>{if !bytes.is_empty(){stdin.write_all(&bytes).await?;let now=tokio::time::Instant::now();if last_activity_flush.is_none_or(|t|now.duration_since(t)>=ACTIVITY_FLUSH_INTERVAL){s.store.activity(resource.resource_id).await?;input_activity(&s,&resource).await?;last_activity_flush=Some(now);activity_dirty=false;}else{activity_dirty=true;}}},Some(Ok(Message::Text(text)))=>{let value:Value=serde_json::from_str(&text)?;if value["type"]!="resize"{return Err(Error::invalid("Only resize JSON is accepted"));}let cols=value["cols"].as_u64().and_then(|v|u16::try_from(v).ok()).filter(|v|*v>0).ok_or_else(||Error::invalid("Invalid terminal width"))?;let rows=value["rows"].as_u64().and_then(|v|u16::try_from(v).ok()).filter(|v|*v>0).ok_or_else(||Error::invalid("Invalid terminal height"))?;resize.send(TerminalSize{width:cols,height:rows}).await.map_err(|_|Error::unavailable("Terminal resize channel closed"))?;},Some(Ok(Message::Ping(bytes)))=>sink.send(Message::Pong(bytes)).await.map_err(|_|Error::unavailable("Terminal connection closed"))?,Some(Ok(Message::Pong(_)))=>{},_=>break,}},
            count=stdout.read(&mut buffer)=>{let count=count?;if count==0{break;}sink.send(Message::Binary(Bytes::copy_from_slice(&buffer[..count]))).await.map_err(|_|Error::unavailable("Terminal connection closed"))?;},
            _=heartbeat.tick()=>{
                crate::classroom::heartbeat(&s.store.pool,resource.resource_id).await?;
                if activity_dirty {
                    s.store.activity(resource.resource_id).await?;
                    input_activity(&s,&resource).await?;
                    last_activity_flush=Some(tokio::time::Instant::now());
                    activity_dirty=false;
                }
            },
            _=timer.tick()=>{
                if activity_dirty {
                    let now=tokio::time::Instant::now();
                    if last_activity_flush.is_none_or(|t|now.duration_since(t)>=ACTIVITY_FLUSH_INTERVAL) {
                        s.store.activity(resource.resource_id).await?;
                        input_activity(&s,&resource).await?;
                        last_activity_flush=Some(now);
                        activity_dirty=false;
                    }
                }
                let current=if forwarded_valid{
                    match s.identity.authenticate(&headers).await{
                        Ok(actor)=>api::checked_resource(&s,&actor,resource.resource_id,
                            if crate::pi::is_agent(&resource) {Access::Mutate} else {Access::Operate},false).await?.0,
                        Err(error) if error.status==http::StatusCode::UNAUTHORIZED=>{forwarded_valid=false;s.store.resource(resource.resource_id).await?}
                        Err(error)=>return Err(error),
                    }
                }else{s.store.resource(resource.resource_id).await?};
                if matches!(current.status,ResourceStatus::Deleting|ResourceStatus::Deleted){break;}
                let generation=s.worker.target(resource.resource_id).await?;
                if generation.pod_uid!=target.pod_uid||generation.container_id!=target.container_id{break;}
            }
        }}Ok::<(),Error>(())
    }.await;
    process.abort();
    let _ = process.join().await;
    result
}
async fn input_activity(s: &ApiState, resource: &Resource) -> Result<(), Error> {
    if resource.owner.owner_service != OwnerService::Sandbox {
        return Ok(());
    }
    let endpoint = s
        .identity
        .scenarios
        .values()
        .find(|e| e.owner_service == OwnerService::Sandbox)
        .ok_or_else(|| Error::unavailable("Sandbox activity endpoint missing"))?;
    let target = endpoint
        .base_url
        .join(&format!(
            "/internal/v1/sandboxes/{}/activity",
            resource.owner.owner_id
        ))
        .map_err(|_| Error::invalid("Invalid Sandbox activity URL"))?;
    let mut h = HeaderMap::new();
    s.identity
        .tokens
        .bearer_auth_for(
            &mut h,
            &endpoint.audience,
            &std::collections::BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Activity authentication unavailable"))?;
    let response = s.identity.http.post(target).headers(h).send().await?;
    if !response.status().is_success() {
        return Err(Error::unavailable("Activity persistence unavailable"));
    }
    Ok(())
}
pub async fn pi(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((id, op)): Path<(Uuid, String)>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<Value>,
) -> Result<Response, Error> {
    let observation = ["piStatus", "piOutput", "piWriterRenew"].contains(&op.as_str());
    let access = if op == "piStatus" {
        Access::View
    } else {
        Access::Mutate
    };
    let (resource, _) = api::checked_resource(&s, &a, id, access, false).await?;
    if !crate::pi::is_agent(&resource) {
        return Err(Error::forbidden());
    }
    if body["op"] != op || body.get("deliveryId").is_some() {
        return Err(Error::invalid("Invalid pi operation"));
    }
    let session = crate::identity::fact_id(&body["sessionId"])?;
    if let Some(facts) = &a.continuation {
        s.identity.owner_allowed(&a, OwnerService::Workspace)?;
        let step = match op.as_str() {
            "piStart" => "piStart",
            "piStop" | "piStatus" => "piStop",
            _ => return Err(Error::forbidden()),
        };
        let intent = crate::pi::bound_step(&resource, facts, step)?;
        if intent["sessionId"] != body["sessionId"]
            || (op == "piStart" && (body["mode"] != intent["mode"]
                || body["resume"] != (facts["action"] == "pi_resume")))
        {
            return Err(Error::forbidden());
        }
        if !observation {
            s.identity.continuation_request(
                &a, "POST", crate::pi::COMMAND, &json!({"id":id,"op":op}),
                &raw, resource.owner.owner_id,
            )?;
        }
    } else if a.caller.is_none() {
        return Err(Error::forbidden());
    } else if a.service.as_ref().is_some_and(|client| s.gateway_clients.contains(client)) {
        if !matches!(op.as_str(), "piStatus" | "piOutput" | "piWriterAcquire"
            | "piWriterRelease" | "piInput" | "piWriterRenew")
        {
            return Err(Error::forbidden());
        }
        crate::pi::live_session(&s.identity, &resource, session, "rpc").await?;
    } else {
        s.identity.owner_allowed(&a, OwnerService::Workspace)?;
        if op != "piStatus" {
            return Err(Error::forbidden());
        }
    }
    let target = s.worker.target(id).await?;
    if observation {
        let result: Value = runtime_result(s.worker.transport.request_json(&target, &body).await?)?;
        return Ok(Json(result).into_response());
    }
    let accepted = s
        .store
        .accept(
            &a,
            key(&h)?,
            "POST",
            "/internal/v1/resources/{id}/pi/{op}",
            &json!({"id":id,"op":op}),
            &raw,
            id,
            resource.project_id,
            "pi",
            &json!({"runtimeRequest":body}),
            202,
            Value::Null,
        )
        .await?;
    response(accepted)
}
pub async fn pi_credentials(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<Value>,
) -> Result<StatusCode, Error> {
    let resource = authorized(&s, &a, id, Access::Mutate, true).await?;
    let facts = a.continuation.as_ref().ok_or_else(Error::forbidden)?;
    let intent = crate::pi::bound_step(&resource, facts, "agentCredentials")?;
    if body["projectId"] != resource.project_id.to_string()
        || body["workspaceId"] != resource.owner.owner_id.to_string()
        || body["clientId"] != format!("lw-workspace-{}", resource.owner.owner_id.simple())
        || body.as_object().is_none_or(|fields| fields.len() != 6)
        || body["clientSecret"].as_str().is_none_or(str::is_empty)
        || !["issuer", "baseUrl"].iter().all(|field|
            body[*field].as_str().is_some_and(|v| v.starts_with("https://")))
    {
        return Err(Error::forbidden());
    }
    let digest = persistence::Sha256Digest::of_canonical(&raw)
        .map_err(|_| Error::invalid("Invalid credential JSON"))?
        .to_string();
    let params = json!({"id":id});
    let expected = json!({"method":"PUT","routeTemplate":crate::pi::CREDENTIALS,"pathParameters":params,"bodySha256":digest});
    if intent["resourceRequests"] != json!([expected]) {
        return Err(Error::forbidden());
    }
    let key = key(&h)?;
    let receipt = json!({"sha256":digest});
    if s.store.replay(&a, key, "PUT", crate::pi::CREDENTIALS, &params, &receipt, "piCredentials").await?.is_none() {
        let target = s.worker.target(id).await?;
        let mut request = body;
        request["op"] = json!("piCredentials");
        let _: Value = runtime_result(s.worker.transport.request_json(&target, &request).await?)?;
        // No recoverable plaintext exists in Resource: only record a receipt after
        // atomic delivery. Lost replies are recovered by Workspace through rotation.
        s.store.accept(
            &a, key, "PUT", crate::pi::CREDENTIALS, &params, &receipt, id, resource.project_id,
            "piCredentials", &receipt, 204, json!({"delivered":true}),
        ).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
pub async fn metrics(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<ResourceMetrics>, Error> {
    authorized(&s, &a, id, Access::View, false).await?;
    let unavailable = || {
        Json(ResourceMetrics {
            available: false,
            cpu_cores: None,
            memory_bytes: None,
            observed_at: None,
        })
    };
    let Ok(target) = s.worker.target(id).await else {
        return Ok(unavailable());
    };
    let pod = target.pod_name;
    let ns = target.namespace;
    let uid = target.pod_uid;
    let cgroup_uid = uid.replace('-', "_");
    let cpu = format!(
        "sum(rate(container_cpu_usage_seconds_total{{namespace=\"{ns}\",pod=\"{pod}\",container=\"runtime\",id=~\".*pod({uid}|{cgroup_uid}).*\"}}[2m]) * on(namespace,pod) group_left(uid) kube_pod_info{{uid=\"{uid}\"}})"
    );
    let memory = format!(
        "sum(container_memory_working_set_bytes{{namespace=\"{ns}\",pod=\"{pod}\",container=\"runtime\",id=~\".*pod({uid}|{cgroup_uid}).*\"}} * on(namespace,pod) group_left(uid) kube_pod_info{{uid=\"{uid}\"}})"
    );
    let (cpu, memory) = tokio::join!(
        crate::prometheus::fresh_scalar(&s.prometheus, &cpu),
        crate::prometheus::fresh_scalar(&s.prometheus, &memory)
    );
    match (cpu, memory) {
        (Some(cpu), Some(memory)) => Ok(Json(ResourceMetrics {
            available: true,
            cpu_cores: Some(cpu),
            memory_bytes: Some(memory),
            observed_at: Some(now()?),
        })),
        _ => Ok(unavailable()),
    }
}
