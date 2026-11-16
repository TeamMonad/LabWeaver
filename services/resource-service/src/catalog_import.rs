//! Catalog imports (M3.7): exact-length uploads, Linux Containers simplestreams
//! sources, the gVisor transfer Job, Harbor publication of OCI layouts and CDI
//! import of verified VM disks. Jobs receive only attempt-scoped presigned URLs
//! through a Secret; registry credentials stay in the worker.
use crate::{
    Error,
    api::ApiState,
    catalog::{self, STEP_DEADLINE, image_error, images_namespace, truncate},
    container::{CoreError, Stage},
    identity::Actor,
    images::{self, RegistryLocation},
    network,
    settings::Platform,
    worker::Worker,
};
use artifact_store::{MAX_TRANSFER_LIFETIME_SECONDS, ObjectStoreError};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use contracts::resource::{
    CreateImage, Image, ImageKind, ImageSource, LxcCatalog, LxcCatalogEntry, LxcImageSource,
    UploadFormat, UploadTarget,
};
use kube::{
    Api,
    api::{Patch, PatchParams, PostParams},
    core::DynamicObject,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

const LXC_BASE: &str = "https://images.linuxcontainers.org/";
const LXC_HOST: &str = "images.linuxcontainers.org";
/// The index host redirects to a regional mirror chosen per client address, so
/// the fetch Pod (on a direct-egress node) follows it itself, only to these hosts.
const LXC_REDIRECT_HOSTS: [&str; 2] = [LXC_HOST, "*.images.linuxcontainers.org"];
const LXC_INDEX_BYTES: usize = 32 * 1024 * 1024;
const LXC_CACHE: Duration = Duration::from_hours(1);
const TRANSFER_CA: &str = "lw-transfer-ca";
const MEDIA: &str = "application/octet-stream";
const GIB: u64 = 1024 * 1024 * 1024;
/// An upload not completed within this time fails and its object is deleted.
const UPLOAD_WINDOW: Duration = Duration::from_hours(2);

#[allow(clippy::needless_pass_by_value, reason = "map_err adapter")]
fn store_error(error: ObjectStoreError) -> Error {
    match error {
        ObjectStoreError::ObjectIdentityInvalid | ObjectStoreError::ObjectTooLarge => {
            Error::unprocessable(
                "invalid_argument",
                "Object exceeds the deployment's object size limit or is invalid",
            )
        }
        _ => Error::unavailable("Artifact storage unavailable"),
    }
}
fn staged_key(worker: &Worker, id: Uuid, suffix: &str) -> Result<String, Error> {
    worker
        .artifacts
        .scoped_key(&format!("images/{}/{suffix}", id.simple()))
        .map_err(store_error)
}
fn job_name(id: Uuid) -> String {
    format!("img-{}-import", id.simple())
}
fn volume_name(id: Uuid) -> String {
    format!("img-{}", id.simple())
}
fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn now() -> Result<contracts::UtcTimestamp, Error> {
    crate::now()
}

// ---------- Linux Containers simplestreams ----------

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcItem {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}
#[derive(Clone, Debug, Default)]
struct LxcVersion {
    rootfs: Option<LxcItem>,
    disk: Option<LxcItem>,
}
#[derive(Clone, Debug)]
struct LxcProduct {
    os: String,
    release: String,
    variant: String,
    versions: BTreeMap<String, LxcVersion>,
}
#[derive(Clone, Debug, Default)]
pub struct LxcIndex {
    products: BTreeMap<String, LxcProduct>,
}
fn lxc_item(value: &Value) -> Option<LxcItem> {
    let path = value["path"].as_str()?;
    let sha256 = value["sha256"].as_str()?;
    let size = value["size"].as_u64()?;
    let safe = path.starts_with("images/")
        && path.split('/').all(|part| !part.is_empty() && part != "..")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b));
    (safe && valid_sha(sha256) && size > 0).then(|| LxcItem {
        path: path.to_owned(),
        sha256: sha256.to_owned(),
        size,
    })
}
/// amd64 products only; containers need `root.tar.xz`, VM disks `disk.qcow2`.
#[must_use]
pub fn parse_lxc(index: &Value) -> LxcIndex {
    let mut products = BTreeMap::new();
    let Some(entries) = index["products"].as_object() else {
        return LxcIndex::default();
    };
    for (key, product) in entries {
        if product["arch"] != "amd64" {
            continue;
        }
        let text = |name: &str| product[name].as_str().unwrap_or_default().to_owned();
        let mut versions = BTreeMap::new();
        for (version, entry) in product["versions"].as_object().into_iter().flatten() {
            let mut parsed = LxcVersion::default();
            for item in entry["items"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(_, v)| v)
            {
                match item["ftype"].as_str() {
                    Some("root.tar.xz") => parsed.rootfs = lxc_item(item),
                    Some("disk-kvm.img")
                        if item["path"]
                            .as_str()
                            .is_some_and(|p| p.ends_with("/disk.qcow2")) =>
                    {
                        parsed.disk = lxc_item(item);
                    }
                    _ => {}
                }
            }
            if parsed.rootfs.is_some() || parsed.disk.is_some() {
                versions.insert(version.clone(), parsed);
            }
        }
        if !versions.is_empty() {
            products.insert(
                key.clone(),
                LxcProduct {
                    os: text("os"),
                    release: text("release"),
                    variant: text("variant"),
                    versions,
                },
            );
        }
    }
    LxcIndex { products }
}
fn pick(version: &LxcVersion, kind: ImageKind) -> Option<&LxcItem> {
    match kind {
        ImageKind::Container => version.rootfs.as_ref(),
        ImageKind::VmDisk => version.disk.as_ref(),
    }
}
#[must_use]
pub fn lxc_entries(index: &LxcIndex, kind: ImageKind) -> Vec<LxcCatalogEntry> {
    index
        .products
        .iter()
        .filter_map(|(key, product)| {
            let (version, item) = product
                .versions
                .iter()
                .rev()
                .find_map(|(v, entry)| pick(entry, kind).map(|item| (v, item)))?;
            Some(LxcCatalogEntry {
                product: key.clone(),
                os: product.os.clone(),
                release: product.release.clone(),
                variant: product.variant.clone(),
                latest_version: version.clone(),
                size: item.size,
                sha256: item.sha256.clone(),
            })
        })
        .collect()
}
/// Pins a product and version (latest when absent) to one verified item.
#[must_use]
pub fn lxc_resolve(
    index: &LxcIndex,
    kind: ImageKind,
    product: &str,
    version: Option<&str>,
) -> Option<(String, LxcItem)> {
    let product = index.products.get(product)?;
    match version {
        Some(version) => pick(product.versions.get(version)?, kind)
            .map(|item| (version.to_owned(), item.clone())),
        None => product
            .versions
            .iter()
            .rev()
            .find_map(|(v, entry)| pick(entry, kind).map(|item| (v.clone(), item.clone()))),
    }
}
type LxcCache = Mutex<Option<(Instant, Arc<LxcIndex>)>>;
static LXC_INDEX_CACHE: LazyLock<LxcCache> = LazyLock::new(|| Mutex::new(None));
async fn lxc_index() -> Result<Arc<LxcIndex>, Error> {
    let mut cache = LXC_INDEX_CACHE.lock().await;
    if let Some((at, index)) = cache.as_ref()
        && at.elapsed() < LXC_CACHE
    {
        return Ok(Arc::clone(index));
    }
    let unavailable = || Error::unavailable("Linux Containers image index unavailable");
    let client = lxc_client().map_err(|_| unavailable())?;
    let mut response = client
        .get(format!("{LXC_BASE}streams/v1/images.json"))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > LXC_INDEX_BYTES {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    let index = Arc::new(parse_lxc(&value));
    *cache = Some((Instant::now(), Arc::clone(&index)));
    Ok(index)
}
fn lxc_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_mins(1))
        .build()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LxcQuery {
    kind: ImageKind,
}
pub async fn lxc_catalog(
    Extension(a): Extension<Actor>,
    Query(q): Query<LxcQuery>,
) -> Result<Json<LxcCatalog>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    Ok(Json(LxcCatalog {
        items: lxc_entries(&*lxc_index().await?, q.kind),
    }))
}

// ---------- API side ----------

pub struct Prepared {
    pub source: ImageSource,
    pub state: Value,
}
/// Validates a create request and computes the worker-private import state.
pub async fn prepare(s: &ApiState, id: Uuid, body: &CreateImage) -> Result<Prepared, Error> {
    let mismatch = || {
        Error::unprocessable(
            "invalid_argument",
            "Image kind does not match the source format",
        )
    };
    match &body.source {
        ImageSource::Builtin(_) => Err(Error::unprocessable(
            "invalid_argument",
            "Builtin images come from deployment settings",
        )),
        ImageSource::Harbor(source) => {
            if body.kind != ImageKind::Container {
                return Err(mismatch());
            }
            catalog::harbor_reference(&s.platform, &source.reference)?;
            Ok(Prepared {
                source: body.source.clone(),
                state: json!({"step":"harbor"}),
            })
        }
        ImageSource::Upload(source) => {
            let container = matches!(
                source.format,
                UploadFormat::DockerArchive | UploadFormat::OciArchive
            );
            if container != (body.kind == ImageKind::Container) {
                return Err(mismatch());
            }
            if !valid_sha(&source.sha256)
                || source.size_bytes == 0
                || source.size_bytes > s.worker.artifacts.max_object_bytes()
            {
                return Err(Error::unprocessable(
                    "invalid_argument",
                    format!(
                        "sha256 must be lowercase hex and sizeBytes 1..={}",
                        s.worker.artifacts.max_object_bytes()
                    ),
                ));
            }
            Ok(Prepared {
                source: body.source.clone(),
                state: json!({"step":"awaitingUpload","key":staged_key(&s.worker, id, "upload")?}),
            })
        }
        ImageSource::Lxc(source) => {
            let index = lxc_index().await?;
            let (version, item) = lxc_resolve(
                &index,
                body.kind,
                &source.product,
                source.version.as_deref(),
            )
            .ok_or_else(|| {
                Error::unprocessable(
                    "invalid_argument",
                    "No amd64 Linux Containers item of this kind for the product/version",
                )
            })?;
            if item.size > s.worker.artifacts.max_object_bytes() {
                return Err(Error::unprocessable(
                    "invalid_argument",
                    "Linux Containers item exceeds the deployment object size limit",
                ));
            }
            Ok(Prepared {
                source: ImageSource::Lxc(LxcImageSource {
                    product: source.product.clone(),
                    version: Some(version),
                }),
                state: json!({"step":"staged","lxc":item}),
            })
        }
    }
}
/// Fresh browser PUT while the upload is still awaited; never persisted.
pub async fn upload_target(
    s: &ApiState,
    image: &Image,
    state: &Value,
) -> Result<Option<UploadTarget>, Error> {
    let (ImageSource::Upload(source), Some(key)) = (&image.source, state["key"].as_str()) else {
        return Ok(None);
    };
    if state["step"] != "awaitingUpload" {
        return Ok(None);
    }
    let signed = s
        .worker
        .artifacts
        .presign_browser_upload_exact(key, source.size_bytes, MEDIA, now()?)
        .await
        .map_err(store_error)?;
    Ok(Some(UploadTarget {
        url: signed.url,
        required_headers: signed.required_headers,
        expires_at: signed.expires_at,
    }))
}
/// Checks the uploaded object's exact size, then hands the image to the worker.
pub async fn complete(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Image>, Error> {
    if !a.admin {
        return Err(Error::forbidden());
    }
    let row = sqlx::query("SELECT source,revision,import_state FROM resource.images WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    let state: Value = row.try_get("import_state")?;
    let ImageSource::Upload(source) = serde_json::from_value(row.try_get("source")?)? else {
        return Err(Error::conflict("Only upload images are completed"));
    };
    if state["step"] != "awaitingUpload" {
        return Ok(Json(catalog::load(&s.store.pool, id).await?));
    }
    let key = state["key"]
        .as_str()
        .ok_or_else(|| Error::conflict("Upload key missing"))?;
    let (version, size, _) = s
        .worker
        .artifacts
        .head_current(key)
        .await
        .map_err(|_| Error::conflict("Uploaded object not found; PUT the file first"))?;
    let revision: i64 = row.try_get("revision")?;
    if size != source.size_bytes {
        catalog::fail(
            &s.worker,
            id,
            revision,
            "invalid_argument",
            &format!("Uploaded {size} bytes; declared {}", source.size_bytes),
        )
        .await?;
        return Err(Error::unprocessable(
            "invalid_argument",
            "Uploaded object size differs from the declared size",
        ));
    }
    sqlx::query("UPDATE resource.images SET import_state=$3,revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='importing'")
        .bind(id)
        .bind(revision)
        .bind(json!({"step":"staged","key":key,"version":version}))
        .execute(&s.store.pool)
        .await?;
    Ok(Json(catalog::load(&s.store.pool, id).await?))
}
pub(crate) async fn expire_uploads(worker: &Worker) -> Result<(), Error> {
    let rows = sqlx::query("SELECT id,revision FROM resource.images WHERE status='importing' AND import_state->>'step'='awaitingUpload' AND updated_at < now() - make_interval(secs => $1) LIMIT 16")
        .bind(UPLOAD_WINDOW.as_secs_f64())
        .fetch_all(&worker.store.pool)
        .await?;
    for row in rows {
        catalog::fail(
            worker,
            row.try_get("id")?,
            row.try_get("revision")?,
            "invalid_argument",
            "Upload was not completed in time",
        )
        .await?;
    }
    Ok(())
}
pub(crate) async fn delete_staged(worker: &Worker, id: Uuid) -> Result<(), Error> {
    for suffix in ["upload", "layout", "disk"] {
        worker
            .artifacts
            .delete_all_versions(&staged_key(worker, id, suffix)?)
            .await
            .map_err(store_error)?;
    }
    Ok(())
}

// ---------- Job rendering ----------

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub path: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// Hosts task-io may follow a redirect to; empty for signed capabilities.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redirect_hosts: Vec<String>,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub path: String,
    pub url: String,
    pub max_bytes: u64,
}
pub struct JobPlan {
    pub input: Download,
    pub command: Vec<String>,
    pub outputs: Vec<Upload>,
    pub work_bytes: u64,
}
fn command(kind: ImageKind, source: &ImageSource, sha256: &str) -> Result<Vec<String>, Error> {
    let input = "/work/input/source".to_owned();
    Ok(match (kind, source) {
        (ImageKind::Container, ImageSource::Upload(_)) => {
            vec![
                "lw-task-io".into(),
                "oci-check".into(),
                input,
                "/work/out".into(),
            ]
        }
        (ImageKind::Container, ImageSource::Lxc(_)) => vec![
            "lw-task-io".into(),
            "oci-from-rootfs".into(),
            input,
            sha256.into(),
            "/work/out".into(),
        ],
        (ImageKind::VmDisk, ImageSource::Upload(upload)) => {
            let format = match upload.format {
                UploadFormat::Qcow2 => "qcow2",
                UploadFormat::Raw => "raw",
                _ => return Err(Error::invalid("VM disks are qcow2 or raw")),
            };
            vec![
                "lw-task-io".into(),
                "verify-disk".into(),
                input,
                format.into(),
            ]
        }
        (ImageKind::VmDisk, ImageSource::Lxc(_)) => {
            vec![
                "lw-task-io".into(),
                "verify-disk".into(),
                input,
                "qcow2".into(),
            ]
        }
        _ => return Err(Error::invalid("Source has no import Job")),
    })
}
/// Transfer Secret and gVisor Job in the stage images namespace. Not queued by
/// Kueue; the Pod carries no credentials, only Secret-mounted presigned URLs.
pub fn render_import_job(
    platform: &Platform,
    stage: Stage,
    id: Uuid,
    plan: &JobPlan,
) -> Result<(DynamicObject, DynamicObject), Error> {
    if !images::digest_image(&platform.task_io_image) {
        return Err(Error::invalid("task-io image must be digest-pinned"));
    }
    let namespace = images_namespace(stage);
    let name = job_name(id);
    let secret_name = format!("img-{}-transfer", id.simple());
    let labels = json!({"labweaver.io/stage":stage.as_str(),"labweaver.io/image-id":id.to_string(),
        "labweaver.io/component":"image-import"});
    let secret = network::dynamic(
        "v1",
        "Secret",
        json!({"metadata":{"name":secret_name,"namespace":namespace,"labels":labels},
            "type":"Opaque","stringData":{
                "inputs.json":serde_json::to_string(&[&plan.input])?,
                "outputs.json":serde_json::to_string(&plan.outputs)?}}),
    )?;
    let security = json!({"runAsUser":1000,"runAsGroup":1000,"runAsNonRoot":true,
        "allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},
        "seccompProfile":{"type":"RuntimeDefault"}});
    let small =
        json!({"requests":{"cpu":"100m","memory":"128Mi"},"limits":{"cpu":"1","memory":"512Mi"}});
    let manifest = |volume: &str, key: &str| json!({"name":volume,"secret":{"secretName":secret_name,"defaultMode":0o440,"items":[{"key":key,"path":"manifest.json"}]}});
    let mut volumes = vec![
        json!({"name":"work","emptyDir":{"sizeLimit":plan.work_bytes.to_string()}}),
        manifest("inputs", "inputs.json"),
        manifest("outputs", "outputs.json"),
    ];
    let mut fetch = json!({"name":"fetch","image":platform.task_io_image,
        "command":["lw-task-io","download","/inputs/manifest.json","/work"],
        "securityContext":security,"resources":small,
        "volumeMounts":[{"name":"inputs","mountPath":"/inputs","readOnly":true},{"name":"work","mountPath":"/work"}]});
    let mut run = vec![
        "lw-task-io".to_owned(),
        "run".into(),
        "/work".into(),
        "--".into(),
    ];
    run.extend(plan.command.iter().cloned());
    let convert = json!({"name":"convert","image":platform.task_io_image,"command":run,
        "securityContext":security,
        "resources":{"requests":{"cpu":"1","memory":"1Gi","ephemeral-storage":plan.work_bytes.to_string()},
            "limits":{"cpu":"2","memory":"2Gi"}},
        "volumeMounts":[{"name":"work","mountPath":"/work"}]});
    let mut results = json!({"name":"results","image":platform.task_io_image,
        "command":["lw-task-io","upload","/outputs/manifest.json","/work",MAX_TRANSFER_LIFETIME_SECONDS.to_string()],
        "securityContext":security,"resources":small,
        "volumeMounts":[{"name":"outputs","mountPath":"/outputs","readOnly":true},{"name":"work","mountPath":"/work","readOnly":true}]});
    // task-io prints only URL-free `<code>: <detail>` on stderr, so its last log line
    // is a safe failure report even if the termination file never reaches the host.
    for container in [&mut fetch, &mut results] {
        container["terminationMessagePolicy"] = json!("FallbackToLogsOnError");
    }
    if platform.transfer_ca_file.is_some() {
        volumes.push(json!({"name":"transfer-ca","configMap":{"name":TRANSFER_CA,"items":[{"key":"ca.crt","path":"ca.crt"}]}}));
        for container in [&mut fetch, &mut results] {
            container["volumeMounts"]
                .as_array_mut()
                .ok_or_else(|| Error::invalid("missing mounts"))?
                .push(json!({"name":"transfer-ca","mountPath":"/transfer-ca","readOnly":true}));
            container["env"] = json!([{"name":"LW_TASK_CA_FILE","value":"/transfer-ca/ca.crt"}]);
        }
    }
    let job = network::dynamic(
        "batch/v1",
        "Job",
        json!({"metadata":{"name":name,"namespace":namespace,"labels":labels},
            "spec":{"backoffLimit":0,"activeDeadlineSeconds":MAX_TRANSFER_LIFETIME_SECONDS,
                "template":{"metadata":{"labels":labels},
                    "spec":{"runtimeClassName":"labweaver-task",
                        "nodeSelector":{"labweaver.io/egress-direct":"true"},
                        "restartPolicy":"Never","automountServiceAccountToken":false,"enableServiceLinks":false,
                        "securityContext":{"fsGroup":1000,"seccompProfile":{"type":"RuntimeDefault"}},
                        "initContainers":[fetch],"containers":[convert,results],"volumes":volumes}}}}),
    )?;
    Ok((secret, job))
}
/// Replaces every URL-like token with `<url>`: CDI/Go transport errors quote the
/// request URL, which here is a presigned capability.
fn without_urls(text: &str) -> String {
    text.split_inclusive(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .map(|token| {
            if token.contains("://") {
                let end = token
                    .chars()
                    .last()
                    .filter(|c| c.is_whitespace() || *c == '"' || *c == '\'');
                format!("<url>{}", end.map(String::from).unwrap_or_default())
            } else {
                token.to_owned()
            }
        })
        .collect()
}
/// Non-empty `DataVolume` condition messages (`Running` first), URL-free.
fn cdi_reason(volume: &Value) -> String {
    let mut conditions: Vec<&Value> = volume["status"]["conditions"]
        .as_array()
        .map(|c| c.iter().collect())
        .unwrap_or_default();
    conditions.sort_by_key(|c| c["type"] != "Running");
    let messages: Vec<String> = conditions
        .iter()
        .filter_map(|c| {
            let message = c["message"].as_str().filter(|m| !m.trim().is_empty())?;
            Some(format!(
                "{}: {}",
                c["type"].as_str().unwrap_or("?"),
                without_urls(message)
            ))
        })
        .collect();
    messages.join("; ")
}
/// Size and sha256 bound to the `DataVolume` HTTP source; the URL is a presign.
pub fn render_data_volume(
    platform: &Platform,
    stage: Stage,
    id: Uuid,
    url: &str,
    virtual_size: u64,
) -> Result<DynamicObject, Error> {
    let parsed = url::Url::parse(url).map_err(|_| Error::invalid("Invalid disk URL"))?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::invalid("Disk URL must be credential-free HTTPS"));
    }
    let mut http = json!({"url":url});
    if platform.transfer_ca_file.is_some() {
        http["certConfigMap"] = json!(TRANSFER_CA);
    }
    Ok(network::dynamic(
        "cdi.kubevirt.io/v1beta1",
        "DataVolume",
        json!({"metadata":{"name":volume_name(id),"namespace":images_namespace(stage),
                "labels":{"labweaver.io/stage":stage.as_str(),"labweaver.io/image-id":id.to_string()},
                "annotations":{"cdi.kubevirt.io/storage.bind.immediate.requested":"true"}},
            "spec":{"source":{"http":http},"storage":{"storageClassName":platform.vm_disk_storage_class,
                "volumeMode":"Filesystem","accessModes":["ReadWriteOnce"],
                "resources":{"requests":{"storage":format!("{}Gi", virtual_size.div_ceil(GIB).max(1))}}}}}),
    )?)
}

// ---------- worker side ----------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    path: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    virtual_size: Option<u64>,
}
fn api(worker: &Worker, api_version: &str, kind: &str) -> Api<DynamicObject> {
    Api::namespaced_with(
        worker.kube.clone(),
        &images_namespace(worker.stage),
        &network::api_resource(api_version, kind),
    )
}
async fn create_once(api: &Api<DynamicObject>, object: &DynamicObject) -> Result<(), Error> {
    match api.create(&PostParams::default(), object).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if e.code == 409 => Ok(()),
        Err(kube::Error::Api(e)) if (400..500).contains(&e.code) => Err(Error::unprocessable(
            "capability_unavailable",
            format!("Import object rejected: {}", truncate(&e.message, 300)),
        )),
        Err(e) => Err(CoreError::from(e).into()),
    }
}
async fn apply(api: &Api<DynamicObject>, object: &DynamicObject) -> Result<(), Error> {
    let name = object.metadata.name.clone().unwrap_or_default();
    api.patch(
        &name,
        &PatchParams::apply("labweaver-catalog").force(),
        &Patch::Apply(object),
    )
    .await
    .map_err(CoreError::from)?;
    Ok(())
}
async fn ensure_ca(worker: &Worker) -> Result<(), Error> {
    let Some(path) = &worker.platform.transfer_ca_file else {
        return Ok(());
    };
    let pem = tokio::fs::read_to_string(path).await?;
    let object = network::dynamic(
        "v1",
        "ConfigMap",
        json!({"metadata":{"name":TRANSFER_CA,"namespace":images_namespace(worker.stage),
            "labels":{"labweaver.io/stage":worker.stage.as_str()}},"data":{"ca.crt":pem}}),
    )?;
    apply(&api(worker, "v1", "ConfigMap"), &object).await
}
async fn save_state(worker: &Worker, row: &PgRow, state: &Value) -> Result<(), Error> {
    sqlx::query("UPDATE resource.images SET import_state=$3,revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='importing'")
        .bind(row.try_get::<Uuid, _>("id")?)
        .bind(row.try_get::<i64, _>("revision")?)
        .bind(state)
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
pub(crate) async fn advance(
    worker: &Worker,
    harbor: &reqwest::Client,
    stop: &watch::Receiver<bool>,
    row: &PgRow,
) -> Result<(), Error> {
    let state: Value = row.try_get("import_state")?;
    match state["step"].as_str() {
        Some("staged") => start_job(worker, row, &state).await,
        Some("job") => observe_job(worker, row, &state).await,
        Some("publish") => publish(worker, harbor, stop, row, &state).await,
        Some("cdi") => cdi(worker, row, &state).await,
        _ => Err(Error::invalid("Unknown import step")),
    }
}
async fn start_job(worker: &Worker, row: &PgRow, state: &Value) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let kind: ImageKind = serde_json::from_value(Value::String(row.try_get("kind")?))?;
    let source: ImageSource = serde_json::from_value(row.try_get("source")?)?;
    let at = now()?;
    let lifetime = MAX_TRANSFER_LIFETIME_SECONDS;
    let (url, size, sha256, redirect_hosts) = match &source {
        ImageSource::Upload(upload) => {
            let key = state["key"]
                .as_str()
                .ok_or_else(|| Error::invalid("key missing"))?;
            let version = state["version"]
                .as_str()
                .ok_or_else(|| Error::invalid("version missing"))?;
            let signed = worker
                .artifacts
                .presign_transfer_download(key, version, lifetime, at)
                .await
                .map_err(store_error)?;
            (signed.url, upload.size_bytes, upload.sha256.clone(), vec![])
        }
        ImageSource::Lxc(_) => {
            let item: LxcItem = serde_json::from_value(state["lxc"].clone())?;
            let url = reqwest::Url::parse(LXC_BASE)
                .and_then(|base| base.join(&item.path))
                .map_err(|_| {
                    Error::unprocessable(
                        "resource_creation_failed",
                        "Linux Containers image path is invalid",
                    )
                })?;
            (
                url.into(),
                item.size,
                item.sha256,
                LXC_REDIRECT_HOSTS.map(str::to_owned).to_vec(),
            )
        }
        _ => return Err(Error::invalid("Source has no import Job")),
    };
    let mut outputs = Vec::new();
    if kind == ImageKind::Container {
        let key = staged_key(worker, id, "layout")?;
        let signed = worker
            .artifacts
            .presign_transfer_upload(&key, lifetime, at)
            .await
            .map_err(store_error)?;
        outputs.push(Upload {
            path: "out/layout.tar".into(),
            url: signed.url,
            max_bytes: worker.artifacts.max_object_bytes(),
        });
    } else if matches!(source, ImageSource::Lxc(_)) {
        let key = staged_key(worker, id, "disk")?;
        let signed = worker
            .artifacts
            .presign_transfer_upload(&key, lifetime, at)
            .await
            .map_err(store_error)?;
        outputs.push(Upload {
            path: "input/source".into(),
            url: signed.url,
            max_bytes: size,
        });
    }
    let work_bytes = match (&source, kind) {
        (ImageSource::Lxc(_), ImageKind::Container) => {
            size.saturating_mul(10).saturating_add(2 * GIB)
        }
        (_, ImageKind::Container) => size.saturating_mul(3).saturating_add(GIB),
        _ => size.saturating_mul(2).saturating_add(GIB),
    };
    let plan = JobPlan {
        input: Download {
            path: "input/source".into(),
            url,
            size,
            sha256: sha256.clone(),
            redirect_hosts,
        },
        command: command(kind, &source, &sha256)?,
        outputs,
        work_bytes,
    };
    let (secret, job) = render_import_job(&worker.platform, worker.stage, id, &plan)?;
    ensure_ca(worker).await?;
    apply(&api(worker, "v1", "Secret"), &secret).await?;
    create_once(&api(worker, "batch/v1", "Job"), &job).await?;
    let mut next = state.clone();
    next["step"] = json!("job");
    save_state(worker, row, &next).await
}
fn terminated<'a>(pod: &'a Value, list: &str, name: &str) -> Option<&'a Value> {
    pod["status"][list]
        .as_array()?
        .iter()
        .find(|c| c["name"] == name)
        .map(|c| &c["state"]["terminated"])
        .filter(|t| t.is_object())
}
fn receipts(terminated: Option<&Value>) -> Result<Vec<Receipt>, Error> {
    let message = terminated
        .filter(|t| t["exitCode"] == 0)
        .and_then(|t| t["message"].as_str())
        .ok_or_else(|| Error::unprocessable("protocol_failed", "Import receipt missing"))?;
    serde_json::from_str(message)
        .map_err(|_| Error::unprocessable("protocol_failed", "Import receipt is malformed"))
}
/// task-io's failure report, which never carries URLs: the JSON termination file
/// (`diagnosticCode`, `detail`) or, under `FallbackToLogsOnError`, its last stderr
/// line `<code>: <detail>`. `None` for anything else.
fn task_io_message<'c>(terminated: &Value, codes: &[&'c str]) -> Option<(&'c str, String)> {
    let message = terminated["message"].as_str()?.trim();
    let (code, detail) = if let Ok(value) = serde_json::from_str::<Value>(message) {
        (
            value["diagnosticCode"].as_str()?.to_owned(),
            value["detail"].as_str()?.to_owned(),
        )
    } else {
        let (code, detail) = message.lines().last()?.split_once(": ")?;
        (code.to_owned(), detail.to_owned())
    };
    let code = codes.iter().find(|c| **c == code).copied()?;
    Some((code, truncate(&detail, 300)))
}
/// Exit code and Kubernetes reason (e.g. `OOMKilled`) of a failed container.
fn exit_reason(terminated: &Value) -> String {
    format!(
        "exit {} ({})",
        terminated["exitCode"],
        terminated["reason"].as_str().unwrap_or("Error")
    )
}
/// Maps a failed import Pod to a readable failure using only task-io's fixed,
/// URL-free termination messages and Kubernetes reasons.
#[must_use]
pub fn job_failure(job: &Value, pod: Option<&Value>) -> (String, String) {
    const TRANSFER: [&str; 3] = [
        "task_io_transfer_failed",
        "task_io_integrity_failed",
        "task_io_failed",
    ];
    let failed = |list: &str, name: &str| {
        pod.and_then(|pod| terminated(pod, list, name))
            .filter(|t| t["exitCode"] != 0)
    };
    let code = |c: &str| {
        if c == "task_io_integrity_failed" {
            "invalid_argument"
        } else {
            "resource_creation_failed"
        }
        .to_owned()
    };
    if let Some(t) = failed("initContainerStatuses", "fetch") {
        return match task_io_message(t, &TRANSFER) {
            Some((c, detail)) => (code(c), format!("Source download failed: {detail}")),
            None => (
                "resource_creation_failed".into(),
                format!("Source download failed: {}", exit_reason(t)),
            ),
        };
    }
    if let Some(t) = failed("containerStatuses", "convert") {
        if let Some((_, detail)) = task_io_message(t, &["task_io_rejected"]) {
            return ("invalid_argument".into(), detail);
        }
        return (
            "resource_creation_failed".into(),
            format!("Image conversion failed: {}", exit_reason(t)),
        );
    }
    if let Some(t) = failed("containerStatuses", "results") {
        return match task_io_message(t, &TRANSFER) {
            Some((c, detail)) => (code(c), format!("Staging upload failed: {detail}")),
            None => (
                "resource_creation_failed".into(),
                format!("Staging upload failed: {}", exit_reason(t)),
            ),
        };
    }
    let reason = job["status"]["conditions"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["type"] == "Failed"))
        .and_then(|c| c["reason"].as_str())
        .unwrap_or("unknown");
    (
        "resource_creation_failed".into(),
        format!("Import Job failed: {reason}"),
    )
}
async fn observe_job(worker: &Worker, row: &PgRow, state: &Value) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let jobs = api(worker, "batch/v1", "Job");
    let Some(job) = jobs.get_opt(&job_name(id)).await.map_err(CoreError::from)? else {
        return Err(Error::unprocessable(
            "resource_creation_failed",
            "Import Job disappeared",
        ));
    };
    let job = serde_json::to_value(&job)?;
    let condition = |kind: &str| {
        job["status"]["conditions"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["type"] == kind && c["status"] == "True"))
    };
    let (complete, failed) = (condition("Complete"), condition("Failed"));
    if !complete && !failed {
        return Ok(());
    }
    let uid = job["metadata"]["uid"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let pod = api(worker, "v1", "Pod")
        .list(
            &kube::api::ListParams::default()
                .labels(&format!("batch.kubernetes.io/job-name={}", job_name(id))),
        )
        .await
        .map_err(CoreError::from)?
        .items
        .into_iter()
        .map(|p| serde_json::to_value(&p))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|p| {
            p["metadata"]["ownerReferences"]
                .as_array()
                .is_some_and(|o| o.iter().any(|o| o["uid"] == uid.as_str()))
        });
    if failed {
        let (code, detail) = job_failure(&job, pod.as_ref());
        return Err(Error::unprocessable(code, detail));
    }
    let pod = pod.ok_or_else(|| Error::unprocessable("protocol_failed", "Import Pod missing"))?;
    let next = completed_state(worker, row, state, &pod).await?;
    // Only the transfer objects go: the staged disk/layout this Job just wrote is
    // the CDI source or publish input, deleted when the import reaches ready/failed.
    catalog::cleanup_native(worker, id, true).await?;
    save_state(worker, row, &next).await
}
async fn completed_state(
    worker: &Worker,
    row: &PgRow,
    state: &Value,
    pod: &Value,
) -> Result<Value, Error> {
    let id: Uuid = row.try_get("id")?;
    let kind: ImageKind = serde_json::from_value(Value::String(row.try_get("kind")?))?;
    let source: ImageSource = serde_json::from_value(row.try_get("source")?)?;
    let main = receipts(terminated(pod, "containerStatuses", "convert"))?;
    let uploaded = receipts(terminated(pod, "containerStatuses", "results"))?;
    let bad = || Error::unprocessable("invalid_argument", "Import receipts do not match");
    if kind == ImageKind::Container {
        let layout = main
            .iter()
            .find(|r| r.path == "layout.tar")
            .ok_or_else(bad)?;
        let sent = uploaded
            .iter()
            .find(|r| r.path == "out/layout.tar")
            .ok_or_else(bad)?;
        if sent.size != layout.size || sent.sha256 != layout.sha256 {
            return Err(bad());
        }
        return Ok(json!({"step":"publish","layout":{"size":layout.size,"sha256":layout.sha256}}));
    }
    let disk = main
        .first()
        .filter(|r| r.path == "disk.img")
        .ok_or_else(bad)?;
    let virtual_size = disk.virtual_size.ok_or_else(bad)?;
    let (key, version) = match &source {
        ImageSource::Upload(upload) => {
            if disk.sha256 != upload.sha256 || disk.size != upload.size_bytes {
                return Err(bad());
            }
            (
                state["key"].as_str().ok_or_else(bad)?.to_owned(),
                state["version"].as_str().ok_or_else(bad)?.to_owned(),
            )
        }
        ImageSource::Lxc(_) => {
            let item: LxcItem = serde_json::from_value(state["lxc"].clone())?;
            let sent = uploaded
                .iter()
                .find(|r| r.path == "input/source")
                .ok_or_else(bad)?;
            if disk.sha256 != item.sha256 || sent.sha256 != item.sha256 || sent.size != item.size {
                return Err(bad());
            }
            let key = staged_key(worker, id, "disk")?;
            let (version, size, _) = worker
                .artifacts
                .head_current(&key)
                .await
                .map_err(store_error)?;
            if size != item.size {
                return Err(bad());
            }
            (key, version)
        }
        _ => return Err(bad()),
    };
    Ok(
        json!({"step":"cdi","key":key,"version":version,"virtualSize":virtual_size,"sha256":disk.sha256}),
    )
}
async fn publish(
    worker: &Worker,
    harbor: &reqwest::Client,
    stop: &watch::Receiver<bool>,
    row: &PgRow,
    state: &Value,
) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let size = state["layout"]["size"]
        .as_u64()
        .ok_or_else(|| Error::invalid("size missing"))?;
    let sha256 = state["layout"]["sha256"]
        .as_str()
        .ok_or_else(|| Error::invalid("sha missing"))?;
    let key = staged_key(worker, id, "layout")?;
    let (version, stored, _) = worker
        .artifacts
        .head_current(&key)
        .await
        .map_err(store_error)?;
    if stored != size {
        return Err(Error::unprocessable(
            "invalid_argument",
            "Staged layout size differs from its receipt",
        ));
    }
    let url = worker
        .artifacts
        .presign_transfer_download(&key, &version, 600, now()?)
        .await
        .map_err(store_error)?
        .url;
    let directory = tempfile::tempdir_in(&worker.staging)?;
    let path = directory.path().join("layout.tar");
    images::verify_disk_download(
        &worker.outbound_http,
        &url,
        size,
        sha256,
        &path,
        stop.clone(),
    )
    .await
    .map_err(image_error)?;
    let target = RegistryLocation {
        base: worker.platform.harbor.base.clone(),
        repository: format!(
            "{}/{}",
            worker.platform.harbor.catalog_repository,
            id.simple()
        ),
    };
    let reference = images::publish_oci_layout(harbor, &target, &path, stop.clone())
        .await
        .map_err(image_error)?;
    sqlx::query("UPDATE resource.images SET status='verifying',digest=$3,size_bytes=$4,import_state='{\"step\":\"selftest\"}',revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='importing'")
        .bind(id)
        .bind(row.try_get::<i64, _>("revision")?)
        .bind(&reference)
        .bind(i64::try_from(size).unwrap_or(i64::MAX))
        .execute(&worker.store.pool)
        .await?;
    delete_staged(worker, id).await
}
async fn cdi(worker: &Worker, row: &PgRow, state: &Value) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let volumes = api(worker, "cdi.kubevirt.io/v1beta1", "DataVolume");
    let Some(volume) = volumes
        .get_opt(&volume_name(id))
        .await
        .map_err(CoreError::from)?
    else {
        let key = state["key"]
            .as_str()
            .ok_or_else(|| Error::invalid("key missing"))?;
        let version = state["version"]
            .as_str()
            .ok_or_else(|| Error::invalid("version missing"))?;
        let virtual_size = state["virtualSize"]
            .as_u64()
            .ok_or_else(|| Error::invalid("size missing"))?;
        let url = worker
            .artifacts
            .presign_transfer_download(key, version, MAX_TRANSFER_LIFETIME_SECONDS, now()?)
            .await
            .map_err(store_error)?
            .url;
        ensure_ca(worker).await?;
        return create_once(
            &volumes,
            &render_data_volume(&worker.platform, worker.stage, id, &url, virtual_size)?,
        )
        .await;
    };
    let volume = serde_json::to_value(&volume)?;
    let mut running = cdi_reason(&volume);
    if running.is_empty() {
        // CDI mirrors the importer's last error onto the target PVC. Best effort: a
        // failed read only leaves the reason empty, never retries a terminal state.
        running = api(worker, "v1", "PersistentVolumeClaim")
            .get_opt(&volume_name(id))
            .await
            .ok()
            .flatten()
            .and_then(|pvc| {
                pvc.metadata
                    .annotations?
                    .get("cdi.kubevirt.io/storage.condition.running.message")
                    .map(|message| without_urls(message))
            })
            .unwrap_or_default();
    }
    let restarts = volume["status"]["restartCount"].as_u64().unwrap_or(0);
    match volume["status"]["phase"].as_str() {
        Some("Succeeded") => {
            let namespace = images_namespace(worker.stage);
            let name = volume_name(id);
            let source = network::dynamic(
                "cdi.kubevirt.io/v1beta1",
                "DataSource",
                json!({"metadata":{"name":name,"namespace":namespace,
                    "labels":{"labweaver.io/stage":worker.stage.as_str(),"labweaver.io/image-id":id.to_string()}},
                    "spec":{"source":{"pvc":{"namespace":namespace,"name":name}}}}),
            )?;
            create_once(
                &api(worker, "cdi.kubevirt.io/v1beta1", "DataSource"),
                &source,
            )
            .await?;
            sqlx::query("UPDATE resource.images SET status='ready',digest=$3,size_bytes=$4,data_source=$5,import_state='{}',revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='importing'")
                .bind(id)
                .bind(row.try_get::<i64, _>("revision")?)
                .bind(format!("sha256:{}", state["sha256"].as_str().unwrap_or_default()))
                .bind(state["virtualSize"].as_i64())
                .bind(json!({"namespace":namespace,"name":name}))
                .execute(&worker.store.pool)
                .await?;
            delete_staged(worker, id).await
        }
        Some("Failed") => Err(Error::unprocessable(
            "resource_creation_failed",
            format!("CDI import failed: {}", truncate(&running, 300)),
        )),
        _ if restarts >= 3 => Err(Error::unprocessable(
            "resource_creation_failed",
            format!(
                "CDI importer restarted {restarts} times: {}",
                truncate(&running, 300)
            ),
        )),
        _ => {
            let updated: time::OffsetDateTime = row.try_get("updated_at")?;
            if time::OffsetDateTime::now_utc() - updated > STEP_DEADLINE {
                return Err(Error::unprocessable(
                    "resource_creation_failed",
                    format!(
                        "CDI import did not finish (importer Pods may be rejected by Pod Security): {}",
                        truncate(&running, 300)
                    ),
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        let sha = |c: &str| c.repeat(64);
        json!({"format":"products:1.0","products":{
            "ubuntu:noble:amd64:cloud":{"arch":"amd64","os":"Ubuntu","release":"noble","variant":"cloud","versions":{
                "20261112_07:42":{"items":{"root.tar.xz":{"ftype":"root.tar.xz","sha256":sha("a"),"size":10,
                    "path":"images/ubuntu/noble/amd64/cloud/20261112_07:42/rootfs.tar.xz"}}},
                "20261113_07:42":{"items":{
                    "root.tar.xz":{"ftype":"root.tar.xz","sha256":sha("b"),"size":11,"path":"images/ubuntu/noble/amd64/cloud/20261113_07:42/rootfs.tar.xz"},
                    "disk.qcow2":{"ftype":"disk-kvm.img","sha256":sha("c"),"size":12,"path":"images/ubuntu/noble/amd64/cloud/20261113_07:42/disk.qcow2"},
                    "incus.tar.xz":{"ftype":"incus.tar.xz","sha256":sha("d"),"size":1,"path":"images/x/incus.tar.xz"}}}}},
            "alpine:3.21:arm64:default":{"arch":"arm64","os":"Alpine","release":"3.21","variant":"default","versions":{
                "1":{"items":{"root.tar.xz":{"ftype":"root.tar.xz","sha256":sha("e"),"size":1,"path":"images/a/rootfs.tar.xz"}}}}},
            "evil:1:amd64:default":{"arch":"amd64","os":"Evil","release":"1","variant":"default","versions":{
                "1":{"items":{"root.tar.xz":{"ftype":"root.tar.xz","sha256":sha("f"),"size":1,"path":"images/../etc/passwd"}}}}}}})
    }
    #[test]
    fn lxc_catalog_lists_amd64_latest_items_per_kind() {
        let index = parse_lxc(&sample());
        let containers = lxc_entries(&index, ImageKind::Container);
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].product, "ubuntu:noble:amd64:cloud");
        assert_eq!(containers[0].latest_version, "20261113_07:42");
        assert_eq!(containers[0].sha256, "b".repeat(64));
        let disks = lxc_entries(&index, ImageKind::VmDisk);
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].size, 12);
        let (version, item) = lxc_resolve(
            &index,
            ImageKind::Container,
            "ubuntu:noble:amd64:cloud",
            Some("20261112_07:42"),
        )
        .unwrap_or_else(|| unreachable!());
        assert_eq!(version, "20261112_07:42");
        assert_eq!(item.sha256, "a".repeat(64));
        assert!(
            lxc_resolve(
                &index,
                ImageKind::VmDisk,
                "ubuntu:noble:amd64:cloud",
                Some("20261112_07:42")
            )
            .is_none()
        );
        assert!(lxc_resolve(&index, ImageKind::Container, "evil:1:amd64:default", None).is_none());
    }
    #[test]
    fn import_job_is_gvisor_direct_egress_unqueued_and_credential_free() -> Result<(), Error> {
        let platform = crate::catalog::tests::platform();
        let id = Uuid::now_v7();
        let plan = JobPlan {
            input: Download {
                path: "input/source".into(),
                url: "https://minio.svc/a?X-Amz-Signature=secret".into(),
                size: 10,
                sha256: "a".repeat(64),
                redirect_hosts: vec![],
            },
            command: vec![
                "lw-task-io".into(),
                "oci-check".into(),
                "/work/input/source".into(),
                "/work/out".into(),
            ],
            outputs: vec![Upload {
                path: "out/layout.tar".into(),
                url: "https://minio.svc/b?X-Amz-Signature=secret".into(),
                max_bytes: 100,
            }],
            work_bytes: 2 * GIB,
        };
        let (secret, job) = render_import_job(&platform, Stage::Dev, id, &plan)?;
        assert_eq!(job.metadata.namespace.as_deref(), Some("lw-dev-images"));
        let text = serde_json::to_string(&job.data)?;
        assert!(!text.contains("X-Amz-Signature"));
        assert!(!text.contains("imagePullSecrets"));
        assert!(!text.contains("dockerconfigjson"));
        assert!(!text.contains("Authorization"));
        let secrets: Vec<&Value> = job.data["spec"]["template"]["spec"]["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.get("secret"))
            .collect();
        assert!(
            secrets
                .iter()
                .all(|s| s["secretName"] == secret.metadata.name.as_deref().unwrap_or_default())
        );
        assert!(!text.contains("kueue"));
        assert!(serde_json::to_string(&secret.data)?.contains("X-Amz-Signature"));
        let labels = job.metadata.labels.clone().unwrap_or_default();
        assert!(!labels.contains_key("kueue.x-k8s.io/queue-name"));
        let pod = &job.data["spec"]["template"]["spec"];
        assert_eq!(pod["runtimeClassName"], "labweaver-task");
        assert_eq!(
            pod["nodeSelector"],
            json!({"labweaver.io/egress-direct":"true"})
        );
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert!(pod.get("serviceAccountName").is_none());
        for container in pod["initContainers"]
            .as_array()
            .into_iter()
            .chain(pod["containers"].as_array())
            .flatten()
        {
            assert_eq!(container["image"], platform.task_io_image);
            assert_eq!(
                container["securityContext"]["allowPrivilegeEscalation"],
                false
            );
            assert_eq!(
                container["securityContext"]["capabilities"]["drop"],
                json!(["ALL"])
            );
            assert!(container.get("envFrom").is_none());
        }
        assert_eq!(pod["containers"][0]["command"][1], "run");
        assert_eq!(
            pod["initContainers"][0]["terminationMessagePolicy"],
            "FallbackToLogsOnError"
        );
        assert_eq!(
            pod["containers"][1]["terminationMessagePolicy"],
            "FallbackToLogsOnError"
        );
        assert!(
            pod["containers"][0]
                .get("terminationMessagePolicy")
                .is_none()
        );
        assert_eq!(job.data["spec"]["backoffLimit"], 0);
        Ok(())
    }
    #[test]
    fn data_volume_requires_https_and_rounds_up() -> Result<(), Error> {
        let platform = crate::catalog::tests::platform();
        let id = Uuid::now_v7();
        let dv = render_data_volume(&platform, Stage::Test, id, "https://minio.svc/x", GIB + 1)?;
        assert_eq!(
            dv.data["spec"]["storage"]["resources"]["requests"]["storage"],
            "2Gi"
        );
        assert_eq!(
            dv.data["spec"]["storage"]["storageClassName"],
            "lw-nfs-data"
        );
        assert!(render_data_volume(&platform, Stage::Test, id, "http://minio.svc/x", 1).is_err());
        Ok(())
    }
    #[test]
    fn job_failures_surface_fixed_task_io_reasons_only() {
        let job = json!({"status":{"conditions":[{"type":"Failed","status":"True","reason":"DeadlineExceeded"}]}});
        assert_eq!(
            job_failure(&job, None).1,
            "Import Job failed: DeadlineExceeded"
        );
        let pod = json!({"status":{"containerStatuses":[{"name":"convert","state":{"terminated":{"exitCode":1,
            "message":"{\"diagnosticCode\":\"task_io_rejected\",\"detail\":\"not a qcow2 v2/v3 image\"}"}}}]}});
        assert_eq!(
            job_failure(&job, Some(&pod)),
            ("invalid_argument".into(), "not a qcow2 v2/v3 image".into())
        );
        let fetch = |terminated: Value| json!({"status":{"initContainerStatuses":[{"name":"fetch","state":{"terminated":terminated}}]}});
        let transfer = fetch(json!({"exitCode":1,"message":
            "{\"diagnosticCode\":\"task_io_transfer_failed\",\"detail\":\"GET images.linuxcontainers.org: HTTP 301 redirect not followed\"}"}));
        assert_eq!(
            job_failure(&job, Some(&transfer)),
            (
                "resource_creation_failed".into(),
                "Source download failed: GET images.linuxcontainers.org: HTTP 301 redirect not followed".into()
            )
        );
        let digest = fetch(json!({"exitCode":1,"message":
            "{\"diagnosticCode\":\"task_io_integrity_failed\",\"detail\":\"GET m: SHA256 differs from the declared digest\"}"}));
        assert_eq!(job_failure(&job, Some(&digest)).0, "invalid_argument");
        let killed = fetch(json!({"exitCode":137,"reason":"OOMKilled"}));
        assert_eq!(
            job_failure(&job, Some(&killed)).1,
            "Source download failed: exit 137 (OOMKilled)"
        );
        let results = json!({"status":{"containerStatuses":[{"name":"results","state":{"terminated":{"exitCode":1,
            "message":"{\"diagnosticCode\":\"task_io_transfer_failed\",\"detail\":\"PUT minio.lw-dev.svc: HTTP 403\"}"}}}]}});
        assert_eq!(
            job_failure(&job, Some(&results)).1,
            "Staging upload failed: PUT minio.lw-dev.svc: HTTP 403"
        );
        // FallbackToLogsOnError: the message is task-io's last stderr line.
        let logged = fetch(json!({"exitCode":1,"reason":"Error","message":
            "task_io_failed: filesystem or protocol: Permission denied (os error 13)\n"}));
        assert_eq!(
            job_failure(&job, Some(&logged)),
            (
                "resource_creation_failed".into(),
                "Source download failed: filesystem or protocol: Permission denied (os error 13)"
                    .into()
            )
        );
        let foreign = fetch(json!({"exitCode":1,"message":"panicked: https://x/?sig=1"}));
        assert_eq!(
            job_failure(&job, Some(&foreign)).1,
            "Source download failed: exit 1 (Error)"
        );
    }
    #[test]
    fn cdi_reason_prefers_running_and_never_carries_urls() {
        let volume = json!({"status":{"conditions":[
            {"type":"Bound","status":"True","message":"PVC img-x Bound"},
            {"type":"Ready","status":"False","message":""},
            {"type":"Running","status":"False","reason":"Error",
             "message":"Unable to connect to http data source: Get \"https://minio.lw-dev.svc:9000/b/k?X-Amz-Signature=secret\": dial tcp: refused"}]}});
        let reason = cdi_reason(&volume);
        assert_eq!(
            reason,
            "Running: Unable to connect to http data source: Get \"<url>\": dial tcp: refused; Bound: PVC img-x Bound"
        );
        assert!(!reason.contains("Signature"));
        assert_eq!(cdi_reason(&json!({"status":{}})), "");
    }
}
