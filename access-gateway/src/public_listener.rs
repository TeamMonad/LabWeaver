//! The public PROXY v2 listener (M12 4.3). The haproxy public entry
//! SNI-dispatches portal and Keycloak connections here and announces each one
//! with a PROXY v2 header carrying the real client address. Every connection
//! must present a valid preamble whose source address belongs to a configured
//! haproxy node; anything else is closed without a response, so the listener
//! never speaks first. After the preamble the connection continues as TLS
//! (haproxy inspects SNI but passes TLS through), and the declared client
//! address replaces the haproxy TCP peer in `ConnectInfo`, so audit and
//! session records carry the real client.

use access_gateway::{config::TrustedCidr, proxy_protocol};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_rustls::TlsAcceptor;

/// Same handshake budget as the TLS listener in services/http_transport.rs.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Serve the public listener until shutdown. An accept failure aborts the
/// process like the 8443 listener does; per-connection problems only close
/// that connection.
pub async fn serve(
    listener: TcpListener,
    router: axum::Router,
    tls: Arc<rustls::ServerConfig>,
    trusted_networks: &[TrustedCidr],
) -> std::io::Result<()> {
    let acceptor = TlsAcceptor::from(tls);
    let mut connections = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            () = crate::service_runtime::wait_for_shutdown() => break,
            _ = connections.join_next(), if !connections.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(connection) => connection,
            Err(error) => return Err(error),
        };
        let acceptor = acceptor.clone();
        let router = router.clone();
        let trusted: Vec<TrustedCidr> = trusted_networks.to_vec();
        connections.spawn(async move {
            let mut stream = stream;
            let client = match proxy_protocol::read_proxy_v2(&mut stream).await {
                Ok(client) => client,
                Err(error) => {
                    tracing::warn!(
                        schema = telemetry::LOG_SCHEMA,
                        event = "http.proxy.preamble_rejected",
                        component = "access-gateway",
                        operation = "proxy.preamble",
                        outcome = "rejected",
                        peer = %peer,
                        error = %error,
                    );
                    return;
                }
            };
            if !proxy_protocol::trusted(client, &trusted) {
                tracing::warn!(
                    schema = telemetry::LOG_SCHEMA,
                    event = "http.proxy.untrusted_peer",
                    component = "access-gateway",
                    operation = "proxy.trust",
                    outcome = "rejected",
                    peer = %peer,
                    client = %client,
                );
                return;
            }
            let stream =
                match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        tracing::warn!(
                            schema = telemetry::LOG_SCHEMA,
                            event = "http.proxy.handshake_failed",
                            component = "access-gateway",
                            operation = "tls.handshake",
                            outcome = "failed",
                            peer = %peer,
                            client = %client,
                            error = %error,
                        );
                        return;
                    }
                    Err(_) => {
                        tracing::warn!(
                            schema = telemetry::LOG_SCHEMA,
                            event = "http.proxy.handshake_timeout",
                            component = "access-gateway",
                            operation = "tls.handshake",
                            outcome = "timed_out",
                            peer = %peer,
                            client = %client,
                            timeout_seconds = TLS_HANDSHAKE_TIMEOUT.as_secs(),
                        );
                        return;
                    }
                };
            let io = TokioIo::new(stream);
            // The PROXY v2 declared address replaces the haproxy peer in
            // ConnectInfo: audit and session records see the real client.
            let service = TowerToHyperService::new(
                router.layer(axum::Extension(axum::extract::ConnectInfo(client))),
            );
            let connection = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(io, service)
                .into_owned();
            tokio::pin!(connection);
            let result = tokio::select! {
                result = &mut connection => result,
                () = crate::service_runtime::wait_for_shutdown() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            };
            if let Err(error) = result {
                tracing::warn!(
                    schema = telemetry::LOG_SCHEMA,
                    event = "http.proxy.connection_failed",
                    component = "access-gateway",
                    operation = "http.connection",
                    outcome = "failed",
                    peer = %peer,
                    client = %client,
                    error = %error,
                );
            }
        });
    }
    while connections.join_next().await.is_some() {}
    Ok(())
}
