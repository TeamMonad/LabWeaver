//! One reauthorized WebSocket relay for terminals, VM consoles and SSH tunnels.
//!
//! Resource owns authorization of every endpoint kind; the gateway only binds
//! the verified caller, forwards it with a service JWT and re-checks both the
//! caller identity and Resource authorization periodically.
use crate::{Error, State as App, browser, proxy, store, supervisor, terminal};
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

/// Close frame sent to the client. The reason names the code, except that a disabled
/// account closes 4401 with reason `account_disabled` so clients can tell it from an
/// expired session (4401 `unauthenticated`).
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
    /// The close for a refused check: its status, or `account_disabled` under 4401.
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
    /// A reauthorization that failed for a transient reason (timeout, transport, 5xx,
    /// identity provider unavailable) keeps the stream open while the last successful
    /// check is recent: two missed periods plus 30 s. Definitive answers (401/403/404)
    /// close at once.
    fn keep_after_failed_check(self, code: u16, since_authorized: Duration) -> bool {
        code == CLOSE_UPSTREAM
            && since_authorized < self.reauthorize_every() * 2 + Duration::from_secs(30)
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
    /// Source of the client connection, reported in the connection audit event.
    pub client: supervisor::ClientIp,
}
impl Binding {
    /// Re-presents the credential, refuses a disabled account (4401 `account_disabled`
    /// at once: definitive, no grace; a failed account read is a transient 1011) and
    /// asks Resource again.
    ///
    /// The account check comes first and uses this connection's own verified identity:
    /// a concurrent request of the same browser session may already have revoked the
    /// session (offboarding stops the resource, so several requests see the disable at
    /// once), and a revoked credential must not turn the fact "account disabled" into
    /// `4401 unauthenticated`.
    async fn recheck(&mut self, app: &App, kind: Kind, id: Uuid) -> Result<Target, Close> {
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

/// Owning resource and project of an endpoint and the caller's effective role,
/// when Resource's authorize answer carries them
/// (`200 {"resourceId","projectId","role"}`; a bare 204 leaves them unknown).
#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub resource_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub role: Option<contracts::platform::EffectiveProjectRole>,
}

async fn authorize(
    app: &App,
    kind: Kind,
    id: Uuid,
    caller: &auth::caller::VerifiedCaller,
    context: &HeaderMap,
) -> Result<Target, Error> {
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
        if status == StatusCode::NO_CONTENT {
            return Ok(Target::default());
        }
        return Ok(
            tokio::time::timeout(Duration::from_secs(1), response.json::<Target>())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default(),
        );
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

/// Every failed Resource call on a relay is logged before it is folded into a
/// generic status or close code, so a 503 or 1011 is never silent. Resource's
/// problem `diagnosticCode`/`detail` are user-facing text; credentials never are logged.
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

/// Issues the one-use, 30 second browser handoff cookie for a terminal or console.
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

/// Consumes a browser handoff cookie (portal Origin required) and upgrades to the relay.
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
            // The session behind this handoff may already be revoked by a concurrent
            // request of the same browser; the ticket's own verified subject still
            // answers `account_disabled` for an account that is disabled.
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
    authorize(&app, kind, id, &identity.caller, &context).await?;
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
        Ok(Ok((stream, _))) => Ok(stream),
        // Pre-upgrade denials stay ordinary HTTP statuses for the client.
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

/// Resource ending the stream is not a statement about the account. When the account is
/// disabled, offboarding is stopping the resource underneath this connection (1011 /
/// 4404 / 4401 `unauthenticated`), and the browser must be told the fact that holds:
/// 4401 `account_disabled`. A normal end (1000) and an unreadable account stay as they are.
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
    let (mut client_sink, mut client_source) = socket.split();
    let (mut resource_sink, mut resource_source) = upstream.split();
    let mut checks = tokio::time::interval(kind.reauthorize_every());
    let mut last_authorized = tokio::time::Instant::now();
    let mut close = None;
    // The first check runs at once; its success is the audited connection open.
    let mut audited = false;
    loop {
        tokio::select! {
            _=checks.tick()=> {
                match binding.recheck(&app,kind,id).await {
                    Ok(target) => {
                        last_authorized = tokio::time::Instant::now();
                        if !audited {
                            audited = true;
                            if let Ok(mut event) = supervisor::ConnectionEvent::new(kind.audit(), &binding.identity.caller, binding.client, id.to_string()) {
                                event.resource_id = target.resource_id;
                                event.project_id = target.project_id;
                                event.actor_kind = supervisor::actor_kind(&app, &binding.identity.caller, target.role);
                                supervisor::audit(&app, event);
                            }
                        }
                    }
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
                        // Control frames are consumed here and never reach Resource.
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
                    // A tunnel transport ending without a close frame is not a deletion fact.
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

// A slow peer must not prevent the next permission/deletion check indefinitely.
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(1), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
    use super::{
        CLOSE_FORBIDDEN, CLOSE_GONE, CLOSE_UNAUTHENTICATED, CLOSE_UPSTREAM, Close, Kind,
        StatusCode, Uuid, log_upstream_failure,
    };
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    #[test]
    fn transient_reauthorization_failures_close_only_after_the_grace() {
        let terminal = Kind::Terminal;
        assert!(terminal.keep_after_failed_check(CLOSE_UPSTREAM, Duration::from_secs(5)));
        assert!(!terminal.keep_after_failed_check(CLOSE_UPSTREAM, Duration::from_secs(36)));
        for definitive in [CLOSE_UNAUTHENTICATED, CLOSE_FORBIDDEN, CLOSE_GONE] {
            assert!(!terminal.keep_after_failed_check(definitive, Duration::from_secs(3)));
        }
        // A tunnel checks every minute, so one missed check is still within the grace.
        assert!(Kind::Tunnel.keep_after_failed_check(CLOSE_UPSTREAM, Duration::from_mins(2)));
        assert!(!Kind::Tunnel.keep_after_failed_check(CLOSE_UPSTREAM, Duration::from_mins(3)));
    }

    #[test]
    fn disabled_account_closes_4401_with_its_own_reason() {
        let disabled =
            Close::from_error(&crate::error(StatusCode::UNAUTHORIZED, "account_disabled"));
        assert_eq!(
            disabled,
            Close {
                code: CLOSE_UNAUTHENTICATED,
                reason: "account_disabled"
            }
        );
        let expired = Close::from_error(&crate::Error::unauthenticated());
        assert_eq!(
            (expired.code, expired.reason),
            (CLOSE_UNAUTHENTICATED, "unauthenticated")
        );
        assert_eq!(
            Close::from_error(&crate::Error::forbidden()).reason,
            "forbidden"
        );
        assert_eq!(
            Close::from_error(&crate::unavailable()).code,
            CLOSE_UPSTREAM
        );
    }

    #[test]
    fn account_close_names_the_disable_only_while_the_account_is_disabled() {
        // A resource ending the stream is never itself a statement about the account:
        // only an account still listed as disabled replaces the upstream reason.
        for upstream in [CLOSE_UPSTREAM, CLOSE_GONE, CLOSE_UNAUTHENTICATED] {
            assert_ne!(
                Close::of(upstream),
                Close {
                    code: CLOSE_UNAUTHENTICATED,
                    reason: "account_disabled"
                },
                "{upstream} must keep its own reason unless the account is disabled"
            );
        }
    }

    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
        type Writer = Self;
        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    #[test]
    fn upstream_failure_log_carries_resource_problem_without_control_characters()
    -> Result<(), Box<dyn std::error::Error>> {
        let logs = Logs::default();
        let id = Uuid::now_v7();
        tracing::subscriber::with_default(
            tracing_subscriber::fmt()
                .json()
                .with_writer(logs.clone())
                .finish(),
            || {
                log_upstream_failure(
                    Kind::Terminal,
                    id,
                    "stream",
                    "status",
                    Some(StatusCode::SERVICE_UNAVAILABLE),
                    Some(
                        br#"{"diagnosticCode":"cluster_unavailable","detail":"Runtime returned unexpected\nterminal attach command"}"#,
                    ),
                );
                log_upstream_failure(Kind::Tunnel, id, "stream", "timeout", None, None);
            },
        );
        let text = String::from_utf8(
            logs.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )?;
        let lines = text
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(lines.len(), 2);
        let fields = &lines[0]["fields"];
        assert_eq!(fields["event"], "gateway.relay.upstream_failed");
        assert_eq!(fields["kind"], "terminal");
        assert_eq!(fields["endpoint_id"], id.to_string());
        assert_eq!(fields["step"], "stream");
        assert_eq!(fields["status"], 503);
        assert_eq!(fields["upstream_diagnostic_code"], "cluster_unavailable");
        assert_eq!(
            fields["upstream_detail"],
            "Runtime returned unexpectedterminal attach command"
        );
        let timeout = &lines[1]["fields"];
        assert_eq!(timeout["class"], "timeout");
        assert!(timeout.get("status").is_none());
        Ok(())
    }
}
