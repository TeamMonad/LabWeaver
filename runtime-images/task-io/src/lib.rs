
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
pub type Error = Box<dyn std::error::Error + Send + Sync>;
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Download {
    pub path: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirect_hosts: Vec<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Upload {
    pub path: String,
    pub url: String,
    pub max_bytes: u64,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_size: Option<u64>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Completion {
    pub version: String,
    pub exit_code: i32,
    pub completed_at: String,
}
fn invalid() -> Error {
    io::Error::other("invalid transfer or failed integrity check").into()
}
#[derive(Debug)]
pub struct Transfer {
    pub integrity: bool,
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
pub fn client() -> Result<reqwest::Client, Error> {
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
