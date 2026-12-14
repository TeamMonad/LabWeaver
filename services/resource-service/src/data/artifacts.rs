use super::{*, files::*, worker_ops::freeze_artifact};
pub(super) fn artifact_row(row: &sqlx::postgres::PgRow) -> Result<Artifact, Error> {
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
pub(super) async fn freeze_and_upload(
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
pub(super) async fn discard_objects(s: &ApiState, keys: Vec<String>) -> Result<(), Error> {
    for key in keys {
        s.worker
            .artifacts
            .delete_all_versions(&key)
            .await
            .map_err(crate::object_store)?;
    }
    Ok(())
}
pub(super) fn check_result_access(resource: &Resource) -> Result<(), Error> {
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
pub(super) async fn artifact_authorized(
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
pub(super) async fn mark_artifact_deleted(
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
pub(super) fn deleted_response(status: u16) -> Result<Response, Error> {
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
