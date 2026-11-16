//! Bounded streaming transfer for Resource-issued, attempt-scoped signed URLs.
//! URLs are capabilities: errors never format requests, URLs, or manifest contents.

use cap_std::{ambient_authority, fs::Dir};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

pub mod oci;
/// Sanitized transfer failure; callers must not print underlying URL errors.
pub type Error = Box<dyn std::error::Error + Send + Sync>;
/// Immutable input download capability issued by Resource.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Download {
    /// Relative destination within the assigned volume.
    pub path: String,
    /// Exact-object signed GET capability; never log this value.
    pub url: String,
    /// Expected byte length.
    pub size: u64,
    /// Expected lowercase SHA256 hex.
    pub sha256: String,
    /// Public sources only: hosts a redirect may lead to (`host` exact or
    /// `*.suffix`), HTTPS on 443. Empty for signed capabilities (never followed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirect_hosts: Vec<String>,
}
/// Attempt-only output staging capability issued by Resource.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Upload {
    /// Relative source beneath the read-only result root.
    pub path: String,
    /// Exact-object signed PUT capability; never log this value.
    pub url: String,
    /// Maximum authorized byte length.
    pub max_bytes: u64,
}
/// Actual transferred bytes, safe for the bounded termination report.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    /// Exact relative artifact path.
    pub path: String,
    /// Actual transferred size.
    pub size: u64,
    /// Actual lowercase SHA256 hex.
    pub sha256: String,
    /// Disk virtual size reported by `verify-disk`; absent for other receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_size: Option<u64>,
}
/// Atomic marker written by the trusted process supervisor.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Completion {
    /// Marker protocol version, currently 1.
    pub version: String,
    /// Main process exit code after descendant cleanup.
    pub exit_code: i32,
    /// UTC RFC3339 completion timestamp.
    pub completed_at: String,
}

fn invalid() -> Error {
    io::Error::other("invalid transfer or failed integrity check").into()
}
/// Transfer failure with a URL-free reason (stage, host, HTTP status or error
/// chain). `integrity` marks bytes that arrived but did not match the declaration.
#[derive(Debug)]
pub struct Transfer {
    /// Bytes arrived but did not match the declared size or digest.
    pub integrity: bool,
    /// `<stage> <host>: <status or cause>`; never contains the URL.
    pub detail: String,
}
impl std::fmt::Display for Transfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}
impl std::error::Error for Transfer {}
fn transfer(stage: &str, url: &url::Url, reason: impl std::fmt::Display) -> Error {
    Transfer {
        integrity: false,
        detail: format!("{stage} {}: {reason}", url.host_str().unwrap_or("?")),
    }
    .into()
}
fn integrity(url: &url::Url, reason: impl std::fmt::Display) -> Error {
    Transfer {
        integrity: true,
        detail: format!("GET {}: {reason}", url.host_str().unwrap_or("?")),
    }
    .into()
}
/// reqwest's own Display embeds the request URL (a capability); its sources do
/// not, so only the source chain is reported.
fn request_reason(error: &reqwest::Error) -> String {
    let kind = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else {
        "request"
    };
    let mut chain = Vec::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        chain.push(cause.to_string());
        source = cause.source();
    }
    let detail = chain.join(": ");
    format!(
        "{kind} error: {}",
        detail.chars().take(200).collect::<String>()
    )
}
fn redirect_allowed(next: &url::Url, hosts: &[String]) -> bool {
    next.scheme() == "https"
        && next.username().is_empty()
        && next.password().is_none()
        && next.port_or_known_default() == Some(443)
        && matches!(next.host(), Some(url::Host::Domain(host)) if hosts.iter().any(|allowed| {
            allowed.strip_prefix("*.").map_or(host == allowed, |suffix| {
                host.strip_suffix(suffix)
                    .and_then(|label| label.strip_suffix('.'))
                    .is_some_and(|label| !label.is_empty())
            })
        }))
}
const MAX_REDIRECTS: usize = 3;
fn relative(path: &str) -> Result<&Path, Error> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(invalid());
    }
    Ok(path)
}
fn validate_url(value: &str) -> Result<(), Error> {
    let url = url::Url::parse(value).map_err(|_| invalid())?;
    if !["https", "http"].contains(&url.scheme())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}
/// Create the transfer client with strict TLS and no capability redirects.
///
/// # Errors
/// Returns an error if the configured CA cannot be read/parsed or the TLS client cannot be built.
pub fn client() -> Result<reqwest::Client, Error> {
    // A redirect must not send a signed capability to an unexpected endpoint.
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_hours(24));
    if let Some(path) = std::env::var_os("LW_TASK_CA_FILE") {
        let bytes = std::fs::read(path)?;
        for certificate in reqwest::Certificate::from_pem_bundle(&bytes)? {
            builder = builder.add_root_certificate(certificate);
        }
    }
    Ok(builder.build()?)
}
/// GET that follows redirects only into `entry.redirect_hosts` (never for signed
/// capabilities) and returns the final URL with its successful response.
async fn get_following(
    client: &reqwest::Client,
    entry: &Download,
) -> Result<(url::Url, reqwest::Response), Error> {
    let mut url = url::Url::parse(&entry.url).map_err(|_| invalid())?;
    for _ in 0..=MAX_REDIRECTS {
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| transfer("GET", &url, request_reason(&e)))?;
        let status = response.status();
        if status.is_success() {
            return Ok((url, response));
        }
        if !status.is_redirection() {
            return Err(transfer("GET", &url, format!("HTTP {}", status.as_u16())));
        }
        url = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .and_then(|l| url.join(l).ok())
            .filter(|next| redirect_allowed(next, &entry.redirect_hosts))
            .ok_or_else(|| {
                transfer(
                    "GET",
                    &url,
                    format!("HTTP {} redirect not followed", status.as_u16()),
                )
            })?;
    }
    Err(transfer("GET", &url, "too many redirects"))
}
/// Init runs before untrusted code. Capability-scoped filesystem operations also
/// prevent a preexisting symlink from escaping the assigned input directory.
///
/// # Errors
/// Returns an error on an invalid URL/path/digest, failed transfer, size/hash mismatch or filesystem failure.
pub async fn download(
    client: &reqwest::Client,
    root: &Path,
    entry: &Download,
) -> Result<Receipt, Error> {
    validate_url(&entry.url)?;
    let path = relative(&entry.path)?;
    if entry.sha256.len() != 64
        || !entry
            .sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(invalid());
    }
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    if let Some(parent) = path.parent() {
        dir.create_dir_all(parent)?;
    }
    let temporary = path.with_extension("lw-transfer-part");
    let file = dir.open_with(
        &temporary,
        cap_std::fs::OpenOptions::new().write(true).create_new(true),
    )?;
    let mut file = tokio::fs::File::from_std(file.into_std());
    let result = async {
        let (url, mut response) = get_following(client, entry).await?;
        if let Some(length) = response.content_length()
            && length != entry.size
        {
            return Err(integrity(
                &url,
                format!("Content-Length {length} != declared {}", entry.size),
            ));
        }
        let mut hash = Sha256::new();
        let mut size = 0_u64;
        while let Some(bytes) = response
            .chunk()
            .await
            .map_err(|e| transfer("GET", &url, request_reason(&e)))?
        {
            size = size
                .checked_add(u64::try_from(bytes.len())?)
                .ok_or_else(invalid)?;
            if size > entry.size {
                return Err(integrity(
                    &url,
                    format!("body exceeds declared {} bytes", entry.size),
                ));
            }
            file.write_all(&bytes)
                .await
                .map_err(|e| transfer("write", &url, format!("after {size} bytes: {e}")))?;
            hash.update(&bytes);
        }
        let sha256 = format!("{:x}", hash.finalize());
        if size != entry.size {
            return Err(integrity(
                &url,
                format!("received {size} of declared {} bytes", entry.size),
            ));
        }
        if sha256 != entry.sha256 {
            return Err(integrity(&url, "SHA256 differs from the declared digest"));
        }
        file.sync_all().await?;
        dir.rename(&temporary, &dir, path)?;
        Ok(Receipt {
            path: entry.path.clone(),
            size,
            sha256,
            virtual_size: None,
        })
    }
    .await;
    if result.is_err() {
        let _ = dir.remove_file(&temporary);
    }
    result
}

/// Hash the same byte stream sent to object storage; never buffer a whole file.
/// The result root is mounted read-only in the sidecar, never in student space.
///
/// # Errors
/// Returns an error for an invalid source or capability, failed transfer or changed file size.
pub async fn upload(
    client: &reqwest::Client,
    root: &Path,
    entry: &Upload,
) -> Result<Receipt, Error> {
    validate_url(&entry.url)?;
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let file = dir.open(relative(&entry.path)?)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > entry.max_bytes {
        return Err(Transfer {
            integrity: true,
            detail: format!(
                "PUT {}: output is {} bytes, limit {}",
                entry.path,
                metadata.len(),
                entry.max_bytes
            ),
        }
        .into());
    }
    let url = url::Url::parse(&entry.url).map_err(|_| invalid())?;
    let expected = metadata.len();
    let state = Arc::new(Mutex::new((0_u64, Sha256::new())));
    let progress = Arc::clone(&state);
    let stream =
        ReaderStream::new(tokio::fs::File::from_std(file.into_std())).inspect_ok(move |bytes| {
            if let Ok(mut state) = progress.lock() {
                state.0 += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                state.1.update(bytes);
            }
        });
    let response = client
        .put(url.clone())
        .header(reqwest::header::CONTENT_LENGTH, expected)
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .map_err(|e| transfer("PUT", &url, request_reason(&e)))?;
    if !response.status().is_success() {
        return Err(transfer(
            "PUT",
            &url,
            format!("HTTP {}", response.status().as_u16()),
        ));
    }
    let state = Arc::try_unwrap(state)
        .map_err(|_| invalid())?
        .into_inner()
        .map_err(|_| invalid())?;
    if state.0 != expected {
        return Err(invalid());
    }
    Ok(Receipt {
        path: entry.path.clone(),
        size: state.0,
        sha256: format!("{:x}", state.1.finalize()),
        virtual_size: None,
    })
}

/// Trusted grader marker only; arbitrary student files are not completion facts.
///
/// # Errors
/// Returns an error for an invalid/unreadable completion marker or an expired wait deadline.
pub async fn wait_for_completion(root: &Path, timeout_seconds: u64) -> Result<Completion, Error> {
    let marker = root.join(".lw-grader-complete.json");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(timeout_seconds);
    loop {
        match tokio::fs::File::open(&marker).await {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(4097).read_to_end(&mut bytes).await?;
                if bytes.len() > 4096 {
                    return Err(invalid());
                }
                let completion: Completion = serde_json::from_slice(&bytes)?;
                if completion.version != "1" {
                    return Err(invalid());
                }
                return Ok(completion);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(invalid());
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    #[tokio::test]
    async fn real_http_download_upload_and_integrity() -> Result<(), Error> {
        let body = b"real task input\0\xff";
        let received = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&received);
        let app = Router::new()
            .route("/input", get(move || async { body.as_slice() }))
            .route(
                "/redirect",
                get(|| async {
                    (
                        axum::http::StatusCode::FOUND,
                        [(axum::http::header::LOCATION, "https://elsewhere.example/x")],
                    )
                }),
            )
            .route(
                "/output",
                axum::routing::put(move |bytes: axum::body::Bytes| async move {
                    if let Ok(mut result) = output.lock() {
                        result.extend_from_slice(&bytes);
                    }
                    axum::http::StatusCode::OK
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let root = tempfile::tempdir()?;
        let mut entry = Download {
            path: "nested/input.bin".into(),
            url: format!("http://{address}/input"),
            size: u64::try_from(body.len())?,
            sha256: format!("{:x}", Sha256::digest(body)),
            redirect_hosts: vec![],
        };
        let downloaded = download(&client()?, root.path(), &entry).await?;
        let uploaded = upload(
            &client()?,
            root.path(),
            &Upload {
                path: entry.path.clone(),
                url: format!("http://{address}/output"),
                max_bytes: 1024,
            },
        )
        .await?;
        assert_eq!(downloaded, uploaded);
        assert_eq!(received.lock().map_err(|_| invalid())?.as_slice(), body);
        // Failures name stage, host and status, never the capability's query.
        let refused = download(
            &client()?,
            root.path(),
            &Download {
                path: "redirected.bin".into(),
                url: format!("http://{address}/redirect?X-Amz-Signature=secret"),
                redirect_hosts: vec!["*.images.linuxcontainers.org".into()],
                ..entry.clone()
            },
        )
        .await
        .err()
        .ok_or("redirect to a non-allowed host must fail")?;
        let refused = refused.downcast_ref::<Transfer>().ok_or("typed failure")?;
        assert!(!refused.integrity);
        assert_eq!(
            refused.detail,
            "GET 127.0.0.1: HTTP 302 redirect not followed"
        );
        entry.sha256 = "0".repeat(64);
        let mismatch = download(&client()?, root.path(), &entry)
            .await
            .err()
            .ok_or("digest mismatch must fail")?;
        assert!(
            mismatch
                .downcast_ref::<Transfer>()
                .is_some_and(|t| t.integrity)
        );
        assert_eq!(std::fs::read(root.path().join("nested/input.bin"))?, body);
        entry.path = "../escape".into();
        assert!(download(&client()?, root.path(), &entry).await.is_err());
        std::os::unix::fs::symlink("/etc/passwd", root.path().join("escape"))?;
        assert!(
            upload(
                &client()?,
                root.path(),
                &Upload {
                    path: "escape".into(),
                    url: format!("http://{address}/output"),
                    max_bytes: 100_000
                }
            )
            .await
            .is_err()
        );
        server.abort();
        Ok(())
    }
    #[tokio::test]
    async fn completion_preserves_failure_and_rejects_invalid_marker() -> Result<(), Error> {
        let root = tempfile::tempdir()?;
        assert!(wait_for_completion(root.path(), 0).await.is_err());
        let marker = root.path().join(".lw-grader-complete.json");
        std::fs::write(
            &marker,
            br#"{"version":"1","exitCode":7,"completedAt":"2026-11-11T00:00:00Z"}"#,
        )?;
        assert_eq!(wait_for_completion(root.path(), 0).await?.exit_code, 7);
        std::fs::write(&marker, b"not-json")?;
        assert!(wait_for_completion(root.path(), 0).await.is_err());
        Ok(())
    }
    #[test]
    fn redirects_follow_only_allowlisted_https_hosts() {
        let hosts = vec![
            "images.linuxcontainers.org".to_owned(),
            "*.images.linuxcontainers.org".to_owned(),
        ];
        let allowed = |s: &str| url::Url::parse(s).is_ok_and(|u| redirect_allowed(&u, &hosts));
        for ok in [
            "https://images.linuxcontainers.org/images/x/disk.qcow2",
            "https://sgp1mirror01.do.images.linuxcontainers.org/images/x/disk.qcow2",
            "https://IMAGES.linuxcontainers.org:443/x",
        ] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "http://images.linuxcontainers.org/x",
            "http://mirror.images.linuxcontainers.org/x",
            "https://user@images.linuxcontainers.org/x",
            "https://user:pw@mirror.images.linuxcontainers.org/x",
            "https://images.linuxcontainers.org:8443/x",
            "https://images.linuxcontainers.org.evil.example/x",
            "https://evilimages.linuxcontainers.org/x",
            "https://.images.linuxcontainers.org/x",
            "https://linuxcontainers.org/x",
            "https://1.2.3.4/x",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
        assert!(
            !url::Url::parse("https://images.linuxcontainers.org/x")
                .is_ok_and(|u| redirect_allowed(&u, &[]))
        );
    }
}
