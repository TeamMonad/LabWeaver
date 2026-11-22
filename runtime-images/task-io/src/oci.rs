//! OCI image-layout conversion for image import Jobs.
//!
//! Inputs are untrusted archives. Nothing is extracted: members are located by their data
//! offsets and streamed into a single uncompressed OCI image-layout tar (`layout.tar`),
//! verifying every blob digest on the way. Failure reasons are fixed strings.
use crate::{Error, Receipt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const OCI_LAYER: &str = "application/vnd.oci.image.layer.v1.tar";
const OCI_LAYER_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const OCI_LAYER_ZSTD: &str = "application/vnd.oci.image.layer.v1.tar+zstd";
const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_CONFIG: &str = "application/vnd.docker.container.image.v1+json";
const METADATA_LIMIT: u64 = 8 * 1024 * 1024;
const MAX_LAYERS: usize = 256;
const MAX_ENTRIES: usize = 1_000_000;
const MAX_INDEX_DEPTH: usize = 4;

/// Validation failure with a fixed, input-free reason.
#[derive(Debug)]
pub struct Rejected(pub &'static str);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Rejected {}

fn reject<T>(reason: &'static str) -> Result<T, Error> {
    Err(Rejected(reason).into())
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    digest
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn is_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest_hex(digest: &str) -> Result<String, Error> {
    match digest.strip_prefix("sha256:") {
        Some(value) if is_hex(value) => Ok(value.to_owned()),
        _ => reject("digest must be sha256 with 64 lowercase hex characters"),
    }
}

struct HashReader<R> {
    inner: R,
    hash: Sha256,
    size: u64,
}
impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.hash.update(&buffer[..count]);
        self.size += u64::try_from(count).map_err(io::Error::other)?;
        Ok(count)
    }
}
fn hashing<R>(inner: R) -> HashReader<R> {
    HashReader {
        inner,
        hash: Sha256::new(),
        size: 0,
    }
}

struct HashWriter<W> {
    inner: W,
    hash: Sha256,
    size: u64,
}
impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(buffer)?;
        self.hash.update(&buffer[..count]);
        self.size += u64::try_from(count).map_err(io::Error::other)?;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Root-relative member name; absolute, parent and non-UTF-8 names are rejected.
fn member(path: &Path) -> Result<Vec<String>, Error> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or(Rejected("non-UTF-8 archive member name"))?
                    .to_owned(),
            ),
            Component::CurDir => {}
            _ => return reject("absolute or parent archive member path"),
        }
    }
    Ok(parts)
}

/// Lexically resolve a symlink target relative to the link's directory, inside the root.
fn link_target(link: &[String], target: &Path) -> Result<String, Error> {
    let mut parts: Vec<String> = link[..link.len().saturating_sub(1)].to_vec();
    for component in target.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or(Rejected("non-UTF-8 archive link target"))?
                    .to_owned(),
            ),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return reject("archive link escapes the archive root");
                }
            }
            _ => return reject("absolute archive link target"),
        }
    }
    Ok(parts.join("/"))
}

#[derive(Default)]
struct Inventory {
    /// Regular members: (data offset, size).
    files: BTreeMap<String, (u64, u64)>,
    /// Symbolic and hard links, already resolved to root-relative names.
    links: BTreeMap<String, String>,
}
impl Inventory {
    fn read(path: &Path) -> Result<Self, Error> {
        let mut inventory = Self::default();
        let mut archive = tar::Archive::new(File::open(path)?);
        for (count, entry) in archive.entries_with_seek()?.enumerate() {
            if count >= MAX_ENTRIES {
                return reject("archive has too many members");
            }
            let entry = entry?;
            let kind = entry.header().entry_type();
            let parts = member(&entry.path()?)?;
            if kind.is_dir() {
                continue;
            }
            if parts.is_empty() {
                return reject("archive member without a name");
            }
            let name = parts.join("/");
            if inventory.files.contains_key(&name) || inventory.links.contains_key(&name) {
                return reject("duplicate archive member");
            }
            if kind.is_file() {
                inventory
                    .files
                    .insert(name, (entry.raw_file_position(), entry.size()));
            } else if kind.is_symlink() || kind.is_hard_link() {
                let target = entry
                    .link_name()?
                    .ok_or(Rejected("archive link without target"))?;
                let resolved = if kind.is_symlink() {
                    link_target(&parts, &target)?
                } else {
                    member(&target)?.join("/")
                };
                inventory.links.insert(name, resolved);
            } else {
                return reject("unsupported archive member type");
            }
        }
        Ok(inventory)
    }
    fn contains(&self, name: &str) -> bool {
        self.files.contains_key(name) || self.links.contains_key(name)
    }
    fn resolve(&self, name: &str) -> Result<(u64, u64), Error> {
        let mut current = name;
        for _ in 0..8 {
            if let Some(found) = self.files.get(current) {
                return Ok(*found);
            }
            current = self
                .links
                .get(current)
                .ok_or(Rejected("missing archive member"))?;
        }
        reject("archive link chain too long")
    }
}

struct Archive<'a> {
    path: &'a Path,
    inventory: Inventory,
}
impl Archive<'_> {
    fn small(&self, name: &str) -> Result<Vec<u8>, Error> {
        let (offset, size) = self.inventory.resolve(name)?;
        if size > METADATA_LIMIT {
            return reject("metadata member too large");
        }
        let mut file = File::open(self.path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::with_capacity(usize::try_from(size)?);
        file.take(size).read_to_end(&mut bytes)?;
        if u64::try_from(bytes.len())? != size {
            return reject("truncated archive member");
        }
        Ok(bytes)
    }
    fn verified(&self, descriptor: &Descriptor) -> Result<Vec<u8>, Error> {
        let bytes = self.small(&format!("blobs/sha256/{}", descriptor.hex))?;
        if u64::try_from(bytes.len())? != descriptor.size
            || hex(Sha256::digest(&bytes)) != descriptor.hex
        {
            return reject("metadata blob does not match its descriptor");
        }
        Ok(bytes)
    }
}

struct Descriptor {
    media_type: String,
    hex: String,
    size: u64,
}
fn descriptor(value: &Value) -> Result<Descriptor, Error> {
    if value.get("urls").is_some() {
        return reject("descriptor references external urls");
    }
    Ok(Descriptor {
        media_type: value["mediaType"]
            .as_str()
            .ok_or(Rejected("descriptor without mediaType"))?
            .to_owned(),
        hex: digest_hex(
            value["digest"]
                .as_str()
                .ok_or(Rejected("descriptor without digest"))?,
        )?,
        size: value["size"]
            .as_u64()
            .ok_or(Rejected("descriptor without size"))?,
    })
}

fn layer_type(media_type: &str) -> Result<&'static str, Error> {
    match media_type {
        OCI_LAYER | "application/vnd.docker.image.rootfs.diff.tar" => Ok(OCI_LAYER),
        OCI_LAYER_GZIP | "application/vnd.docker.image.rootfs.diff.tar.gzip" => Ok(OCI_LAYER_GZIP),
        OCI_LAYER_ZSTD => Ok(OCI_LAYER_ZSTD),
        other if other.contains("foreign") || other.contains("nondistributable") => {
            reject("foreign or nondistributable layer")
        }
        _ => reject("unsupported layer media type"),
    }
}

fn parse(bytes: &[u8]) -> Result<Value, Error> {
    serde_json::from_slice(bytes).map_err(|_| Rejected("invalid JSON metadata").into())
}

/// Require a linux/amd64 config whose `rootfs.diff_ids` matches the layer count.
fn diff_ids(config: &[u8], layers: usize) -> Result<Vec<String>, Error> {
    let config = parse(config)?;
    if config["os"] != "linux" || config["architecture"] != "amd64" {
        return reject("image is not linux/amd64");
    }
    let ids = config["rootfs"]["diff_ids"]
        .as_array()
        .ok_or(Rejected("config without rootfs.diff_ids"))?;
    if ids.len() != layers {
        return reject("config diff_ids do not match the layers");
    }
    ids.iter()
        .map(|id| digest_hex(id.as_str().ok_or(Rejected("invalid diff_id"))?))
        .collect()
}

enum Source {
    Member(u64),
    File(PathBuf),
}
struct Layer {
    media_type: &'static str,
    hex: String,
    size: u64,
    source: Source,
}
struct Image {
    config: Vec<u8>,
    layers: Vec<Layer>,
}

/// Index entries never imported: `BuildKit` attestations (by reference-type annotation or the
/// containerd subject link Docker 29 writes for `--platform` saves) and any explicitly
/// declared platform other than linux/amd64. Docker 29 keeps the whole upstream index but
/// only the local platform's blobs, so skipped entries must not be resolved at all.
fn skipped(value: &Value) -> bool {
    let annotations = &value["annotations"];
    let platform = &value["platform"];
    annotations["vnd.docker.reference.type"] == "attestation-manifest"
        || annotations.get("io.containerd.manifest.subject").is_some()
        || (platform.is_object()
            && (platform["os"] != "linux" || platform["architecture"] != "amd64"))
}

fn from_oci(archive: &Archive<'_>) -> Result<Image, Error> {
    if parse(&archive.small("oci-layout")?)?["imageLayoutVersion"] != "1.0.0" {
        return reject("unsupported OCI layout version");
    }
    let index = parse(&archive.small("index.json")?)?;
    let mut queue: Vec<(Value, usize)> = index["manifests"]
        .as_array()
        .ok_or(Rejected("index without manifests"))?
        .iter()
        .map(|d| (d.clone(), 0))
        .collect();
    // Keyed by manifest digest: several tags of one image are one platform.
    let mut images: BTreeMap<String, (Value, Vec<u8>)> = BTreeMap::new();
    while let Some((value, depth)) = queue.pop() {
        if skipped(&value) {
            continue;
        }
        let found = descriptor(&value)?;
        match found.media_type.as_str() {
            OCI_INDEX | DOCKER_LIST => {
                if depth >= MAX_INDEX_DEPTH {
                    return reject("image index nesting too deep");
                }
                let nested = parse(&archive.verified(&found)?)?;
                for child in nested["manifests"]
                    .as_array()
                    .ok_or(Rejected("index without manifests"))?
                {
                    queue.push((child.clone(), depth + 1));
                }
            }
            OCI_MANIFEST | DOCKER_MANIFEST => {
                if images.contains_key(&found.hex) {
                    continue;
                }
                let manifest = parse(&archive.verified(&found)?)?;
                let config = descriptor(&manifest["config"])?;
                if config.media_type != OCI_CONFIG && config.media_type != DOCKER_CONFIG {
                    return reject("unsupported config media type");
                }
                let config = archive.verified(&config)?;
                let platform = parse(&config)?;
                // Attestation manifests without annotations still carry an unknown/unknown config.
                if platform["os"] == "unknown" && platform["architecture"] == "unknown" {
                    continue;
                }
                images.insert(found.hex, (manifest, config));
            }
            _ => return reject("unsupported manifest media type"),
        }
    }
    let mut images = images.into_values();
    let (Some((manifest, config)), None) = (images.next(), images.next()) else {
        return reject("archive must contain exactly one image platform (linux/amd64)");
    };
    let entries = manifest["layers"]
        .as_array()
        .ok_or(Rejected("manifest without layers"))?;
    if entries.is_empty() || entries.len() > MAX_LAYERS {
        return reject("image must have 1..=256 layers");
    }
    diff_ids(&config, entries.len())?;
    let mut layers = Vec::with_capacity(entries.len());
    for entry in entries {
        let found = descriptor(entry)?;
        let media_type = layer_type(&found.media_type)?;
        let (offset, size) = archive
            .inventory
            .resolve(&format!("blobs/sha256/{}", found.hex))?;
        if size != found.size {
            return reject("layer size does not match its descriptor");
        }
        layers.push(Layer {
            media_type,
            hex: found.hex,
            size,
            source: Source::Member(offset),
        });
    }
    Ok(Image { config, layers })
}

fn from_docker(archive: &Archive<'_>) -> Result<Image, Error> {
    let manifest = parse(&archive.small("manifest.json")?)?;
    let [entry] = manifest
        .as_array()
        .ok_or(Rejected("invalid docker manifest.json"))?
        .as_slice()
    else {
        return reject("docker archive must contain exactly one image");
    };
    if let Some(sources) = entry.get("LayerSources") {
        for source in sources
            .as_object()
            .ok_or(Rejected("invalid LayerSources"))?
            .values()
        {
            layer_type(&descriptor(source)?.media_type)?;
        }
    }
    let name = |value: &Value| -> Result<String, Error> {
        Ok(member(Path::new(
            value
                .as_str()
                .ok_or(Rejected("invalid docker archive path"))?,
        ))?
        .join("/"))
    };
    let config = archive.small(&name(&entry["Config"])?)?;
    let names = entry["Layers"]
        .as_array()
        .ok_or(Rejected("docker manifest without Layers"))?;
    if names.is_empty() || names.len() > MAX_LAYERS {
        return reject("image must have 1..=256 layers");
    }
    let ids = diff_ids(&config, names.len())?;
    let mut layers = Vec::with_capacity(names.len());
    for (layer, id) in names.iter().zip(ids) {
        // Legacy layers are uncompressed tars: their digest must equal the diff_id.
        let (offset, size) = archive.inventory.resolve(&name(layer)?)?;
        layers.push(Layer {
            media_type: OCI_LAYER,
            hex: id,
            size,
            source: Source::Member(offset),
        });
    }
    Ok(Image { config, layers })
}

fn header(size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_size(size);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    header
}

fn write_layout(
    output: &Path,
    archive: Option<&Path>,
    image: &Image,
) -> Result<Vec<Receipt>, Error> {
    let config_hex = hex(Sha256::digest(&image.config));
    let layers: Vec<Value> = image
        .layers
        .iter()
        .map(|l| json!({"mediaType": l.media_type, "digest": format!("sha256:{}", l.hex), "size": l.size}))
        .collect();
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_MANIFEST,
        "config": {"mediaType": OCI_CONFIG, "digest": format!("sha256:{config_hex}"), "size": image.config.len()},
        "layers": layers,
    }))?;
    let manifest_hex = hex(Sha256::digest(&manifest));
    let index = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_INDEX,
        "manifests": [{"mediaType": OCI_MANIFEST, "digest": format!("sha256:{manifest_hex}"),
            "size": manifest.len(), "platform": {"architecture": "amd64", "os": "linux"}}],
    }))?;
    fs::create_dir_all(output)?;
    let partial = output.join("layout.tar.partial");
    let written = (|| -> Result<(u64, String), Error> {
        let mut builder = tar::Builder::new(HashWriter {
            inner: File::create(&partial)?,
            hash: Sha256::new(),
            size: 0,
        });
        let small: [(&str, &[u8]); 3] = [
            ("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#),
            ("index.json", &index),
            (&format!("blobs/sha256/{config_hex}"), &image.config),
        ];
        for (name, bytes) in small {
            builder.append_data(&mut header(u64::try_from(bytes.len())?), name, bytes)?;
        }
        let mut done = BTreeSet::from([config_hex.clone()]);
        for layer in &image.layers {
            if !done.insert(layer.hex.clone()) {
                continue;
            }
            let file = match &layer.source {
                Source::Member(offset) => {
                    let mut file = File::open(archive.ok_or(Rejected("missing source archive"))?)?;
                    file.seek(SeekFrom::Start(*offset))?;
                    file
                }
                Source::File(path) => File::open(path)?,
            };
            let mut reader = hashing(file.take(layer.size));
            builder.append_data(
                &mut header(layer.size),
                format!("blobs/sha256/{}", layer.hex),
                &mut reader,
            )?;
            if reader.size != layer.size || hex(reader.hash.finalize()) != layer.hex {
                return reject("layer content does not match its digest");
            }
        }
        if done.insert(manifest_hex.clone()) {
            builder.append_data(
                &mut header(u64::try_from(manifest.len())?),
                format!("blobs/sha256/{manifest_hex}"),
                manifest.as_slice(),
            )?;
        }
        let writer = builder.into_inner()?;
        writer.inner.sync_all()?;
        Ok((writer.size, hex(writer.hash.finalize())))
    })();
    match written {
        Ok((size, sha256)) => {
            fs::rename(&partial, output.join("layout.tar"))?;
            Ok(vec![
                Receipt {
                    path: "layout.tar".into(),
                    size,
                    sha256,
                    virtual_size: None,
                },
                Receipt {
                    path: format!("blobs/sha256/{manifest_hex}"),
                    size: u64::try_from(manifest.len())?,
                    sha256: manifest_hex,
                    virtual_size: None,
                },
            ])
        }
        Err(error) => {
            let _ = fs::remove_file(&partial);
            Err(error)
        }
    }
}

/// Validate a `docker save` or OCI-layout tar holding exactly one linux/amd64 image and
/// write `<output>/layout.tar`. Returns receipts for the tar and its manifest blob.
///
/// # Errors
/// Returns [`Rejected`] for foreign layers, external URLs, other platforms, unsafe member
/// names or digest mismatches, and I/O errors for unreadable input.
pub fn check(input: &Path, output: &Path) -> Result<Vec<Receipt>, Error> {
    let archive = Archive {
        path: input,
        inventory: Inventory::read(input)?,
    };
    let image =
        if archive.inventory.contains("index.json") && archive.inventory.contains("oci-layout") {
            from_oci(&archive)?
        } else if archive.inventory.contains("manifest.json") {
            from_docker(&archive)?
        } else {
            return reject("neither an OCI image layout nor a docker save archive");
        };
    write_layout(output, Some(input), &image)
}

/// Verify `rootfs.tar.xz` against `expected` (lowercase SHA256 hex) and package it as a
/// single uncompressed-layer linux/amd64 image in `<output>/layout.tar`.
///
/// # Errors
/// Returns [`Rejected`] for a digest mismatch, invalid xz/tar data or unsafe member names.
pub fn from_rootfs(rootfs: &Path, expected: &str, output: &Path) -> Result<Vec<Receipt>, Error> {
    if !is_hex(expected) {
        return reject("expected sha256 must be 64 lowercase hex characters");
    }
    let mut digest = Sha256::new();
    io::copy(&mut File::open(rootfs)?, &mut digest)?;
    if hex(digest.finalize()) != expected {
        return reject("rootfs sha256 does not match");
    }
    fs::create_dir_all(output)?;
    let staged = output.join("rootfs.tar.partial");
    let result = (|| -> Result<Vec<Receipt>, Error> {
        let mut child = Command::new("xz")
            .args(["-dc", "--"])
            .arg(rootfs)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut reader = hashing(
            child
                .stdout
                .take()
                .ok_or(Rejected("xz output unavailable"))?,
        );
        io::copy(&mut reader, &mut File::create(&staged)?)?;
        if !child.wait()?.success() {
            return reject("rootfs is not valid xz data");
        }
        let (size, diff) = (reader.size, hex(reader.hash.finalize()));
        let mut entries = 0_usize;
        for entry in tar::Archive::new(File::open(&staged)?).entries_with_seek()? {
            member(&entry?.path()?)?;
            entries += 1;
        }
        if entries == 0 {
            return reject("rootfs tar is empty");
        }
        let config = serde_json::to_vec(&json!({
            "architecture": "amd64",
            "os": "linux",
            "config": {"Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"], "Cmd": ["/bin/sh"]},
            "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{diff}")]},
            "history": [{"created_by": "lw-task-io oci-from-rootfs"}],
        }))?;
        let layer = Layer {
            media_type: OCI_LAYER,
            hex: diff,
            size,
            source: Source::File(staged.clone()),
        };
        write_layout(
            output,
            None,
            &Image {
                config,
                layers: vec![layer],
            },
        )
    })();
    let _ = fs::remove_file(&staged);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_of(entries: &[(&str, &[u8])], links: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, bytes) in entries {
            builder.append_data(&mut header(u64::try_from(bytes.len())?), name, *bytes)?;
        }
        for (name, target) in links {
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            builder.append_link(&mut link, name, target)?;
        }
        Ok(builder.into_inner()?)
    }

    fn layer() -> Result<Vec<u8>, Error> {
        tar_of(&[("etc/alpine-release", b"3.21.0\n")], &[])
    }

    fn config(arch: &str, diff: &str, count: usize) -> Vec<u8> {
        let ids: Vec<String> = (0..count).map(|_| format!("sha256:{diff}")).collect();
        json!({"os":"linux","architecture":arch,"rootfs":{"type":"layers","diff_ids":ids}})
            .to_string()
            .into_bytes()
    }

    fn layout(path: &Path) -> Result<BTreeMap<String, Vec<u8>>, Error> {
        let mut found = BTreeMap::new();
        for entry in tar::Archive::new(File::open(path)?).entries()? {
            let mut entry = entry?;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            found.insert(entry.path()?.to_string_lossy().into_owned(), bytes);
        }
        Ok(found)
    }

    #[test]
    fn docker_save_with_shared_symlinked_layer_becomes_layout() -> Result<(), Error> {
        let work = tempfile::tempdir()?;
        let layer = layer()?;
        let diff = hex(Sha256::digest(&layer));
        let manifest =
            json!([{"Config":"c.json","RepoTags":["x:1"],"Layers":["a/layer.tar","b/layer.tar"]}])
                .to_string();
        let input = work.path().join("save.tar");
        fs::write(
            &input,
            tar_of(
                &[
                    ("manifest.json", manifest.as_bytes()),
                    ("c.json", &config("amd64", &diff, 2)),
                    ("a/layer.tar", &layer),
                ],
                &[("b/layer.tar", "../a/layer.tar")],
            )?,
        )?;
        let receipts = check(&input, &work.path().join("out"))?;
        let tar_path = work.path().join("out/layout.tar");
        assert_eq!(
            receipts[0].sha256,
            hex(Sha256::digest(fs::read(&tar_path)?))
        );
        let files = layout(&tar_path)?;
        assert_eq!(files[&format!("blobs/sha256/{diff}")], layer);
        let manifest = parse(&files[&receipts[1].path])?;
        assert_eq!(manifest["layers"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            parse(&files["index.json"])?["manifests"][0]["platform"]["architecture"],
            "amd64"
        );
        Ok(())
    }

    #[test]
    fn rejects_other_platforms_foreign_layers_urls_and_traversal() -> Result<(), Error> {
        let work = tempfile::tempdir()?;
        let layer = layer()?;
        let diff = hex(Sha256::digest(&layer));
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("arm64", tar_of(&[("manifest.json", br#"[{"Config":"c","Layers":["l"]}]"#), ("c", &config("arm64", &diff, 1)), ("l", &layer)], &[])?),
            ("foreign", tar_of(&[("manifest.json", format!(r#"[{{"Config":"c","Layers":["l"],"LayerSources":{{"sha256:{diff}":{{"mediaType":"application/vnd.docker.image.rootfs.foreign.diff.tar.gzip","size":1,"digest":"sha256:{diff}"}}}}}}]"#).as_bytes()), ("c", &config("amd64", &diff, 1)), ("l", &layer)], &[])?),
            ("urls", tar_of(&[("manifest.json", format!(r#"[{{"Config":"c","Layers":["l"],"LayerSources":{{"sha256:{diff}":{{"mediaType":"application/vnd.oci.image.layer.v1.tar","size":1,"digest":"sha256:{diff}","urls":["http://x"]}}}}}}]"#).as_bytes()), ("c", &config("amd64", &diff, 1)), ("l", &layer)], &[])?),
            ("escape", tar_of(&[("manifest.json", br#"[{"Config":"c","Layers":["l"]}]"#), ("c", &config("amd64", &diff, 1))], &[("l", "../../etc/passwd")])?),
            ("digest", tar_of(&[("manifest.json", br#"[{"Config":"c","Layers":["l"]}]"#), ("c", &config("amd64", &"0".repeat(64), 1)), ("l", &layer)], &[])?),
        ];
        for (label, bytes) in cases {
            let input = work.path().join(format!("{label}.tar"));
            fs::write(&input, bytes)?;
            let output = work.path().join(label);
            assert!(check(&input, &output).is_err(), "{label} accepted");
            assert!(!output.join("layout.tar").exists(), "{label} left output");
        }
        Ok(())
    }

    #[test]
    fn oci_layout_requires_single_amd64_manifest_and_verifies_blobs() -> Result<(), Error> {
        let work = tempfile::tempdir()?;
        let layer = layer()?;
        let diff = hex(Sha256::digest(&layer));
        let image = |arch: &str| -> Result<(Vec<u8>, Vec<u8>, String), Error> {
            let config = config(arch, &diff, 1);
            let manifest = json!({"schemaVersion":2,"mediaType":OCI_MANIFEST,
                "config":{"mediaType":OCI_CONFIG,"digest":format!("sha256:{}",hex(Sha256::digest(&config))),"size":config.len()},
                "layers":[{"mediaType":OCI_LAYER,"digest":format!("sha256:{diff}"),"size":layer.len()}]}).to_string().into_bytes();
            let digest = hex(Sha256::digest(&manifest));
            Ok((config, manifest, digest))
        };
        let (amd_config, amd_manifest, amd) = image("amd64")?;
        let (arm_config, arm_manifest, arm) = image("arm64")?;
        let descriptor = |digest: &str, size: usize| json!({"mediaType":OCI_MANIFEST,"digest":format!("sha256:{digest}"),"size":size});
        let blob = |bytes: &[u8]| format!("blobs/sha256/{}", hex(Sha256::digest(bytes)));
        for (label, manifests) in [
            ("single", vec![descriptor(&amd, amd_manifest.len())]),
            (
                "multi",
                vec![
                    descriptor(&amd, amd_manifest.len()),
                    descriptor(&arm, arm_manifest.len()),
                ],
            ),
        ] {
            let index = json!({"schemaVersion":2,"manifests":manifests}).to_string();
            let names = [
                blob(&amd_config),
                blob(&amd_manifest),
                blob(&arm_config),
                blob(&arm_manifest),
                blob(&layer),
            ];
            let input = work.path().join(format!("{label}.tar"));
            fs::write(
                &input,
                tar_of(
                    &[
                        ("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#),
                        ("index.json", index.as_bytes()),
                        (&names[0], &amd_config),
                        (&names[1], &amd_manifest),
                        (&names[2], &arm_config),
                        (&names[3], &arm_manifest),
                        (&names[4], &layer),
                    ],
                    &[],
                )?,
            )?;
            let result = check(&input, &work.path().join(label));
            assert_eq!(result.is_ok(), label == "single", "{label}");
        }
        Ok(())
    }

    #[test]
    fn rootfs_xz_is_digest_checked_and_packaged() -> Result<(), Error> {
        let work = tempfile::tempdir()?;
        let rootfs = work.path().join("rootfs.tar.xz");
        let mut xz = Command::new("xz")
            .args(["-zc"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        xz.stdin.take().ok_or("stdin")?.write_all(&layer()?)?;
        let compressed = xz.wait_with_output()?;
        fs::write(&rootfs, &compressed.stdout)?;
        let sha = hex(Sha256::digest(&compressed.stdout));
        assert!(from_rootfs(&rootfs, &"0".repeat(64), &work.path().join("bad")).is_err());
        assert!(!work.path().join("bad/layout.tar").exists());
        let receipts = from_rootfs(&rootfs, &sha, &work.path().join("ok"))?;
        let files = layout(&work.path().join("ok/layout.tar"))?;
        let manifest = parse(&files[&receipts[1].path])?;
        let diff = digest_hex(manifest["layers"][0]["digest"].as_str().ok_or("digest")?)?;
        assert_eq!(files[&format!("blobs/sha256/{diff}")], layer()?);
        assert!(!work.path().join("ok/rootfs.tar.partial").exists());
        Ok(())
    }

    /// The two shapes Docker 29 (containerd image store) writes for `docker save`.
    #[test]
    #[allow(clippy::too_many_lines, reason = "builds three archive shapes inline")]
    fn docker29_save_archives_skip_attestations_and_absent_platforms() -> Result<(), Error> {
        let work = tempfile::tempdir()?;
        let layer = layer()?;
        let diff = hex(Sha256::digest(&layer));
        let sha = |bytes: &[u8]| hex(Sha256::digest(bytes));
        let blob = |bytes: &[u8]| format!("blobs/sha256/{}", sha(bytes));
        let manifest_of = |config: &[u8], layer_type: &str, layer: &[u8]| {
            json!({"schemaVersion":2,"mediaType":OCI_MANIFEST,
                "config":{"mediaType":OCI_CONFIG,"digest":format!("sha256:{}",sha(config)),"size":config.len()},
                "layers":[{"mediaType":layer_type,"digest":format!("sha256:{}",sha(layer)),"size":layer.len()}]})
            .to_string()
            .into_bytes()
        };
        let amd_config = config("amd64", &diff, 1);
        let amd_manifest = manifest_of(&amd_config, OCI_LAYER, &layer);
        let statement = br#"{"_type":"https://in-toto.io/Statement/v0.1"}"#;
        let attestation_config = json!({"os":"unknown","architecture":"unknown","rootfs":{"type":"layers","diff_ids":[format!("sha256:{}",sha(statement))]}}).to_string().into_bytes();
        let attestation = manifest_of(
            &attestation_config,
            "application/vnd.in-toto+json",
            statement,
        );
        let reference = |bytes: &[u8], extra: Value| {
            let mut value = json!({"mediaType":OCI_MANIFEST,"digest":format!("sha256:{}",sha(bytes)),"size":bytes.len()});
            if let (Some(target), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
                target.extend(extra.clone());
            }
            value
        };
        let amd_platform = json!({"platform":{"architecture":"amd64","os":"linux"}});
        // Full save: index.json -> upstream multi-platform index; only amd64 blobs present.
        let nested = json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[
            reference(&amd_manifest, amd_platform.clone()),
            reference(&attestation, json!({"platform":{"architecture":"unknown","os":"unknown"},
                "annotations":{"vnd.docker.reference.type":"attestation-manifest"}})),
            {"mediaType":OCI_MANIFEST,"digest":format!("sha256:{}","a".repeat(64)),"size":1,
                "platform":{"architecture":"arm64","os":"linux","variant":"v8"}},
            {"mediaType":OCI_MANIFEST,"digest":format!("sha256:{}","b".repeat(64)),"size":1,
                "platform":{"architecture":"unknown","os":"unknown"},
                "annotations":{"vnd.docker.reference.type":"attestation-manifest"}},
        ]})
        .to_string()
        .into_bytes();
        let full = json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[
            {"mediaType":OCI_INDEX,"digest":format!("sha256:{}",sha(&nested)),"size":nested.len(),
                "annotations":{"io.containerd.image.name":"docker.io/library/alpine:3.21"}}]});
        // `--platform linux/amd64`: image manifest plus its attestation at the top level.
        let subject = json!({"annotations":{"io.containerd.manifest.subject":format!("sha256:{}",sha(&amd_manifest))}});
        let platform = json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[
            reference(&amd_manifest, amd_platform.clone()), reference(&attestation, subject)]});
        // An attestation without annotations is recognised by its unknown/unknown config.
        let bare = json!({"schemaVersion":2,"mediaType":OCI_INDEX,"manifests":[
            reference(&amd_manifest, json!({})), reference(&attestation, json!({}))]});
        let legacy = json!([{"Config":blob(&amd_config),"RepoTags":["alpine:3.21"],"Layers":[blob(&layer)]}]).to_string();
        for (label, index) in [("full", full), ("platform", platform), ("bare", bare)] {
            let index = index.to_string();
            let input = work.path().join(format!("{label}.tar"));
            fs::write(
                &input,
                tar_of(
                    &[
                        ("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#),
                        ("index.json", index.as_bytes()),
                        ("manifest.json", legacy.as_bytes()),
                        (&blob(&nested), &nested),
                        (&blob(&amd_manifest), &amd_manifest),
                        (&blob(&amd_config), &amd_config),
                        (&blob(&layer), &layer),
                        (&blob(&attestation), &attestation),
                        (&blob(&attestation_config), &attestation_config),
                        (&blob(statement), statement),
                    ],
                    &[],
                )?,
            )?;
            let receipts = check(&input, &work.path().join(label))?;
            let files = layout(&work.path().join(label).join("layout.tar"))?;
            let manifest = parse(&files[&receipts[1].path])?;
            assert_eq!(
                manifest["layers"][0]["digest"],
                format!("sha256:{diff}"),
                "{label}"
            );
            assert_eq!(
                manifest["layers"].as_array().map(Vec::len),
                Some(1),
                "{label}"
            );
        }
        // The digest check stays: a tampered amd64 manifest blob is still rejected.
        let mut tampered = amd_manifest.clone();
        tampered.push(b' ');
        let index = json!({"schemaVersion":2,"manifests":[reference(&amd_manifest, amd_platform)]})
            .to_string();
        let input = work.path().join("tampered.tar");
        fs::write(
            &input,
            tar_of(
                &[
                    ("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#),
                    ("index.json", index.as_bytes()),
                    (&blob(&amd_manifest), &tampered),
                    (&blob(&amd_config), &amd_config),
                    (&blob(&layer), &layer),
                ],
                &[],
            )?,
        )?;
        assert!(check(&input, &work.path().join("tampered")).is_err());
        Ok(())
    }
}
