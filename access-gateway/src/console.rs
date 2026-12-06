use crate::{Checked, Error, State as App, relay};
use axum::{
    extract::{Path, State, WebSocketUpgrade},
    http::HeaderMap,
    response::Response,
};
use std::sync::Arc;
use uuid::Uuid;
pub async fn handoff(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    relay::handoff(&app, relay::Kind::Console, id, &headers).await
}
pub async fn connect(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
    client: crate::supervisor::ClientIp,
    Checked(ws): Checked<WebSocketUpgrade>,
) -> Result<Response, Error> {
    relay::connect_browser(app, relay::Kind::Console, id, headers, client, ws).await
}
