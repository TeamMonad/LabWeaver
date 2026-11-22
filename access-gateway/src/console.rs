//! VM VNC/serial consoles: browser handoff identical to terminals, raw binary relay.
use crate::{Checked, Error, State as App, relay};
use axum::{
    extract::{Path, State, WebSocketUpgrade},
    http::HeaderMap,
    response::Response,
};
use std::sync::Arc;
use uuid::Uuid;

/// `POST /api/v1/consoles/{id}/connect`: one-use 30 s `__Host-labweaver_console_<id>` cookie.
pub async fn handoff(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    relay::handoff(&app, relay::Kind::Console, id, &headers).await
}
/// `GET /connect/consoles/{id}`: portal Origin + handoff cookie, binary frames only.
pub async fn connect(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
    client: crate::supervisor::ClientIp,
    Checked(ws): Checked<WebSocketUpgrade>,
) -> Result<Response, Error> {
    relay::connect_browser(app, relay::Kind::Console, id, headers, client, ws).await
}
