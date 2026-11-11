//! One-use, cookie-only terminal handoff and continuously reauthorized WS bridging.
use crate::{Error, State as App, browser, proxy, store};
use axum::{
    Json,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{
    Connector,
    tungstenite::{Message as UpstreamMessage, client::IntoClientRequest},
};
use uuid::Uuid;

/// Established connection identity is missing or expired; obtain a new handoff.
pub const CLOSE_UNAUTHENTICATED: u16 = 4401;
/// Current project/scenario permission no longer permits terminal input.
pub const CLOSE_FORBIDDEN: u16 = 4403;
/// Terminal or owning resource is gone; reconnecting this ID cannot restore it.
pub const CLOSE_GONE: u16 = 4404;

#[must_use]
pub fn close_code(status: StatusCode) -> u16 {
    match status {
        StatusCode::UNAUTHORIZED => CLOSE_UNAUTHENTICATED,
        StatusCode::FORBIDDEN => CLOSE_FORBIDDEN,
        StatusCode::NOT_FOUND | StatusCode::GONE => CLOSE_GONE,
        _ => 1011,
    }
}

fn cookie_name(id: Uuid) -> String {
    format!("__Host-labweaver_terminal_{}", id.simple())
}
async fn authorize(
    app: &App,
    id: Uuid,
    caller: &auth::caller::VerifiedCaller,
    context: &HeaderMap,
) -> Result<(), Error> {
    let route = app.config.route("/api/v1/terminals")?;
    let target = route
        .base_url
        .join(&format!("internal/v1/terminals/{id}/authorize"))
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
pub async fn handoff(
    State(app): State<Arc<App>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let identity = browser::authenticate(&app, &headers, &Method::POST).await?;
    let credentials = store::TicketCredentials::new(identity.token, &headers)?;
    authorize(&app, id, &identity.caller, &credentials.headers()?).await?;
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
        connect_url: format!("/connect/terminals/{id}"),
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        browser::cookie(&cookie_name(id), &secret, 30)?,
    );
    Ok(response)
}
pub async fn connect(
    State(app): State<Arc<App>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    browser::require_origin(&app, &headers)?;
    let ticket = store::consume_ticket(
        &app.pool,
        &app.keys,
        id,
        browser::cookie_value(&headers, &cookie_name(id))?,
    )
    .await?;
    let identity = if let Some(session_id) = ticket.session_id {
        let identity = browser::authenticate(&app, &headers, &Method::GET).await?;
        if identity.session.as_ref().is_none_or(|s| s.id != session_id) {
            return Err(Error::unauthenticated());
        }
        identity
    } else {
        browser::authenticate(
            &app,
            &browser::bearer(&ticket.credentials.token)?,
            &Method::GET,
        )
        .await?
    };
    if identity.caller.issuer != ticket.issuer
        || identity.caller.claims.sub != ticket.subject
        || identity.caller.client_id() != ticket.client
    {
        return Err(Error::unauthenticated());
    }
    let context = ticket.credentials.headers()?;
    authorize(&app, id, &identity.caller, &context).await?;
    let route = app.config.route("/api/v1/terminals")?;
    let mut target = route
        .base_url
        .join(&format!("internal/v1/terminals/{id}/stream"))
        .map_err(|_| Error::invalid())?;
    target.set_scheme("wss").map_err(|()| Error::invalid())?;
    let mut request = target
        .as_str()
        .into_client_request()
        .map_err(|_| Error::invalid())?;
    let upstream = proxy::upstream_headers(&app, &identity.caller, route, context).await?;
    request.headers_mut().extend(upstream);
    let ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(65_536))
        .max_frame_size(Some(65_536));
    let (stream, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async_tls_with_config(
            request,
            Some(ws_config),
            false,
            Some(Connector::Rustls(app.ws_tls.clone())),
        ),
    )
    .await
    .map_err(|_| Error::unavailable())?
    .map_err(|_| Error::unavailable())?;
    let mut response = ws
        .max_message_size(65_536)
        .max_frame_size(65_536)
        .on_upgrade(move |socket| bridge(app, id, headers, ticket, identity, socket, stream))
        .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        browser::cookie(&cookie_name(id), "", 0)?,
    );
    Ok(response)
}
async fn bridge(
    app: Arc<App>,
    id: Uuid,
    headers: HeaderMap,
    ticket: store::Ticket,
    mut identity: browser::Identity,
    socket: WebSocket,
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    let (mut browser_sink, mut browser_source) = socket.split();
    let (mut resource_sink, mut resource_source) = stream.split();
    let mut checks = tokio::time::interval(Duration::from_secs(3));
    let Ok(context) = ticket.credentials.headers() else {
        return;
    };
    let mut close = None;
    let bearer_headers = browser::bearer(&ticket.credentials.token).ok();
    loop {
        tokio::select! {
            _=checks.tick()=> {
                let auth_headers = if ticket.session_id.is_some() { Some(&headers) } else { bearer_headers.as_ref() };
                let Some(auth_headers) = auth_headers else { close=Some(CLOSE_UNAUTHENTICATED); break; };
                match browser::authenticate(&app,auth_headers,&Method::GET).await {
                    Ok(current) if current.caller.issuer==identity.caller.issuer
                        && current.caller.claims.sub==identity.caller.claims.sub
                        && current.caller.client_id()==identity.caller.client_id()
                        && (ticket.session_id.is_none() || current.session.as_ref().is_some_and(|s|Some(s.id)==ticket.session_id))=>identity=current,
                    Ok(_)=>{close=Some(CLOSE_UNAUTHENTICATED);break;}
                    Err(error)=>{close=Some(close_code(error.0));break;}
                }
                if let Err(error)=authorize(&app,id,&identity.caller,&context).await {close=Some(close_code(error.0));break;}
            }
            message=browser_source.next()=> {
                let outgoing=match message {
                    Some(Ok(Message::Binary(bytes)))=>UpstreamMessage::Binary(bytes),
                    Some(Ok(Message::Text(text)))=> {
                        if !valid_resize(text.as_str()) {break;}
                        UpstreamMessage::Text(text.as_str().into())
                    }
                    Some(Ok(Message::Ping(bytes)))=> {if !send(&mut browser_sink,Message::Pong(bytes)).await {break;} continue;}
                    Some(Ok(Message::Pong(_)))=>continue,
                    _=>break,
                };
                if !send(&mut resource_sink,outgoing).await {break;}
            }
            message=resource_source.next()=> {
                let outgoing=match message {
                    Some(Ok(UpstreamMessage::Binary(bytes)))=>Message::Binary(bytes),
                    Some(Ok(UpstreamMessage::Text(text)))=>Message::Text(text.as_str().into()),
                    Some(Ok(UpstreamMessage::Ping(bytes)))=>{if !send(&mut resource_sink,UpstreamMessage::Pong(bytes)).await {break;} continue;}
                    Some(Ok(UpstreamMessage::Pong(_)|UpstreamMessage::Frame(_)))=>continue,
                    Some(Ok(UpstreamMessage::Close(frame)))=> {
                        close=Some(frame.map_or(CLOSE_GONE, |frame| match u16::from(frame.code) { 4401|4403|4404=>u16::from(frame.code), 1000|1001=>CLOSE_GONE, _=>1011 }));
                        break;
                    }
                    Some(Err(_))=>{close=Some(1011);break;}
                    None=>{close=Some(CLOSE_GONE);break;}
                };
                if !send(&mut browser_sink,outgoing).await {break;}
            }
        }
    }
    if let Some(code) = close {
        let reason = match code {
            CLOSE_UNAUTHENTICATED => "unauthenticated",
            CLOSE_FORBIDDEN => "forbidden",
            CLOSE_GONE => "gone",
            _ => "upstream_unavailable",
        };
        send(
            &mut browser_sink,
            Message::Close(Some(axum::extract::ws::CloseFrame {
                code,
                reason: reason.into(),
            })),
        )
        .await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), resource_sink.close()).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), browser_sink.close()).await;
}
fn valid_resize(text: &str) -> bool {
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

// A slow peer must not prevent the next permission/deletion check indefinitely.
async fn send<S, T>(sink: &mut S, message: T) -> bool
where
    S: futures_util::Sink<T> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(1), sink.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}
