use super::{*, worker_ops::event_frames};
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileQuery {
    #[serde(default)]
    path: String,
    view: Option<String>,
    cursor: Option<String>,
    limit: Option<u16>,
}
pub(super) fn checked_path(path: &str) -> Result<(), Error> {
    if path.starts_with('/') || path.split('/').any(|c| c == "..") || path.as_bytes().contains(&0) {
        return Err(Error::new(
            StatusCode::BAD_REQUEST,
            "path_outside_workspace",
            "Path must be relative to /workspace",
        ));
    }
    Ok(())
}
pub async fn files(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
) -> Result<Response, Error> {
    if crate::pi::is_agent(&authorized(&s, &a, id, Access::View, false).await?) {
        return Err(Error::forbidden());
    }
    checked_path(&q.path)?;
    let target = s.worker.target(id).await?;
    match q.view.as_deref().unwrap_or("list") {
        "list" => {
            let limit = ListQuery {
                cursor: q.cursor.clone(),
                limit: q.limit,
            }
            .limit()
            .map_err(Error::invalid)?;
            let result: protocol::FileListResult = runtime_result(
                s.worker
                    .transport
                    .request(
                        &target,
                        &Request::FileList {
                            path: q.path,
                            cursor: q.cursor,
                            limit: usize::from(limit),
                        },
                    )
                    .await?,
            )?;
            Ok(Json(result).into_response())
        }
        "text" => {
            let result: protocol::FileText = runtime_result(
                s.worker
                    .transport
                    .request(
                        &target,
                        &Request::FileRead {
                            path: q.path,
                            view: "text".into(),
                        },
                    )
                    .await?,
            )?;
            Ok(Json(result).into_response())
        }
        "content" => {
            let temp = tempfile::NamedTempFile::new_in(&s.worker.staging)?.into_temp_path();
            let mut file = tokio::fs::File::create(&temp).await?;
            let result = runtime_result(
                s.worker
                    .transport
                    .file_read(&target, q.path, &mut file)
                    .await?,
            )?;
            file.sync_all().await?;
            drop(file);
            let file = tokio::fs::File::open(&temp).await?;
            let stream =
                tokio_util::io::ReaderStream::with_capacity(file, 16 * 1024).map(move |chunk| {
                    let _guard = &temp;
                    chunk
                });
            Ok((
                [
                    (http::header::CONTENT_TYPE, "application/octet-stream"),
                    (
                        http::header::CONTENT_LENGTH,
                        &result.content_length.to_string(),
                    ),
                ],
                Body::from_stream(stream),
            )
                .into_response())
        }
        _ => Err(Error::invalid("view must be list, content or text")),
    }
}
pub(super) async fn hash_file(path: &FsPath) -> Result<(u64, String), Error> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 8 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hash.update(&buffer[..n]);
    }
    Ok((size, format!("{:x}", hash.finalize())))
}
pub(super) async fn wait_operation(s: &ApiState, id: Uuid) -> Result<Value, Error> {
    loop {
        let op = s.store.operation(id).await?;
        match op.status {
            OperationStatus::Succeeded => return Ok(op.result.unwrap_or(Value::Null)),
            OperationStatus::Failed => {
                return Err(Error::new(
                    StatusCode::CONFLICT,
                    op.diagnostic_code.unwrap_or_else(|| "conflict".into()),
                    op.detail.unwrap_or_else(|| "Operation failed".into()),
                ));
            }
            OperationStatus::Cancelled => return Err(Error::conflict("Operation cancelled")),
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}
const MAX_FILE: u64 = 1024 * 1024 * 1024;
const OPERATION_WAIT: Duration = Duration::from_mins(2);
pub async fn write_file(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
    h: HeaderMap,
    body: Body,
) -> Result<Response, Error> {
    let resource = authorized(&s, &a, id, Access::Operate, false).await?;
    checked_path(&q.path)?;
    let too_large = || {
        Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_argument",
            "File exceeds 1 GiB",
        )
    };
    let length = match h.get(http::header::CONTENT_LENGTH) {
        Some(value) => Some(
            value
                .to_str()
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(|| Error::invalid("Invalid Content-Length"))?,
        ),
        None => None,
    };
    if length.is_some_and(|length| length > MAX_FILE) {
        return Err(too_large());
    }
    let temp = tempfile::NamedTempFile::new_in(&s.worker.staging)?.into_temp_path();
    let mut file = tokio::fs::File::create(&temp).await?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    let mut hash = Sha256::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Error::invalid("Upload interrupted"))?;
        size = size
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| Error::invalid("Upload length overflow"))?;
        if size > MAX_FILE {
            return Err(too_large());
        }
        if length.is_some_and(|length| size > length) {
            return Err(Error::invalid("Upload exceeds Content-Length"));
        }
        file.write_all(&chunk).await?;
        hash.update(&chunk);
    }
    if length.is_some_and(|length| size != length) {
        return Err(Error::invalid("Upload shorter than Content-Length"));
    }
    file.sync_all().await?;
    drop(file);
    let sha256 = format!("{:x}", hash.finalize());
    let if_match = api::if_match(&h);
    let identity = json!({"path":q.path,"ifMatch":if_match,"sha256":sha256,"size":size});
    s.identity.continuation_request(
        &a,
        "PUT",
        "/api/v1/resources/{id}/files",
        &json!({"id":id,"path":q.path}),
        &identity,
        resource.owner.owner_id,
    )?;
    let stage = if size == 0 {
        None
    } else {
        let key = staging_key(&s.artifact_prefix);
        let staged = s
            .worker
            .artifacts
            .put_versioned_file(&key, &temp, size, "application/octet-stream")
            .await
            .inspect_err(|error| {
                tracing::warn!(event = "resource.file.stage_failed", error = ?error);
            })
            .map_err(crate::object_store)?;
        Some((key, staged.object_version))
    };
    drop(temp);
    let (stage_key, stage_version) = stage.clone().unzip();
    let result=s.store.accept(&a,key(&h)?,"PUT","/api/v1/resources/{id}/files",&json!({"id":id,"path":q.path}),&identity,id,resource.project_id,"fileWrite",&json!({"stageKey":stage_key,"stageVersion":stage_version,"path":q.path,"ifMatch":if_match,"sha256":sha256,"size":size,"byteSha256":sha256}),200,json!({"path":q.path,"size":size,"sha256":sha256})).await;
    let accepted = match result {
        Ok(a) => a,
        Err(error) => {
            if let Some((key, _)) = &stage {
                discard_staged(&s, key).await?;
            }
            return Err(error);
        }
    };
    let operation = sqlx::query("SELECT request FROM resource.operations WHERE operation_id=$1")
        .bind(accepted.operation_id)
        .fetch_one(&s.store.pool)
        .await?
        .try_get::<Value, _>("request")?;
    if let Some((key, _)) = &stage
        && operation["stageKey"].as_str() != Some(key.as_str())
    {
        discard_staged(&s, key).await?;
    }
    bounded_response(&s, accepted).await
}
pub(super) async fn discard_staged(s: &ApiState, key: &str) -> Result<(), Error> {
    s.worker
        .artifacts
        .delete_all_versions(key)
        .await
        .map_err(crate::object_store)
}
pub(super) fn staging_key(prefix: &str) -> String {
    format!(
        "{}/staging/{}",
        prefix.trim_end_matches('/'),
        Uuid::now_v7()
    )
}
pub(super) async fn bounded_response(s: &ApiState, accepted: Accepted) -> Result<Response, Error> {
    match tokio::time::timeout(OPERATION_WAIT, wait_operation(s, accepted.operation_id)).await {
        Ok(finished) => {
            finished?;
            response(accepted)
        }
        Err(_) => Ok((
            StatusCode::ACCEPTED,
            Json(
                json!({"operationId":accepted.operation_id,"status":"running",
                "statusUrl":format!("/api/v1/resources/operations/{}",accepted.operation_id)}),
            ),
        )
            .into_response()),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsQuery {
    after: Option<String>,
}
pub async fn events(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path((id, eid)): Path<(Uuid, Uuid)>,
    Query(q): Query<EventsQuery>,
    h: HeaderMap,
) -> Result<Response, Error> {
    authorized(&s, &a, id, Access::View, false).await?;
    let execution = s.store.execution(id, eid).await?;
    if !execution.output_available {
        return Err(Error::new(
            StatusCode::GONE,
            "not_found",
            "Execution output was released",
        ));
    }
    let after = q
        .after
        .or_else(|| {
            h.get("Last-Event-ID")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "0".into());
    if after.parse::<u64>().is_err() {
        return Err(Error::invalid("Invalid output event cursor"));
    }
    let stream = futures_util::stream::try_unfold(
        (s, h, after, VecDeque::<Bytes>::new(), false),
        move |(s, h, mut after, mut pending, mut done)| async move {
            loop {
                if let Some(bytes) = pending.pop_front() {
                    return Ok::<_, Error>(Some((bytes, (s, h, after, pending, done))));
                }
                if done {
                    return Ok(None);
                }
                let actor = s.identity.authenticate(&h).await?;
                authorized(&s, &actor, id, Access::View, false).await?;
                let execution = s.store.execution(id, eid).await?;
                if !execution.output_available {
                    return Err(Error::new(
                        StatusCode::GONE,
                        "not_found",
                        "Execution output released",
                    ));
                }
                if execution.state == ExecutionState::Queued {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                let unstarted:bool=sqlx::query_scalar("SELECT receipt IS NULL FROM resource.executions WHERE id=$1 AND resource_id=$2").bind(eid).bind(id).fetch_one(&s.store.pool).await?;
                if unstarted
                    && !matches!(
                        execution.state,
                        ExecutionState::Queued | ExecutionState::Running
                    )
                {
                    if after == "0" {
                        let event = json!({"id":"1","type":"result","state":execution.state,"exitCode":execution.exit_code,"diagnosticCode":execution.diagnostic_code,"cancelReason":execution.cancel_reason});
                        pending.push_back(Bytes::from(format!(
                            "id: 1\nevent: result\ndata: {event}\n\n"
                        )));
                    }
                    done = true;
                    continue;
                }
                let target = s.worker.target(id).await?;
                let output: protocol::OutputPage = runtime_result(
                    s.worker
                        .transport
                        .request(
                            &target,
                            &Request::Output {
                                execution_id: eid,
                                after: Some(after.clone()),
                                limit: 1,
                            },
                        )
                        .await?,
                )?;
                pending = event_frames(output.events)?;
                after = output.next_event_id;
                done =
                    !["queued", "running"].contains(&output.state.as_str()) && pending.is_empty();
                if pending.is_empty() {
                    if done {
                        continue;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    pending.push_back(Bytes::from_static(b": keepalive\n\n"));
                }
            }
        },
    );
    Ok((
        [
            (http::header::CONTENT_TYPE, "text/event-stream"),
            (http::header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
