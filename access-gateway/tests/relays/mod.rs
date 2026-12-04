//! Console and tunnel relays with real stage OIDC, database and gateway code; only the
//! owning Resource service is replaced, at its HTTPS/WS boundary, by a local stand-in
//! that verifies the forwarded service JWT and original caller token like Resource does.
use super::*;
use access_gateway::{config::Route, relay::TUNNEL_TICKET};
use axum::{
    Router,
    extract::{
        Path, State as Shared, WebSocketUpgrade,
        ws::{CloseFrame, Message as Upstream, WebSocket},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use rustls::{ServerConfig, pki_types::PrivateKeyDer};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fmt::Write as _,
    io::Cursor,
    net::SocketAddr,
    sync::{Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::{Message as Frame, client::IntoClientRequest};

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
async fn sleep_until(unix: i64) {
    tokio::time::sleep(Duration::from_secs(
        u64::try_from(unix - now()).unwrap_or(0),
    ))
    .await;
}

/// One verified request reaching the Resource boundary.
struct Call {
    stream: bool,
    endpoint: Uuid,
    subject: String,
    caller_token: String,
    ticket: Option<String>,
    at: i64,
}
/// How the stand-in Resource ends a stream after its first data frame.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum End {
    /// Keeps echoing.
    #[default]
    Open,
    /// A normal close frame (1000).
    Normal,
    /// An abnormal close frame (1011), as a killed runtime produces.
    Abnormal,
    /// The transport ends without a close frame.
    Drop,
}
#[derive(Default)]
struct Boundary {
    /// Scripted authorize statuses, consumed in order; 204 once exhausted.
    authorize: VecDeque<u16>,
    /// Unconsumed tunnel tickets this Resource issued.
    tickets: HashSet<String>,
    calls: Vec<Call>,
    received: Vec<Vec<u8>>,
    texts: usize,
    /// Resource ends the stream after the first data frame.
    end: End,
    /// Resource refuses the stream before upgrading with this status and problem body.
    stream_failure: Option<(u16, Value)>,
    /// Authorize answers `200 {"resourceId","projectId","role":"org_admin"}` instead of a bare 204.
    target: Option<(Uuid, Uuid)>,
}
struct Resource {
    callers: CallerTokenVerifier,
    services: ServiceTokenVerifier,
    boundary: Mutex<Boundary>,
}
impl Resource {
    fn with<R>(&self, f: impl FnOnce(&mut Boundary) -> R) -> R {
        f(&mut self.boundary.lock().unwrap_or_else(PoisonError::into_inner))
    }
    async fn record(&self, headers: &HeaderMap, endpoint: Uuid, stream: bool) -> bool {
        let Ok((_, caller)) = self
            .callers
            .authenticate_forwarded(&self.services, headers)
            .await
        else {
            return false;
        };
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let call = Call {
            stream,
            endpoint,
            subject: caller.claims.sub,
            caller_token: header("x-labweaver-caller-token").unwrap_or_default(),
            ticket: header(TUNNEL_TICKET),
            at: now(),
        };
        self.with(|b| b.calls.push(call));
        true
    }
}
async fn authorize(
    Shared(resource): Shared<Arc<Resource>>,
    Path((kind, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
) -> Response {
    if !matches!(kind.as_str(), "consoles" | "tunnels" | "terminals") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !resource.record(&headers, id, false).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let code = resource.with(|b| b.authorize.pop_front()).unwrap_or(204);
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match resource.with(|b| b.target) {
        Some((resource, project)) if status == StatusCode::NO_CONTENT => {
            axum::Json(json!({"resourceId": resource, "projectId": project, "role": "org_admin"}))
                .into_response()
        }
        _ => status.into_response(),
    }
}
async fn stream(
    Shared(resource): Shared<Arc<Resource>>,
    Path((kind, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !resource.record(&headers, id, true).await {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some((status, problem)) = resource.with(|b| b.stream_failure.clone()) {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return (status, axum::Json(problem)).into_response();
    }
    let ticket = headers.get(TUNNEL_TICKET).and_then(|v| v.to_str().ok());
    let admitted = match kind.as_str() {
        // sha256/consumed/actor checks are Resource's; here: issued and unconsumed.
        "tunnels" => ticket.is_some_and(|t| resource.with(|b| b.tickets.remove(t))),
        "consoles" | "terminals" => ticket.is_none(),
        _ => false,
    };
    if !admitted {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let end = resource.with(|b| b.end);
    ws.on_upgrade(move |socket| echo(resource, socket, end))
}
async fn echo(resource: Arc<Resource>, mut socket: WebSocket, end: End) {
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Upstream::Binary(bytes) => {
                resource.with(|b| b.received.push(bytes.to_vec()));
                if end == End::Open {
                    if socket.send(Upstream::Binary(bytes)).await.is_err() {
                        return;
                    }
                    continue;
                }
                let closing = match end {
                    End::Normal => Upstream::Close(Some(CloseFrame {
                        code: 1000,
                        reason: "".into(),
                    })),
                    End::Abnormal => Upstream::Close(Some(CloseFrame {
                        code: 1011,
                        reason: "runtime stopped".into(),
                    })),
                    _ => return,
                };
                let _ = socket.send(closing).await;
                return;
            }
            Upstream::Text(_) => resource.with(|b| b.texts += 1),
            Upstream::Close(_) => return,
            Upstream::Ping(_) | Upstream::Pong(_) => {}
        }
    }
}

pub(super) async fn serve_tls(listener: TcpListener, router: Router, config: Arc<ServerConfig>) {
    let acceptor = TlsAcceptor::from(config);
    while let Ok((stream, _)) = listener.accept().await {
        let acceptor = acceptor.clone();
        let router = router.clone();
        tokio::spawn(async move {
            let Ok(stream) = acceptor.accept(stream).await else {
                return;
            };
            let _ = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(
                    TokioIo::new(stream),
                    TowerToHyperService::new(router),
                )
                .await;
        });
    }
}
pub(super) fn tls_material() -> TestResult<(String, Arc<ServerConfig>)> {
    let mut authority = CertificateParams::new(Vec::<String>::new())?;
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    authority.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
    ];
    let ca = CertifiedIssuer::self_signed(authority, KeyPair::generate()?)?;
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()])?;
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate()?;
    let certificate = leaf.signed_by(&key, &ca)?;
    let certificates = rustls_pemfile::certs(&mut Cursor::new(certificate.pem().as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let private: PrivateKeyDer<'static> =
        rustls_pemfile::private_key(&mut Cursor::new(key.serialize_pem().as_bytes()))?
            .ok_or("private key missing")?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, private)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((ca.pem(), Arc::new(config)))
}

pub(super) struct Abort(pub(super) tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct Harness {
    app: Arc<State>,
    resource: Arc<Resource>,
    supervisor: super::platform::StandIn,
    gateway: SocketAddr,
    _servers: [Abort; 2],
}
async fn harness(pool: sqlx::PgPool) -> TestResult<Harness> {
    let (ca, tls) = tls_material()?;
    let (supervisor_ca, supervisor_tls) = tls_material()?;
    let (supervisor_listener, supervisor_base) = super::platform::listen().await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = url::Url::parse(&format!(
        "https://localhost:{}/",
        listener.local_addr()?.port()
    ))?;
    let trust = format!("{ca}\n{supervisor_ca}");
    let app = fixture_with(pool, trust.as_bytes(), |config| {
        let audience = config.route("/api/v1/resources")?.audience.clone();
        config.routes.push(Route {
            prefixes: vec![
                "/api/v1/consoles".into(),
                "/api/v1/tunnels".into(),
                // Same length as the stage route's terminal prefix; the last route wins ties.
                "/api/v1/terminals".into(),
            ],
            base_url: base,
            audience,
            enabled: true,
        });
        super::platform::point(config, &supervisor_base)
    })
    .await?;
    let supervisor = super::platform::serve(&app, supervisor_listener, supervisor_tls).await?;
    let services = ServiceTokenVerifier::discover(
        ServiceAuthConfig::new(
            &app.config.issuer,
            app.config.route("/api/v1/tunnels")?.audience.clone(),
            BTreeSet::from([app.config.service_client_id.clone()]),
            BTreeSet::from(["invoke".into()]),
            app.config.jwt_algorithms.clone(),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        app.http.clone(),
    )
    .await?;
    let resource = Arc::new(Resource {
        callers: app.callers.clone(),
        services,
        boundary: Mutex::default(),
    });
    let routes = Router::new()
        .route("/internal/v1/{kind}/{id}/authorize", post(authorize))
        .route("/internal/v1/{kind}/{id}/stream", get(stream))
        .with_state(resource.clone());
    let upstream = Abort(tokio::spawn(serve_tls(listener, routes, tls)));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let gateway = listener.local_addr()?;
    let routes = router(app.clone());
    let downstream = Abort(tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            routes.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    }));
    Ok(Harness {
        app,
        resource,
        supervisor,
        gateway,
        _servers: [upstream, downstream],
    })
}
impl Harness {
    fn origin(&self) -> String {
        self.app.config.portal_origin.origin().ascii_serialization()
    }
    async fn subject(&self, token: &str) -> TestResult<String> {
        Ok(self
            .app
            .callers
            .authenticate(&browser::bearer(token)?)
            .await?
            .claims
            .sub)
    }
    /// WS upgrade on the portal host; `Err(status)` when refused before upgrading.
    async fn upgrade(
        &self,
        path: &str,
        headers: &[(&'static str, String)],
    ) -> TestResult<Result<Client, u16>> {
        let mut request = format!("ws://{}{path}", self.gateway).into_client_request()?;
        let host = self
            .app
            .config
            .portal_origin
            .host_str()
            .ok_or("portal host missing")?;
        request.headers_mut().insert(header::HOST, host.parse()?);
        for (name, value) in headers {
            request.headers_mut().append(*name, value.parse()?);
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((socket, _)) => Ok(Ok(socket)),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Ok(Err(response.status().as_u16()))
            }
            Err(error) => Err(error.into()),
        }
    }
    fn ticket(&self) -> TestResult<String> {
        let ticket = store::random()?;
        self.resource.with(|b| b.tickets.insert(ticket.clone()));
        Ok(ticket)
    }
    /// A refused `/connect/*` upgrade as the browser sees it: the status and the whole
    /// problem body, read over one raw HTTP exchange. The WebSocket client is not usable
    /// here: it returns as soon as the response headers parse, so the problem JSON that
    /// names the reason (`account_disabled` vs `unauthenticated`) is left unread.
    async fn refusal(
        &self,
        path: &str,
        headers: &[(&'static str, String)],
    ) -> TestResult<(u16, Value)> {
        let host = self.app.config.portal_origin.authority();
        // `Upgrade` is what the extractor requires; `close` makes the peer end the
        // exchange, so a response without a length is still complete when it stops.
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade, close\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        );
        for (name, value) in headers {
            write!(request, "{name}: {value}\r\n")?;
        }
        request.push_str("\r\n");
        let mut stream = TcpStream::connect(self.gateway).await?;
        stream.write_all(request.as_bytes()).await?;
        let received = tokio::time::timeout(Duration::from_secs(15), async {
            let mut received = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let read = stream.read(&mut chunk).await?;
                if read == 0 {
                    return Ok::<_, std::io::Error>(received);
                }
                received.extend_from_slice(&chunk[..read]);
            }
        })
        .await
        .map_err(|_| "refused upgrade did not end")??;
        let at = received
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or("refusal has no headers")?;
        let (head, body) = received.split_at(at + 4);
        let head = String::from_utf8_lossy(head).into_owned();
        let status = head
            .split_whitespace()
            .nth(1)
            .ok_or("refusal has no status")?
            .parse::<u16>()?;
        Ok((status, serde_json::from_slice(body)?))
    }
    async fn tunnel(&self, id: Uuid, user: &str) -> TestResult<Client> {
        let headers = [
            ("authorization", format!("Bearer {user}")),
            (TUNNEL_TICKET, self.ticket()?),
        ];
        match self
            .upgrade(&format!("/connect/tunnels/{id}"), &headers)
            .await?
        {
            Ok(socket) => Ok(socket),
            Err(status) => Err(format!("tunnel upgrade refused with {status}").into()),
        }
    }
    async fn console_cookie(&self, id: Uuid, user: &str) -> TestResult<String> {
        self.handoff_cookie("consoles", "console", id, user).await
    }
    async fn handoff_cookie(
        &self,
        segment: &str,
        name: &str,
        id: Uuid,
        user: &str,
    ) -> TestResult<String> {
        let response = router(self.app.clone())
            .oneshot(
                request(
                    &self.app,
                    Method::POST,
                    &format!("/api/v1/{segment}/{id}/connect"),
                )
                .header(header::AUTHORIZATION, format!("Bearer {user}"))
                .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let set = response
            .headers()
            .get(header::SET_COOKIE)
            .ok_or("handoff cookie missing")?
            .to_str()?
            .to_owned();
        assert!(set.contains("Max-Age=30") && set.contains("HttpOnly"));
        let cookie = set.split(';').next().ok_or("empty cookie")?.to_owned();
        assert!(cookie.starts_with(&format!("__Host-labweaver_{name}_{}=", id.simple())));
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 4096).await?)?;
        assert_eq!(body["connectUrl"], format!("/connect/{segment}/{id}"));
        Ok(cookie)
    }
    async fn console(&self, id: Uuid, user: &str) -> TestResult<Client> {
        let headers = [
            ("cookie", self.console_cookie(id, user).await?),
            ("origin", self.origin()),
        ];
        match self
            .upgrade(&format!("/connect/consoles/{id}"), &headers)
            .await?
        {
            Ok(socket) => Ok(socket),
            Err(status) => Err(format!("console upgrade refused with {status}").into()),
        }
    }
    /// A handoff issued from a real browser session of `user` for `segment`
    /// (`consoles`/`terminals`): the one-use handoff cookie and the session secret behind
    /// it, so a case can end that session after the handoff exists (the first portal
    /// request of a disabled account revokes it). The handoff request itself needs a live
    /// account, so callers issue it before the disable.
    async fn session_handoff(
        &self,
        segment: &str,
        name: &str,
        id: Uuid,
        user: &str,
    ) -> TestResult<(String, String)> {
        let (portal_session, csrf) = session(&self.app, user.to_owned()).await?;
        let response = router(self.app.clone())
            .oneshot(
                request(
                    &self.app,
                    Method::POST,
                    &format!("/api/v1/{segment}/{id}/connect"),
                )
                .header(
                    header::COOKIE,
                    format!("{}={portal_session}", browser::SESSION_COOKIE),
                )
                .header("x-csrf-token", &csrf)
                .body(Body::empty())?,
            )
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the handoff itself needs a live account"
        );
        let set = response
            .headers()
            .get(header::SET_COOKIE)
            .ok_or("handoff cookie missing")?
            .to_str()?
            .to_owned();
        let handoff = set.split(';').next().ok_or("empty cookie")?.to_owned();
        assert!(handoff.starts_with(&format!("__Host-labweaver_{name}_{}=", id.simple())));
        Ok((handoff, portal_session))
    }
    /// Ends the browser session behind a handoff, as the first portal request of a
    /// disabled account does.
    async fn end_session(&self, secret: &str) -> TestResult {
        let loaded = store::load_session(&self.app.pool, &self.app.keys, secret, 300).await?;
        store::revoke(&self.app.pool, loaded.id).await?;
        Ok(())
    }
    /// Presents a handoff together with the browser session that issued it; the refused
    /// upgrade's status and problem, which names why it was refused.
    async fn session_upgrade(
        &self,
        segment: &str,
        id: Uuid,
        handoff: &str,
        session_secret: &str,
    ) -> TestResult<(u16, Value)> {
        self.refusal(
            &format!("/connect/{segment}/{id}"),
            &[
                (
                    "cookie",
                    format!("{handoff}; {}={session_secret}", browser::SESSION_COOKIE),
                ),
                ("origin", self.origin()),
            ],
        )
        .await
    }
    /// Sends one data frame and requires Resource and the client to see identical bytes.
    async fn round_trip(&self, socket: &mut Client, bytes: &[u8]) -> TestResult {
        socket.send(Frame::Binary(bytes.to_vec().into())).await?;
        let echoed = next_binary(socket).await?;
        assert!(echoed == bytes, "client bytes changed in transit");
        let received = self.resource.with(|b| b.received.last().cloned());
        assert!(
            received.as_deref() == Some(bytes),
            "Resource bytes changed in transit"
        );
        Ok(())
    }
}
fn payload() -> Vec<u8> {
    // Every byte value, near the 1 MiB relay frame limit.
    (0..=255u8).cycle().take(1_000_003).collect()
}
async fn next_binary(socket: &mut Client) -> TestResult<Vec<u8>> {
    loop {
        match tokio::time::timeout(Duration::from_secs(15), socket.next())
            .await?
            .ok_or("relay ended")??
        {
            Frame::Binary(bytes) => return Ok(bytes.to_vec()),
            Frame::Close(frame) => return Err(format!("relay closed: {frame:?}").into()),
            _ => {}
        }
    }
}
async fn next_close(socket: &mut Client) -> TestResult<(u16, String)> {
    while let Some(frame) = socket.next().await {
        if let Frame::Close(close) = frame? {
            return Ok(close.map_or((1005, String::new()), |c| {
                (u16::from(c.code), c.reason.to_string())
            }));
        }
    }
    Err("relay ended without a close frame".into())
}
async fn closed(socket: &mut Client) -> TestResult<u16> {
    Ok(closed_with_reason(socket).await?.0)
}
async fn closed_with_reason(socket: &mut Client) -> TestResult<(u16, String)> {
    tokio::time::timeout(Duration::from_secs(15), next_close(socket)).await?
}
fn control(value: &Value) -> Frame {
    Frame::Text(value.to_string().into())
}

#[tokio::test]
async fn console_connect_requires_portal_origin_and_one_use_cookie_and_relays_bytes_unchanged()
-> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let id = Uuid::now_v7();
        let cookie = h.console_cookie(id, &user).await?;
        let path = format!("/connect/consoles/{id}");
        for origin in [None, Some("https://attacker.invalid".to_owned())] {
            let mut headers = vec![("cookie", cookie.clone())];
            headers.extend(origin.map(|origin| ("origin", origin)));
            assert_eq!(h.upgrade(&path, &headers).await?.err(), Some(403));
        }
        let headers = [("cookie", cookie), ("origin", h.origin())];
        let mut socket = h
            .upgrade(&path, &headers)
            .await?
            .map_err(|s| s.to_string())?;
        h.round_trip(&mut socket, &[0, 255, 0x1b, b'\n']).await?;
        h.round_trip(&mut socket, &payload()).await?;
        // Consoles carry no text protocol.
        socket.send(control(&json!({"type": "resize"}))).await?;
        assert_eq!(closed(&mut socket).await?, 1008);
        assert_eq!(h.upgrade(&path, &headers).await?.err(), Some(401));
        let subject = h.subject(&user).await?;
        h.resource.with(|b| {
            assert_eq!(b.calls.iter().filter(|c| c.stream).count(), 1);
            assert!(
                b.calls
                    .iter()
                    .all(|c| c.endpoint == id && c.subject == subject && c.ticket.is_none())
            );
            assert_eq!(b.texts, 0);
        });
        Ok(())
    })
    .await
}

#[tokio::test]
async fn console_reauthorization_denial_closes_4403_and_upstream_end_stays_4404() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        // handoff, connect, then the bridge's first periodic check.
        h.resource.with(|b| b.authorize.extend([204, 204, 403]));
        let mut denied = h.console(Uuid::now_v7(), &user).await?;
        assert_eq!(closed(&mut denied).await?, 4403);
        h.resource.with(|b| b.end = End::Normal);
        let mut ended = h.console(Uuid::now_v7(), &user).await?;
        ended.send(Frame::Binary(vec![1, 2, 3].into())).await?;
        assert_eq!(closed(&mut ended).await?, 4404);
        Ok(())
    })
    .await
}

/// Captures the gateway's structured log lines (current-thread test runtime).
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

/// Resource refusing a terminal stream before the upgrade (here the runtime-attach
/// validation failure seen on dev) reaches the browser as 503 and is logged, not silent.
#[tokio::test]
async fn terminal_stream_refusal_is_503_and_logged_with_resource_problem() -> TestResult {
    let logs = Logs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(logs.clone())
            .finish(),
    );
    let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
    let caller = user.clone();
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let id = Uuid::now_v7();
        h.resource.with(|b| {
            b.stream_failure = Some((
                503,
                json!({"status": 503, "diagnosticCode": "cluster_unavailable",
                    "detail": "Runtime returned unexpected terminal attach command"}),
            ));
        });
        let headers = [
            (
                "cookie",
                h.handoff_cookie("terminals", "terminal", id, &caller)
                    .await?,
            ),
            ("origin", h.origin()),
        ];
        let refused = h
            .upgrade(&format!("/connect/terminals/{id}"), &headers)
            .await?;
        assert_eq!(refused.err(), Some(503));
        h.resource
            .with(|b| assert_eq!(b.calls.iter().filter(|c| c.stream).count(), 1));
        Ok(())
    })
    .await?;
    let logs = String::from_utf8(
        logs.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
    )?;
    let failure = logs
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["fields"]["event"] == "gateway.relay.upstream_failed")
        .ok_or("upstream failure was not logged")?;
    let fields = &failure["fields"];
    assert_eq!(fields["kind"], "terminal");
    assert_eq!(fields["step"], "stream");
    assert_eq!(fields["status"], 503);
    assert_eq!(fields["upstream_diagnostic_code"], "cluster_unavailable");
    assert_eq!(
        fields["upstream_detail"],
        "Runtime returned unexpected terminal attach command"
    );
    // Do not let assertion diagnostics print the token itself.
    let token_logged = logs.contains(&user);
    assert!(!token_logged, "credentials must never be logged");
    Ok(())
}

#[tokio::test]
async fn tunnel_requires_bearer_and_ticket_refuses_cookies_and_relays_bytes_unchanged() -> TestResult
{
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let (portal_session, _) = session(&h.app, user.clone()).await?;
        let cookie = format!("{}={portal_session}", browser::SESSION_COOKIE);
        let bearer = format!("Bearer {user}");
        let id = Uuid::now_v7();
        let path = format!("/connect/tunnels/{id}");
        let ticket = h.ticket()?;
        for headers in [
            vec![(TUNNEL_TICKET, ticket.clone())],
            vec![("cookie", cookie.clone()), (TUNNEL_TICKET, ticket.clone())],
            vec![
                ("cookie", cookie),
                ("authorization", bearer.clone()),
                (TUNNEL_TICKET, ticket.clone()),
            ],
            vec![("authorization", bearer.clone())],
        ] {
            assert_eq!(h.upgrade(&path, &headers).await?.err(), Some(401));
        }
        assert_eq!(h.resource.with(|b| b.calls.len()), 0);
        let headers = [("authorization", bearer), (TUNNEL_TICKET, ticket.clone())];
        let mut socket = h
            .upgrade(&path, &headers)
            .await?
            .map_err(|s| s.to_string())?;
        h.round_trip(&mut socket, b"SSH-2.0-OpenSSH_9.6\r\n")
            .await?;
        h.round_trip(&mut socket, &payload()).await?;
        // Resource consumed the one-use ticket.
        assert_eq!(h.upgrade(&path, &headers).await?.err(), Some(401));
        let subject = h.subject(&user).await?;
        h.resource.with(|b| {
            assert!(
                b.calls
                    .iter()
                    .all(|c| c.endpoint == id && c.subject == subject)
            );
            assert!(
                b.calls
                    .iter()
                    .filter(|c| c.stream)
                    .all(|c| c.ticket.as_deref() == Some(ticket.as_str()))
            );
            assert!(
                b.calls
                    .iter()
                    .filter(|c| !c.stream)
                    .all(|c| c.ticket.is_none())
            );
        });
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tunnel_reauthorization_denial_closes_4403() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        h.resource.with(|b| b.authorize.push_back(403));
        let mut socket = h.tunnel(Uuid::now_v7(), &user).await?;
        assert_eq!(closed(&mut socket).await?, 4403);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tunnel_control_frames_reject_other_subjects_4401_and_unknown_messages_1008() -> TestResult
{
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let other = secret("LABWEAVER_TEST_USER_B_TOKEN_FILE")?;
        for (message, code) in [
            (json!({"type": "token", "token": other}), 4401),
            (json!({"type": "token", "token": "not-a-jwt"}), 4401),
            (json!({"type": "resize", "cols": 80, "rows": 24}), 1008),
        ] {
            let mut socket = h.tunnel(Uuid::now_v7(), &user).await?;
            socket.send(control(&message)).await?;
            assert_eq!(closed(&mut socket).await?, code);
        }
        // Control frames are consumed by the gateway, never relayed.
        assert_eq!(h.resource.with(|b| b.texts), 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tunnel_upstream_normal_close_is_passed_through_as_1000() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        h.resource.with(|b| b.end = End::Normal);
        let mut socket = h.tunnel(Uuid::now_v7(), &user).await?;
        socket
            .send(Frame::Binary(b"exit\n".to_vec().into()))
            .await?;
        assert_eq!(closed(&mut socket).await?, 1000);
        Ok(())
    })
    .await
}

/// Real password grant for the same verification user as `USER_A`, as the runner does.
async fn mint_user_a(app: &State) -> TestResult<String> {
    let auth = test_support::verification_auth(&app.config.issuer)?;
    let discovery: Value = app
        .http
        .get(format!(
            "{}/.well-known/openid-configuration",
            app.config.issuer
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let endpoint = discovery["token_endpoint"]
        .as_str()
        .filter(|e| e.starts_with(&format!("{}/", app.config.issuer)))
        .ok_or("token endpoint escaped its realm")?;
    test_support::password_grant(&app.http, endpoint, &auth, &auth["users"][0]).await
}

/// Runs for the remaining lifetime of the `USER_A` token plus one reauthorization period.
#[tokio::test]
async fn tunnel_token_frame_keeps_the_relay_past_the_original_token_expiry() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let original = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let caller = h
            .app
            .callers
            .authenticate(&browser::bearer(&original)?)
            .await?;
        let expires = caller.claims.exp;
        let issued = caller
            .claims
            .claims
            .get("iat")
            .and_then(Value::as_i64)
            .ok_or("iat missing")?;
        if expires - issued <= 75 || now() >= expires - 20 {
            return Err("USER_A token must outlive one reauthorization period".into());
        }
        let (renewed_id, stale_id) = (Uuid::now_v7(), Uuid::now_v7());
        let mut renewed = h.tunnel(renewed_id, &original).await?;
        let mut stale = h.tunnel(stale_id, &original).await?;
        h.round_trip(&mut renewed, b"before").await?;
        h.round_trip(&mut stale, b"before").await?;
        sleep_until(expires - 10).await;
        let fresh = mint_user_a(&h.app).await?;
        let current = h
            .app
            .callers
            .authenticate(&browser::bearer(&fresh)?)
            .await?;
        assert_eq!(current.claims.sub, caller.claims.sub);
        assert!(current.claims.exp > expires + 70);
        renewed
            .send(control(&json!({"type": "token", "token": fresh})))
            .await?;
        // Ticks are 60 s apart, so each relay is rechecked at least once after `expires`.
        sleep_until(expires + 66).await;
        assert_eq!(closed(&mut stale).await?, 4401);
        h.round_trip(&mut renewed, b"after").await?;
        h.resource.with(|b| {
            assert!(b.calls.iter().any(|c| !c.stream
                && c.endpoint == renewed_id
                && c.at >= expires
                && c.caller_token == fresh));
        });
        Ok(())
    })
    .await
}

/// Opening a terminal posts exactly one connection audit event to Supervisor, in the
/// background, with the verified actor, the TCP client address and Resource's target.
#[tokio::test]
async fn terminal_open_posts_one_connection_audit_event() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = mint_user_a(&h.app).await?;
        let subject = h.subject(&user).await?;
        let (id, resource, project) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        h.resource.with(|b| b.target = Some((resource, project)));
        let headers = [
            (
                "cookie",
                h.handoff_cookie("terminals", "terminal", id, &user).await?,
            ),
            ("origin", h.origin()),
        ];
        let mut socket = h
            .upgrade(&format!("/connect/terminals/{id}"), &headers)
            .await?
            .map_err(|status| format!("terminal upgrade refused with {status}"))?;
        h.round_trip(&mut socket, b"echo audited\n").await?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while h.supervisor.supervisor.events().is_empty() {
            if std::time::Instant::now() >= deadline {
                return Err("no connection audit event within 10 s".into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Later reauthorizations (every 3 s for terminals) are not new connections.
        tokio::time::sleep(Duration::from_secs(4)).await;
        h.round_trip(&mut socket, b"still open\n").await?;
        let events = h.supervisor.supervisor.events();
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        assert_eq!(event["kind"], "terminal_connect");
        assert_eq!(event["object"], id.to_string());
        assert_eq!(event["resourceId"], resource.to_string());
        assert_eq!(event["projectId"], project.to_string());
        // The authorize answer's effective role becomes the audited authority.
        assert_eq!(event["actorKind"], "org_admin");
        assert_eq!(event["actorIssuer"], h.app.config.issuer);
        assert_eq!(event["actorSubject"], subject);
        assert_eq!(event["clientIp"], "127.0.0.1");
        let event_id: Uuid = event["eventId"].as_str().ok_or("eventId")?.parse()?;
        assert_eq!(event_id.get_version_num(), 7);
        let at = event["at"].as_str().ok_or("at")?;
        assert!(at.len() == 24 && at.ends_with('Z'), "{at}");
        let keys: Vec<_> = event
            .as_object()
            .ok_or("event object")?
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys.iter().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "eventId",
                "at",
                "kind",
                "actorIssuer",
                "actorSubject",
                "actorClientId",
                "actorKind",
                "clientIp",
                "projectId",
                "resourceId",
                "object",
                "detail",
            ])
        );
        Ok(())
    })
    .await
}

/// Disabling an account closes its open terminal at the next reauthorization (every
/// 3 s) with 4401 `account_disabled`, without the transient-failure grace, and a new
/// tunnel of the same account is refused 401 before upgrading. The browser session is
/// revoked first (as a concurrent portal request of the same session would), so the
/// recheck no longer has a credential: the disable, not the missing session, is the
/// reason the stream closes.
#[tokio::test]
async fn disable_closes_open_streams_4401_and_refuses_new_ones() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = mint_user_a(&h.app).await?;
        let caller = h.app.callers.authenticate(&browser::bearer(&user)?).await?;
        super::platform::set_account(&h.app.pool, &caller.issuer, &caller.claims.sub, false)
            .await?;
        let id = Uuid::now_v7();
        let headers = [
            (
                "cookie",
                h.handoff_cookie("terminals", "terminal", id, &user).await?,
            ),
            ("origin", h.origin()),
        ];
        let mut socket = h
            .upgrade(&format!("/connect/terminals/{id}"), &headers)
            .await?
            .map_err(|status| format!("terminal upgrade refused with {status}"))?;
        h.round_trip(&mut socket, b"before disable\n").await?;

        super::platform::set_account(&h.app.pool, &caller.issuer, &caller.claims.sub, true).await?;
        let disabled_at = std::time::Instant::now();
        // Every browser session of this subject ends at once, as the first portal
        // request of this account does.
        sqlx::query(
            "UPDATE access.browser_sessions SET revoked_at=now() WHERE issuer=$1 AND subject_id=$2",
        )
        .bind(&caller.issuer)
        .bind(&caller.claims.sub)
        .execute(&h.app.pool)
        .await?;
        assert_eq!(
            closed_with_reason(&mut socket).await?,
            (4401, "account_disabled".to_owned())
        );
        assert!(
            disabled_at.elapsed() < Duration::from_secs(8),
            "closed after {:?}, not at the next 3 s check",
            disabled_at.elapsed()
        );
        let refused = h
            .upgrade(
                &format!("/connect/tunnels/{}", Uuid::now_v7()),
                &[
                    ("authorization", format!("Bearer {user}")),
                    (TUNNEL_TICKET, h.ticket()?),
                ],
            )
            .await?;
        assert_eq!(refused.err(), Some(401));
        Ok(())
    })
    .await
}

/// A handoff whose browser session already ended still names the account: 401
/// `account_disabled` while the account is disabled, plain 401 `unauthenticated` once it
/// is active again. Each handoff is issued while the account is live and its session ends
/// afterwards, so the refusal answers about the ended session behind the handoff rather
/// than about a disable seen by the handoff request itself.
#[tokio::test]
async fn handoff_of_an_ended_session_answers_account_disabled_only_while_disabled() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = mint_user_a(&h.app).await?;
        let caller = h.app.callers.authenticate(&browser::bearer(&user)?).await?;
        let account = |disabled: bool| {
            let (pool, issuer, subject) = (&h.app.pool, &caller.issuer, &caller.claims.sub);
            async move { super::platform::set_account(pool, issuer, subject, disabled).await }
        };
        // An active account whose session ended is only unauthenticated.
        account(false).await?;
        let ended = Uuid::now_v7();
        let (handoff, session_secret) = h
            .session_handoff("consoles", "console", ended, &user)
            .await?;
        h.end_session(&session_secret).await?;
        let (status, problem) = h
            .session_upgrade("consoles", ended, &handoff, &session_secret)
            .await?;
        assert_eq!(status, 401, "{problem}");
        assert_eq!(problem["diagnosticCode"], "unauthenticated", "{problem}");

        // The same ended session, once the account is disabled, names the disable. The
        // handoff is still issued while the account is live: the handoff request itself
        // is refused for a disabled account, so issuing it after the disable would test
        // that refusal instead of the one this case names.
        let disabled = Uuid::now_v7();
        let (handoff, session_secret) = h
            .session_handoff("consoles", "console", disabled, &user)
            .await?;
        h.end_session(&session_secret).await?;
        account(true).await?;
        let (status, problem) = h
            .session_upgrade("consoles", disabled, &handoff, &session_secret)
            .await?;
        assert_eq!(status, 401, "{problem}");
        assert_eq!(problem["diagnosticCode"], "account_disabled", "{problem}");
        // The ticket's own verified subject answered; Resource never opened a stream for
        // the refused handoffs.
        h.resource
            .with(|b| assert_eq!(b.calls.iter().filter(|c| c.stream).count(), 0));

        // Enabling the account ends that answer: the same ended session is only
        // unauthenticated again.
        account(false).await?;
        let enabled = Uuid::now_v7();
        let (handoff, session_secret) = h
            .session_handoff("consoles", "console", enabled, &user)
            .await?;
        h.end_session(&session_secret).await?;
        let (status, problem) = h
            .session_upgrade("consoles", enabled, &handoff, &session_secret)
            .await?;
        assert_eq!(status, 401, "{problem}");
        assert_eq!(problem["diagnosticCode"], "unauthenticated", "{problem}");

        // A live session of the same account, holding a handoff issued before the
        // disable, is refused the same way: the disable is named, not a missing
        // credential. (A disabled account can never open a stream: the handoff and the
        // upgrade both refuse it, and the closing of an already-open stream is what
        // `disable_closes_open_streams_4401_and_refuses_new_ones` covers.)
        let live = Uuid::now_v7();
        let (handoff, live_session) = h
            .session_handoff("consoles", "console", live, &user)
            .await?;
        account(true).await?;
        let (status, problem) = h
            .session_upgrade("consoles", live, &handoff, &live_session)
            .await?;
        assert_eq!(status, 401, "{problem}");
        assert_eq!(problem["diagnosticCode"], "account_disabled", "{problem}");
        h.resource
            .with(|b| assert_eq!(b.calls.iter().filter(|c| c.stream).count(), 0));
        Ok(())
    })
    .await
}

/// Offboarding stops the resource under an open console, so Resource ends the stream
/// (here a protocol failure and a normal close frame) before the next 60 s recheck. A
/// disabled account is still told 4401 `account_disabled`, never 1011 or 4404; a
/// tunnel's normal end stays 1000, and a healthy account keeps the upstream reason.
/// Every console opens while the account is live and is disabled only once its stream is
/// established, so what the close answers is the upstream teardown under a disabled
/// account and not a disable seen by the handoff request itself.
#[tokio::test]
#[allow(
    clippy::large_futures,
    reason = "four streams and two account states in one real relay case"
)]
async fn upstream_teardown_under_a_disabled_account_closes_4401_account_disabled() -> TestResult {
    postgres::run(|pool| async move {
        let h = harness(pool).await?;
        let user = mint_user_a(&h.app).await?;
        let caller = h.app.callers.authenticate(&browser::bearer(&user)?).await?;
        let account = |disabled: bool| {
            let (pool, issuer, subject) = (&h.app.pool, &caller.issuer, &caller.claims.sub);
            async move { super::platform::set_account(pool, issuer, subject, disabled).await }
        };
        account(false).await?;
        let open = async |h: &Harness, id: Uuid| -> TestResult<Client> {
            let headers = [
                (
                    "cookie",
                    h.handoff_cookie("consoles", "console", id, &user).await?,
                ),
                ("origin", h.origin()),
            ];
            Ok(h.upgrade(&format!("/connect/consoles/{id}"), &headers)
                .await?
                .map_err(|status| format!("console upgrade refused with {status}"))?)
        };
        // Resource closes the console with a normal frame while the account is disabled.
        h.resource.with(|b| b.end = End::Normal);
        let mut ended = open(&h, Uuid::now_v7()).await?;
        account(true).await?;
        ended.send(Frame::Binary(vec![1, 2, 3].into())).await?;
        assert_eq!(
            closed_with_reason(&mut ended).await?,
            (4401, "account_disabled".to_owned())
        );
        // Resource kills the runtime: an abnormal close frame and a dropped transport,
        // the two upstream failures seen on dev.
        account(false).await?;
        h.resource.with(|b| b.end = End::Abnormal);
        let mut killed = open(&h, Uuid::now_v7()).await?;
        account(true).await?;
        killed.send(Frame::Binary(vec![10, 11, 12].into())).await?;
        assert_eq!(
            closed_with_reason(&mut killed).await?,
            (4401, "account_disabled".to_owned())
        );
        account(false).await?;
        h.resource.with(|b| b.end = End::Drop);
        let mut dropped = open(&h, Uuid::now_v7()).await?;
        account(true).await?;
        dropped.send(Frame::Binary(vec![4, 5, 6].into())).await?;
        assert_eq!(
            closed_with_reason(&mut dropped).await?,
            (4401, "account_disabled".to_owned())
        );
        // An enabled account keeps the upstream reason. Resource stating the console is
        // gone (a normal 1000 frame) is 4404 `gone`, never rewritten to a disable. Set
        // it explicitly: the previous block left Resource dropping the transport, and a
        // dropped transport is not a deletion fact, so it stays the transient 1011.
        account(false).await?;
        h.resource.with(|b| b.end = End::Normal);
        let mut healthy = open(&h, Uuid::now_v7()).await?;
        healthy.send(Frame::Binary(vec![7, 8, 9].into())).await?;
        assert_eq!(closed(&mut healthy).await?, 4404);
        // The two upstream failures an enabled account must not have rewritten either.
        for (end, expected) in [(End::Abnormal, 1011), (End::Drop, 1011)] {
            h.resource.with(|b| b.end = end);
            let mut healthy = open(&h, Uuid::now_v7()).await?;
            healthy.send(Frame::Binary(vec![7, 8, 9].into())).await?;
            assert_eq!(closed(&mut healthy).await?, expected);
        }
        // A tunnel's normal end is a finished SSH stream (1000), not a deletion fact.
        // The account must be enabled: tunnel::connect refuses a disabled account
        // before upgrading, so there is no disabled tunnel to end.
        h.resource.with(|b| b.end = End::Normal);
        account(false).await?;
        let mut tunnel = h.tunnel(Uuid::now_v7(), &user).await?;
        tunnel
            .send(Frame::Binary(b"exit\n".to_vec().into()))
            .await?;
        assert_eq!(closed(&mut tunnel).await?, 1000);
        Ok(())
    })
    .await
}
