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
    files: BTreeMap<String, (u64, u64)>,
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
