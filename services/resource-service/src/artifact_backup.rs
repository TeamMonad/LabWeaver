//! Metadata only. The backup job has neither a database connection nor a way to
//! obtain object content or temporary download credentials from these routes.
use crate::{Error, api::ApiState, secret::SecretKeys, store::Store};
use axum::{
    Json,
    extract::{Path, Query, RawQuery, State, rejection::{PathRejection, QueryRejection}},
};
use contracts::{
    ArtifactId, ProjectId,
    resource::{BackupArtifact, ListQuery, Page},
};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) async fn list(
    State(state): State<Arc<ApiState>>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Page<BackupArtifact>>, Error> {
    let Query(query) = query.map_err(|_| Error::invalid("Invalid artifact inventory query"))?;
    let page = state
        .store
        .backup_artifacts(&state.artifact_prefix, &state.worker.secrets, &query)
        .await?;
    Ok(Json(page))
}

pub(crate) async fn get(
    State(state): State<Arc<ApiState>>,
    path: Result<Path<(ProjectId, ArtifactId)>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Result<Json<BackupArtifact>, Error> {
    if query.is_some() {
        return Err(Error::invalid("Artifact lookup does not accept query parameters"));
    }
    let Path((project, artifact)) = path.map_err(|_| Error::invalid("Invalid artifact identity"))?;
    let item = state
        .store
        .backup_artifact(&state.artifact_prefix, project.as_uuid(), artifact.as_uuid())
        .await?;
    Ok(Json(item))
}

impl Store {
    pub async fn backup_artifact(
        &self,
        prefix: &str,
        project: Uuid,
        artifact: Uuid,
    ) -> Result<BackupArtifact, Error> {
        self.backup_range(prefix, artifact, artifact, Some(project), 1)
            .await?
            .pop()
            .ok_or_else(Error::not_found)
    }

    pub async fn backup_artifacts(
        &self,
        prefix: &str,
        secrets: &SecretKeys,
        query: &ListQuery,
    ) -> Result<Page<BackupArtifact>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        // A signed inclusive upper bound is the first *unseen* primary key. Newer
        // publications cannot displace rows, even if the boundary row expires.
        let upper = query
            .cursor
            .as_deref()
            .map(|cursor| secrets.artifact_position(prefix, cursor))
            .transpose()?
            .unwrap_or_else(Uuid::max);
        let mut items = self.backup_range(prefix, Uuid::nil(), upper, None, limit + 1).await?;
        let next_cursor = if items.len() > usize::from(limit) {
            items.pop().map(|next| secrets.artifact_cursor(prefix, next.artifact_id)).transpose()?
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    // The artifact PK serves both keyset pagination and a one-row point lookup.
    // Container publications use their artifact UUID; verified job outputs and
    // workspace exports keep the task's compact UUID and canonical output index.
    async fn backup_range(
        &self,
        prefix: &str,
        lower: Uuid,
        upper: Uuid,
        project: Option<Uuid>,
        count: u16,
    ) -> Result<Vec<BackupArtifact>, Error> {
        let rows = sqlx::query(
            "SELECT a.id, a.project_id, a.object_key, a.object_version, a.sha256, a.size, a.expires_at
             FROM resource.artifacts a
             JOIN resource.resource_locations r
               ON r.resource_id = a.source_resource_id AND r.project_id = a.project_id
             WHERE a.id BETWEEN $1 AND $2 AND ($3::uuid IS NULL OR a.project_id = $3)
               AND a.state = 'ready' AND a.expires_at > now()
               AND a.object_version NOT IN ('', 'null') AND a.object_version !~ '[[:space:][:cntrl:]]'
               AND a.sha256 ~ '^[0-9a-f]{64}$'
               AND ((r.kind = 'container' AND a.object_key = $4 || '/' || a.id::text)
                 OR (r.kind = 'task'
                     AND a.object_key = $4 || '/tasks/' || replace(r.resource_id::text, '-', '')
                         || '/' || substring(a.object_key FROM '/([0-9]|1[0-5])$')
                     AND (r.owner_service <> 'experiment' OR EXISTS (
                         SELECT 1 FROM resource.resource_projection p
                         WHERE p.resource_id = r.resource_id AND p.observation->>'phase' = 'succeeded'
                     ))))
             ORDER BY a.id DESC LIMIT $5",
        )
        .bind(lower)
        .bind(upper)
        .bind(project)
        .bind(prefix.trim_matches('/'))
        .bind(i64::from(count))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(BackupArtifact {
                    artifact_id: row.try_get("id")?,
                    project_id: row.try_get("project_id")?,
                    key: row.try_get("object_key")?,
                    version: row.try_get("object_version")?,
                    sha256: row.try_get("sha256")?,
                    size: u64::try_from(row.try_get::<i64, _>("size")?)
                        .map_err(|_| Error::invalid("Invalid artifact size"))?,
                    expires_at: crate::timestamp(row.try_get("expires_at")?)?,
                })
            })
            .collect()
    }
}
