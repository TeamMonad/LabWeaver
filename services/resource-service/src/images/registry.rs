//! OCI distribution publication with complete blob verification before push.
use super::{ImageError, valid_digest};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::SeekFrom;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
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
/// Pushes `descriptor.size` bytes starting at `offset` of `path`.
async fn push_blob(
    client: &reqwest::Client,
    location: &RegistryLocation,
    descriptor: &Descriptor,
    path: &Path,
    offset: u64,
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
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ImageError::Transfer)?;
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(|_| ImageError::Transfer)?;
    let file = file.take(descriptor.size);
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
            push_blob(target_client, target, &descriptor, &path, 0).await?;
        }
        put_manifest(target_client, target, &manifest, bytes, digest).await
    };
    tokio::select! {result=publish=>result,_=cancel.wait_for(|value|*value)=>Err(ImageError::Cancelled)}
}
async fn put_manifest(
    client: &reqwest::Client,
    target: &RegistryLocation,
    manifest: &Value,
    bytes: Vec<u8>,
    digest: &str,
) -> Result<String, ImageError> {
    let media_type = manifest["mediaType"]
        .as_str()
        .ok_or(ImageError::Verification)?;
    let response = client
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
}

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
/// Requires a linux/amd64 image config with exactly the manifest's digest.
fn check_platform(config: &[u8], descriptor: &Descriptor) -> Result<(), ImageError> {
    if u64::try_from(config.len()).ok() != Some(descriptor.size)
        || format!("sha256:{:x}", Sha256::digest(config)) != descriptor.digest
    {
        return Err(ImageError::Verification);
    }
    let config: Value = serde_json::from_slice(config).map_err(|_| ImageError::Verification)?;
    if config["os"] != "linux" || config["architecture"] != "amd64" {
        return Err(ImageError::Platform);
    }
    Ok(())
}
fn manifest_config(bytes: &[u8]) -> Result<(Value, Descriptor), ImageError> {
    let manifest: Value = serde_json::from_slice(bytes).map_err(|_| ImageError::Verification)?;
    if manifest["mediaType"].as_str().is_none() {
        return Err(ImageError::Verification);
    }
    let config: Descriptor =
        serde_json::from_value(manifest["config"].clone()).map_err(|_| ImageError::Verification)?;
    if !valid_digest(&config.digest) || config.size > MAX_CONFIG_BYTES {
        return Err(ImageError::Verification);
    }
    Ok((manifest, config))
}
/// Verifies a digest-pinned single-platform manifest on the platform Harbor and
/// its linux/amd64 config blob. Returns the total compressed size.
pub async fn verify_platform_manifest(
    client: &reqwest::Client,
    location: &RegistryLocation,
    digest: &str,
) -> Result<u64, ImageError> {
    let bytes = verified_manifest(client, location, digest).await?;
    let (manifest, config) = manifest_config(&bytes)?;
    let mut response = client
        .get(location.endpoint(&format!("blobs/{}", config.digest))?)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Verification);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
        if u64::try_from(body.len() + chunk.len()).unwrap_or(u64::MAX) > config.size {
            return Err(ImageError::Verification);
        }
        body.extend_from_slice(&chunk);
    }
    check_platform(&body, &config)?;
    let mut size = config.size;
    for layer in manifest["layers"]
        .as_array()
        .ok_or(ImageError::Verification)?
    {
        let layer: Descriptor =
            serde_json::from_value(layer.clone()).map_err(|_| ImageError::Verification)?;
        size = size.saturating_add(layer.size);
    }
    Ok(size)
}

/// One regular file inside an uncompressed tar: byte offset and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TarEntry {
    pub offset: u64,
    pub size: u64,
}
const MAX_TAR_ENTRIES: usize = 4096;
fn octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}
fn tar_size(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        // GNU base-256: big-endian magnitude after the marker bit.
        let mut value = u64::from(field[0] & 0x7f);
        for byte in &field[1..] {
            value = value.checked_mul(256)?.checked_add(u64::from(*byte))?;
        }
        return Some(value);
    }
    octal(field)
}
/// Minimal ustar index of regular files. Rejects links, devices, PAX/GNU long
/// names, absolute or `..` paths, duplicates, bad checksums and truncation.
pub fn tar_index<R: std::io::Read>(
    reader: &mut R,
    length: u64,
) -> Result<std::collections::BTreeMap<String, TarEntry>, ImageError> {
    let mut entries = std::collections::BTreeMap::new();
    let mut offset = 0_u64;
    let mut header = [0_u8; 512];
    loop {
        if offset + 512 > length {
            return Err(ImageError::Verification);
        }
        reader
            .read_exact(&mut header)
            .map_err(|_| ImageError::Verification)?;
        offset += 512;
        if header.iter().all(|b| *b == 0) {
            return Ok(entries);
        }
        let expected = octal(&header[148..156]).ok_or(ImageError::Verification)?;
        let actual: u64 = header
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        if expected != actual {
            return Err(ImageError::Verification);
        }
        let field = |range: std::ops::Range<usize>| {
            let raw = &header[range];
            let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            std::str::from_utf8(&raw[..end]).map_err(|_| ImageError::Verification)
        };
        let mut name = field(0..100)?.to_owned();
        if &header[257..262] == b"ustar" {
            let prefix = field(345..500)?;
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let size = tar_size(&header[124..136]).ok_or(ImageError::Verification)?;
        let padded = size.div_ceil(512) * 512;
        if offset.checked_add(padded).is_none_or(|end| end > length) {
            return Err(ImageError::Verification);
        }
        let name = name
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_owned();
        match header[156] {
            b'0' | 0 => {
                if name.is_empty()
                    || name.starts_with('/')
                    || name.split('/').any(|part| part.is_empty() || part == "..")
                    || entries.len() >= MAX_TAR_ENTRIES
                    || entries.insert(name, TarEntry { offset, size }).is_some()
                {
                    return Err(ImageError::Verification);
                }
            }
            b'5' if size == 0 => {}
            _ => return Err(ImageError::Verification),
        }
        std::io::copy(
            &mut <&mut R as std::io::Read>::take(&mut *reader, padded),
            &mut std::io::sink(),
        )
        .map_err(|_| ImageError::Verification)?;
        offset += padded;
    }
}
fn read_entry(path: &Path, entry: TarEntry, limit: u64) -> Result<Vec<u8>, ImageError> {
    use std::io::{Read, Seek};
    if entry.size > limit {
        return Err(ImageError::Verification);
    }
    let mut file = std::fs::File::open(path).map_err(|_| ImageError::Transfer)?;
    file.seek(SeekFrom::Start(entry.offset))
        .map_err(|_| ImageError::Transfer)?;
    let mut bytes = vec![0; usize::try_from(entry.size).map_err(|_| ImageError::Verification)?];
    file.read_exact(&mut bytes)
        .map_err(|_| ImageError::Transfer)?;
    Ok(bytes)
}
/// Verified content of a single-image linux/amd64 OCI layout tar.
struct Layout {
    entries: std::collections::BTreeMap<String, TarEntry>,
    manifest_digest: String,
    manifest_bytes: Vec<u8>,
    manifest: Value,
    blobs: Vec<Descriptor>,
}
fn read_layout(path: &Path) -> Result<Layout, ImageError> {
    let length = std::fs::metadata(path)
        .map_err(|_| ImageError::Transfer)?
        .len();
    let mut file =
        std::io::BufReader::new(std::fs::File::open(path).map_err(|_| ImageError::Transfer)?);
    let entries = tar_index(&mut file, length)?;
    let entry = |name: &str| entries.get(name).copied().ok_or(ImageError::Verification);
    let index: Value =
        serde_json::from_slice(&read_entry(path, entry("index.json")?, MAX_CONFIG_BYTES)?)
            .map_err(|_| ImageError::Verification)?;
    let manifests = index["manifests"]
        .as_array()
        .ok_or(ImageError::Verification)?;
    if manifests.len() != 1 {
        return Err(ImageError::Verification);
    }
    let descriptor: Descriptor =
        serde_json::from_value(manifests[0].clone()).map_err(|_| ImageError::Verification)?;
    if !valid_digest(&descriptor.digest) || descriptor.size > MAX_CONFIG_BYTES {
        return Err(ImageError::Verification);
    }
    let blob = |digest: &str| entry(&format!("blobs/sha256/{}", &digest["sha256:".len()..]));
    let manifest_bytes = read_entry(path, blob(&descriptor.digest)?, descriptor.size)?;
    if u64::try_from(manifest_bytes.len()).ok() != Some(descriptor.size)
        || format!("sha256:{:x}", Sha256::digest(&manifest_bytes)) != descriptor.digest
    {
        return Err(ImageError::Verification);
    }
    let (manifest, config) = manifest_config(&manifest_bytes)?;
    check_platform(
        &read_entry(path, blob(&config.digest)?, config.size)?,
        &config,
    )?;
    let mut blobs = vec![config];
    for layer in manifest["layers"]
        .as_array()
        .ok_or(ImageError::Verification)?
    {
        let layer: Descriptor =
            serde_json::from_value(layer.clone()).map_err(|_| ImageError::Verification)?;
        if !valid_digest(&layer.digest) || blob(&layer.digest)?.size != layer.size {
            return Err(ImageError::Verification);
        }
        blobs.push(layer);
    }
    if blobs.len() < 2 {
        return Err(ImageError::Verification);
    }
    Ok(Layout {
        entries,
        manifest_digest: descriptor.digest,
        manifest_bytes,
        manifest,
        blobs,
    })
}
/// Publishes a verified single linux/amd64 OCI layout tar to `target`. Each
/// blob streams from its tar offset; the registry verifies its digest on push.
/// Returns the digest-pinned reference.
pub async fn publish_oci_layout(
    client: &reqwest::Client,
    target: &RegistryLocation,
    layout: &Path,
    mut cancel: watch::Receiver<bool>,
) -> Result<String, ImageError> {
    if *cancel.borrow() {
        return Err(ImageError::Cancelled);
    }
    let path = layout.to_owned();
    let parsed = tokio::task::spawn_blocking(move || read_layout(&path))
        .await
        .map_err(|_| ImageError::Transfer)??;
    let publish = async {
        for descriptor in &parsed.blobs {
            let entry = parsed
                .entries
                .get(&format!(
                    "blobs/sha256/{}",
                    &descriptor.digest["sha256:".len()..]
                ))
                .ok_or(ImageError::Verification)?;
            push_blob(client, target, descriptor, layout, entry.offset).await?;
        }
        put_manifest(
            client,
            target,
            &parsed.manifest,
            parsed.manifest_bytes.clone(),
            &parsed.manifest_digest,
        )
        .await
    };
    tokio::select! {result=publish=>result,_=cancel.wait_for(|value|*value)=>Err(ImageError::Cancelled)}
}

#[cfg(test)]
mod tests {
    use super::*;
    fn header(name: &str, size: usize, kind: u8) -> [u8; 512] {
        let mut h = [0_u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = kind;
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h
    }
    fn tar(files: &[(&str, &[u8], u8)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, body, kind) in files {
            out.extend_from_slice(&header(name, body.len(), *kind));
            out.extend_from_slice(body);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.extend_from_slice(&[0; 1024]);
        out
    }
    #[test]
    fn tar_index_records_offsets_and_rejects_unsafe_entries() -> Result<(), ImageError> {
        let bytes = tar(&[
            ("oci-layout", b"{}", b'0'),
            ("blobs/sha256/ab", b"hello", b'0'),
        ]);
        let index = tar_index(&mut bytes.as_slice(), bytes.len() as u64)?;
        assert_eq!(
            index["oci-layout"],
            TarEntry {
                offset: 512,
                size: 2
            }
        );
        assert_eq!(
            index["blobs/sha256/ab"],
            TarEntry {
                offset: 1536,
                size: 5
            }
        );
        for bad in [
            tar(&[("../x", b"a", b'0')]),
            tar(&[("link", b"", b'2')]),
            tar(&[("a", b"1", b'0'), ("a", b"2", b'0')]),
        ] {
            assert!(tar_index(&mut bad.as_slice(), bad.len() as u64).is_err());
        }
        let truncated = &bytes[..700];
        assert!(tar_index(&mut &truncated[..], 700).is_err());
        let mut corrupt = bytes.clone();
        corrupt[0] = b'X';
        assert!(tar_index(&mut corrupt.as_slice(), corrupt.len() as u64).is_err());
        Ok(())
    }
    #[test]
    fn platform_check_requires_linux_amd64_and_digest() {
        let config = br#"{"os":"linux","architecture":"amd64"}"#;
        let descriptor = Descriptor {
            digest: format!("sha256:{:x}", Sha256::digest(config)),
            size: config.len() as u64,
        };
        assert!(check_platform(config, &descriptor).is_ok());
        let arm = br#"{"os":"linux","architecture":"arm64"}"#;
        let arm_descriptor = Descriptor {
            digest: format!("sha256:{:x}", Sha256::digest(arm)),
            size: arm.len() as u64,
        };
        assert!(matches!(
            check_platform(arm, &arm_descriptor),
            Err(ImageError::Platform)
        ));
        assert!(check_platform(arm, &descriptor).is_err());
    }
}
