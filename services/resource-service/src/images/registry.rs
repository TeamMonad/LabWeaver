//! OCI distribution publication with complete blob verification before push.
use super::{ImageError, valid_digest};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tokio_util::io::ReaderStream;

pub struct RegistryLocation {
    pub base: url::Url,
    pub repository: String,
}
impl RegistryLocation {
    fn endpoint(&self, suffix: &str) -> Result<url::Url, ImageError> {
        if self.base.scheme() != "https"
            || self.base.path() != "/"
            || !self.base.username().is_empty()
            || self.base.password().is_some()
            || self.repository.split('/').any(|part| {
                part.is_empty()
                    || part == ".."
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
        {
            return Err(ImageError::Verification);
        }
        self.base
            .join(&format!("v2/{}/{suffix}", self.repository))
            .map_err(|_| ImageError::Verification)
    }
}
#[derive(Deserialize)]
struct Descriptor {
    digest: String,
    size: u64,
}
pub(super) async fn verified_manifest(
    client: &reqwest::Client,
    location: &RegistryLocation,
    digest: &str,
) -> Result<Vec<u8>, ImageError> {
    if !valid_digest(digest) {
        return Err(ImageError::Verification);
    }
    let mut response=client.get(location.endpoint(&format!("manifests/{digest}"))?)
        .header(reqwest::header::ACCEPT,"application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json")
        .send().await.map_err(|_|ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Verification);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(ImageError::Verification);
        }
        bytes.extend_from_slice(&chunk);
    }
    if format!("sha256:{:x}", Sha256::digest(&bytes)) != digest {
        return Err(ImageError::Verification);
    }
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|_| ImageError::Verification)?;
    if manifest["schemaVersion"] != 2 || manifest["layers"].as_array().is_none_or(Vec::is_empty) {
        return Err(ImageError::Verification);
    }
    Ok(bytes)
}
async fn download_blob(
    client: &reqwest::Client,
    url: url::Url,
    descriptor: &Descriptor,
    path: &Path,
) -> Result<(), ImageError> {
    if !valid_digest(&descriptor.digest) || descriptor.size > 8 * 1024 * 1024 * 1024 {
        return Err(ImageError::Verification);
    }
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Transfer);
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .await
        .map_err(|_| ImageError::Transfer)?;
    let mut size = 0_u64;
    let mut hash = Sha256::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
        size = size
            .checked_add(u64::try_from(bytes.len()).map_err(|_| ImageError::Verification)?)
            .ok_or(ImageError::Verification)?;
        if size > descriptor.size {
            return Err(ImageError::Verification);
        }
        file.write_all(&bytes)
            .await
            .map_err(|_| ImageError::Transfer)?;
        hash.update(&bytes);
    }
    if size != descriptor.size || format!("sha256:{:x}", hash.finalize()) != descriptor.digest {
        return Err(ImageError::Verification);
    }
    file.sync_all().await.map_err(|_| ImageError::Transfer)?;
    Ok(())
}
async fn push_blob(
    client: &reqwest::Client,
    location: &RegistryLocation,
    descriptor: &Descriptor,
    path: &Path,
) -> Result<(), ImageError> {
    let existing = client
        .head(location.endpoint(&format!("blobs/{}", descriptor.digest))?)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if existing.status().is_success() {
        return Ok(());
    }
    if existing.status() != reqwest::StatusCode::NOT_FOUND {
        return Err(ImageError::Transfer);
    }
    let response = client
        .post(location.endpoint("blobs/uploads/")?)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Transfer);
    }
    let upload = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or(ImageError::Verification)?;
    let mut upload = location
        .base
        .join(upload)
        .map_err(|_| ImageError::Verification)?;
    // Never forward Harbor credentials to a server-controlled different origin.
    if upload.origin() != location.base.origin() {
        return Err(ImageError::Verification);
    }
    upload
        .query_pairs_mut()
        .append_pair("digest", &descriptor.digest);
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ImageError::Transfer)?;
    let response = client
        .put(upload)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::CONTENT_LENGTH, descriptor.size)
        .body(reqwest::Body::wrap_stream(ReaderStream::new(file)))
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Transfer);
    }
    Ok(())
}
/// Clients carry separate registry-scoped credentials, private CA trust, and
/// redirect policy none. The manifest is published last by its immutable digest.
pub async fn publish_oci_digest(
    source_client: &reqwest::Client,
    target_client: &reqwest::Client,
    source: &RegistryLocation,
    target: &RegistryLocation,
    digest: &str,
    mut cancel: watch::Receiver<bool>,
) -> Result<String, ImageError> {
    if *cancel.borrow() {
        return Err(ImageError::Cancelled);
    }
    let publish = async {
        let bytes = verified_manifest(source_client, source, digest).await?;
        let manifest: Value =
            serde_json::from_slice(&bytes).map_err(|_| ImageError::Verification)?;
        let layers = manifest["layers"]
            .as_array()
            .ok_or(ImageError::Verification)?;
        for value in std::iter::once(&manifest["config"]).chain(layers) {
            let descriptor: Descriptor =
                serde_json::from_value(value.clone()).map_err(|_| ImageError::Verification)?;
            let staging = tempfile::tempdir().map_err(|_| ImageError::Transfer)?;
            let path = staging.path().join("blob");
            download_blob(
                source_client,
                source.endpoint(&format!("blobs/{}", descriptor.digest))?,
                &descriptor,
                &path,
            )
            .await?;
            push_blob(target_client, target, &descriptor, &path).await?;
        }
        let media_type = manifest["mediaType"]
            .as_str()
            .ok_or(ImageError::Verification)?;
        let response = target_client
            .put(target.endpoint(&format!("manifests/{digest}"))?)
            .header(reqwest::header::CONTENT_TYPE, media_type)
            .body(bytes)
            .send()
            .await
            .map_err(|_| ImageError::Transfer)?;
        if !response.status().is_success()
            || response
                .headers()
                .get("docker-content-digest")
                .and_then(|v| v.to_str().ok())
                != Some(digest)
        {
            return Err(ImageError::Verification);
        }
        Ok(format!(
            "{}/{}@{digest}",
            target.base.host_str().ok_or(ImageError::Verification)?,
            target.repository
        ))
    };
    tokio::select! {result=publish=>result,_=cancel.wait_for(|value|*value)=>Err(ImageError::Cancelled)}
}
