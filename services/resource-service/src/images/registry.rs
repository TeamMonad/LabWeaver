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
    #[serde(rename = "mediaType")]
    media_type: Option<String>,
}
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const ACCEPT_MANIFESTS: &str = concat!(
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json"
);
const OCI_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const DOCKER_MANIFEST_MEDIA_TYPE: &str = "application/vnd.docker.distribution.manifest.v2+json";
const ATTESTATION_TYPE_ANNOTATION: &str = "vnd.docker.reference.type";
const ATTESTATION_MANIFEST_VALUE: &str = "attestation-manifest";
const ATTESTATION_DIGEST_ANNOTATION: &str = "vnd.docker.reference.digest";
const ATTESTATION_LAYER_MEDIA_TYPE: &str = "application/vnd.in-toto+json";
fn is_image_manifest_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        OCI_MANIFEST_MEDIA_TYPE | DOCKER_MANIFEST_MEDIA_TYPE
    )
}
fn verify_manifest_bytes(
    bytes: &[u8],
    digest: &str,
    expected_size: Option<u64>,
) -> Result<(), ImageError> {
    let size = u64::try_from(bytes.len()).map_err(|_| ImageError::Verification)?;
    if !valid_digest(digest)
        || size > MAX_MANIFEST_BYTES
        || expected_size.is_some_and(|expected| expected != size)
        || format!("sha256:{:x}", Sha256::digest(bytes)) != digest
    {
        return Err(ImageError::Verification);
    }
    Ok(())
}
async fn fetch_manifest_bytes(
    client: &reqwest::Client,
    location: &RegistryLocation,
    digest: &str,
    expected_size: Option<u64>,
) -> Result<Vec<u8>, ImageError> {
    if !valid_digest(digest) {
        return Err(ImageError::Verification);
    }
    let limit = expected_size.unwrap_or(MAX_MANIFEST_BYTES);
    if limit > MAX_MANIFEST_BYTES {
        return Err(ImageError::Verification);
    }
    let mut response = client
        .get(location.endpoint(&format!("manifests/{digest}"))?)
        .header(reqwest::header::ACCEPT, ACCEPT_MANIFESTS)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Verification);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
        if u64::try_from(bytes.len() + chunk.len()).unwrap_or(u64::MAX) > limit {
            return Err(ImageError::Verification);
        }
        bytes.extend_from_slice(&chunk);
    }
    verify_manifest_bytes(&bytes, digest, expected_size)?;
    Ok(bytes)
}
pub(super) async fn verified_manifest(
    client: &reqwest::Client,
    location: &RegistryLocation,
    digest: &str,
) -> Result<Vec<u8>, ImageError> {
    let bytes = fetch_manifest_bytes(client, location, digest, None).await?;
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|_| ImageError::Verification)?;
    if manifest["schemaVersion"] != 2
        || manifest["layers"].as_array().is_none_or(Vec::is_empty)
        || manifest.get("manifests").is_some()
        || manifest["mediaType"] == OCI_INDEX_MEDIA_TYPE
    {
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
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageDocument {
    schema_version: u64,
    media_type: String,
    config: Option<Descriptor>,
    layers: Option<Vec<Descriptor>>,
    manifests: Option<Vec<IndexDescriptor>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexDescriptor {
    media_type: String,
    digest: String,
    size: u64,
    platform: Option<Platform>,
    annotations: Option<std::collections::BTreeMap<String, String>>,
}
#[derive(Deserialize)]
struct Platform {
    os: String,
    architecture: String,
}
struct ManifestBody {
    config: Descriptor,
    layers: Vec<Descriptor>,
}
fn parse_document(bytes: &[u8]) -> Result<ImageDocument, ImageError> {
    serde_json::from_slice(bytes).map_err(|_| ImageError::Verification)
}
fn validate_manifest_document(
    document: ImageDocument,
    expected_media_type: Option<&str>,
    attestation: bool,
) -> Result<ManifestBody, ImageError> {
    if document.schema_version != 2
        || !is_image_manifest_media_type(&document.media_type)
        || expected_media_type.is_some_and(|expected| expected != document.media_type.as_str())
        || document.manifests.is_some()
    {
        return Err(ImageError::Verification);
    }
    let config = document.config.ok_or(ImageError::Verification)?;
    if !valid_digest(&config.digest) || config.size > MAX_CONFIG_BYTES {
        return Err(ImageError::Verification);
    }
    let layers = document.layers.ok_or(ImageError::Verification)?;
    if layers.is_empty()
        || layers.iter().any(|layer| !valid_digest(&layer.digest))
        || layers.iter().any(|layer| {
            (layer.media_type.as_deref() == Some(ATTESTATION_LAYER_MEDIA_TYPE)) != attestation
        })
    {
        return Err(ImageError::Verification);
    }
    Ok(ManifestBody { config, layers })
}
fn validate_platform_index(
    document: ImageDocument,
) -> Result<(IndexDescriptor, Option<IndexDescriptor>), ImageError> {
    if document.schema_version != 2
        || document.media_type != OCI_INDEX_MEDIA_TYPE
        || document.config.is_some()
        || document.layers.is_some()
    {
        return Err(ImageError::Verification);
    }
    let entries = document.manifests.ok_or(ImageError::Verification)?;
    if entries.is_empty() || entries.len() > 2 {
        return Err(ImageError::Verification);
    }
    for entry in &entries {
        if entry.media_type != OCI_MANIFEST_MEDIA_TYPE
            || !valid_digest(&entry.digest)
            || entry.size == 0
            || entry.size > MAX_MANIFEST_BYTES
        {
            return Err(ImageError::Verification);
        }
    }
    if entries.len() == 2 && entries[0].digest == entries[1].digest {
        return Err(ImageError::Verification);
    }
    let mut runtime = None;
    let mut proof = None;
    for entry in entries {
        let platform = entry.platform.as_ref().ok_or(ImageError::Verification)?;
        if platform.os == "linux" && platform.architecture == "amd64" {
            let disguised = entry.annotations.as_ref().is_some_and(|annotations| {
                annotations.contains_key(ATTESTATION_TYPE_ANNOTATION)
                    || annotations.contains_key(ATTESTATION_DIGEST_ANNOTATION)
            });
            if disguised {
                return Err(ImageError::Verification);
            }
            if runtime.replace(entry).is_some() {
                return Err(ImageError::Platform);
            }
        } else if platform.os == "unknown" && platform.architecture == "unknown" {
            let annotations = entry.annotations.as_ref().ok_or(ImageError::Verification)?;
            if annotations
                .get(ATTESTATION_TYPE_ANNOTATION)
                .map(String::as_str)
                != Some(ATTESTATION_MANIFEST_VALUE)
            {
                return Err(ImageError::Verification);
            }
            let reference = annotations
                .get(ATTESTATION_DIGEST_ANNOTATION)
                .ok_or(ImageError::Verification)?;
            if !valid_digest(reference) {
                return Err(ImageError::Verification);
            }
            if proof.replace(entry).is_some() {
                return Err(ImageError::Verification);
            }
        } else {
            return Err(ImageError::Platform);
        }
    }
    let runtime = runtime.ok_or(ImageError::Platform)?;
    if proof.as_ref().is_some_and(|proof| {
        proof
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get(ATTESTATION_DIGEST_ANNOTATION))
            .map(String::as_str)
            != Some(runtime.digest.as_str())
    }) {
        return Err(ImageError::Verification);
    }
    Ok((runtime, proof))
}
async fn verify_image_manifest(
    client: &reqwest::Client,
    location: &RegistryLocation,
    manifest: ManifestBody,
) -> Result<u64, ImageError> {
    let mut response = client
        .get(location.endpoint(&format!("blobs/{}", manifest.config.digest))?)
        .send()
        .await
        .map_err(|_| ImageError::Transfer)?;
    if !response.status().is_success() {
        return Err(ImageError::Verification);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ImageError::Transfer)? {
        if u64::try_from(body.len() + chunk.len()).unwrap_or(u64::MAX) > manifest.config.size {
            return Err(ImageError::Verification);
        }
        body.extend_from_slice(&chunk);
    }
    check_platform(&body, &manifest.config)?;
    let mut size = manifest.config.size;
    for layer in &manifest.layers {
        size = size.saturating_add(layer.size);
    }
    Ok(size)
}
async fn verify_platform_index(
    client: &reqwest::Client,
    location: &RegistryLocation,
    document: ImageDocument,
) -> Result<u64, ImageError> {
    let (runtime, proof) = validate_platform_index(document)?;
    let runtime_bytes =
        fetch_manifest_bytes(client, location, &runtime.digest, Some(runtime.size)).await?;
    let runtime_manifest = validate_manifest_document(
        parse_document(&runtime_bytes)?,
        Some(&runtime.media_type),
        false,
    )?;
    if let Some(proof) = proof {
        let bytes = fetch_manifest_bytes(client, location, &proof.digest, Some(proof.size)).await?;
        validate_manifest_document(
            parse_document(&bytes)?,
            Some(&proof.media_type),
            true,
        )?;
    }
    verify_image_manifest(client, location, runtime_manifest).await
}
pub async fn verify_platform_manifest(
    client: &reqwest::Client,
    location: &RegistryLocation,
    digest: &str,
) -> Result<u64, ImageError> {
    let bytes = fetch_manifest_bytes(client, location, digest, None).await?;
    let document = parse_document(&bytes)?;
    if is_image_manifest_media_type(&document.media_type) {
        let manifest = validate_manifest_document(document, None, false)?;
        verify_image_manifest(client, location, manifest).await
    } else if document.media_type == OCI_INDEX_MEDIA_TYPE {
        verify_platform_index(client, location, document).await
    } else {
        Err(ImageError::Verification)
    }
}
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
        let mut value = u64::from(field[0] & 0x7f);
        for byte in &field[1..] {
            value = value.checked_mul(256)?.checked_add(u64::from(*byte))?;
        }
        return Some(value);
    }
    octal(field)
}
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
    use serde_json::{Value, json};
    fn digest(tag: u8) -> String {
        format!("sha256:{}", format!("{tag:02x}").repeat(32))
    }
    fn document(value: Value) -> ImageDocument {
        serde_json::from_value(value).unwrap()
    }
    fn runtime(digest: &str, size: u64) -> Value {
        json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": digest,
            "size": size,
            "platform": {"os": "linux", "architecture": "amd64"}
        })
    }
    fn attestation(digest: &str, size: u64, reference: &str) -> Value {
        json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": digest,
            "size": size,
            "platform": {"os": "unknown", "architecture": "unknown"},
            "annotations": {
                "vnd.docker.reference.type": "attestation-manifest",
                "vnd.docker.reference.digest": reference
            }
        })
    }
    fn index(manifests: Vec<Value>) -> Value {
        json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": manifests
        })
    }
    fn manifest(media_type: &str) -> Value {
        json!({
            "schemaVersion": 2,
            "mediaType": media_type,
            "config": {"digest": digest(2), "size": 128},
            "layers": [{"digest": digest(3), "size": 4096}]
        })
    }
    #[test]
    fn accepts_direct_single_manifests_and_valid_single_platform_index() {
        for media_type in [
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.v2+json",
        ] {
            let value = manifest(media_type);
            let body =
                validate_manifest_document(document(value.clone()), None, false).unwrap();
            assert_eq!(body.config.size, 128);
            assert_eq!(body.layers.len(), 1);
            assert!(
                validate_manifest_document(document(value), Some(media_type), false).is_ok()
            );
        }
        let run = digest(1);
        let proof = digest(4);
        let cases = [
            (vec![runtime(&run, 2048)], false),
            (vec![runtime(&run, 2048), attestation(&proof, 512, &run)], true),
            (vec![attestation(&proof, 512, &run), runtime(&run, 2048)], true),
        ];
        for (manifests, has_proof) in cases {
            let (selected, attestation) =
                validate_platform_index(document(index(manifests))).unwrap();
            assert_eq!(selected.digest, run);
            assert_eq!(attestation.is_some(), has_proof);
        }
    }
    #[test]
    fn rejects_multi_platform_multiple_runnable_and_unbound_attestations() {
        let run = digest(1);
        let other = digest(2);
        let proof = digest(3);
        let arm = json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": other,
            "size": 100,
            "platform": {"os": "linux", "architecture": "arm64"}
        });
        assert!(matches!(
            validate_platform_index(document(index(vec![runtime(&run, 100), arm]))),
            Err(ImageError::Platform)
        ));
        assert!(matches!(
            validate_platform_index(document(index(vec![
                runtime(&run, 100),
                runtime(&other, 100)
            ]))),
            Err(ImageError::Platform)
        ));
        let absent = digest(9);
        for reference in [other.as_str(), absent.as_str()] {
            assert!(matches!(
                validate_platform_index(document(index(vec![
                    runtime(&run, 100),
                    attestation(&proof, 50, reference)
                ]))),
                Err(ImageError::Verification)
            ));
        }
        let bare = json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": proof,
            "size": 50,
            "platform": {"os": "unknown", "architecture": "unknown"}
        });
        assert!(matches!(
            validate_platform_index(document(index(vec![runtime(&run, 100), bare]))),
            Err(ImageError::Verification)
        ));
        let mut wrong_type = attestation(&proof, 50, &run);
        wrong_type["annotations"]["vnd.docker.reference.type"] = json!("other");
        let mut missing_reference = attestation(&proof, 50, &run);
        missing_reference["annotations"]
            .as_object_mut()
            .unwrap()
            .remove("vnd.docker.reference.digest");
        for proof_entry in [wrong_type, missing_reference] {
            assert!(matches!(
                validate_platform_index(document(index(vec![
                    runtime(&run, 100),
                    proof_entry
                ]))),
                Err(ImageError::Verification)
            ));
        }
        let mut disguised = runtime(&run, 100);
        disguised["annotations"] = json!({
            "vnd.docker.reference.type": "attestation-manifest",
            "vnd.docker.reference.digest": run
        });
        assert!(matches!(
            validate_platform_index(document(index(vec![disguised]))),
            Err(ImageError::Verification)
        ));
    }
    #[test]
    fn rejects_extra_proofs_and_disguised_attestation_layers() {
        let run = digest(1);
        let proof = digest(4);
        let extra = digest(5);
        assert!(matches!(
            validate_platform_index(document(index(vec![
                runtime(&run, 100),
                attestation(&proof, 50, &run),
                attestation(&extra, 50, &run),
            ]))),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_platform_index(document(index(vec![
                attestation(&proof, 50, &run),
                attestation(&extra, 50, &run),
            ]))),
            Err(ImageError::Verification)
        ));
        let media_type = "application/vnd.oci.image.manifest.v1+json";
        let mut proof_manifest = manifest(media_type);
        proof_manifest["layers"][0]["mediaType"] = json!("application/vnd.in-toto+json");
        assert!(
            validate_manifest_document(document(proof_manifest.clone()), Some(media_type), true)
                .is_ok()
        );
        assert!(matches!(
            validate_manifest_document(document(proof_manifest), Some(media_type), false),
            Err(ImageError::Verification)
        ));
        let mut disguised = manifest(media_type);
        disguised["layers"][0]["mediaType"] =
            json!("application/vnd.oci.image.layer.v1.tar+gzip");
        assert!(matches!(
            validate_manifest_document(document(disguised), Some(media_type), true),
            Err(ImageError::Verification)
        ));
        let mut image = manifest(media_type);
        image["layers"][0]["mediaType"] = json!("application/vnd.oci.image.layer.v1.tar+gzip");
        assert!(validate_manifest_document(document(image), Some(media_type), false).is_ok());
    }
    #[test]
    fn rejects_mixed_nested_invalid_metadata_and_sizes() {
        let run = digest(1);
        let proof = digest(2);
        let mut mixed_index = index(vec![runtime(&run, 100)]);
        mixed_index["layers"] = json!([]);
        assert!(matches!(
            validate_platform_index(document(mixed_index)),
            Err(ImageError::Verification)
        ));
        let mut bad_schema = index(vec![runtime(&run, 100)]);
        bad_schema["schemaVersion"] = json!(1);
        assert!(matches!(
            validate_platform_index(document(bad_schema)),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_platform_index(document(index(vec![]))),
            Err(ImageError::Verification)
        ));
        let mut nested = index(vec![runtime(&run, 100)]);
        nested["manifests"][0]["mediaType"] = json!("application/vnd.oci.image.index.v1+json");
        assert!(matches!(
            validate_platform_index(document(nested)),
            Err(ImageError::Verification)
        ));
        let mut docker_child = index(vec![runtime(&run, 100)]);
        docker_child["manifests"][0]["mediaType"] =
            json!("application/vnd.docker.distribution.manifest.v2+json");
        assert!(matches!(
            validate_platform_index(document(docker_child)),
            Err(ImageError::Verification)
        ));
        for size in [0, MAX_MANIFEST_BYTES + 1] {
            assert!(matches!(
                validate_platform_index(document(index(vec![runtime(&run, size)]))),
                Err(ImageError::Verification)
            ));
        }
        assert!(matches!(
            validate_platform_index(document(index(vec![runtime("sha256:abc", 100)]))),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_platform_index(document(index(vec![
                runtime(&run, 100),
                attestation(&run, 50, &run)
            ]))),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_platform_index(document(index(vec![
                runtime(&run, 100),
                attestation(&proof, 50, "sha256:00")
            ]))),
            Err(ImageError::Verification)
        ));
        let mut mixed_manifest = manifest("application/vnd.oci.image.manifest.v1+json");
        mixed_manifest["manifests"] = json!([]);
        assert!(matches!(
            validate_manifest_document(document(mixed_manifest), None, false),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_manifest_document(
                document(manifest(
                    "application/vnd.docker.distribution.manifest.v2+json"
                )),
                Some("application/vnd.oci.image.manifest.v1+json"),
                false
            ),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_manifest_document(
                document(json!({
                    "schemaVersion": 2,
                    "mediaType": "application/vnd.oci.image.index.v1+json",
                    "manifests": []
                })),
                Some("application/vnd.oci.image.manifest.v1+json"),
                false
            ),
            Err(ImageError::Verification)
        ));
        let mut empty_layers = manifest("application/vnd.oci.image.manifest.v1+json");
        empty_layers["layers"] = json!([]);
        assert!(matches!(
            validate_manifest_document(document(empty_layers), None, false),
            Err(ImageError::Verification)
        ));
        let mut bad_layer = manifest("application/vnd.oci.image.manifest.v1+json");
        bad_layer["layers"][0]["digest"] = json!("sha256:xyz");
        assert!(matches!(
            validate_manifest_document(document(bad_layer), None, false),
            Err(ImageError::Verification)
        ));
        let mut bad_config = manifest("application/vnd.oci.image.manifest.v1+json");
        bad_config["config"]["size"] = json!(MAX_CONFIG_BYTES + 1);
        assert!(matches!(
            validate_manifest_document(document(bad_config), None, false),
            Err(ImageError::Verification)
        ));
        let mut bad_schema_manifest = manifest("application/vnd.oci.image.manifest.v1+json");
        bad_schema_manifest["schemaVersion"] = json!(1);
        assert!(matches!(
            validate_manifest_document(document(bad_schema_manifest), None, false),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            validate_platform_index(document(manifest(
                "application/vnd.oci.image.manifest.v1+json"
            ))),
            Err(ImageError::Verification)
        ));
    }
    #[test]
    fn rejects_invalid_json_and_missing_fields() {
        assert!(matches!(parse_document(b"{"), Err(ImageError::Verification)));
        assert!(matches!(
            parse_document(br#"{"schemaVersion":2}"#),
            Err(ImageError::Verification)
        ));
    }
    #[test]
    fn verifies_manifest_digest_size_limit_and_runtime_config() {
        let bytes = br#"{"schemaVersion":2}"#;
        let sha = format!("sha256:{:x}", Sha256::digest(bytes));
        let size = u64::try_from(bytes.len()).unwrap();
        assert!(verify_manifest_bytes(bytes, &sha, None).is_ok());
        assert!(verify_manifest_bytes(bytes, &sha, Some(size)).is_ok());
        assert!(matches!(
            verify_manifest_bytes(bytes, &sha, Some(size + 1)),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            verify_manifest_bytes(bytes, &format!("sha256:{}", "0".repeat(64)), Some(size)),
            Err(ImageError::Verification)
        ));
        assert!(matches!(
            verify_manifest_bytes(bytes, "sha256:abcd", None),
            Err(ImageError::Verification)
        ));
        let oversized = vec![0_u8; usize::try_from(MAX_MANIFEST_BYTES).unwrap() + 1];
        let oversized_sha = format!("sha256:{:x}", Sha256::digest(&oversized));
        assert!(matches!(
            verify_manifest_bytes(&oversized, &oversized_sha, None),
            Err(ImageError::Verification)
        ));
        let config = br#"{"os":"linux","architecture":"amd64"}"#;
        let descriptor = Descriptor {
            digest: format!("sha256:{:x}", Sha256::digest(config)),
            size: u64::try_from(config.len()).unwrap(),
            media_type: None,
        };
        assert!(check_platform(config, &descriptor).is_ok());
        let wrong_size = Descriptor {
            digest: descriptor.digest.clone(),
            size: descriptor.size + 1,
            media_type: None,
        };
        assert!(matches!(
            check_platform(config, &wrong_size),
            Err(ImageError::Verification)
        ));
        let arm = br#"{"os":"linux","architecture":"arm64"}"#;
        let arm_descriptor = Descriptor {
            digest: format!("sha256:{:x}", Sha256::digest(arm)),
            size: u64::try_from(arm.len()).unwrap(),
            media_type: None,
        };
        assert!(matches!(
            check_platform(arm, &arm_descriptor),
            Err(ImageError::Platform)
        ));
    }
}
