//! One-use, cookie-only terminal handoff; the reauthorized bridge lives in `relay`.
use crate::{Checked, Error, State as App, relay, supervisor::ClientIp};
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
    relay::handoff(&app, relay::Kind::Terminal, id, &headers).await
}
pub async fn connect(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
    client: ClientIp,
    Checked(ws): Checked<WebSocketUpgrade>,
) -> Result<Response, Error> {
    relay::connect_browser(app, relay::Kind::Terminal, id, headers, client, ws).await
}
/// The only terminal text message: `{"type":"resize","cols":1..=1000,"rows":1..=1000}`.
pub(crate) fn valid_resize(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Resize {
        r#type: String,
        cols: u16,
        rows: u16,
    }
    serde_json::from_str::<Resize>(text).is_ok_and(|r| {
        r.r#type == "resize" && (1..=1000).contains(&r.cols) && (1..=1000).contains(&r.rows)
    })
}
