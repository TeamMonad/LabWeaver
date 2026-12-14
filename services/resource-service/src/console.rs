use crate::{
    Error,
    api::{ApiState, MutationJson, authorized_with_role},
    identity::{Access, Actor},
    network, timestamp,
};
use axum::{
    Extension, Json,
    extract::{
        Path, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use contracts::platform::EffectiveProjectRole;
use contracts::resource::{
    AuthorizedEndpoint, Console, ConsoleKind, CreateConsole, CreateTunnel, Resource, ResourceKind,
    ResourceStatus, Tunnel,
};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, StatusCode, header};
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{sync::Arc, time::Duration};
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        self,
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    },
};
use uuid::Uuid;
pub const TICKET_HEADER: &str = "x-labweaver-tunnel-ticket";
pub const TUNNEL_PORT: u16 = 22;
const TICKET_TTL_SECONDS: i32 = 30;
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_POLICY: u16 = 1008;
pub const CLOSE_UPSTREAM: u16 = 1011;
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
pub const CLOSE_FORBIDDEN: u16 = 4403;
pub const CLOSE_GONE: u16 = 4404;
const REAUTHORIZE_EVERY: Duration = Duration::from_mins(1);
const MAX_FRAME: usize = 1 << 20;
const UPSTREAM_CHUNK: usize = 32 * 1024;
/// Port forwarded into a container for the VNC console (Xvnc).
pub const CONTAINER_VNC_PORT: u16 = 5900;
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TicketActor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
}
impl TicketActor {
    #[must_use]
    pub fn of(actor: &Actor) -> Self {
        Self {
            issuer: actor.issuer.clone(),
            subject: actor.subject.clone(),
            client_id: actor.client_id.clone(),
        }
    }
}
#[must_use]
pub fn ticket_digest(ticket: &str) -> String {
    format!("{:x}", Sha256::digest(ticket.as_bytes()))
}
pub fn new_ticket() -> Result<(String, String), Error> {
    use rand::TryRngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Error::unavailable("Randomness unavailable"))?;
    let ticket = URL_SAFE_NO_PAD.encode(bytes);
    let digest = ticket_digest(&ticket);
    Ok((ticket, digest))
}
pub struct TicketRecord {
    pub actor: TicketActor,
    pub ticket_sha256: String,
    pub expires_at: OffsetDateTime,
    pub consumed_at: Option<OffsetDateTime>,
}
impl TicketRecord {
    pub fn admit(
        &self,
        presented: &str,
        actor: &TicketActor,
        now: OffsetDateTime,
    ) -> Result<(), Error> {
        if self.consumed_at.is_some()
            || now >= self.expires_at
            || ticket_digest(presented) != self.ticket_sha256
            || &self.actor != actor
        {
            return Err(unauthenticated());
        }
        Ok(())
    }
}
fn unauthenticated() -> Error {
    Error::new(
        StatusCode::UNAUTHORIZED,
        "unauthenticated",
        "Tunnel ticket is invalid, expired, already used or issued to another caller",
    )
}
/// Gate for consoles and tunnels: VMs and containers expose both, everything
/// else has no machine to attach to.
pub fn access_endpoint(kind: ResourceKind, status: ResourceStatus) -> Result<(), Error> {
    if matches!(status, ResourceStatus::Deleting | ResourceStatus::Deleted) {
        return Err(Error::not_found());
    }
    if !matches!(kind, ResourceKind::Vm | ResourceKind::Container) {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "execution_unsupported",
            "Consoles and tunnels are available only for VM and container resources",
        ));
    }
    Ok(())
}
/// Consoles additionally depend on the guest: containers have no serial port.
pub fn console_endpoint(
    kind: ResourceKind,
    status: ResourceStatus,
    requested: ConsoleKind,
) -> Result<(), Error> {
    access_endpoint(kind, status)?;
    if kind == ResourceKind::Container && requested == ConsoleKind::Serial {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "execution_unsupported",
            "Containers have no serial console; open the VNC console or connect over SSH",
        ));
    }
    Ok(())
}
async fn operated(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
) -> Result<(Resource, Option<EffectiveProjectRole>), Error> {
    let (resource, role) = authorized_with_role(s, a, id, Access::Operate, false).await?;
    access_endpoint(resource.kind, resource.status)?;
    if crate::pi::is_agent(&resource) {
        return Err(Error::forbidden());
    }
    Ok((resource, role))
}
pub fn authorized_endpoint(
    resource: &Resource,
    role: Option<EffectiveProjectRole>,
) -> Result<Json<AuthorizedEndpoint>, Error> {
    Ok(Json(AuthorizedEndpoint {
        resource_id: resource.resource_id,
        project_id: resource.project_id,
        role: role.ok_or_else(Error::forbidden)?,
    }))
}
fn require_console(resource: &Resource, kind: ConsoleKind) -> Result<(), Error> {
    if crate::vm_probe::protected(resource) {
        return Err(Error::forbidden());
    }
    console_endpoint(resource.kind, resource.status, kind)?;
    if resource.kind == ResourceKind::Container && resource.spec["desktop"] != true {
        return Err(Error::new(StatusCode::CONFLICT, "execution_unsupported",
            "This container was not created with a desktop"));
    }
    Ok(())
}

pub async fn create_console(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    MutationJson { typed, raw }: MutationJson<CreateConsole>,
) -> Result<Response, Error> {
    let (resource, _) = operated(&s, &a, id).await?;
    require_console(&resource, typed.kind)?;
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/consoles",
        &json!({"id":id}),
        &raw,
        resource.owner.owner_id,
    )?;
    let console_id = Uuid::now_v7();
    let kind = match typed.kind {
        ConsoleKind::Vnc => "vnc",
        ConsoleKind::Serial => "serial",
    };
    sqlx::query(
        "INSERT INTO resource.terminals(id,resource_id,project_id,kind) VALUES($1,$2,$3,$4)",
    )
    .bind(console_id)
    .bind(id)
    .bind(resource.project_id)
    .bind(kind)
    .execute(&s.store.pool)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(Console {
            console_id,
            connect_url: format!("/connect/consoles/{console_id}"),
        }),
    )
        .into_response())
}
pub async fn create_tunnel(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    MutationJson { typed, raw }: MutationJson<CreateTunnel>,
) -> Result<Response, Error> {
    if typed.port != TUNNEL_PORT {
        return Err(Error::invalid("Only port 22 can be tunnelled"));
    }
    let (resource, _) = operated(&s, &a, id).await?;
    s.identity.continuation_request(
        &a,
        "POST",
        "/api/v1/resources/{id}/tunnels",
        &json!({"id":id}),
        &raw,
        resource.owner.owner_id,
    )?;
    let tunnel_id = Uuid::now_v7();
    let (ticket, digest) = new_ticket()?;
    let expires_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO resource.tunnels(id,resource_id,port,actor,ticket_sha256,expires_at) VALUES($1,$2,$3,$4,$5,now()+make_interval(secs=>$6)) RETURNING expires_at",
    )
    .bind(tunnel_id)
    .bind(id)
    .bind(i32::from(typed.port))
    .bind(serde_json::to_value(TicketActor::of(&a))?)
    .bind(digest)
    .bind(TICKET_TTL_SECONDS)
    .fetch_one(&s.store.pool)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(Tunnel {
            tunnel_id,
            ticket,
            connect_url: format!("/connect/tunnels/{tunnel_id}"),
            expires_at: timestamp(expires_at)?,
        }),
    )
        .into_response())
}
async fn console_target(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
) -> Result<(Resource, ConsoleKind, Option<EffectiveProjectRole>), Error> {
    if a.caller.is_none() {
        return Err(Error::forbidden());
    }
    let row = sqlx::query(
        "SELECT resource_id,kind FROM resource.terminals WHERE id=$1 AND kind IN ('vnc','serial')",
    )
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(Error::not_found)?;
    let (resource, role) = operated(s, a, row.try_get("resource_id")?).await?;
    let kind = if row.try_get::<String, _>("kind")? == "vnc" {
        ConsoleKind::Vnc
    } else {
        ConsoleKind::Serial
    };
    require_console(&resource, kind)?;
    Ok((resource, kind, role))
}
pub async fn console_authorize(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<AuthorizedEndpoint>, Error> {
    let (resource, _, role) = console_target(&s, &a, id).await?;
    authorized_endpoint(&resource, role)
}
pub async fn console_stream(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let (resource, kind, _) = console_target(&s, &a, id).await?;
    let upstream = match resource.kind {
        ResourceKind::Container => {
            connect_pod_portforward(&s, &resource, CONTAINER_VNC_PORT).await?
        }
        _ => {
            let subresource = match kind {
                ConsoleKind::Vnc => "vnc",
                ConsoleKind::Serial => "console",
            };
            connect_vmi(&s, &resource, subresource).await?
        }
    };
    let mut response = relay(
        s,
        ws,
        upstream,
        Watch {
            headers,
            resource_id: resource.resource_id,
            endpoint: Endpoint::Console(id),
        },
    );
    response.headers_mut().insert(
        "x-labweaver-access-channel",
        header::HeaderValue::from_static(match kind {
            ConsoleKind::Vnc => "vnc",
            ConsoleKind::Serial => "serial",
        }),
    );
    Ok(response)
}
pub async fn tunnel_stream(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    if a.caller.is_none() {
        return Err(Error::forbidden());
    }
    let ticket = headers
        .get(TICKET_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(unauthenticated)?
        .to_owned();
    let resource_id: Uuid =
        sqlx::query_scalar("SELECT resource_id FROM resource.tunnels WHERE id=$1")
            .bind(id)
            .fetch_optional(&s.store.pool)
            .await?
            .ok_or_else(Error::not_found)?;
    let (resource, _) = operated(&s, &a, resource_id).await?;
    let port = consume(&s, id, &ticket, &TicketActor::of(&a)).await?;
    let upstream = match connect_machine(&s, &resource, port).await {
        Ok(upstream) => upstream,
        Err(error) if error.status == StatusCode::SERVICE_UNAVAILABLE => {
            return Ok(ws.on_upgrade(|socket| refuse_upstream(socket, TUNNEL_UPSTREAM_UNAVAILABLE)));
        }
        Err(error) => return Err(error),
    };
    let mut response = relay(
        s,
        ws,
        upstream,
        Watch {
            headers,
            resource_id,
            endpoint: Endpoint::Tunnel(id),
        },
    );
    // An unavailable destination also upgrades to send a close frame. Only
    // this successful port-forward represents a connection to the machine.
    response.headers_mut().insert(
        "x-labweaver-access-channel", header::HeaderValue::from_static("tunnel"),
    );
    Ok(response)
}
const TUNNEL_UPSTREAM_UNAVAILABLE: &str = "tunnel_upstream_unavailable";
async fn refuse_upstream(mut socket: WebSocket, reason: &'static str) {
    tracing::info!(
        event = "resource.console.closed",
        close_code = CLOSE_UPSTREAM,
        reason
    );
    send(
        &mut socket,
        Message::Close(Some(CloseFrame {
            code: CLOSE_UPSTREAM,
            reason: reason.into(),
        })),
    )
    .await;
}
async fn consume(s: &ApiState, id: Uuid, ticket: &str, actor: &TicketActor) -> Result<u16, Error> {
    let mut tx = s.store.pool.begin().await?;
    let row = sqlx::query(
        "SELECT port,actor,ticket_sha256,expires_at,consumed_at,now() AS db_now FROM resource.tunnels WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::not_found)?;
    TicketRecord {
        actor: serde_json::from_value(row.try_get("actor")?)?,
        ticket_sha256: row.try_get("ticket_sha256")?,
        expires_at: row.try_get("expires_at")?,
        consumed_at: row.try_get("consumed_at")?,
    }
    .admit(ticket, actor, row.try_get("db_now")?)?;
    sqlx::query("UPDATE resource.tunnels SET consumed_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    u16::try_from(row.try_get::<i32, _>("port")?).map_err(|_| Error::invalid("Invalid port"))
}
pub async fn tunnel_authorize(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<AuthorizedEndpoint>, Error> {
    if a.caller.is_none() {
        return Err(Error::forbidden());
    }
    let row = sqlx::query("SELECT resource_id,actor,consumed_at FROM resource.tunnels WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    if row
        .try_get::<Option<OffsetDateTime>, _>("consumed_at")?
        .is_none()
    {
        return Err(unauthenticated());
    }
    let actor: TicketActor = serde_json::from_value(row.try_get("actor")?)?;
    if actor != TicketActor::of(&a) {
        return Err(Error::forbidden());
    }
    let (resource, role) = operated(&s, &a, row.try_get("resource_id")?).await?;
    authorized_endpoint(&resource, role)
}
/// Byte stream into a container, as handed out by the port-forward subresource.
trait PodIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> PodIo for T {}
type PodStream = Box<dyn PodIo>;
/// The machine side of a console or tunnel. VMs speak WebSocket through the
/// KubeVirt subresource API; containers speak raw TCP through a Pod
/// port-forward.
enum Upstream {
    KubeVirt {
        sink: futures_util::stream::SplitSink<
            WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>,
            tungstenite::Message,
        >,
        source: futures_util::stream::SplitStream<
            WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>,
        >,
    },
    Pod {
        forwarder: Box<kube::api::Portforwarder>,
        reader: tokio::io::ReadHalf<PodStream>,
        writer: tokio::io::WriteHalf<PodStream>,
        buffer: Vec<u8>,
    },
}
impl Upstream {
    async fn kubevirt(stream: WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>) -> Self {
        let (sink, source) = stream.split();
        Self::KubeVirt { sink, source }
    }
    /// Sends one binary frame or byte chunk; false when the upstream is gone.
    async fn send(&mut self, bytes: Vec<u8>) -> bool {
        match self {
            Self::KubeVirt { sink, .. } => {
                send(sink, tungstenite::Message::Binary(bytes.into())).await
            }
            Self::Pod { writer, .. } => {
                tokio::time::timeout(Duration::from_secs(5), writer.write_all(&bytes))
                    .await
                    .is_ok_and(|result| result.is_ok())
            }
        }
    }
    /// Next payload from the upstream; `None` is a clean close.
    async fn next(&mut self) -> Option<Result<Vec<u8>, ()>> {
        match self {
            Self::KubeVirt { source, .. } => loop {
                match source.next().await {
                    Some(Ok(tungstenite::Message::Binary(bytes))) => {
                        return Some(Ok(bytes.to_vec()));
                    }
                    Some(Ok(
                        tungstenite::Message::Ping(_)
                        | tungstenite::Message::Pong(_)
                        | tungstenite::Message::Frame(_),
                    )) => {}
                    Some(Ok(tungstenite::Message::Text(_))) | Some(Err(_)) => {
                        return Some(Err(()));
                    }
                    Some(Ok(tungstenite::Message::Close(_))) | None => return None,
                }
            },
            Self::Pod {
                reader, buffer, ..
            } => match reader.read(&mut buffer[..]).await {
                Ok(0) => None,
                Ok(count) => Some(Ok(buffer[..count].to_vec())),
                Err(_) => Some(Err(())),
            },
        }
    }
    async fn close(&mut self) {
        match self {
            Self::KubeVirt { sink, .. } => {
                let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
            }
            Self::Pod {
                forwarder,
                writer,
                ..
            } => {
                let _ = tokio::time::timeout(Duration::from_secs(1), writer.shutdown()).await;
                forwarder.abort();
            }
        }
    }
}
/// Tunnel transport for both machine kinds.
async fn connect_machine(
    s: &ApiState,
    resource: &Resource,
    port: u16,
) -> Result<Upstream, Error> {
    match resource.kind {
        ResourceKind::Container => connect_pod_portforward(s, resource, port).await,
        _ => connect_vmi(s, resource, &format!("portforward/{port}/tcp")).await,
    }
}
// The API server may wrap the KubeVirt dial error in a JSON Status. Record a
// bounded class, never its raw body (which can include upstream addresses).
fn vmi_rejection(body: &[u8]) -> &'static str {
    let message = std::str::from_utf8(body).unwrap_or_default();
    if message.contains("no route to host") {
        "no_route_to_host"
    } else if message.contains("connection refused") {
        "connection_refused"
    } else if message.contains("i/o timeout") || message.contains("connection timed out") {
        "dial_timeout"
    } else {
        "upstream_rejected"
    }
}

#[test]
fn vmi_dial_errors_are_classified_without_relaying_the_response() {
    assert_eq!(vmi_rejection(br#"{"message":"dialing VM: connect: no route to host"}"#), "no_route_to_host");
    assert_eq!(vmi_rejection(b"dialing VM: connect: connection refused"), "connection_refused");
    assert_eq!(vmi_rejection(b"unexpected response"), "upstream_rejected");
}

async fn connect_vmi(
    s: &ApiState,
    resource: &Resource,
    subresource: &str,
) -> Result<Upstream, Error> {
    let namespace = network::namespace_name(s.worker.stage, resource.project_id);
    let name = format!("r-{}", resource.resource_id.simple());
    let key = generate_key();
    let request = http::Request::get(format!(
        "/apis/subresources.kubevirt.io/v1/namespaces/{namespace}/virtualmachineinstances/{name}/{subresource}"
    ))
    .header(header::CONNECTION, "Upgrade")
    .header(header::UPGRADE, "websocket")
    .header(header::SEC_WEBSOCKET_VERSION, "13")
    .header(header::SEC_WEBSOCKET_KEY, &key)
    .header(header::SEC_WEBSOCKET_PROTOCOL, "plain.kubevirt.io")
    .body(kube::client::Body::empty())
    .map_err(|_| Error::invalid("Invalid KubeVirt request"))?;
    let response =
        tokio::time::timeout(Duration::from_secs(10), s.worker.stream_kube.send(request))
            .await
            .map_err(|_| Error::unavailable("KubeVirt connection timed out"))?
            .map_err(|_| Error::unavailable("KubeVirt API unavailable"))?;
    match response.status() {
        StatusCode::SWITCHING_PROTOCOLS => {}
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::CONFLICT => {
            return Err(Error::conflict("VM is not running"));
        }
        status => {
            let body = axum::body::Body::new(response.into_body());
            let reason = match tokio::time::timeout(
                Duration::from_secs(1),
                axum::body::to_bytes(body, 8192),
            ).await {
                Ok(Ok(bytes)) => vmi_rejection(&bytes),
                _ => "upstream_rejected",
            };
            tracing::warn!(
                event = "resource.console.upstream_rejected",
                resource_id = %resource.resource_id, subresource, reason,
                status = status.as_u16()
            );
            return Err(Error::unavailable("KubeVirt refused the connection"));
        }
    }
    let accept = derive_accept_key(key.as_bytes());
    if response
        .headers()
        .get(header::SEC_WEBSOCKET_ACCEPT)
        .is_none_or(|v| v.as_bytes() != accept.as_bytes())
    {
        return Err(Error::unavailable("KubeVirt WebSocket handshake failed"));
    }
    let upgraded = hyper::upgrade::on(response)
        .await
        .map_err(|_| Error::unavailable("KubeVirt upgrade failed"))?;
    Ok(
        Upstream::kubevirt(
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, None).await,
        )
        .await,
    )
}
async fn pod_uid(api: &Api<Pod>, name: &str, controller_uid: &str) -> Result<String, Error> {
    let pod = api.get_opt(name).await
        .map_err(|_| Error::unavailable("Container identity lookup failed"))?
        .ok_or_else(|| Error::conflict("Container is not running"))?;
    checked_pod_uid(pod, name, controller_uid)
}

fn checked_pod_uid(pod: Pod, name: &str, controller_uid: &str) -> Result<String, Error> {
    if pod.metadata.deletion_timestamp.is_some()
        || !pod.metadata.owner_references.iter().flatten().any(|owner|
            owner.controller == Some(true) && owner.kind == "StatefulSet"
            && owner.api_version == "apps/v1" && owner.uid == controller_uid
            && Some(owner.name.as_str()) == name.strip_suffix("-0"))
    {
        return Err(Error::forbidden());
    }
    pod.metadata.uid.ok_or_else(Error::forbidden)
}

#[test]
fn portforward_rejects_recreated_or_unowned_controller() -> Result<(), Error> {
    let pod: Pod = serde_json::from_value(json!({"metadata":{"uid":"pod",
        "ownerReferences":[{"apiVersion":"apps/v1","kind":"StatefulSet","name":"r-id",
        "controller":true,"uid":"current"}]}}))?;
    assert!(checked_pod_uid(pod.clone(), "r-id-0", "stale").is_err());
    assert!(checked_pod_uid(pod.clone(), "other-0", "current").is_err());
    assert_eq!(checked_pod_uid(pod, "r-id-0", "current")?, "pod");
    Ok(())
}

/// Opens a Pod port-forward into a container. The port-forward subresource is
/// the only in-cluster path to a container port: exec cannot speak SSH or RFB.
async fn connect_pod_portforward(
    s: &ApiState,
    resource: &Resource,
    port: u16,
) -> Result<Upstream, Error> {
    let namespace = network::namespace_name(s.worker.stage, resource.project_id);
    let controller = format!("r-{}", resource.resource_id.simple());
    let target = resource.references.iter().find(|r| r.kind == "StatefulSet"
        && r.name == controller && r.namespace == namespace
        && r.resource_id == resource.resource_id && r.cluster_id == resource.cluster_id
        && !r.uid.is_empty()).ok_or_else(|| Error::conflict("Container is not running"))?;
    let name = format!("{controller}-0");
    let api: Api<Pod> = Api::namespaced(s.worker.stream_kube.clone(), &namespace);
    let uid = pod_uid(&api, &name, &target.uid).await?;
    let mut forwarder =
        tokio::time::timeout(Duration::from_secs(10), api.portforward(&name, &[port]))
            .await
            .map_err(|_| Error::unavailable("Container connection timed out"))?
            .map_err(|error| match &error {
                kube::Error::Api(response) if matches!(response.code, 400 | 404 | 409) => {
                    Error::conflict("Container is not running")
                }
                _ => {
                    tracing::warn!(
                        event = "resource.console.upstream_rejected",
                        %error
                    );
                    Error::unavailable("Container API refused the connection")
                }
            })?;
    // Port-forward is name-based. Check again before exposing any bytes.
    if pod_uid(&api, &name, &target.uid).await? != uid {
        forwarder.abort();
        return Err(Error::conflict("Container changed while connecting"));
    }
    let stream = forwarder
        .take_stream(port)
        .ok_or_else(|| Error::unavailable("Container port forward failed"))?;
    if let Some(error) = forwarder.take_error(port) {
        tokio::spawn(async move {
            if let Some(message) = error.await {
                tracing::warn!(
                    event = "resource.console.pod_forward_failed",
                    %message
                );
            }
        });
    }
    let (reader, writer) = tokio::io::split(Box::new(stream) as PodStream);
    Ok(Upstream::Pod {
        forwarder: Box::new(forwarder),
        reader,
        writer,
        buffer: vec![0; UPSTREAM_CHUNK],
    })
}
enum Endpoint {
    Console(Uuid),
    Tunnel(Uuid),
}
struct Watch {
    headers: HeaderMap,
    resource_id: Uuid,
    endpoint: Endpoint,
}
#[must_use]
pub fn close_code(status: StatusCode) -> u16 {
    match status {
        StatusCode::UNAUTHORIZED => CLOSE_UNAUTHENTICATED,
        StatusCode::FORBIDDEN => CLOSE_FORBIDDEN,
        StatusCode::NOT_FOUND | StatusCode::GONE => CLOSE_GONE,
        _ => CLOSE_UPSTREAM,
    }
}
async fn recheck(s: &ApiState, watch: &Watch, forwarded_valid: &mut bool) -> Result<(), u16> {
    let result = async {
        let present: bool = match watch.endpoint {
            Endpoint::Console(id) => {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.terminals WHERE id=$1)")
                    .bind(id)
            }
            Endpoint::Tunnel(id) => {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resource.tunnels WHERE id=$1)")
                    .bind(id)
            }
        }
        .fetch_one(&s.store.pool)
        .await?;
        if !present {
            return Err(Error::not_found());
        }
        if !*forwarded_valid {
            let resource = s.store.resource(watch.resource_id).await?;
            return access_endpoint(resource.kind, resource.status);
        }
        match s.identity.authenticate(&watch.headers).await {
            Ok(actor) => operated(s, &actor, watch.resource_id).await.map(drop),
            Err(error) if error.status == StatusCode::UNAUTHORIZED => {
                *forwarded_valid = false;
                let resource = s.store.resource(watch.resource_id).await?;
                access_endpoint(resource.kind, resource.status)
            }
            Err(error) => Err(error),
        }
    }
    .await;
    result.map_err(|error| close_code(error.status))
}
fn relay(s: Arc<ApiState>, ws: WebSocketUpgrade, upstream: Upstream, watch: Watch) -> Response {
    ws.max_message_size(MAX_FRAME)
        .max_frame_size(MAX_FRAME)
        .on_upgrade(move |socket| bridge(s, socket, upstream, watch))
}
async fn bridge(s: Arc<ApiState>, socket: WebSocket, mut upstream: Upstream, watch: Watch) {
    let (mut client_sink, mut client_source) = socket.split();
    let mut checks = tokio::time::interval(REAUTHORIZE_EVERY);
    let mut forwarded_valid = true;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(30));
    checks.tick().await;
    let code = loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if crate::classroom::heartbeat(&s.store.pool, watch.resource_id).await.is_err() {
                    break CLOSE_UPSTREAM;
                }
            }
            _ = checks.tick() => {
                if let Err(code) = recheck(&s, &watch, &mut forwarded_valid).await {
                    break code;
                }
            }
            message = client_source.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if !upstream.send(bytes.to_vec()).await {
                        break CLOSE_UPSTREAM;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Text(_))) => break CLOSE_POLICY,
                Some(Ok(Message::Close(_)) | Err(_)) | None => break CLOSE_NORMAL,
            },
            event = upstream.next() => match event {
                Some(Ok(bytes)) => {
                    if !send(&mut client_sink, Message::Binary(bytes.into())).await {
                        break CLOSE_NORMAL;
                    }
                }
                Some(Err(())) => break CLOSE_UPSTREAM,
                None => break CLOSE_NORMAL,
            },
        }
    };
    if code != CLOSE_NORMAL {
        tracing::info!(event = "resource.console.closed", close_code = code);
    }
    send(
        &mut client_sink,
        Message::Close(Some(CloseFrame {
            code,
            reason: match code {
                CLOSE_NORMAL => "closed",
                CLOSE_POLICY => "unsupported_message",
                CLOSE_UNAUTHENTICATED => "unauthenticated",
                CLOSE_FORBIDDEN => "forbidden",
                CLOSE_GONE => "gone",
                _ => "upstream_unavailable",
            }
            .into(),
        })),
    )
    .await;
    upstream.close().await;
}
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(5), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}
