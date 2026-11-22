//! Static origin is an external HTTP boundary, not a substituted business backend.
use access_gateway::{config::Web, proxy::forward_web};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
    routing::get,
};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

#[tokio::test]
async fn static_origin_never_receives_credentials() -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let upstream = format!("http://{}/", listener.local_addr()?).parse()?;
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/runtime-config.json",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key("cookie"));
                    assert!(!headers.contains_key("authorization"));
                    assert!(
                        !headers
                            .keys()
                            .any(|name| name.as_str().starts_with("x-labweaver-"))
                    );
                    "static config"
                }),
            ),
        )
        .await
    });
    // Plain HTTP is limited to this isolated static-only boundary.
    let web = Web {
        upstream,
        ca_file: None,
    };
    let response = forward_web(
        &web.client().map_err(|e| e.to_string())?,
        &web.upstream,
        Request::builder()
            .uri("/runtime-config.json")
            .header("cookie", "session=private")
            .header("authorization", "Bearer private")
            .header("x-labweaver-caller-token", "private")
            .header("x-labweaver-tenant", "private")
            .body(Body::empty())?,
    )
    .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(response.into_body(), 1024).await?[..],
        b"static config"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn static_paths_reject_mutations_and_unknown_api() -> TestResult {
    let client = reqwest::Client::new();
    let origin = "https://web.invalid/".parse()?;
    let error = forward_web(
        &client,
        &origin,
        Request::builder()
            .method("POST")
            .uri("/index.html")
            .body(Body::empty())?,
    )
    .await
    .err()
    .ok_or("static mutation unexpectedly accepted")?;
    assert_eq!(error.status, StatusCode::METHOD_NOT_ALLOWED);
    let error = forward_web(
        &client,
        &origin,
        Request::builder()
            .uri("/api/v1/unknown")
            .body(Body::empty())?,
    )
    .await
    .err()
    .ok_or("unknown API unexpectedly forwarded")?;
    assert_eq!(error.status, StatusCode::NOT_FOUND);
    Ok(())
}
