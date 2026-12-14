use super::{*, files::*};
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
pub(super) fn event_frames(events: Vec<protocol::OutputEvent>) -> Result<VecDeque<Bytes>, Error> {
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
pub(super) async fn freeze_artifact(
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
pub(super) fn validate_terminal_attach(runtime: &Value, id: Uuid) -> Result<(), Error> {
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
pub(super) fn validate_pi_start(result: &Value, session: Uuid, mode: &str) -> Result<(), Error> {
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
