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
mod artifacts;
mod files;
mod terminal;
mod worker_ops;
pub use artifacts::{artifact, artifacts, delete_artifact, download, publish, remove_deleted_object};
pub use files::{EventsQuery, FileQuery, events, files, write_file};
pub use terminal::{get_terminal, metrics, pi, pi_credentials, terminal, terminal_authorize, terminal_stream};
pub use worker_ops::{advance, clean_orphan_staging, cleanup_failed_publications};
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
