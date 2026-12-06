//! Fast L0 in-process HTTP helpers for driving Axum [`Router`]s without sockets or a cluster.
//!
//! Use [`LocalRouter`] in unit and service-level tests to verify routing, authorization guards,
//! serialization, idempotency, and error status contracts in milliseconds.
use crate::TestResult;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tower::ServiceExt;

/// Maximum buffered response size for in-process L0 router tests (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Ergonomic in-process HTTP harness wrapping an Axum [`Router`].
#[derive(Clone)]
pub struct LocalRouter {
    router: Router,
    default_headers: HeaderMap,
}

impl LocalRouter {
    /// Wraps `router` with an empty default header set.
    #[must_use]
    pub fn new(router: Router) -> Self {
        Self {
            router,
            default_headers: HeaderMap::new(),
        }
    }

    /// Returns a clone carrying `Authorization: Bearer <token>` on every request.
    pub fn with_bearer(&self, token: &str) -> TestResult<Self> {
        let mut next = self.clone();
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
        value.set_sensitive(true);
        next.default_headers.insert(header::AUTHORIZATION, value);
        Ok(next)
    }

    /// Returns a clone carrying an additional default header on every request.
    pub fn with_header(&self, name: HeaderName, value: &str) -> TestResult<Self> {
        let mut next = self.clone();
        next.default_headers
            .insert(name, HeaderValue::from_str(value)?);
        Ok(next)
    }

    /// Sends a `GET` request to `uri`.
    pub async fn get(&self, uri: &str) -> TestResult<LocalResponse> {
        self.request(Method::GET, uri, HeaderMap::new(), Body::empty())
            .await
    }

    /// Sends a `DELETE` request to `uri`.
    pub async fn delete(&self, uri: &str) -> TestResult<LocalResponse> {
        self.request(Method::DELETE, uri, HeaderMap::new(), Body::empty())
            .await
    }

    /// Sends a `POST` request with a JSON-serialized body.
    pub async fn post_json<T: Serialize + Sync>(
        &self,
        uri: &str,
        body: &T,
    ) -> TestResult<LocalResponse> {
        self.json_request(Method::POST, uri, HeaderMap::new(), body)
            .await
    }

    /// Sends a `PUT` request with a JSON-serialized body.
    pub async fn put_json<T: Serialize + Sync>(
        &self,
        uri: &str,
        body: &T,
    ) -> TestResult<LocalResponse> {
        self.json_request(Method::PUT, uri, HeaderMap::new(), body)
            .await
    }

    /// Sends a `PATCH` request with a JSON-serialized body.
    pub async fn patch_json<T: Serialize + Sync>(
        &self,
        uri: &str,
        body: &T,
    ) -> TestResult<LocalResponse> {
        self.json_request(Method::PATCH, uri, HeaderMap::new(), body)
            .await
    }

    /// Sends a JSON request with explicit per-request headers (such as `Idempotency-Key` or `If-Match`).
    pub async fn json_request<T: Serialize + Sync>(
        &self,
        method: Method,
        uri: &str,
        mut headers: HeaderMap,
        body: &T,
    ) -> TestResult<LocalResponse> {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let payload = serde_json::to_vec(body)?;
        self.request(method, uri, headers, Body::from(payload))
            .await
    }

    /// Sends a request built from `method`, `uri`, extra `headers`, and `body`.
    pub async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: HeaderMap,
        body: Body,
    ) -> TestResult<LocalResponse> {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in &self.default_headers {
            builder = builder.header(name, value);
        }
        for (name, value) in &headers {
            builder = builder.header(name, value);
        }
        let request = builder.body(body)?;
        self.send(request).await
    }

    /// Dispatches a raw [`Request<Body>`] through the router using `tower::ServiceExt::oneshot`.
    pub async fn send(&self, request: Request<Body>) -> TestResult<LocalResponse> {
        let response = self.router.clone().oneshot(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), MAX_RESPONSE_BYTES)
            .await?
            .to_vec();
        Ok(LocalResponse {
            status,
            headers,
            bytes,
        })
    }
}

/// Captured response from an in-process [`LocalRouter`] call.
#[derive(Debug, Clone)]
pub struct LocalResponse {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl LocalResponse {
    /// HTTP status code returned by the router.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// Response headers returned by the router.
    #[must_use]
    pub const fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// Raw response payload bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Decodes the response payload as UTF-8 text.
    pub fn text(&self) -> TestResult<String> {
        Ok(String::from_utf8(self.bytes.clone())?)
    }

    /// Deserializes the response payload as JSON into `T`.
    pub fn json<T: DeserializeOwned>(&self) -> TestResult<T> {
        Ok(serde_json::from_slice(&self.bytes)?)
    }

    /// Deserializes the response payload as an untyped [`serde_json::Value`].
    pub fn json_value(&self) -> TestResult<Value> {
        self.json()
    }

    /// Asserts that the response has `expected` status, returning a diagnostic with body preview on mismatch.
    pub fn assert_status(&self, expected: StatusCode) -> TestResult<&Self> {
        if self.status == expected {
            return Ok(self);
        }
        let preview = String::from_utf8_lossy(&self.bytes);
        Err(format!("expected HTTP {expected}, got {}: {preview}", self.status).into())
    }
}

/// Builds a [`HeaderMap`] containing an `Idempotency-Key` header.
pub fn idempotency_headers(key: &str) -> TestResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("idempotency-key"),
        HeaderValue::from_str(key)?,
    );
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::{LocalRouter, idempotency_headers};
    use crate::TestResult;
    use axum::{
        Json, Router,
        http::{HeaderMap, Method, StatusCode, header},
        routing::{get, post},
    };
    use serde_json::{Value, json};

    async fn echo(headers: HeaderMap, Json(payload): Json<Value>) -> (StatusCode, Json<Value>) {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let key = headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        (
            StatusCode::CREATED,
            Json(json!({"auth": auth, "idempotencyKey": key, "payload": payload})),
        )
    }

    #[tokio::test]
    async fn local_router_drives_axum_in_process() -> TestResult {
        let app = Router::new()
            .route("/health", get(|| async { "ok" }))
            .route("/echo", post(echo));
        let client = LocalRouter::new(app).with_bearer("local-dev-token")?;

        let health = client.get("/health").await?;
        health.assert_status(StatusCode::OK)?;
        assert_eq!(health.text()?, "ok");

        let created = client
            .json_request(
                Method::POST,
                "/echo",
                idempotency_headers("req-1")?,
                &json!({"name": "demo"}),
            )
            .await?;
        created.assert_status(StatusCode::CREATED)?;
        assert_eq!(
            created.json_value()?,
            json!({
                "auth": "Bearer local-dev-token",
                "idempotencyKey": "req-1",
                "payload": {"name": "demo"}
            })
        );
        assert!(created.assert_status(StatusCode::OK).is_err());
        Ok(())
    }
}
