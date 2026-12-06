//! Credential replacement and backpressured byte-stream proxying.
use crate::{Error, State as App, browser, supervisor};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode, header},
    response::Response,
};
use std::{collections::BTreeSet, sync::Arc};

pub fn strip_hop_headers(headers: &mut HeaderMap) {
    let nominated: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|v| http::HeaderName::from_bytes(v.trim().as_bytes()).ok())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}
pub fn strip_credentials(headers: &mut HeaderMap) {
    strip_hop_headers(headers);
    for name in [
        "authorization",
        "x-labweaver-caller-token",
        crate::relay::TUNNEL_TICKET,
        "cookie",
        "x-csrf-token",
        "host",
        "forwarded",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-for",
    ] {
        headers.remove(name);
    }
}
pub async fn upstream_headers(
    app: &App,
    caller: &auth::caller::VerifiedCaller,
    route: &crate::config::Route,
    mut headers: HeaderMap,
) -> Result<HeaderMap, Error> {
    strip_credentials(&mut headers);
    auth::caller::forward_caller(
        &mut headers,
        caller,
        &app.tokens,
        &route.base_url,
        &route.audience,
        &BTreeSet::from(["invoke".into()]),
    )
    .await
    .map_err(|_| crate::unavailable())?;
    Ok(headers)
}
pub async fn forward(
    State(app): State<Arc<App>>,
    request: Request<Body>,
) -> Result<Response, Error> {
    let path = request.uri().path();
    let route = match app.config.route(path) {
        Ok(route) => route,
        Err(error) => {
            if reserved_path(path) {
                return Err(error);
            }
            return forward_web(&app.web_http, &app.config.web.upstream, request).await;
        }
    };
    // Anonymous, read-only public facts: protected-resource metadata and site settings.
    let public_metadata = (path.starts_with("/.well-known/oauth-protected-resource")
        || matches!(path, "/api/v1/site" | "/api/v1/site/logo"))
        && request.method() == http::Method::GET;
    let anonymous_mcp = path == "/mcp/sandbox"
        && !request.headers().contains_key(header::AUTHORIZATION)
        && browser::cookie_value(request.headers(), browser::SESSION_COOKIE).is_err();
    let identity = if public_metadata || anonymous_mcp {
        None
    } else {
        let identity = browser::authenticate(&app, request.headers(), request.method()).await?;
        supervisor::require_consent(&app, path, &identity).await?;
        Some(identity)
    };
    let client = supervisor::ClientIp::of(request.extensions());
    let (parts, body) = request.into_parts();
    let mut target = route.base_url.clone();
    target.set_path(parts.uri.path());
    target.set_query(parts.uri.query());
    let headers = if let Some(identity) = &identity {
        upstream_headers(&app, &identity.caller, route, parts.headers).await?
    } else {
        let mut headers = parts.headers;
        strip_credentials(&mut headers);
        headers
    };
    let file = supervisor::file_access(&parts.method, parts.uri.path());
    let accepts_policy =
        parts.method == http::Method::POST && parts.uri.path() == "/api/v1/policies/accept";
    let response = app
        .http
        .request(parts.method, target)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|_| crate::unavailable())?;
    let status = response.status();
    if let Some(identity) = identity.as_ref().filter(|_| status.is_success()) {
        if accepts_policy {
            app.consent
                .forget(&identity.caller.issuer, &identity.caller.claims.sub);
        }
        if let Some((kind, resource, id)) = file
            && let Ok(mut event) =
                supervisor::ConnectionEvent::new(kind, &identity.caller, client, id.to_string())
        {
            event.resource_id = resource.then_some(id);
            // Proxied file access has no role answer; only service clients are known.
            event.actor_kind = supervisor::actor_kind(&app, &identity.caller, None);
            event.detail = serde_json::json!({"path": parts.uri.query().and_then(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .find(|(name, _)| name == "path")
                    .map(|(_, value)| value.into_owned())
            })});
            supervisor::audit(&app, event);
        }
    }
    let mut headers = response.headers().clone();
    strip_hop_headers(&mut headers);
    headers.remove(header::SET_COOKIE);
    let mut result = Response::new(Body::from_stream(response.bytes_stream()));
    *result.status_mut() = status;
    *result.headers_mut() = headers;
    if status == StatusCode::UNAUTHORIZED {
        result.headers_mut().insert(
            header::CACHE_CONTROL,
            http::HeaderValue::from_static("no-store"),
        );
    }
    Ok(result)
}

fn reserved_path(path: &str) -> bool {
    ["/api", "/mcp", "/connect", "/auth", "/.well-known"]
        .iter()
        .any(|prefix| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.starts_with('/'))
        })
}

/// Unauthenticated, read-only static proxy, isolated from the service token client.
pub async fn forward_web(
    http: &reqwest::Client,
    origin: &url::Url,
    request: Request<Body>,
) -> Result<Response, Error> {
    if reserved_path(request.uri().path()) {
        return Err(Error::not_found());
    }
    if !matches!(*request.method(), http::Method::GET | http::Method::HEAD) {
        return Err(crate::error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
        ));
    }
    let (mut parts, _) = request.into_parts();
    strip_credentials(&mut parts.headers);
    let private: Vec<_> = parts
        .headers
        .keys()
        .filter(|name| name.as_str().starts_with("x-labweaver-"))
        .cloned()
        .collect();
    for name in private {
        parts.headers.remove(name);
    }
    let mut target = origin.clone();
    target.set_path(parts.uri.path());
    target.set_query(parts.uri.query());
    let response = http
        .request(parts.method, target)
        .headers(parts.headers)
        .send()
        .await
        .map_err(|_| crate::unavailable())?;
    let status = response.status();
    let mut headers = response.headers().clone();
    strip_hop_headers(&mut headers);
    headers.remove(header::SET_COOKIE);
    let mut result = Response::new(Body::from_stream(response.bytes_stream()));
    *result.status_mut() = status;
    *result.headers_mut() = headers;
    Ok(result)
}
