use std::{
    io::Cursor,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use axum::Router;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rustls::{ServerConfig, pki_types::PrivateKeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::Service;

const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub type TlsServerConfig = Arc<ServerConfig>;

#[derive(Debug, thiserror::Error)]
pub enum HttpTransportError {
    #[error("LW_HTTP_TLS_MATERIAL_READ_FAILED")]
    MaterialRead(#[source] std::io::Error),
    #[error("LW_HTTP_TLS_MATERIAL_INVALID")]
    MaterialInvalid,
    #[error("LW_HTTP_TLS_CONFIGURATION_INVALID")]
    Configuration(#[source] rustls::Error),
    #[error("LW_HTTP_TLS_ACCEPT_FAILED")]
    Accept(#[source] std::io::Error),
}

/// Lightweight per-connection wrapper that injects `ConnectInfo<SocketAddr>` into
/// request extensions without calling `Router::layer(...)` (which clones and re-wraps
/// every route in the router on every accepted TCP connection).
#[derive(Clone)]
pub struct ConnectInfoService {
    inner: Router,
    peer: SocketAddr,
}

impl ConnectInfoService {
    #[must_use]
    pub fn new(inner: Router, peer: SocketAddr) -> Self {
        Self { inner, peer }
    }
}

impl Service<http::Request<hyper::body::Incoming>> for ConnectInfoService {
    type Response = axum::response::Response;
    type Error = std::convert::Infallible;
    type Future = axum::routing::future::RouteFuture<std::convert::Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        <Router as Service<http::Request<axum::body::Body>>>::poll_ready(&mut self.inner, cx)
    }

    fn call(&mut self, mut req: http::Request<hyper::body::Incoming>) -> Self::Future {
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(self.peer));
        let req = req.map(axum::body::Body::new);
        <Router as Service<http::Request<axum::body::Body>>>::call(&mut self.inner, req)
    }
}

pub fn load_server_config(
    certificate_path: impl AsRef<Path>,
    private_key_path: impl AsRef<Path>,
) -> Result<Arc<ServerConfig>, HttpTransportError> {
    let certificate_pem =
        std::fs::read(certificate_path).map_err(HttpTransportError::MaterialRead)?;
    let private_key_pem =
        std::fs::read(private_key_path).map_err(HttpTransportError::MaterialRead)?;
    server_config(&certificate_pem, &private_key_pem)
}

pub fn server_config(
    certificate_pem: &[u8],
    private_key_pem: &[u8],
) -> Result<Arc<ServerConfig>, HttpTransportError> {
    let certificates = rustls_pemfile::certs(&mut Cursor::new(certificate_pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| HttpTransportError::MaterialInvalid)?;
    if certificates.is_empty() {
        return Err(HttpTransportError::MaterialInvalid);
    }
    let key: PrivateKeyDer<'static> =
        rustls_pemfile::private_key(&mut Cursor::new(private_key_pem))
            .map_err(|_| HttpTransportError::MaterialInvalid)?
            .ok_or(HttpTransportError::MaterialInvalid)?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(HttpTransportError::Configuration)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub async fn serve_tls(
    listener: TcpListener,
    router: Router,
    config: Arc<ServerConfig>,
) -> Result<(), HttpTransportError> {
    let acceptor = TlsAcceptor::from(config);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            () = crate::wait_for_shutdown() => break,
            _ = connections.join_next(), if !connections.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(connection) => connection,
            Err(error) => {
                tracing::error!(
                    schema = telemetry::LOG_SCHEMA,
                    event = "http.tls.accept_failed",
                    component = "http-transport",
                    operation = "tcp.accept",
                    outcome = "failed",
                    error_kind = "transport",
                    retryable = false,
                    error = %error,
                );
                return Err(HttpTransportError::Accept(error));
            }
        };
        let _ = stream.set_nodelay(true);
        let acceptor = acceptor.clone();
        let router = router.clone();
        connections.spawn(async move {
            let stream =
                match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        tracing::warn!(
                            schema = telemetry::LOG_SCHEMA,
                            event = "http.tls.handshake_failed",
                            component = "http-transport",
                            operation = "tls.handshake",
                            outcome = "failed",
                            peer = %peer,
                            error = %error,
                        );
                        return;
                    }
                    Err(_) => {
                        tracing::warn!(
                            schema = telemetry::LOG_SCHEMA,
                            event = "http.tls.handshake_timeout",
                            component = "http-transport",
                            operation = "tls.handshake",
                            outcome = "timed_out",
                            peer = %peer,
                            timeout_seconds = TLS_HANDSHAKE_TIMEOUT.as_secs(),
                        );
                        return;
                    }
                };
            let io = TokioIo::new(stream);
            let service = TowerToHyperService::new(ConnectInfoService::new(router, peer));
            let connection = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(io, service)
                .into_owned();
            tokio::pin!(connection);
            let result = tokio::select! {
                result = &mut connection => result,
                () = crate::wait_for_shutdown() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            };
            if let Err(error) = result {
                tracing::warn!(
                    schema = telemetry::LOG_SCHEMA,
                    event = "http.tls.connection_failed",
                    component = "http-transport",
                    operation = "http.connection",
                    outcome = "failed",
                    peer = %peer,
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
    use super::server_config;
    #[test]
    fn invalid_server_material_fails_closed() {
        assert!(server_config(b"not-a-certificate", b"not-a-key").is_err());
    }
}
