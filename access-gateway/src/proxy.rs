//! Credential replacement and backpressured byte-stream proxying.
use crate::{Error, State as App, browser};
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
    .map_err(|_| Error::unavailable())?;
    Ok(headers)
}
pub async fn forward(
    State(app): State<Arc<App>>,
    request: Request<Body>,
) -> Result<Response, Error> {
    let path = request.uri().path();
    let route = app.config.route(path)?;
    let public_metadata = path.starts_with("/.well-known/oauth-protected-resource")
        && request.method() == http::Method::GET;
    let anonymous_mcp = path == "/mcp/sandbox"
        && !request.headers().contains_key(header::AUTHORIZATION)
        && browser::cookie_value(request.headers(), browser::SESSION_COOKIE).is_err();
    let identity = if public_metadata || anonymous_mcp {
        None
    } else {
        Some(browser::authenticate(&app, request.headers(), request.method()).await?)
    };
    let (parts, body) = request.into_parts();
    let mut target = route.base_url.clone();
    target.set_path(parts.uri.path());
    target.set_query(parts.uri.query());
    let headers = if let Some(identity) = identity {
        upstream_headers(&app, &identity.caller, route, parts.headers).await?
    } else {
        let mut headers = parts.headers;
        strip_credentials(&mut headers);
        headers
    };
    let response = app
        .http
        .request(parts.method, target)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|_| Error::unavailable())?;
    let status = response.status();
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
