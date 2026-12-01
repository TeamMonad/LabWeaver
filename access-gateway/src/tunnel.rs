//! CLI SSH tunnels: Bearer-only WS relay authorized by a one-use Resource ticket.
use crate::{Checked, Error, State as App, browser, relay, store};
use axum::{
    extract::{Path, State, WebSocketUpgrade},
    http::{HeaderMap, Method, header},
    response::Response,
};
use std::sync::Arc;
use uuid::Uuid;

/// `GET /connect/tunnels/{id}`: requires `Authorization: Bearer` (audience
/// `labweaver-api`) and `X-Labweaver-Tunnel-Ticket`; browser sessions are refused.
/// Resource consumes the ticket when the stream opens, so no prior authorize call.
pub async fn connect(
    State(app): State<Arc<App>>,
    Checked(Path(id)): Checked<Path<Uuid>>,
    headers: HeaderMap,
    client: crate::supervisor::ClientIp,
    Checked(ws): Checked<WebSocketUpgrade>,
) -> Result<Response, Error> {
    if headers.contains_key(header::COOKIE) || !headers.contains_key(header::AUTHORIZATION) {
        return Err(Error::unauthenticated());
    }
    let mut tickets = headers.get_all(relay::TUNNEL_TICKET).iter();
    let ticket = match (tickets.next(), tickets.next()) {
        (Some(ticket), None) if !ticket.is_empty() => ticket.clone(),
        _ => return Err(Error::unauthenticated()),
    };
    let identity = browser::authenticate(&app, &headers, &Method::GET).await?;
    crate::supervisor::refuse_disabled(&app, &identity).await?;
    let context = store::TicketCredentials::new(identity.token.clone(), &headers)?.headers()?;
    // The presented credential (a JWT or an `lwpat_` secret) is re-presented on each check.
    let mut reauthenticate = HeaderMap::new();
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let mut value = value.clone();
        value.set_sensitive(true);
        reauthenticate.insert(header::AUTHORIZATION, value);
    }
    let upstream = relay::open_upstream(
        &app,
        relay::Kind::Tunnel,
        id,
        &identity.caller,
        &context,
        Some(ticket),
    )
    .await?;
    let binding = relay::Binding {
        identity,
        reauthenticate,
        session_id: None,
        context,
        client,
    };
    Ok(relay::upgrade(
        app,
        relay::Kind::Tunnel,
        id,
        ws,
        binding,
        upstream,
    ))
}
