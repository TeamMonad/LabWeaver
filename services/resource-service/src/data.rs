use crate::{
    Error,
    api::{self, ApiState, MutationJson, authorized, key, response},
    identity::{Access, Actor},
    now,
    store::{Accepted, finish},
    timestamp,
    worker::Worker,
};
use artifact_store::ImmutableObjectStore;
use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{IntoResponse, Response},
};
use contracts::resource::{
    Artifact, CreateTerminal, ExecutionState, ListQuery, OperationStatus, OwnerService, Page,
    PublishArtifacts, PublishedArtifacts, Resource, ResourceMetrics, ResourceStatus, Terminal,
};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, StatusCode};
use sandbox_runtime::protocol::{self, Request};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{collections::VecDeque, path::Path as FsPath, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;
pub fn runtime_result<T>(response: protocol::Response<T>) -> Result<T, Error> {
    if let Some(error) = response.error {
        return Err(Error::new(
            StatusCode::from_u16(error.status)
                .map_err(|_| Error::unavailable("Invalid runtime error status"))?,
            error.diagnostic_code,
            error.detail,
        ));
    }
    response
        .result
        .ok_or_else(|| Error::unavailable("Runtime response missing result"))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileQuery {
    #[serde(default)]
    path: String,
    view: Option<String>,
    cursor: Option<String>,
    limit: Option<u16>,
}
fn checked_path(path: &str) -> Result<(), Error> {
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
async fn hash_file(path: &FsPath) -> Result<(u64, String), Error> {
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
async fn wait_operation(s: &ApiState, id: Uuid) -> Result<Value, Error> {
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
async fn discard_staged(s: &ApiState, key: &str) -> Result<(), Error> {
    s.worker
        .artifacts
        .delete_all_versions(key)
        .await
        .map_err(crate::object_store)
}
fn staging_key(prefix: &str) -> String {
    format!(
        "{}/staging/{}",
        prefix.trim_end_matches('/'),
        Uuid::now_v7()
    )
}
async fn bounded_response(s: &ApiState, accepted: Accepted) -> Result<Response, Error> {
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
fn artifact_row(row: &sqlx::postgres::PgRow) -> Result<Artifact, Error> {
    let id = row.try_get("id")?;
    Ok(Artifact {
        artifact_id: id,
        resource_id: row.try_get("source_resource_id")?,
        project_id: row.try_get("project_id")?,
        name: row.try_get("name")?,
        media_type: row.try_get("media_type")?,
        size: u64::try_from(row.try_get::<i64, _>("size")?)
            .map_err(|_| Error::invalid("Invalid stored artifact size"))?,
        sha256: row.try_get("sha256")?,
        created_at: timestamp(row.try_get("created_at")?)?,
        expires_at: timestamp(row.try_get("expires_at")?)?,
        download_url: format!("/api/v1/artifacts/{id}/download"),
    })
}
pub async fn publish(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<PublishArtifacts>,
) -> Result<Response, Error> {
    let r = authorized(&s, &a, id, Access::Mutate, false).await?;
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/artifacts",
        &json!({"id":id}),
        &raw,
        r.owner.owner_id,
    )?;
    let submission = s
        .identity
        .experiment_operation(&a)
        .map(|facts| crate::identity::fact_id(&facts["objectId"]))
        .transpose()?;
    if body.paths.is_empty() || body.paths.len() > 100 {
        return Err(Error::invalid("Publish requires 1..100 paths"));
    }
    if let Some(replay) = s
        .store
        .replay(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources/{id}/artifacts",
            &json!({"id":id}),
            &raw,
            "artifactPublish",
        )
        .await?
    {
        return bounded_response(&s, replay).await;
    }
    let retention = body.retention_seconds.unwrap_or(7 * 86400);
    if retention == 0 || retention > 365 * 86400 {
        return Err(Error::invalid("Retention must be 1 second to 365 days"));
    }
    let target = s.worker.target(id).await?;
    let (staged, keys, items) = freeze_and_upload(&s, &target, &r, body.paths, retention).await?;
    let discard = |keys: Vec<String>| async { discard_objects(&s, keys).await };
    let published = PublishedArtifacts { items };
    let accepted = s
        .store
        .accept(
            &a,
            key(&h)?,
            "POST",
            "/api/v1/resources/{id}/artifacts",
            &json!({"id":id}),
            &raw,
            id,
            r.project_id,
            "artifactPublish",
            &json!({"files":staged,"experimentSubmissionId":submission}),
            201,
            serde_json::to_value(&published)?,
        )
        .await;
    let accepted = match accepted {
        Ok(accepted) => accepted,
        Err(error) => {
            discard(keys).await?;
            return Err(error);
        }
    };
    let operation = sqlx::query("SELECT request FROM resource.operations WHERE operation_id=$1")
        .bind(accepted.operation_id)
        .fetch_one(&s.store.pool)
        .await?
        .try_get::<Value, _>("request")?;
    let kept: Vec<&str> = operation["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["objectKey"].as_str())
        .collect();
    discard(
        keys.iter()
            .filter(|key| !kept.contains(&key.as_str()))
            .cloned()
            .collect(),
    )
    .await?;
    bounded_response(&s, accepted).await
}
type Frozen = (Vec<Value>, Vec<String>, Vec<Artifact>);
async fn freeze_and_upload(
    s: &ApiState,
    target: &crate::execution::ExecutionTarget,
    resource: &Resource,
    paths: Vec<String>,
    retention: u64,
) -> Result<Frozen, Error> {
    let (mut staged, mut keys, mut items) = (Vec::new(), Vec::new(), Vec::new());
    for path in paths {
        let uploaded = async {
            let (artifact, temp) = freeze_artifact(s, target, resource, path, retention).await?;
            let key = format!(
                "{}/{}",
                s.artifact_prefix.trim_end_matches('/'),
                artifact.artifact_id
            );
            keys.push(key.clone());
            s.worker
                .artifacts
                .put_versioned_file(&key, &temp, artifact.size, &artifact.media_type)
                .await
                .inspect_err(|error| {
                    tracing::warn!(event = "resource.artifact.stage_failed", error = ?error);
                })
                .map_err(crate::object_store)?;
            Ok::<_, Error>((artifact, key))
        }
        .await;
        match uploaded {
            Ok((artifact, key)) => {
                staged.push(json!({"artifact":artifact,"objectKey":key}));
                items.push(artifact);
            }
            Err(error) => {
                discard_objects(s, keys).await?;
                return Err(error);
            }
        }
    }
    Ok((staged, keys, items))
}
async fn discard_objects(s: &ApiState, keys: Vec<String>) -> Result<(), Error> {
    for key in keys {
        s.worker
            .artifacts
            .delete_all_versions(&key)
            .await
            .map_err(crate::object_store)?;
    }
    Ok(())
}
fn check_result_access(resource: &Resource) -> Result<(), Error> {
    if resource.owner.owner_service == OwnerService::Experiment
        && resource.kind == contracts::resource::ResourceKind::Task
        && resource.observation.as_ref().and_then(|o| o.phase.as_deref()) != Some("succeeded")
    {
        return Err(Error::not_found());
    }
    Ok(())
}
pub async fn artifacts(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Page<Artifact>>, Error> {
    let source = authorized(&s, &a, id, Access::View, false).await?;
    check_result_access(&source)?;
    let limit = q.limit().map_err(Error::invalid)?;
    let pos = q
        .cursor
        .as_deref()
        .map(persistence::mutation::decode_position)
        .transpose()?;
    let rows=sqlx::query("SELECT ar.* FROM resource.artifacts ar LEFT JOIN resource.operations o ON o.operation_id=ar.operation_id \
        WHERE ar.source_resource_id=$1 AND ar.state='ready' AND ar.expires_at>now() \
        AND ($2::timestamptz IS NULL OR (ar.created_at,ar.id)<($2,$3)) AND (o.action IS DISTINCT FROM 'export' OR \
        (o.actor_issuer=$5 AND o.actor=$6 AND o.client_id=$7)) ORDER BY ar.created_at DESC,ar.id DESC LIMIT $4")
        .bind(id).bind(pos.as_ref().map(|p|p.created_at.get())).bind(pos.map(|p|p.id)).bind(i64::from(limit)+1)
        .bind(&a.issuer).bind(&a.subject).bind(&a.client_id).fetch_all(&s.store.pool).await?;
    let more = rows.len() > usize::from(limit);
    let items = rows
        .iter()
        .take(usize::from(limit))
        .map(artifact_row)
        .collect::<Result<Vec<_>, _>>()?;
    let next_cursor = if more {
        items
            .last()
            .map(|a| {
                persistence::mutation::encode_position(&contracts::platform::PagePosition {
                    created_at: a.created_at,
                    id: a.artifact_id,
                })
            })
            .transpose()?
    } else {
        None
    };
    Ok(Json(Page { items, next_cursor }))
}
async fn artifact_authorized(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
) -> Result<(Artifact, String, String), Error> {
    let row = sqlx::query("SELECT ar.* FROM resource.artifacts ar LEFT JOIN resource.operations o ON o.operation_id=ar.operation_id \
        WHERE ar.id=$1 AND ar.state<>'deleted' AND (o.action IS DISTINCT FROM 'export' OR \
        (o.actor_issuer=$2 AND o.actor=$3 AND o.client_id=$4))")
        .bind(id)
        .bind(&a.issuer)
        .bind(&a.subject)
        .bind(&a.client_id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    let artifact = artifact_row(&row)?;
    let source = authorized(s, a, artifact.resource_id, Access::View, false).await?;
    if source.project_id != artifact.project_id {
        return Err(Error::not_found());
    }
    check_result_access(&source)?;
    if artifact.expires_at <= now()? || row.try_get::<String, _>("state")? == "expired" {
        return Err(Error::new(
            StatusCode::GONE,
            "not_found",
            "Artifact retention expired",
        ));
    }
    if row.try_get::<String, _>("state")? != "ready" {
        return Err(Error::conflict("Artifact is not published"));
    }
    Ok((
        artifact,
        row.try_get("object_key")?,
        row.try_get("object_version")?,
    ))
}
pub async fn artifact(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Artifact>, Error> {
    Ok(Json(artifact_authorized(&s, &a, id).await?.0))
}
pub async fn download(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Response, Error> {
    let (artifact, key, version) = artifact_authorized(&s, &a, id).await?;
    if s.identity.experiment_operation(&a).is_some() {
        // Keep grading results on the internal authenticated connection. Never
        // hand out a bearer URL for a result, even to the evaluation worker.
        if !(1..=crate::tasks::MAX_RESULT_BYTES).contains(&artifact.size) {
            return Err(Error::conflict("Invalid evaluation result size"));
        }
        let reference = contracts::ArtifactRef {
            artifact_id: id.to_string().parse().map_err(|_| Error::not_found())?,
            store_binding: s.worker.artifacts.binding().into(),
            object_version: version,
            size_bytes: artifact.size,
            media_type: artifact.media_type,
        };
        let file = s
            .worker
            .artifacts
            .read_verified_file(&key, &reference)
            .await
            .map_err(crate::object_store)?;
        if file.sha256() != artifact.sha256 {
            return Err(Error::conflict("Evaluation result integrity check failed"));
        }
        return Ok((
            [
                (http::header::CONTENT_TYPE, "application/json"),
                (http::header::CACHE_CONTROL, "no-store"),
            ],
            tokio::fs::read(file.path()).await?,
        )
            .into_response());
    }
    let signed = s
        .worker
        .artifacts
        .presign_browser_download(&key, &version, artifact.size, &artifact.media_type, now()?)
        .await
        .map_err(crate::object_store)?;
    Ok((StatusCode::FOUND, [(http::header::LOCATION, signed.url)]).into_response())
}
const ARTIFACT_ROUTE: &str = "/api/v1/artifacts/{artifactId}";
const ARTIFACT_DELETE: &str = "artifactDelete";
pub async fn delete_artifact(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
) -> Result<Response, Error> {
    let idempotency = key(&h)?;
    let params = json!({"artifactId":id});
    let row =
        sqlx::query("SELECT a.project_id,a.source_resource_id FROM resource.artifacts a LEFT JOIN resource.operations o ON o.operation_id=a.operation_id WHERE a.id=$1 AND o.request->>'experimentSubmissionId' IS NULL \
            AND (o.action IS DISTINCT FROM 'export' OR (o.actor_issuer=$2 AND o.actor=$3 AND o.client_id=$4))")
            .bind(id).bind(&a.issuer).bind(&a.subject).bind(&a.client_id)
            .fetch_optional(&s.store.pool)
            .await?
            .ok_or_else(Error::not_found)?;
    let resource: Uuid = row.try_get("source_resource_id")?;
    let project: Uuid = row.try_get("project_id")?;
    let r = authorized(&s, &a, resource, Access::Mutate, false).await?;
    if r.project_id != project {
        return Err(Error::not_found());
    }
    s.identity.continuation_request(
        &a,
        "DELETE",
        ARTIFACT_ROUTE,
        &params,
        &Value::Null,
        r.owner.owner_id,
    )?;
    if let Some(replay) = s
        .store
        .replay(
            &a,
            idempotency,
            "DELETE",
            ARTIFACT_ROUTE,
            &params,
            &Value::Null,
            ARTIFACT_DELETE,
        )
        .await?
    {
        return deleted_response(replay.response.status);
    }
    let digest = persistence::mutation::MutationRequest {
        method: "DELETE",
        route_template: ARTIFACT_ROUTE,
        path_parameters: &params,
        body: &Value::Null,
        byte_sha256: None,
    }
    .digest()?;
    let mut tx = s.store.pool.begin().await?;
    match persistence::mutation::reserve_mutation(
        &mut tx,
        persistence::Domain::Resource,
        &a.scope,
        ARTIFACT_DELETE,
        idempotency,
        digest,
    )
    .await?
    {
        persistence::mutation::MutationDecision::Conflict => {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "Key was already used for a different request",
            ));
        }
        persistence::mutation::MutationDecision::Replay(response) => {
            tx.commit().await?;
            return deleted_response(response.status);
        }
        persistence::mutation::MutationDecision::Reserved => {}
    }
    let object_key = mark_artifact_deleted(&mut tx, &a, id, project, idempotency).await?;
    tx.commit().await?;
    remove_deleted_object(&s.worker, id, &object_key).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
async fn mark_artifact_deleted(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    a: &Actor,
    id: Uuid,
    project: Uuid,
    idempotency: &str,
) -> Result<String, Error> {
    let row = sqlx::query("SELECT state,object_key FROM resource.artifacts WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    match row.try_get::<String, _>("state")?.as_str() {
        "ready" | "expired" => {}
        "deleted" => return Err(Error::not_found()),
        _ => return Err(Error::conflict("Artifact is not published")),
    }
    sqlx::query("UPDATE resource.artifacts SET state='deleted' WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    let operation = Uuid::now_v7();
    sqlx::query("INSERT INTO resource.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status) VALUES($1,$2,$3,$4,$5,$6,$7,'succeeded')")
        .bind(operation)
        .bind(project)
        .bind(&a.subject)
        .bind(&a.issuer)
        .bind(&a.client_id)
        .bind(id)
        .bind(ARTIFACT_DELETE)
        .execute(&mut **tx)
        .await?;
    persistence::wake::notify_tx(tx, "lw_resource").await;
    persistence::mutation::complete_mutation(
        tx,
        persistence::Domain::Resource,
        &a.scope,
        ARTIFACT_DELETE,
        idempotency,
        id,
        operation,
        &persistence::mutation::MutationResponse {
            status: StatusCode::NO_CONTENT.as_u16(),
            body: Value::Null,
        },
    )
    .await?;
    Ok(row.try_get("object_key")?)
}
fn deleted_response(status: u16) -> Result<Response, Error> {
    Ok(StatusCode::from_u16(status)
        .map_err(|_| Error::invalid("Invalid stored status"))?
        .into_response())
}
pub async fn remove_deleted_object(worker: &Worker, id: Uuid, key: &str) -> Result<(), Error> {
    worker
        .artifacts
        .delete_all_versions(key)
        .await
        .map_err(crate::object_store)?;
    sqlx::query(
        "UPDATE resource.artifacts SET object_version=NULL WHERE id=$1 AND state='deleted'",
    )
    .bind(id)
    .execute(&worker.store.pool)
    .await?;
    Ok(())
}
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
    let mut timer = tokio::time::interval(Duration::from_secs(2));
    let mut buffer = [0u8; 8 * 1024];
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    let mut forwarded_valid = true;
    let result=async {
        loop {tokio::select!{
            message=source.next()=>{match message{Some(Ok(Message::Binary(bytes)))=>{if !bytes.is_empty(){stdin.write_all(&bytes).await?;s.store.activity(resource.resource_id).await?;input_activity(&s,&resource).await?;}},Some(Ok(Message::Text(text)))=>{let value:Value=serde_json::from_str(&text)?;if value["type"]!="resize"{return Err(Error::invalid("Only resize JSON is accepted"));}let cols=value["cols"].as_u64().and_then(|v|u16::try_from(v).ok()).filter(|v|*v>0).ok_or_else(||Error::invalid("Invalid terminal width"))?;let rows=value["rows"].as_u64().and_then(|v|u16::try_from(v).ok()).filter(|v|*v>0).ok_or_else(||Error::invalid("Invalid terminal height"))?;resize.send(TerminalSize{width:cols,height:rows}).await.map_err(|_|Error::unavailable("Terminal resize channel closed"))?;},Some(Ok(Message::Ping(bytes)))=>sink.send(Message::Pong(bytes)).await.map_err(|_|Error::unavailable("Terminal connection closed"))?,Some(Ok(Message::Pong(_)))=>{},_=>break,}},
            count=stdout.read(&mut buffer)=>{let count=count?;if count==0{break;}sink.send(Message::Binary(Bytes::copy_from_slice(&buffer[..count]))).await.map_err(|_|Error::unavailable("Terminal connection closed"))?;},
            _=heartbeat.tick()=>crate::classroom::heartbeat(&s.store.pool,resource.resource_id).await?,
            _=timer.tick()=>{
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
pub async fn advance(
    worker: &Worker,
    operation: Uuid,
    resource: &Resource,
    action: &str,
    request: &Value,
) -> Result<(), Error> {
    let target = if action == "artifactPublish" {
        None
    } else {
        Some(worker.target(resource.resource_id).await?)
    };
    let result = match action {
        "fileWrite" => {
            write_runtime_file(
                worker,
                operation,
                resource,
                request,
                target
                    .as_ref()
                    .ok_or_else(|| Error::unavailable("Runtime target missing"))?,
            )
            .await?
        }
        "terminal" => {
            let target = target
                .as_ref()
                .ok_or_else(|| Error::unavailable("Runtime target missing"))?;
            let id = request["terminalId"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| Error::invalid("Terminal identity missing"))?;
            let terminal: protocol::Terminal = runtime_result(
                worker
                    .transport
                    .request(target, &Request::TerminalOpen { terminal_id: id })
                    .await?,
            )?;
            sqlx::query("UPDATE resource.terminals SET runtime=$2 WHERE id=$1")
                .bind(id)
                .bind(serde_json::to_value(&terminal)?)
                .execute(&worker.store.pool)
                .await?;
            serde_json::to_value(terminal)?
        }
        "pi" => {
            if !crate::pi::is_agent(resource) {
                return Err(Error::forbidden());
            }
            let mut runtime_request = request["runtimeRequest"].clone();
            runtime_request["deliveryId"] = json!(operation);
            runtime_result(
                worker
                    .transport
                    .request_json::<Value>(
                        target
                            .as_ref()
                            .ok_or_else(|| Error::unavailable("Runtime target missing"))?,
                        &runtime_request,
                    )
                    .await?,
            )?
        }
        "artifactPublish" => upload_artifact_batch(worker, operation, request).await?,
        _ => return Err(Error::invalid("Unsupported runtime operation")),
    };
    let mut tx = worker.store.pool.begin().await?;
    if action == "pi" && request["runtimeRequest"]["op"] == "piStart" {
        let launch = &request["runtimeRequest"];
        let session = crate::identity::fact_id(&launch["sessionId"])?;
        validate_pi_start(&result, session, launch["mode"].as_str().ok_or_else(Error::forbidden)?)?;
        record_pi_terminal(&mut tx, resource, &result).await?;
    }
    if action == "artifactPublish" {
        let expired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.artifacts WHERE operation_id=$1 AND expires_at<=now())").bind(operation).fetch_one(&mut *tx).await?;
        if expired {
            return Err(Error::conflict(
                "Artifact retention elapsed before publication completed",
            ));
        }
        sqlx::query(
            "UPDATE resource.artifacts SET state='ready' WHERE operation_id=$1 AND state='staging'",
        )
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    }
    finish(&mut tx, operation, &result).await?;
    tx.commit().await?;
    if action == "fileWrite"
        && let Some(key) = request["stageKey"].as_str()
    {
        worker
            .artifacts
            .delete_all_versions(key)
            .await
            .map_err(crate::object_store)?;
    }
    Ok(())
}
async fn runtime_file_hash(
    worker: &Worker,
    target: &crate::execution::ExecutionTarget,
    path: &str,
) -> Result<Option<String>, Error> {
    let temp = tempfile::NamedTempFile::new_in(&worker.staging)?.into_temp_path();
    let mut file = tokio::fs::File::create(&temp).await?;
    let response = worker
        .transport
        .file_read(target, path.to_owned(), &mut file)
        .await?;
    if response.error.as_ref().is_some_and(|e| e.status == 404) {
        return Ok(None);
    }
    runtime_result(response)?;
    file.flush().await?;
    drop(file);
    Ok(Some(hash_file(&temp).await?.1))
}
pub async fn cleanup_failed_publications(worker: &Worker) -> Result<(), Error> {
    let rows=sqlx::query("SELECT o.operation_id,o.action,o.request FROM resource.operations o JOIN resource.resource_locations l ON l.resource_id=o.object_id WHERE l.cluster_id=$1 AND o.action IN ('artifactPublish','fileWrite') AND o.status IN ('failed','cancelled') AND NOT COALESCE((o.progress->>'cleanupComplete')::boolean,false) LIMIT 20").bind(worker.cluster_id).fetch_all(&worker.store.pool).await?;
    for row in rows {
        let operation: Uuid = row.try_get("operation_id")?;
        let request: Value = row.try_get("request")?;
        let keys: Vec<&str> = if row.try_get::<String, _>("action")? == "fileWrite" {
            request["stageKey"].as_str().into_iter().collect()
        } else {
            request["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|file| file["objectKey"].as_str())
                .collect()
        };
        for key in keys {
            worker
                .artifacts
                .delete_all_versions(key)
                .await
                .map_err(crate::object_store)?;
        }
        let mut tx = worker.store.pool.begin().await?;
        sqlx::query("DELETE FROM resource.artifacts WHERE operation_id=$1 AND state='staging'")
            .bind(operation)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE resource.operations SET progress=progress||'{\"cleanupComplete\":true}'::jsonb WHERE operation_id=$1").bind(operation).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}
pub async fn clean_orphan_staging(worker: &Worker) -> Result<(), Error> {
    let mut entries = tokio::fs::read_dir(&worker.staging).await?;
    while let Some(entry) = entries.next_entry().await? {
        let metadata = entry.metadata().await?;
        if metadata.is_file()
            && metadata
                .modified()?
                .elapsed()
                .ok()
                .is_some_and(|age| age >= Duration::from_hours(1))
        {
            tokio::fs::remove_file(entry.path()).await?;
        }
    }
    Ok(())
}
async fn write_runtime_file(
    worker: &Worker,
    operation: Uuid,
    resource: &Resource,
    request: &Value,
    target: &crate::execution::ExecutionTarget,
) -> Result<Value, Error> {
    let progress: Value =
        sqlx::query_scalar("SELECT progress FROM resource.operations WHERE operation_id=$1")
            .bind(operation)
            .fetch_one(&worker.store.pool)
            .await?;
    let logical = request["path"]
        .as_str()
        .ok_or_else(|| Error::invalid("File path missing"))?;
    let current = runtime_file_hash(worker, target, logical).await?;
    let attempted = progress["fileWriteAttempted"] == true;
    let already_written = attempted && current.as_deref() == request["sha256"].as_str();
    if attempted && !already_written && current.as_deref() != progress["beforeSha256"].as_str() {
        return Err(Error::conflict(
            "File changed after the accepted upload; refusing to replay it",
        ));
    }
    if !attempted {
        if request["ifMatch"]
            .as_str()
            .is_some_and(|expected| current.as_deref() != Some(expected))
        {
            return Err(Error::conflict("File content digest changed"));
        }
        sqlx::query(
            "UPDATE resource.operations SET progress=progress||$2::jsonb WHERE operation_id=$1",
        )
        .bind(operation)
        .bind(json!({"fileWriteAttempted":true,"beforeSha256":current}))
        .execute(&worker.store.pool)
        .await?;
    }
    let result = if already_written {
        json!({"path":logical,"size":request["size"],"sha256":request["sha256"]})
    } else {
        let staged = staged_upload(worker, request).await?;
        let mut file = tokio::fs::File::open(staged.path()).await?;
        let result = runtime_result(
            worker
                .transport
                .file_write(
                    target,
                    logical.into(),
                    request["size"]
                        .as_u64()
                        .ok_or_else(|| Error::invalid("File size missing"))?,
                    request["ifMatch"].as_str().map(str::to_owned),
                    &mut file,
                )
                .await?,
        )?;
        if result.sha256 != request["sha256"] {
            return Err(Error::conflict(
                "Runtime file hash differs from frozen upload",
            ));
        }
        serde_json::to_value(result)?
    };
    worker.store.activity(resource.resource_id).await?;
    Ok(result)
}
async fn staged_upload(
    worker: &Worker,
    request: &Value,
) -> Result<artifact_store::VerifiedObjectFile, Error> {
    let size = request["size"]
        .as_u64()
        .ok_or_else(|| Error::invalid("File size missing"))?;
    let digest = request["sha256"]
        .as_str()
        .ok_or_else(|| Error::invalid("File digest missing"))?;
    let reference = |version: String| contracts::ArtifactRef {
        artifact_id: contracts::ArtifactId::new(),
        store_binding: worker.artifacts.binding().into(),
        object_version: version,
        size_bytes: size,
        media_type: "application/octet-stream".into(),
    };
    if size == 0 {
        return artifact_store::VerifiedObjectFile::from_bytes(reference("empty".into()), &[])
            .map_err(crate::object_store);
    }
    let (Some(key), Some(version)) = (
        request["stageKey"].as_str(),
        request["stageVersion"].as_str(),
    ) else {
        return Err(Error::unprocessable(
            "resource_creation_failed",
            "Staged upload is no longer available; upload the file again",
        ));
    };
    let staged = worker
        .artifacts
        .read_verified_file(key, &reference(version.to_owned()))
        .await
        .inspect_err(|error| {
            tracing::warn!(event = "resource.file.staged_read_failed", error = ?error);
        })
        .map_err(crate::object_store)?;
    if staged.sha256() != digest {
        return Err(Error::conflict(
            "Staged upload differs from the accepted digest",
        ));
    }
    Ok(staged)
}
async fn upload_artifact_batch(
    worker: &Worker,
    operation: Uuid,
    request: &Value,
) -> Result<Value, Error> {
    let files = request["files"]
        .as_array()
        .ok_or_else(|| Error::invalid("Artifact staging missing"))?;
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        let artifact = Artifact::deserialize(&file["artifact"])?;
        let key = file["objectKey"]
            .as_str()
            .ok_or_else(|| Error::invalid("Artifact object key missing"))?;
        sqlx::query("INSERT INTO resource.artifacts(id,project_id,source_resource_id,name,media_type,size,sha256,object_key,created_at,expires_at,state,operation_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'staging',$11) ON CONFLICT(id) DO NOTHING").bind(artifact.artifact_id).bind(artifact.project_id).bind(artifact.resource_id).bind(&artifact.name).bind(&artifact.media_type).bind(i64::try_from(artifact.size).map_err(|_|Error::invalid("Artifact too large"))?).bind(&artifact.sha256).bind(key).bind(artifact.created_at.get()).bind(artifact.expires_at.get()).bind(operation).execute(&worker.store.pool).await?;
        let version = match worker.artifacts.current_version(key).await {
            Ok((version, size)) => {
                if size != artifact.size {
                    return Err(Error::conflict("Existing frozen object size differs"));
                }
                version
            }
            Err(error) => {
                tracing::warn!(event = "resource.artifact.frozen_object_missing", error = ?error);
                return Err(crate::object_store(error));
            }
        };
        let reference = contracts::ArtifactRef {
            artifact_id: contracts::ArtifactId::new(),
            store_binding: worker.artifacts.binding().into(),
            object_version: version.clone(),
            size_bytes: artifact.size,
            media_type: artifact.media_type.clone(),
        };
        let verified = worker
            .artifacts
            .read_verified_file(key, &reference)
            .await
            .map_err(crate::object_store)?;
        if verified.sha256() != artifact.sha256 {
            return Err(Error::conflict(
                "S3 artifact hash differs from frozen source",
            ));
        }
        sqlx::query("UPDATE resource.artifacts SET object_version=$2 WHERE id=$1")
            .bind(artifact.artifact_id)
            .bind(version)
            .execute(&worker.store.pool)
            .await?;
        items.push(artifact);
    }
    Ok(serde_json::to_value(PublishedArtifacts { items })?)
}
fn event_frames(events: Vec<protocol::OutputEvent>) -> Result<VecDeque<Bytes>, Error> {
    let mut frames = VecDeque::new();
    let mut buffered = 0usize;
    for event in events {
        let (id, name) = match &event {
            protocol::OutputEvent::Stdout { id, .. } => (id, "stdout"),
            protocol::OutputEvent::Stderr { id, .. } => (id, "stderr"),
            protocol::OutputEvent::State { id, .. } => (id, "state"),
            protocol::OutputEvent::Result { id, .. } => (id, "result"),
        };
        let header = Bytes::from(format!("id: {id}\nevent: {name}\ndata: "));
        let body = Bytes::from(serde_json::to_vec(&event)?);
        buffered += header.len() + body.len() + 2;
        if buffered > 256 * 1024 {
            return Err(Error::unavailable(
                "Runtime events exceed connection buffer",
            ));
        }
        for payload in [header, body] {
            for offset in (0..payload.len()).step_by(16 * 1024) {
                frames.push_back(payload.slice(offset..(offset + 16 * 1024).min(payload.len())));
            }
        }
        frames.push_back(Bytes::from_static(b"\n\n"));
    }
    Ok(frames)
}
async fn freeze_artifact(
    s: &ApiState,
    target: &crate::execution::ExecutionTarget,
    resource: &Resource,
    path: String,
    retention: u64,
) -> Result<(Artifact, tempfile::TempPath), Error> {
    checked_path(&path)?;
    let temp = tempfile::NamedTempFile::new_in(&s.worker.staging)?.into_temp_path();
    let mut file = tokio::fs::File::create(&temp).await?;
    runtime_result(
        s.worker
            .transport
            .file_read(target, path.clone(), &mut file)
            .await?,
    )?;
    file.sync_all().await?;
    drop(file);
    let (size, sha256) = hash_file(&temp).await?;
    let artifact_id = Uuid::now_v7();
    let created_at = now()?;
    let expires_at = timestamp(
        created_at.get()
            + time::Duration::seconds(
                i64::try_from(retention).map_err(|_| Error::invalid("Invalid retention"))?,
            ),
    )?;
    let media_type = match FsPath::new(&path).extension().and_then(|v| v.to_str()) {
        Some("png") => "image/png",
        Some("csv") => "text/csv",
        Some("md") => "text/markdown",
        Some("zip") => "application/zip",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    let artifact = Artifact {
        artifact_id,
        resource_id: resource.resource_id,
        project_id: resource.project_id,
        name: path,
        media_type: media_type.into(),
        size,
        sha256,
        created_at,
        expires_at,
        download_url: format!("/api/v1/artifacts/{artifact_id}/download"),
    };
    Ok((artifact, temp))
}
fn validate_terminal_attach(runtime: &Value, id: Uuid) -> Result<(), Error> {
    let argv = runtime["attachArgv"]
        .as_array()
        .ok_or_else(|| Error::unavailable("Runtime terminal attach command missing"))?;
    if argv.len() != 3
        || argv[0] != crate::container::RUNTIME_BINARY
        || argv[1] != "terminal-attach"
        || argv[2]
            .as_str()
            .and_then(|value| value.parse::<Uuid>().ok())
            != Some(id)
    {
        return Err(Error::unavailable(
            "Runtime returned unexpected terminal attach command",
        ));
    }
    Ok(())
}
fn validate_pi_start(result: &Value, session: Uuid, mode: &str) -> Result<(), Error> {
    if result["sessionId"] != json!(session) || result["mode"] != mode
        || result["status"] != "running" || crate::identity::fact_id(&result["incarnation"]).is_err()
    {
        return Err(Error::conflict("Runtime did not start the requested native pi process"));
    }
    match mode {
        "interactive" if result["terminalId"] == json!(session)
            && result["session"] == format!("t-{}", session.simple()) =>
                validate_terminal_attach(result, session),
        "rpc" if result["terminalId"].is_null() && result["attachArgv"].is_null()
            && result["session"].is_null() && result["socketPath"].is_null() => Ok(()),
        _ => Err(Error::conflict("Unexpected native pi terminal binding")),
    }
}
#[cfg(test)]
#[test]
fn pi_start_cannot_register_a_shell_or_reuse_another_terminal() {
    let session = Uuid::from_u128(1);
    let mut result = json!({
        "mode":"interactive", "sessionId":session, "terminalId":session, "status":"running",
        "incarnation":Uuid::from_u128(2), "session":format!("t-{}",session.simple()),
        "attachArgv":[crate::container::RUNTIME_BINARY,"terminal-attach",session],
    });
    assert!(validate_pi_start(&result, session, "interactive").is_ok());
    assert!(validate_pi_start(&result, session, "rpc").is_err());
    for path in ["/sessionId", "/terminalId", "/attachArgv/2"] {
        let mut other = result.clone();
        if let Some(slot) = other.pointer_mut(path) {
            *slot = json!(Uuid::from_u128(3));
        }
        assert!(validate_pi_start(&other, session, "interactive").is_err());
    }
    result["attachArgv"][1] = json!("serve");
    assert!(validate_pi_start(&result, session, "interactive").is_err());
    result["mode"] = json!("rpc");
    result["terminalId"] = Value::Null;
    result["session"] = Value::Null;
    result["attachArgv"] = Value::Null;
    assert!(validate_pi_start(&result, session, "rpc").is_ok());
}
async fn record_pi_terminal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    resource: &Resource,
    result: &Value,
) -> Result<(), Error> {
    let Some(id) = result["terminalId"].as_str() else {
        return Ok(());
    };
    let id: Uuid = id
        .parse()
        .map_err(|_| Error::unavailable("Invalid pi terminal UUID"))?;
    let session = result
        .get("session")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::unavailable("Pi terminal session mapping missing"))?;
    let affected=sqlx::query("INSERT INTO resource.terminals(id,resource_id,project_id,tmux_session,runtime) VALUES($1,$2,$3,$4,$5) ON CONFLICT(id) DO UPDATE SET runtime=$5 WHERE resource.terminals.resource_id=$2 AND resource.terminals.project_id=$3 AND resource.terminals.tmux_session=$4 AND resource.terminals.runtime->>'sessionId'=$1::uuid::text").bind(id).bind(resource.resource_id).bind(resource.project_id).bind(session).bind(result).execute(&mut **tx).await?.rows_affected();
    if affected != 1 {
        return Err(Error::conflict(
            "Pi terminal identity belongs to another resource",
        ));
    }
    Ok(())
}
