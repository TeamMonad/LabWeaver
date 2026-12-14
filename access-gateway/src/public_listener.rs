//! The public PROXY v2 listener (M12 4.3). The haproxy public entry
//! SNI-dispatches portal and Keycloak connections here and announces each one
//! with a PROXY v2 header carrying the real client address. Every connection
//! must originate from a configured HAProxy node and present a valid preamble;
//! anything else is closed without a response, so the listener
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

/// Same handshake budget as the TLS listener in crates/service-runtime.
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
            () = service_runtime::wait_for_shutdown() => break,
            _ = connections.join_next(), if !connections.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(connection) => connection,
            Err(error) => return Err(error),
        };
        let _ = stream.set_nodelay(true);
        // Only the kernel's peer address is authoritative until the proxy is trusted.
        if !proxy_protocol::trusted(peer, trusted_networks) {
            tracing::warn!(
                schema = telemetry::LOG_SCHEMA,
                event = "http.proxy.untrusted_peer",
                component = "access-gateway",
                operation = "proxy.trust",
                outcome = "rejected",
                peer = %peer,
            );
            continue;
        }
        let acceptor = acceptor.clone();
        let router = router.clone();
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
                service_runtime::http_transport::ConnectInfoService::new(router, client),
            );
            let connection = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(io, service)
                .into_owned();
            tokio::pin!(connection);
            let result = tokio::select! {
                result = &mut connection => result,
                () = service_runtime::wait_for_shutdown() => {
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::ConnectInfo, routing::get};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use std::net::SocketAddr;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    #[tokio::test]
    async fn trusts_the_socket_peer_and_audits_the_forwarded_client() -> test_support::TestResult {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone())?;
        let tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
            )?;
        let tls = Arc::new(tls);
        let client = tokio_rustls::TlsConnector::from(Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        ));
        let app = Router::new().route(
            "/",
            get(|ConnectInfo(client): ConnectInfo<SocketAddr>| async move { client.to_string() }),
        );
        for (trusted, allowed) in [("192.0.2.10/32", false), ("127.0.0.1/32", true)] {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let (app, tls) = (app.clone(), tls.clone());
            let cidr = trusted.parse().unwrap();
            let server = tokio::spawn(async move { serve(listener, app, tls, &[cidr]).await });
            let mut stream = TcpStream::connect(addr).await?;
            if allowed {
                stream.write_all(&proxy_protocol::SIGNATURE).await?;
                stream
                    .write_all(&[
                        0x21, 0x11, 0, 12, 192, 0, 2, 10, 127, 0, 0, 1, 4, 210, 1, 187,
                    ])
                    .await?;
                let mut stream = client.connect("localhost".try_into()?, stream).await?;
                stream
                    .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                    .await?;
                let mut response = String::new();
                tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut response))
                    .await??;
                assert!(response.ends_with("192.0.2.10:1234"), "{response}");
            } else {
                // An untrusted socket must be dropped without waiting for any header.
                let mut byte = [0];
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), stream.read(&mut byte)).await??,
                    0
                );
            }
            server.abort();
        }
        Ok(())
    }
}
