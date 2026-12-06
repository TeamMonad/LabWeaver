//! VM VNC/serial consoles and SSH tunnels bridged to `KubeVirt` VMI subresources.
//!
//! Consoles reuse `resource.terminals` (kind `vnc`/`serial`, no tmux session). Tunnels
//! carry a one-use, 30 second ticket bound to the issuing actor; only its SHA256 is stored.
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
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{sync::Arc, time::Duration};
use time::OffsetDateTime;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        self,
        handshake::{client::generate_key, derive_accept_key},
        protocol::Role,
    },
};
use uuid::Uuid;

/// One-use tunnel credential forwarded by the Gateway only on the stream request.
pub const TICKET_HEADER: &str = "x-labweaver-tunnel-ticket";
/// V0 tunnels reach the guest SSH daemon only.
pub const TUNNEL_PORT: u16 = 22;
const TICKET_TTL_SECONDS: i32 = 30;
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_POLICY: u16 = 1008;
pub const CLOSE_UPSTREAM: u16 = 1011;
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
pub const CLOSE_FORBIDDEN: u16 = 4403;
pub const CLOSE_GONE: u16 = 4404;
const REAUTHORIZE_EVERY: Duration = Duration::from_mins(1);
/// VNC framebuffer updates and SSH bursts; matches the Gateway relay limit.
const MAX_FRAME: usize = 1 << 20;

type Upstream = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// Caller a tunnel ticket is issued to; consume and reauthorize require the same triple.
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

/// base64url of 32 OS-random bytes and its SHA256 (the only stored form).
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

/// A tunnel row as locked by the consuming transaction.
pub struct TicketRecord {
    pub actor: TicketActor,
    pub ticket_sha256: String,
    pub expires_at: OffsetDateTime,
    pub consumed_at: Option<OffsetDateTime>,
}
impl TicketRecord {
    /// Unused, unexpired and presented by the issuing actor; every failure is 401.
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

/// Consoles and tunnels exist only for live VMs.
pub fn vm_endpoint(kind: ResourceKind, status: ResourceStatus) -> Result<(), Error> {
    if matches!(status, ResourceStatus::Deleting | ResourceStatus::Deleted) {
        return Err(Error::not_found());
    }
    if kind != ResourceKind::Vm {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "execution_unsupported",
            "Consoles and tunnels are available only for VM resources",
        ));
    }
    Ok(())
}
/// The VM a console or tunnel operates and the caller's effective role.
async fn operated(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
) -> Result<(Resource, Option<EffectiveProjectRole>), Error> {
    // Consoles and tunnels operate the guest: never viewers.
    let (resource, role) = authorized_with_role(s, a, id, Access::Operate, false).await?;
    vm_endpoint(resource.kind, resource.status)?;
    Ok((resource, role))
}
/// `authorize` answer: the endpoint's owner and the caller's effective role, for
/// the Gateway's connection audit. Only verified callers (never continuations) get one.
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

/// `POST /api/v1/resources/{id}/consoles`.
pub async fn create_console(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    MutationJson { typed, raw }: MutationJson<CreateConsole>,
) -> Result<Response, Error> {
    let (resource, _) = operated(&s, &a, id).await?;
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

/// `POST /api/v1/resources/{id}/tunnels`: the ticket appears only in this response.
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
    Ok((resource, kind, role))
}

/// `POST /internal/v1/consoles/{id}/authorize`: 200 with the owner while the caller may still operate the VM.
pub async fn console_authorize(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<AuthorizedEndpoint>, Error> {
    let (resource, _, role) = console_target(&s, &a, id).await?;
    authorized_endpoint(&resource, role)
}

/// `GET /internal/v1/consoles/{id}/stream`: VMI `vnc` or `console`, raw binary frames.
pub async fn console_stream(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let (resource, kind, _) = console_target(&s, &a, id).await?;
    let subresource = match kind {
        ConsoleKind::Vnc => "vnc",
        ConsoleKind::Serial => "console",
    };
    let upstream = connect_vmi(&s, &resource, subresource).await?;
    Ok(relay(
        s,
        ws,
        upstream,
        Watch {
            headers,
            resource_id: resource.resource_id,
            endpoint: Endpoint::Console(id),
        },
    ))
}

/// `GET /internal/v1/tunnels/{id}/stream`: consumes the ticket, then VMI `portforward/<port>/tcp`.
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
    let upstream = match connect_vmi(&s, &resource, &format!("portforward/{port}/tcp")).await {
        Ok(upstream) => upstream,
        // Authorized, but KubeVirt could not reach the VM (virt-api dials the Pod
        // IP). A pre-upgrade HTTP status is invisible to WebSocket clients (they
        // only see 1006), so upgrade and close with the transient-upstream code.
        Err(error) if error.status == StatusCode::SERVICE_UNAVAILABLE => {
            return Ok(ws.on_upgrade(|socket| refuse_upstream(socket, TUNNEL_UPSTREAM_UNAVAILABLE)));
        }
        Err(error) => return Err(error),
    };
    Ok(relay(
        s,
        ws,
        upstream,
        Watch {
            headers,
            resource_id,
            endpoint: Endpoint::Tunnel(id),
        },
    ))
}

/// Close reason when `KubeVirt` cannot reach the VM's tunnel port.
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

/// Atomic one-use consume: the row lock serialises concurrent presentations.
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

/// `POST /internal/v1/tunnels/{id}/authorize`: an opened tunnel, same actor, still an operator.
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

/// WebSocket to a VMI subresource (`plain.kubevirt.io`: raw bytes in binary frames).
/// `Client::connect` insists on the `*.channel.k8s.io` subprotocols, so the upgrade is
/// performed on the authenticated kube client directly: the stream client, whose reads
/// never time out, because an idle VNC/serial console or SSH tunnel carries no frames.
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
        // No running VMI (stopped, starting or migrating away).
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::CONFLICT => {
            return Err(Error::conflict("VM is not running"));
        }
        status => {
            tracing::warn!(
                event = "resource.console.upstream_rejected",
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
    Ok(WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, None).await)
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
/// Periodic reauthorization of an open stream. The caller credentials forwarded at
/// open re-prove membership while valid; once that access token expires (checked
/// once, then no longer presented), the Gateway's 60 s `/authorize` calls (made with
/// the caller's fresh token) carry the permission check and this side still closes
/// 4404 when the endpoint or VM is gone.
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
            return vm_endpoint(resource.kind, resource.status);
        }
        match s.identity.authenticate(&watch.headers).await {
            Ok(actor) => operated(s, &actor, watch.resource_id).await.map(drop),
            Err(error) if error.status == StatusCode::UNAUTHORIZED => {
                *forwarded_valid = false;
                let resource = s.store.resource(watch.resource_id).await?;
                vm_endpoint(resource.kind, resource.status)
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

async fn bridge(s: Arc<ApiState>, socket: WebSocket, upstream: Upstream, watch: Watch) {
    let (mut client_sink, mut client_source) = socket.split();
    let (mut vm_sink, mut vm_source) = upstream.split();
    let mut checks = tokio::time::interval(REAUTHORIZE_EVERY);
    let mut forwarded_valid = true;
    // The first tick is immediate; the stream was authorized when it opened.
    checks.tick().await;
    let code = loop {
        tokio::select! {
            _ = checks.tick() => {
                if let Err(code) = recheck(&s, &watch, &mut forwarded_valid).await {
                    break code;
                }
            }
            message = client_source.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if !send(&mut vm_sink, tungstenite::Message::Binary(bytes)).await {
                        break CLOSE_UPSTREAM;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Text(_))) => break CLOSE_POLICY,
                Some(Ok(Message::Close(_)) | Err(_)) | None => break CLOSE_NORMAL,
            },
            message = vm_source.next() => match message {
                Some(Ok(tungstenite::Message::Binary(bytes))) => {
                    if !send(&mut client_sink, Message::Binary(bytes)).await {
                        break CLOSE_NORMAL;
                    }
                }
                Some(Ok(
                    tungstenite::Message::Ping(_)
                    | tungstenite::Message::Pong(_)
                    | tungstenite::Message::Frame(_),
                )) => {}
                Some(Ok(tungstenite::Message::Close(_))) | None => break CLOSE_NORMAL,
                Some(Ok(tungstenite::Message::Text(_)) | Err(_)) => break CLOSE_UPSTREAM,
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
    let _ = tokio::time::timeout(Duration::from_secs(1), vm_sink.close()).await;
}

// A stalled peer must not block the next reauthorization indefinitely.
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(5), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::platform::EffectiveProjectRole;

    fn actor(subject: &str, client: &str) -> TicketActor {
        TicketActor {
            issuer: "https://keycloak.example/realms/lw-dev".into(),
            subject: subject.into(),
            client_id: client.into(),
        }
    }
    fn issued(now: OffsetDateTime) -> Result<(String, TicketRecord), Error> {
        let (ticket, digest) = new_ticket()?;
        Ok((
            ticket,
            TicketRecord {
                actor: actor("alice", "lw-cli"),
                ticket_sha256: digest,
                expires_at: now + time::Duration::seconds(i64::from(TICKET_TTL_SECONDS)),
                consumed_at: None,
            },
        ))
    }
    fn denied(result: Result<(), Error>) -> Option<StatusCode> {
        result.err().map(|error| error.status)
    }

    #[test]
    fn ticket_is_32_random_bytes_and_only_its_digest_is_kept() -> Result<(), Error> {
        let (a, digest) = new_ticket()?;
        let (b, _) = new_ticket()?;
        let raw = URL_SAFE_NO_PAD
            .decode(&a)
            .map_err(|_| Error::invalid("ticket is not base64url"))?;
        assert_eq!(raw.len(), 32);
        assert_ne!(a, b);
        assert_eq!(digest, ticket_digest(&a));
        assert_eq!(digest.len(), 64);
        assert!(!digest.contains(&a));
        Ok(())
    }

    #[test]
    fn ticket_is_one_use() -> Result<(), Error> {
        let now = OffsetDateTime::now_utc();
        let (ticket, mut record) = issued(now)?;
        let alice = actor("alice", "lw-cli");
        record.admit(&ticket, &alice, now)?;
        record.consumed_at = Some(now);
        assert_eq!(
            denied(record.admit(&ticket, &alice, now)),
            Some(StatusCode::UNAUTHORIZED)
        );
        Ok(())
    }

    #[test]
    fn ticket_expires_after_thirty_seconds() -> Result<(), Error> {
        let now = OffsetDateTime::now_utc();
        let (ticket, record) = issued(now)?;
        let alice = actor("alice", "lw-cli");
        record.admit(&ticket, &alice, now + time::Duration::seconds(29))?;
        for late in [30, 31, 3600] {
            assert_eq!(
                denied(record.admit(&ticket, &alice, now + time::Duration::seconds(late))),
                Some(StatusCode::UNAUTHORIZED)
            );
        }
        Ok(())
    }

    #[test]
    fn ticket_is_bound_to_the_issuing_actor() -> Result<(), Error> {
        let now = OffsetDateTime::now_utc();
        let (ticket, record) = issued(now)?;
        for other in [
            actor("bob", "lw-cli"),
            actor("alice", "other-client"),
            TicketActor {
                issuer: "https://other.example/realms/x".into(),
                ..actor("alice", "lw-cli")
            },
        ] {
            assert_eq!(
                denied(record.admit(&ticket, &other, now)),
                Some(StatusCode::UNAUTHORIZED)
            );
        }
        let (forged, _) = new_ticket()?;
        assert_eq!(
            denied(record.admit(&forged, &actor("alice", "lw-cli"), now)),
            Some(StatusCode::UNAUTHORIZED)
        );
        Ok(())
    }

    #[test]
    fn viewers_cannot_open_consoles_or_tunnels() -> Result<(), Error> {
        assert_eq!(
            denied(crate::identity::permits(
                EffectiveProjectRole::Viewer,
                Access::Operate
            )),
            Some(StatusCode::FORBIDDEN)
        );
        for role in [
            EffectiveProjectRole::Owner,
            EffectiveProjectRole::Editor,
            EffectiveProjectRole::OrgAdmin,
        ] {
            crate::identity::permits(role, Access::Operate)?;
        }
        Ok(())
    }

    #[test]
    fn consoles_and_tunnels_are_vm_only() -> Result<(), Error> {
        vm_endpoint(ResourceKind::Vm, ResourceStatus::Ready)?;
        for kind in [
            ResourceKind::Container,
            ResourceKind::Volume,
            ResourceKind::Task,
            ResourceKind::Network,
        ] {
            let error = vm_endpoint(kind, ResourceStatus::Ready).err();
            assert_eq!(
                error.as_ref().map(|e| (e.status, e.code.as_str())),
                Some((StatusCode::CONFLICT, "execution_unsupported"))
            );
        }
        assert_eq!(
            denied(vm_endpoint(ResourceKind::Vm, ResourceStatus::Deleting)),
            Some(StatusCode::NOT_FOUND)
        );
        Ok(())
    }

    #[test]
    fn denials_map_to_relay_close_codes() {
        assert_eq!(close_code(StatusCode::UNAUTHORIZED), 4401);
        assert_eq!(close_code(StatusCode::FORBIDDEN), 4403);
        assert_eq!(close_code(StatusCode::NOT_FOUND), 4404);
        assert_eq!(close_code(StatusCode::SERVICE_UNAVAILABLE), 1011);
    }
}
