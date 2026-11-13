//! One reauthorized WebSocket relay for terminals, VM consoles and SSH tunnels.
//!
//! Resource owns authorization of every endpoint kind; the gateway only binds
//! the verified caller, forwards it with a service JWT and re-checks both the
//! caller identity and Resource authorization periodically.
use crate::{Error, State as App, browser, proxy, store, terminal};
use axum::{
    Json,
    extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{
    Connector,
    tungstenite::{
        Error as UpstreamError, Message as UpstreamMessage, client::IntoClientRequest,
        protocol::WebSocketConfig,
    },
};
use uuid::Uuid;

/// Normal end of a tunnel byte stream (Resource closed 1000/1001).
pub const CLOSE_NORMAL: u16 = 1000;
/// Unsupported client message (unknown control frame or text on a byte stream).
pub const CLOSE_POLICY: u16 = 1008;
/// Transient upstream failure; never presented as a permission or deletion fact.
pub const CLOSE_UPSTREAM: u16 = 1011;
/// Established connection identity is missing or expired; obtain a new handoff.
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
/// Current project/scenario permission no longer permits this connection.
pub const CLOSE_FORBIDDEN: u16 = 4403;
/// Endpoint or owning resource is gone; reconnecting this ID cannot restore it.
pub const CLOSE_GONE: u16 = 4404;
/// One-use tunnel credential issued by Resource; forwarded only to the tunnel stream.
pub const TUNNEL_TICKET: &str = "x-labweaver-tunnel-ticket";

#[must_use]
pub fn close_code(status: StatusCode) -> u16 {
    match status {
        StatusCode::UNAUTHORIZED => CLOSE_UNAUTHENTICATED,
        StatusCode::FORBIDDEN => CLOSE_FORBIDDEN,
        StatusCode::NOT_FOUND | StatusCode::GONE => CLOSE_GONE,
        _ => CLOSE_UPSTREAM,
    }
}

/// Resource endpoint family; selects paths, limits and the reauthorization period.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Terminal,
    Console,
    Tunnel,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Console => "console",
            Self::Tunnel => "tunnel",
        }
    }
    fn segment(self) -> &'static str {
        match self {
            Self::Terminal => "terminals",
            Self::Console => "consoles",
            Self::Tunnel => "tunnels",
        }
    }
    /// Public prefix whose configured route locates the owning Resource service.
    fn route(self) -> &'static str {
        match self {
            Self::Terminal => "/api/v1/terminals",
            Self::Console => "/api/v1/consoles",
            Self::Tunnel => "/api/v1/tunnels",
        }
    }
    /// Terminal frames are keystrokes/output; VNC updates and SSH bursts are larger.
    fn max_frame(self) -> usize {
        match self {
            Self::Terminal => 65_536,
            Self::Console | Self::Tunnel => 1_048_576,
        }
    }
    fn reauthorize_every(self) -> Duration {
        match self {
            Self::Terminal => Duration::from_secs(3),
            Self::Console | Self::Tunnel => Duration::from_mins(1),
        }
    }
}

pub type Upstream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Verified caller of an established connection and the credentials re-presented on each check.
pub struct Binding {
    pub identity: browser::Identity,
    /// Browser request headers (cookie handoff) or a single Bearer header.
    pub reauthenticate: HeaderMap,
    /// Browser session a cookie handoff is pinned to.
    pub session_id: Option<Uuid>,
    /// Delegation headers forwarded with every Resource call.
    pub context: HeaderMap,
}
impl Binding {
    async fn recheck(&mut self, app: &App, kind: Kind, id: Uuid) -> Result<(), u16> {
        match browser::authenticate(app, &self.reauthenticate, &Method::GET).await {
            Ok(current)
                if same_caller(&current, &self.identity)
                    && (self.session_id.is_none()
                        || current
                            .session
                            .as_ref()
                            .is_some_and(|s| Some(s.id) == self.session_id)) =>
            {
                self.identity = current;
            }
            Ok(_) => return Err(CLOSE_UNAUTHENTICATED),
            Err(error) => return Err(close_code(error.0)),
        }
        authorize(app, kind, id, &self.identity.caller, &self.context)
            .await
            .map_err(|error| close_code(error.0))
    }
    /// Tunnel control frame `{"type":"token","token":"<jwt>"}`: a fresh access token
    /// of the same actor replaces the one used for later reauthorization.
    async fn accept_token(&mut self, app: &App, text: &str) -> Result<(), u16> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Control {
            r#type: String,
            token: String,
        }
        let control = serde_json::from_str::<Control>(text)
            .ok()
            .filter(|c| c.r#type == "token")
            .ok_or(CLOSE_POLICY)?;
        let headers = browser::bearer(&control.token).map_err(|_| CLOSE_UNAUTHENTICATED)?;
        let current = browser::authenticate(app, &headers, &Method::GET)
            .await
            .map_err(|_| CLOSE_UNAUTHENTICATED)?;
        if current.session.is_some() || !same_caller(&current, &self.identity) {
            return Err(CLOSE_UNAUTHENTICATED);
        }
        self.identity = current;
        self.reauthenticate = headers;
        Ok(())
    }
}
fn same_caller(a: &browser::Identity, b: &browser::Identity) -> bool {
    a.caller.issuer == b.caller.issuer
        && a.caller.claims.sub == b.caller.claims.sub
        && a.caller.client_id() == b.caller.client_id()
}

fn cookie_name(kind: Kind, id: Uuid) -> String {
    format!("__Host-labweaver_{}_{}", kind.name(), id.simple())
}

async fn authorize(
    app: &App,
    kind: Kind,
    id: Uuid,
    caller: &auth::caller::VerifiedCaller,
    context: &HeaderMap,
) -> Result<(), Error> {
    let route = app.config.route(kind.route())?;
    let target = route
        .base_url
        .join(&format!("internal/v1/{}/{id}/authorize", kind.segment()))
        .map_err(|_| Error::invalid())?;
    let headers = proxy::upstream_headers(app, caller, route, context.clone()).await?;
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        app.http.post(target).headers(headers).send(),
    )
    .await
    .map_err(|_| Error::unavailable())?
    .map_err(|_| Error::unavailable())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(Error(
            response.status(),
            if response.status() == StatusCode::FORBIDDEN {
                "forbidden"
            } else if response.status() == StatusCode::NOT_FOUND {
                "not_found"
            } else {
                "unauthenticated"
            },
        ))
    }
}

/// Issues the one-use, 30 second browser handoff cookie for a terminal or console.
pub async fn handoff(
    app: &App,
    kind: Kind,
    id: Uuid,
    headers: &HeaderMap,
) -> Result<Response, Error> {
    let identity = browser::authenticate(app, headers, &Method::POST).await?;
    let credentials = store::TicketCredentials::new(identity.token, headers)?;
    authorize(app, kind, id, &identity.caller, &credentials.headers()?).await?;
    let secret = store::issue_ticket(
        &app.pool,
        &app.keys,
        id,
        identity.session.as_ref().map(|s| s.id),
        &identity.caller.issuer,
        &identity.caller.claims.sub,
        identity.caller.client_id(),
        &credentials,
    )
    .await?;
    let mut response = Json(contracts::resource::TerminalHandoff {
        connect_url: format!("/connect/{}/{id}", kind.segment()),
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        browser::cookie(&cookie_name(kind, id), &secret, 30)?,
    );
    Ok(response)
}

/// Consumes a browser handoff cookie (portal Origin required) and upgrades to the relay.
pub async fn connect_browser(
    app: Arc<App>,
    kind: Kind,
    id: Uuid,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    browser::require_origin(&app, &headers)?;
    let name = cookie_name(kind, id);
    let ticket = store::consume_ticket(
        &app.pool,
        &app.keys,
        id,
        browser::cookie_value(&headers, &name)?,
    )
    .await?;
    let (identity, reauthenticate) = if let Some(session_id) = ticket.session_id {
        let identity = browser::authenticate(&app, &headers, &Method::GET).await?;
        if identity.session.as_ref().is_none_or(|s| s.id != session_id) {
            return Err(Error::unauthenticated());
        }
        (identity, headers)
    } else {
        let bearer = browser::bearer(&ticket.credentials.token)?;
        (
            browser::authenticate(&app, &bearer, &Method::GET).await?,
            bearer,
        )
    };
    if identity.caller.issuer != ticket.issuer
        || identity.caller.claims.sub != ticket.subject
        || identity.caller.client_id() != ticket.client
    {
        return Err(Error::unauthenticated());
    }
    let context = ticket.credentials.headers()?;
    authorize(&app, kind, id, &identity.caller, &context).await?;
    let upstream = open_upstream(&app, kind, id, &identity.caller, &context, None).await?;
    let binding = Binding {
        identity,
        reauthenticate,
        session_id: ticket.session_id,
        context,
    };
    let mut response = upgrade(app, kind, id, ws, binding, upstream);
    response
        .headers_mut()
        .insert(header::SET_COOKIE, browser::cookie(&name, "", 0)?);
    Ok(response)
}

/// Opens `internal/v1/<kind>/<id>/stream` with the verified caller and service JWT.
/// `ticket` is the tunnel credential, added only to this stream request.
pub async fn open_upstream(
    app: &App,
    kind: Kind,
    id: Uuid,
    caller: &auth::caller::VerifiedCaller,
    context: &HeaderMap,
    ticket: Option<HeaderValue>,
) -> Result<Upstream, Error> {
    let route = app.config.route(kind.route())?;
    let mut target = route
        .base_url
        .join(&format!("internal/v1/{}/{id}/stream", kind.segment()))
        .map_err(|_| Error::invalid())?;
    target.set_scheme("wss").map_err(|()| Error::invalid())?;
    let mut request = target
        .as_str()
        .into_client_request()
        .map_err(|_| Error::invalid())?;
    let upstream = proxy::upstream_headers(app, caller, route, context.clone()).await?;
    request.headers_mut().extend(upstream);
    if let Some(mut ticket) = ticket {
        ticket.set_sensitive(true);
        request.headers_mut().insert(TUNNEL_TICKET, ticket);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(kind.max_frame()))
        .max_frame_size(Some(kind.max_frame()));
    match tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async_tls_with_config(
            request,
            Some(config),
            false,
            Some(Connector::Rustls(app.ws_tls.clone())),
        ),
    )
    .await
    {
        Ok(Ok((stream, _))) => Ok(stream),
        // Pre-upgrade denials stay ordinary HTTP statuses for the client.
        Ok(Err(UpstreamError::Http(response))) => Err(match response.status() {
            StatusCode::UNAUTHORIZED => Error::unauthenticated(),
            StatusCode::FORBIDDEN => Error(StatusCode::FORBIDDEN, "forbidden"),
            status @ (StatusCode::NOT_FOUND | StatusCode::GONE) => Error(status, "not_found"),
            _ => Error::unavailable(),
        }),
        Ok(Err(_)) | Err(_) => Err(Error::unavailable()),
    }
}

/// Completes the client upgrade and relays until close, denial or deletion.
pub fn upgrade(
    app: Arc<App>,
    kind: Kind,
    id: Uuid,
    ws: WebSocketUpgrade,
    binding: Binding,
    upstream: Upstream,
) -> Response {
    ws.max_message_size(kind.max_frame())
        .max_frame_size(kind.max_frame())
        .on_upgrade(move |socket| bridge(app, kind, id, binding, socket, upstream))
        .into_response()
}

fn upstream_close(kind: Kind, code: Option<u16>) -> u16 {
    match code {
        Some(code @ (CLOSE_UNAUTHENTICATED | CLOSE_FORBIDDEN | CLOSE_GONE)) => code,
        // A finished SSH stream is a normal end, not a deleted resource; 4404 stays
        // reserved for Resource stating the tunnel or its resource is gone.
        None | Some(1000 | 1001) if kind == Kind::Tunnel => CLOSE_NORMAL,
        None | Some(1000 | 1001) => CLOSE_GONE,
        Some(_) => CLOSE_UPSTREAM,
    }
}

async fn bridge(
    app: Arc<App>,
    kind: Kind,
    id: Uuid,
    mut binding: Binding,
    socket: WebSocket,
    upstream: Upstream,
) {
    let (mut client_sink, mut client_source) = socket.split();
    let (mut resource_sink, mut resource_source) = upstream.split();
    let mut checks = tokio::time::interval(kind.reauthorize_every());
    let mut close = None;
    loop {
        tokio::select! {
            _=checks.tick()=> {
                if let Err(code)=binding.recheck(&app,kind,id).await {close=Some(code);break;}
            }
            message=client_source.next()=> {
                let outgoing=match message {
                    Some(Ok(Message::Binary(bytes)))=>UpstreamMessage::Binary(bytes),
                    Some(Ok(Message::Text(text)))=>match kind {
                        Kind::Terminal=> {
                            if !terminal::valid_resize(text.as_str()) {break;}
                            UpstreamMessage::Text(text.as_str().into())
                        }
                        Kind::Console=>{close=Some(CLOSE_POLICY);break;}
                        // Control frames are consumed here and never reach Resource.
                        Kind::Tunnel=> {
                            if let Err(code)=binding.accept_token(&app,text.as_str()).await {close=Some(code);break;}
                            continue;
                        }
                    },
                    Some(Ok(Message::Ping(bytes)))=> {if !send(&mut client_sink,Message::Pong(bytes)).await {break;} continue;}
                    Some(Ok(Message::Pong(_)))=>continue,
                    _=>break,
                };
                if !send(&mut resource_sink,outgoing).await {break;}
            }
            message=resource_source.next()=> {
                let outgoing=match message {
                    Some(Ok(UpstreamMessage::Binary(bytes)))=>Message::Binary(bytes),
                    Some(Ok(UpstreamMessage::Text(text))) if kind==Kind::Terminal=>Message::Text(text.as_str().into()),
                    Some(Ok(UpstreamMessage::Text(_))|Err(_))=>{close=Some(CLOSE_UPSTREAM);break;}
                    Some(Ok(UpstreamMessage::Ping(bytes)))=>{if !send(&mut resource_sink,UpstreamMessage::Pong(bytes)).await {break;} continue;}
                    Some(Ok(UpstreamMessage::Pong(_)|UpstreamMessage::Frame(_)))=>continue,
                    Some(Ok(UpstreamMessage::Close(frame)))=> {
                        close=Some(upstream_close(kind, frame.map(|frame| u16::from(frame.code))));
                        break;
                    }
                    // A tunnel transport ending without a close frame is not a deletion fact.
                    None=>{close=Some(if kind==Kind::Tunnel {CLOSE_UPSTREAM} else {CLOSE_GONE});break;}
                };
                if !send(&mut client_sink,outgoing).await {break;}
            }
        }
    }
    if let Some(code) = close {
        let reason = match code {
            CLOSE_NORMAL => "closed",
            CLOSE_POLICY => "unsupported_message",
            CLOSE_UNAUTHENTICATED => "unauthenticated",
            CLOSE_FORBIDDEN => "forbidden",
            CLOSE_GONE => "gone",
            _ => "upstream_unavailable",
        };
        send(
            &mut client_sink,
            Message::Close(Some(CloseFrame {
                code,
                reason: reason.into(),
            })),
        )
        .await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), resource_sink.close()).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), client_sink.close()).await;
}

// A slow peer must not prevent the next permission/deletion check indefinitely.
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(1), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}
