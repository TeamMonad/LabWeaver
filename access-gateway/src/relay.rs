use crate::{Error, State as App, browser, proxy, store, supervisor, terminal};
use axum::{
    Json,
    extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use contracts::resource::AuthorizedEndpoint;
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
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_POLICY: u16 = 1008;
pub const CLOSE_UPSTREAM: u16 = 1011;
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
pub const CLOSE_FORBIDDEN: u16 = 4403;
pub const CLOSE_GONE: u16 = 4404;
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Close {
    pub code: u16,
    pub reason: &'static str,
}
impl Close {
    #[must_use]
    pub const fn of(code: u16) -> Self {
        let reason = match code {
            CLOSE_NORMAL => "closed",
            CLOSE_POLICY => "unsupported_message",
            CLOSE_UNAUTHENTICATED => "unauthenticated",
            CLOSE_FORBIDDEN => "forbidden",
            CLOSE_GONE => "gone",
            _ => "upstream_unavailable",
        };
        Self { code, reason }
    }
    #[must_use]
    pub fn from_error(error: &Error) -> Self {
        if error.status == StatusCode::UNAUTHORIZED && error.code == "account_disabled" {
            Self {
                code: CLOSE_UNAUTHENTICATED,
                reason: "account_disabled",
            }
        } else {
            Self::of(close_code(error.status))
        }
    }
}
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
    fn audit(self) -> supervisor::ConnectionKind {
        match self {
            Self::Terminal => supervisor::ConnectionKind::TerminalConnect,
            Self::Console => supervisor::ConnectionKind::ConsoleConnect,
            Self::Tunnel => supervisor::ConnectionKind::TunnelConnect,
        }
    }
    fn segment(self) -> &'static str {
        match self {
            Self::Terminal => "terminals",
            Self::Console => "consoles",
            Self::Tunnel => "tunnels",
        }
    }
    fn route(self) -> &'static str {
        match self {
            Self::Terminal => "/api/v1/terminals",
            Self::Console => "/api/v1/consoles",
            Self::Tunnel => "/api/v1/tunnels",
        }
    }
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
    fn keep_after_failed_check(self, code: u16, since_authorized: Duration) -> bool {
        code == CLOSE_UPSTREAM
            && since_authorized < self.reauthorize_every() * 2 + Duration::from_secs(30)
    }
}
pub struct Upstream {
    stream: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    target: Option<AuthorizedEndpoint>,
    channel: Option<&'static str>,
}
pub struct Binding {
    pub identity: browser::Identity,
    pub reauthenticate: HeaderMap,
    pub session_id: Option<Uuid>,
    pub context: HeaderMap,
    pub client: supervisor::ClientIp,
}
impl Binding {
    async fn recheck(&mut self, app: &App, kind: Kind, id: Uuid) -> Result<AuthorizedEndpoint, Close> {
        if supervisor::is_disabled(app, &self.identity)
            .await
            .map_err(|error| Close::from_error(&error))?
        {
            supervisor::refuse_disabled(app, &self.identity)
                .await
                .map_err(|error| Close::from_error(&error))?;
        }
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
            Ok(_) => return Err(Close::of(CLOSE_UNAUTHENTICATED)),
            Err(error) => return Err(Close::from_error(&error)),
        }
        authorize(app, kind, id, &self.identity.caller, &self.context)
            .await
            .map_err(|error| Close::from_error(&error))
    }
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
) -> Result<AuthorizedEndpoint, Error> {
    let route = app.config.route(kind.route())?;
    let target = route
        .base_url
        .join(&format!("internal/v1/{}/{id}/authorize", kind.segment()))
        .map_err(|_| crate::invalid())?;
    let headers = proxy::upstream_headers(app, caller, route, context.clone()).await?;
    let response = match tokio::time::timeout(
        Duration::from_secs(5),
        app.http.post(target).headers(headers).send(),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            log_upstream_failure(kind, id, "authorize", "transport", None, None);
            return Err(crate::unavailable());
        }
        Err(_) => {
            log_upstream_failure(kind, id, "authorize", "timeout", None, None);
            return Err(crate::unavailable());
        }
    };
    let status = response.status();
    if status.is_success() {
        return tokio::time::timeout(Duration::from_secs(1), response.json::<AuthorizedEndpoint>())
            .await
            .map_err(|_| crate::unavailable())?
            .map_err(|_| crate::unavailable());
    }
    let body = tokio::time::timeout(Duration::from_secs(1), response.bytes())
        .await
        .ok()
        .and_then(Result::ok);
    log_upstream_failure(
        kind,
        id,
        "authorize",
        "status",
        Some(status),
        body.as_deref(),
    );
    Err(crate::error(
        status,
        if status == StatusCode::FORBIDDEN {
            "forbidden"
        } else if status == StatusCode::NOT_FOUND {
            "not_found"
        } else {
            "unauthenticated"
        },
    ))
}
fn log_upstream_failure(
    kind: Kind,
    id: Uuid,
    step: &'static str,
    class: &'static str,
    status: Option<StatusCode>,
    body: Option<&[u8]>,
) {
    #[derive(Default, serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Problem {
        diagnostic_code: Option<String>,
        detail: Option<String>,
    }
    let problem: Problem = body
        .and_then(|body| serde_json::from_slice(body).ok())
        .unwrap_or_default();
    let clean = |value: Option<String>| {
        value.map(|v| {
            v.chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>()
        })
    };
    tracing::warn!(
        event = "gateway.relay.upstream_failed",
        kind = kind.name(),
        endpoint_id = %id,
        step,
        class,
        status = status.map(|s| s.as_u16()),
        upstream_diagnostic_code = clean(problem.diagnostic_code).as_deref(),
        upstream_detail = clean(problem.detail).as_deref(),
    );
}
pub async fn handoff(
    app: &App,
    kind: Kind,
    id: Uuid,
    headers: &HeaderMap,
) -> Result<Response, Error> {
    let identity = browser::authenticate(app, headers, &Method::POST).await?;
    supervisor::require_consent(app, kind.route(), &identity).await?;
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
pub async fn connect_browser(
    app: Arc<App>,
    kind: Kind,
    id: Uuid,
    headers: HeaderMap,
    client: supervisor::ClientIp,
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
        let identity = match browser::authenticate(&app, &headers, &Method::GET).await {
            Ok(identity) => identity,
            Err(error) if error.status == StatusCode::UNAUTHORIZED => {
                if supervisor::disabled_subject(
                    &app,
                    &ticket.issuer,
                    &ticket.subject,
                    &ticket.client,
                )
                .await?
                {
                    app.pat.forget_subject(&ticket.issuer, &ticket.subject);
                    return Err(crate::error(StatusCode::UNAUTHORIZED, "account_disabled"));
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        };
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
    supervisor::refuse_disabled(&app, &identity).await?;
    let upstream = open_upstream(&app, kind, id, &identity.caller, &context, None).await?;
    let binding = Binding {
        identity,
        reauthenticate,
        session_id: ticket.session_id,
        context,
        client,
    };
    let mut response = upgrade(app, kind, id, ws, binding, upstream);
    response
        .headers_mut()
        .insert(header::SET_COOKIE, browser::cookie(&name, "", 0)?);
    Ok(response)
}
pub async fn open_upstream(
    app: &App,
    kind: Kind,
    id: Uuid,
    caller: &auth::caller::VerifiedCaller,
    context: &HeaderMap,
    ticket: Option<HeaderValue>,
) -> Result<Upstream, Error> {
    // Resource verifies the single-use tunnel ticket during the handshake;
    // it only authorizes a consumed tunnel. Browser endpoints authorize first.
    let authorized = if kind == Kind::Tunnel {
        None
    } else {
        Some(authorize(app, kind, id, caller, context).await?)
    };
    let route = app.config.route(kind.route())?;
    let mut target = route
        .base_url
        .join(&format!("internal/v1/{}/{id}/stream", kind.segment()))
        .map_err(|_| crate::invalid())?;
    target.set_scheme("wss").map_err(|()| crate::invalid())?;
    let mut request = target
        .as_str()
        .into_client_request()
        .map_err(|_| crate::invalid())?;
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
        Ok(Ok((stream, response))) => {
            let channel = access_channel(kind, response.headers());
            let target = if kind == Kind::Tunnel && channel.is_some() {
                Some(authorize(app, kind, id, caller, context).await?)
            } else {
                authorized
            };
            Ok(Upstream { stream, target, channel })
        }
        Ok(Err(UpstreamError::Http(response))) => {
            log_upstream_failure(
                kind,
                id,
                "stream",
                "status",
                Some(response.status()),
                response.body().as_deref(),
            );
            Err(match response.status() {
                StatusCode::UNAUTHORIZED => Error::unauthenticated(),
                StatusCode::FORBIDDEN => Error::forbidden(),
                status @ (StatusCode::NOT_FOUND | StatusCode::GONE) => {
                    crate::error(status, "not_found")
                }
                _ => crate::unavailable(),
            })
        }
        Ok(Err(_)) => {
            log_upstream_failure(kind, id, "stream", "transport", None, None);
            Err(crate::unavailable())
        }
        Err(_) => {
            log_upstream_failure(kind, id, "stream", "timeout", None, None);
            Err(crate::unavailable())
        }
    }
}
fn access_channel(kind: Kind, headers: &HeaderMap) -> Option<&'static str> {
    // Only the TLS-authenticated Resource response supplies this header.
    match (kind, headers.get("x-labweaver-access-channel")?.to_str().ok()?) {
        (Kind::Console, "vnc") => Some("vnc"),
        (Kind::Console, "serial") => Some("serial"),
        (Kind::Tunnel, "tunnel") => Some("tunnel"),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn staff_access_ignores_refused_tunnels_and_untrusted_channels() {
    let mut headers = HeaderMap::new();
    assert_eq!(access_channel(Kind::Tunnel, &headers), None);
    for channel in ["vnc", "serial"] {
        headers.insert("x-labweaver-access-channel", HeaderValue::from_static(channel));
        assert_eq!(access_channel(Kind::Tunnel, &headers), None);
        assert_eq!(access_channel(Kind::Console, &headers), Some(channel));
    }
    headers.insert("x-labweaver-access-channel", HeaderValue::from_static("tunnel"));
    assert_eq!(access_channel(Kind::Tunnel, &headers), Some("tunnel"));
    assert_eq!(access_channel(Kind::Console, &headers), None);
}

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
        None | Some(1000 | 1001) if kind == Kind::Tunnel => CLOSE_NORMAL,
        None | Some(1000 | 1001) => CLOSE_GONE,
        Some(_) => CLOSE_UPSTREAM,
    }
}
async fn account_close(
    app: &App,
    kind: Kind,
    id: Uuid,
    binding: &Binding,
    close: Option<Close>,
) -> Option<Close> {
    let close = close?;
    if close == Close::of(CLOSE_NORMAL)
        || !matches!(
            supervisor::is_disabled(app, &binding.identity).await,
            Ok(true)
        )
    {
        return Some(close);
    }
    let _ = supervisor::refuse_disabled(app, &binding.identity).await;
    tracing::warn!(
        event = "gateway.relay.closed_disabled",
        kind = kind.name(),
        endpoint_id = %id,
        upstream_close_code = close.code,
        upstream_close_reason = close.reason,
    );
    Some(Close {
        code: CLOSE_UNAUTHENTICATED,
        reason: "account_disabled",
    })
}
async fn bridge(
    app: Arc<App>,
    kind: Kind,
    id: Uuid,
    mut binding: Binding,
    socket: WebSocket,
    upstream: Upstream,
) {
    // Both ends have upgraded. Do not wait for the first periodic recheck:
    // even a short-lived connection needs exactly one audit event.
    if let Some(target) = upstream.target
        && let Ok(mut event) = supervisor::ConnectionEvent::new(
            kind.audit(), &binding.identity.caller, binding.client, id.to_string(),
        )
    {
        event.resource_id = Some(target.resource_id);
        event.project_id = Some(target.project_id);
        event.actor_kind = supervisor::actor_kind(&app, &binding.identity.caller, Some(target.role));
        if let Some(channel) = upstream.channel {
            event.detail = serde_json::json!({"channel":channel});
        }
        supervisor::audit(&app, event).await;
    }
    let (mut client_sink, mut client_source) = socket.split();
    let (mut resource_sink, mut resource_source) = upstream.stream.split();
    let mut checks = tokio::time::interval(kind.reauthorize_every());
    let mut last_authorized = tokio::time::Instant::now();
    let mut close = None;
    loop {
        tokio::select! {
            _=checks.tick()=> {
                match binding.recheck(&app,kind,id).await {
                    Ok(_) => last_authorized = tokio::time::Instant::now(),
                    Err(refused) if kind.keep_after_failed_check(refused.code,last_authorized.elapsed())=>{}
                    Err(refused)=>{close=Some(refused);break;}
                }
            }
            message=client_source.next()=> {
                let outgoing=match message {
                    Some(Ok(Message::Binary(bytes)))=>UpstreamMessage::Binary(bytes),
                    Some(Ok(Message::Text(text)))=>match kind {
                        Kind::Terminal=> {
                            if !terminal::valid_resize(text.as_str()) {break;}
                            UpstreamMessage::Text(text.as_str().into())
                        }
                        Kind::Console=>{close=Some(Close::of(CLOSE_POLICY));break;}
                        Kind::Tunnel=> {
                            if let Err(code)=binding.accept_token(&app,text.as_str()).await {close=Some(Close::of(code));break;}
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
                    Some(Ok(UpstreamMessage::Text(_))|Err(_))=>{
                        log_upstream_failure(kind, id, "relay", "protocol", None, None);
                        close=Some(Close::of(CLOSE_UPSTREAM));break;
                    }
                    Some(Ok(UpstreamMessage::Ping(bytes)))=>{if !send(&mut resource_sink,UpstreamMessage::Pong(bytes)).await {break;} continue;}
                    Some(Ok(UpstreamMessage::Pong(_)|UpstreamMessage::Frame(_)))=>continue,
                    Some(Ok(UpstreamMessage::Close(frame)))=> {
                        let code = upstream_close(kind, frame.map(|frame| u16::from(frame.code)));
                        if code == CLOSE_UPSTREAM {
                            log_upstream_failure(kind, id, "relay", "upstream_close", None, None);
                        }
                        close=Some(Close::of(code));
                        break;
                    }
                    None=>{
                        if kind==Kind::Tunnel {
                            log_upstream_failure(kind, id, "relay", "transport_ended", None, None);
                        }
                        close=Some(Close::of(if kind==Kind::Tunnel {CLOSE_UPSTREAM} else {CLOSE_GONE}));break;
                    }
                };
                if !send(&mut client_sink,outgoing).await {break;}
            }
        }
    }
    let close = account_close(&app, kind, id, &binding, close).await;
    if let Some(Close { code, reason }) = close {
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
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(1), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}
