use crate::{
    Error,
    api::{ApiState, MutationJson},
    container::{
        CoreError, RUNTIME_BINARY, Stage, USER_RUNTIME_CLASS, init_resources, init_security,
    },
    identity::Actor,
    images::{self, ImageError, RegistryLocation},
    network,
    settings::Platform,
    worker::Worker,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use contracts::resource::{
    CreateImage, CreatedImage, Image, ImageCapabilities, ImageKind, ImageList, ImageSource,
    ImageStatus, ImageUpload, UpdateImage, UploadTarget, VmImageCapabilities,
};
use k8s_openapi::api::core::v1::Pod;
use kube::{
    Api,
    api::{DeleteParams, ListParams, LogParams, PostParams},
    core::DynamicObject,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row, postgres::PgRow};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;
const SELFTEST_SECONDS: i64 = 300;
const SELFTEST_DEADLINE: Duration = Duration::from_mins(15);
pub(crate) const STEP_DEADLINE: Duration = Duration::from_hours(2);
const MAX_NAME_CHARS: usize = 128;
macro_rules! select_images {
    ($tail:literal) => {
        concat!("SELECT i.*,(SELECT count(*) FROM resource.resource_locations l WHERE l.lifecycle<>'deleted' AND l.plan->'profile'->>'image_id'=i.id::text) AS refs FROM resource.images i ", $tail)
    };
}
#[must_use]
pub fn images_namespace(stage: Stage) -> String {
    format!("lw-{}-images", stage.as_str())
}
#[must_use]
pub fn selftest_name(id: Uuid, revision: i64) -> String {
    format!("st-{}-{revision}", id.simple())
}
fn image(row: &PgRow) -> Result<Image, Error> {
    let text = |name: &str| -> Result<Value, Error> { Ok(Value::String(row.try_get(name)?)) };
    Ok(Image {
        image_id: row.try_get("id")?,
        name: row.try_get("name")?,
        kind: serde_json::from_value(text("kind")?)?,
        source: serde_json::from_value(row.try_get("source")?)?,
        project_id: row.try_get("project_id")?,
        digest: row.try_get("digest")?,
        status: serde_json::from_value(text("status")?)?,
        capabilities: row
            .try_get::<Option<Value>, _>("capabilities")?
            .map(serde_json::from_value)
            .transpose()?,
        vm_capabilities: row
            .try_get::<Option<Value>, _>("data_source")?
            .and_then(|mut source| source.as_object_mut()?.remove("vmCapabilities"))
            .map(serde_json::from_value)
            .transpose()?,
        size_bytes: row
            .try_get::<Option<i64>, _>("size_bytes")?
            .map(u64::try_from)
            .transpose()
            .map_err(|_| Error::invalid("Invalid image size"))?,
        failure: row
            .try_get::<Option<Value>, _>("failure")?
            .map(serde_json::from_value)
            .transpose()?,
        scan: row
            .try_get::<Option<Value>, _>("scan")?
            .map(serde_json::from_value)
            .transpose()?,
        references: u64::try_from(row.try_get::<i64, _>("refs")?).unwrap_or(0),
        created_at: crate::timestamp(row.try_get("created_at")?)?,
        revision: u64::try_from(row.try_get::<i64, _>("revision")?)
            .map_err(|_| Error::invalid("Invalid image revision"))?,
    })
}
pub(crate) async fn load(pool: &PgPool, id: Uuid) -> Result<Image, Error> {
    let row = sqlx::query(select_images!("WHERE i.id=$1"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(Error::not_found)?;
    image(&row)
}
fn admin(a: &Actor) -> Result<(), Error> {
    if a.admin {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
/// A project image may be mutated by its project's owner/editor; a platform
/// image (project_id NULL) only by a platform administrator.
pub(crate) async fn require_image_mutation(
    s: &ApiState,
    a: &Actor,
    project: Option<Uuid>,
) -> Result<(), Error> {
    match project {
        Some(project) => s
            .identity
            .authorize(a, project, crate::identity::Access::Mutate)
            .await
            .map(|_| ()),
        None if a.admin => Ok(()),
        None => Err(Error::forbidden()),
    }
}
/// Platform images are readable by every authenticated caller; a project image
/// is readable only inside its project.
async fn require_image_view(s: &ApiState, a: &Actor, project: Option<Uuid>) -> Result<(), Error> {
    match project {
        Some(project) => s
            .identity
            .authorize(a, project, crate::identity::Access::View)
            .await
            .map(|_| ()),
        None => Ok(()),
    }
}
pub(crate) fn truncate(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}
fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && !name.chars().any(char::is_control)
}
pub(crate) fn harbor_reference(
    platform: &Platform,
    reference: &str,
) -> Result<(RegistryLocation, String), Error> {
    let invalid = || {
        Error::unprocessable(
            "invalid_argument",
            "Harbor reference must be <platform-harbor>/<repository>@sha256:<digest>",
        )
    };
    let (path, digest) = reference
        .rsplit_once('@')
        .filter(|(_, digest)| images::valid_digest(digest))
        .ok_or_else(invalid)?;
    let base = &platform.harbor.base;
    let host = base.host_str().ok_or_else(invalid)?;
    let host = base
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    let repository = path
        .strip_prefix(&format!("{host}/"))
        .filter(|repository| {
            repository.split('/').all(|part| {
                !part.is_empty()
                    && part != ".."
                    && part.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
            })
        })
        .ok_or_else(invalid)?;
    Ok((
        RegistryLocation {
            base: base.clone(),
            repository: repository.to_owned(),
        },
        digest.to_owned(),
    ))
}
pub(crate) fn image_error(error: ImageError) -> Error {
    match error {
        ImageError::Verification => {
            Error::unprocessable("invalid_argument", "Image content failed verification")
        }
        ImageError::Platform => Error::unprocessable(
            "invalid_argument",
            "Image is not a single-platform linux/amd64 image",
        ),
        ImageError::Core(core) => core.into(),
        ImageError::VmRunning => Error::conflict("VM must be stopped"),
        ImageError::Transfer | ImageError::Cancelled => {
            Error::unavailable("Image registry or storage transfer failed")
        }
    }
}
pub fn harbor_client(platform: &Platform) -> Result<reqwest::Client, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let user = crate::settings::read_secret(&platform.harbor.username_secret_ref)?;
    let password = crate::settings::read_secret(&platform.harbor.password_secret_ref)?;
    let mut value = reqwest::header::HeaderValue::from_str(&format!(
        "Basic {}",
        STANDARD.encode(format!("{user}:{password}"))
    ))
    .map_err(|_| "Harbor credentials are not header-safe".to_owned())?;
    value.set_sensitive(true);
    reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::AUTHORIZATION,
            value,
        )]))
        .build()
        .map_err(|_| "Harbor client unavailable".to_owned())
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageQuery {
    #[serde(default)]
    kind: Option<ImageKind>,
    #[serde(default)]
    project_id: Option<Uuid>,
}
impl ImageQuery {
    fn check_agent_scope(&self, project: Uuid) -> Result<(), Error> {
        if self.kind != Some(ImageKind::Container) || self.project_id != Some(project) {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn pi_task_images_are_only_the_bound_projects_container_catalog() {
    let project = Uuid::from_u128(1);
    let mut query = ImageQuery { kind: Some(ImageKind::Container), project_id: Some(project) };
    assert!(query.check_agent_scope(project).is_ok());
    assert!(query.check_agent_scope(Uuid::from_u128(2)).is_err());
    query.kind = None;
    assert!(query.check_agent_scope(project).is_err());
    query.kind = Some(ImageKind::Container);
    query.project_id = None;
    assert!(query.check_agent_scope(project).is_err());
}

pub async fn list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<ImageQuery>,
) -> Result<Json<ImageList>, Error> {
    if a.workspace_client().is_some() {
        q.check_agent_scope(a.mapped_project.ok_or_else(Error::forbidden)?)?;
    }
    let projects = match q.project_id {
        Some(project) => {
            s.identity
                .authorize(&a, project, crate::identity::Access::View)
                .await?;
            vec![project]
        }
        None => s.identity.projects(&a).await?,
    };
    let rows = sqlx::query(select_images!("WHERE i.status='ready' AND (i.project_id IS NULL OR i.project_id=ANY($1)) AND ($2::text IS NULL OR i.kind=$2) ORDER BY i.name,i.id"))
        .bind(&projects)
        .bind(q.kind.map(ImageKind::as_str))
        .fetch_all(&s.store.pool)
        .await?;
    Ok(Json(ImageList {
        items: rows.iter().map(image).collect::<Result<_, _>>()?,
    }))
}
pub async fn admin_list(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Query(q): Query<ImageQuery>,
) -> Result<Json<ImageList>, Error> {
    admin(&a)?;
    let rows = sqlx::query(select_images!("WHERE ($1::text IS NULL OR i.kind=$1) AND ($2::uuid IS NULL OR i.project_id=$2) ORDER BY i.created_at DESC,i.id"))
        .bind(q.kind.map(ImageKind::as_str))
        .bind(q.project_id)
        .fetch_all(&s.store.pool)
        .await?;
    Ok(Json(ImageList {
        items: rows.iter().map(image).collect::<Result<_, _>>()?,
    }))
}
pub async fn admin_get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Image>, Error> {
    admin(&a)?;
    Ok(Json(load(&s.store.pool, id).await?))
}
fn derived_id(a: &Actor, key: &str) -> Uuid {
    let hash = Sha256::digest(format!("{}\n{}\n{key}", a.issuer, a.subject));
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}
fn validate_vm_declaration(
    admin: bool,
    kind: ImageKind,
    source: &ImageSource,
    capabilities: &VmImageCapabilities,
) -> Result<(), Error> {
    if !admin {
        return Err(Error::forbidden());
    }
    if kind != ImageKind::VmDisk || !matches!(source, ImageSource::Upload(_)) {
        return Err(Error::invalid("vmCapabilities requires an uploaded VM disk"));
    }
    crate::kubevirt::validate_guest_user(&capabilities.default_user)?;
    Ok(())
}
#[cfg(test)]
mod guest_access {
    use super::*;

    #[test]
    fn only_admins_can_declare_a_safe_guest_login_on_uploaded_vm_disks() {
        let image: CreateImage = serde_json::from_value(json!({
            "kind":"vm_disk", "name":"guest", "projectId":Uuid::nil(),
            "source":{"upload":{"format":"qcow2","sizeBytes":4096,"sha256":"a".repeat(64)}},
            "vmCapabilities":{"guestAgent":true,"defaultUser":"cloud-user"}
        })).unwrap();
        let mut caps = image.vm_capabilities.unwrap();
        assert!(validate_vm_declaration(true, image.kind, &image.source, &caps).is_ok());
        assert_eq!(
            validate_vm_declaration(false, image.kind, &image.source, &caps).unwrap_err().status,
            StatusCode::FORBIDDEN
        );
        assert!(validate_vm_declaration(true, ImageKind::Container, &image.source, &caps).is_err());
        for name in ["", "root", "-u", "123", "cloud user", "a\nb", "../etc", "a;id"] {
            caps.default_user = name.to_owned();
            assert!(validate_vm_declaration(true, image.kind, &image.source, &caps).is_err());
        }
    }
}
/// The shared create pipeline for the administrator and project routes. Returns
/// the stored image, its presigned upload target and whether this was a replay.
async fn create_image(
    s: &ApiState,
    a: &Actor,
    body: CreateImage,
    raw: Value,
    key: &str,
) -> Result<(Image, Option<UploadTarget>, bool), Error> {
    if !valid_name(&body.name) {
        return Err(Error::invalid(
            "Image name must be 1-128 printable characters",
        ));
    }
    let id = derived_id(a, key);
    let digest = persistence::Sha256Digest::of_canonical(&raw)
        .map_err(|_| Error::invalid("Request cannot be canonicalized"))?
        .to_string();
    if let Some((image, upload)) = replay(s, id, &digest).await? {
        return Ok((image, upload, true));
    }
    if let Some(capabilities) = &body.vm_capabilities {
        validate_vm_declaration(a.admin, body.kind, &body.source, capabilities)?;
    }
    let prepared = crate::catalog_import::prepare(s, id, &body).await?;
    let mut tx = s.store.pool.begin().await?;
    if body.kind == ImageKind::VmDisk
        && let Some(project) = body.project_id
        && let Some(bytes) = prepared.reserved_bytes
    {
        crate::limits::ensure_image_storage(
            &mut tx,
            s.platform.project_defaults.storage_gib,
            project,
            bytes,
            None,
        )
        .await?;
    }
    let inserted = sqlx::query("INSERT INTO resource.images(id,name,kind,source,project_id,status,created_by,import_state,data_source) VALUES($1,$2,$3,$4,$5,'importing',$6,$7,$8) ON CONFLICT (id) DO NOTHING")
        .bind(id)
        .bind(body.name.trim())
        .bind(body.kind.as_str())
        .bind(serde_json::to_value(&prepared.source)?)
        .bind(body.project_id)
        .bind(json!({"issuer":a.issuer,"subject":a.subject,"clientId":a.client_id,"requestSha256":digest}))
        .bind(&prepared.state)
        .bind(body.vm_capabilities.map(|caps| json!({"vmCapabilities":caps})))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if inserted == 0 {
        tx.rollback().await?;
        let (image, upload) = replay(s, id, &digest)
            .await?
            .ok_or_else(|| Error::conflict("Image identity conflict"))?;
        return Ok((image, upload, true));
    }
    tx.commit().await?;
    let image = load(&s.store.pool, id).await?;
    let upload = crate::catalog_import::upload_target(s, &image, &prepared.state).await?;
    Ok((image, upload, false))
}
pub async fn admin_create(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateImage>,
) -> Result<Response, Error> {
    admin(&a)?;
    let key = crate::api::key(&h)?;
    let (image, upload, replayed) = create_image(&s, &a, body, raw, key).await?;
    let body = Json(CreatedImage { image, upload });
    Ok(if replayed {
        body.into_response()
    } else {
        (StatusCode::CREATED, body).into_response()
    })
}
/// Project-scoped upload: the caller must be able to mutate the target project,
/// and the image always belongs to that project (platform images stay admin-only).
pub async fn create(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<CreateImage>,
) -> Result<Response, Error> {
    let project = body.project_id.ok_or_else(|| {
        Error::unprocessable(
            "invalid_argument",
            "projectId is required when creating a project image",
        )
    })?;
    s.identity
        .authorize(&a, project, crate::identity::Access::Mutate)
        .await?;
    let key = crate::api::key(&h)?;
    let (image, upload, replayed) = create_image(&s, &a, body, raw, key).await?;
    let body = Json(ImageUpload { image, upload });
    Ok(if replayed {
        body.into_response()
    } else {
        (StatusCode::CREATED, body).into_response()
    })
}
pub async fn get(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<Json<Image>, Error> {
    let image = load(&s.store.pool, id).await?;
    require_image_view(&s, &a, image.project_id).await?;
    Ok(Json(image))
}
async fn replay(
    s: &ApiState,
    id: Uuid,
    digest: &str,
) -> Result<Option<(Image, Option<UploadTarget>)>, Error> {
    let Some(row) = sqlx::query("SELECT created_by->>'requestSha256' AS request,import_state FROM resource.images WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
    else {
        return Ok(None);
    };
    if row.try_get::<Option<String>, _>("request")?.as_deref() != Some(digest) {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "Idempotency-Key was used with a different request",
        ));
    }
    let state: Value = row.try_get("import_state")?;
    let image = load(&s.store.pool, id).await?;
    let upload = crate::catalog_import::upload_target(s, &image, &state).await?;
    Ok(Some((image, upload)))
}
pub async fn admin_update(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    h: HeaderMap,
    MutationJson { typed: body, raw }: MutationJson<UpdateImage>,
) -> Result<Json<Image>, Error> {
    admin(&a)?;
    let expected = i64::try_from(crate::api::revision(&h)?)
        .map_err(|_| Error::invalid("Invalid If-Match revision"))?;
    if body.name.as_deref().is_some_and(|name| !valid_name(name)) {
        return Err(Error::invalid(
            "Image name must be 1-128 printable characters",
        ));
    }
    let mut tx = s.store.pool.begin().await?;
    let row = sqlx::query("SELECT status,revision,kind,source,digest FROM resource.images WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::not_found)?;
    if row.try_get::<i64, _>("revision")? != expected {
        return Err(Error::conflict("If-Match revision is stale"));
    }
    if crate::vm_probe::pinned(&s.platform, row.try_get("digest")?) {
        return Err(Error::conflict("Withdraw the deployment's routing image approval before editing it"));
    }
    let current: ImageStatus = serde_json::from_value(Value::String(row.try_get("status")?))?;
    let status = match body.status {
        None => current,
        Some(target) => {
            if !matches!(target, ImageStatus::Ready | ImageStatus::Disabled) {
                return Err(Error::invalid("status may only be ready or disabled"));
            }
            if !matches!(current, ImageStatus::Ready | ImageStatus::Disabled) {
                return Err(Error::conflict(
                    "Only ready or disabled images can change status",
                ));
            }
            target
        }
    };
    if let Some(capabilities) = &body.vm_capabilities {
        validate_vm_declaration(
            a.admin,
            serde_json::from_value(Value::String(row.try_get("kind")?))?,
            &serde_json::from_value(row.try_get("source")?)?,
            capabilities,
        )?;
    }
    // Omission keeps the declaration. An explicit null withdraws it for future VMs.
    sqlx::query("UPDATE resource.images SET name=COALESCE($2,name),status=$3,\
        data_source=CASE WHEN NOT $4 THEN data_source WHEN $5::jsonb IS NULL THEN data_source-'vmCapabilities' \
        ELSE jsonb_set(COALESCE(data_source,'{}'::jsonb),'{vmCapabilities}',$5) END,\
        revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(body.name.as_deref().map(str::trim))
        .bind(status.as_str())
        .bind(raw.get("vmCapabilities").is_some())
        .bind(body.vm_capabilities.map(serde_json::to_value).transpose()?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(load(&s.store.pool, id).await?))
}
pub async fn admin_delete(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Error> {
    admin(&a)?;
    delete_image(&s, &a, id, true).await
}
/// Project route: only the owning project's owner/editor may delete; a platform
/// image stays administrator-only.
pub async fn delete(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Error> {
    delete_image(&s, &a, id, false).await
}
async fn delete_image(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
    admin_only: bool,
) -> Result<StatusCode, Error> {
    let row = sqlx::query("SELECT project_id FROM resource.images WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.store.pool)
        .await?
        .ok_or_else(Error::not_found)?;
    let authorized_project: Option<Uuid> = row.try_get("project_id")?;
    if !admin_only {
        require_image_mutation(s, a, authorized_project).await?;
    }
    let mut tx = s.store.pool.begin().await?;
    let row = sqlx::query(
        "SELECT project_id,source,status,import_state,digest FROM resource.images WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(Error::not_found)?;
    let project: Option<Uuid> = row.try_get("project_id")?;
    if project.is_none() && crate::vm_probe::pinned(&s.platform, row.try_get("digest")?) {
        return Err(Error::conflict("Withdraw the deployment's routing image approval before deleting it"));
    }
    if !admin_only && project != authorized_project {
        return Err(Error::conflict(
            "Image changed while the request was authorized; retry",
        ));
    }
    let source: ImageSource = serde_json::from_value(row.try_get("source")?)?;
    if let ImageSource::Builtin(builtin) = &source
        && s.platform
            .builtin_images
            .iter()
            .any(|b| b.name == builtin.name)
    {
        return Err(Error::conflict(
            "Builtin images are managed by deployment settings",
        ));
    }
    let status: String = row.try_get("status")?;
    let state: Value = row.try_get("import_state")?;
    if status == "verifying" || (status == "importing" && state["step"] != "awaitingUpload") {
        return Err(Error::conflict(
            "Import in progress; delete after it is ready or failed",
        ));
    }
    let users: Vec<Uuid> = sqlx::query_scalar("SELECT resource_id FROM resource.resource_locations WHERE lifecycle<>'deleted' AND plan->'profile'->>'image_id'=$1::text ORDER BY resource_id LIMIT 50")
        .bind(id.to_string())
        .fetch_all(&mut *tx)
        .await?;
    if !users.is_empty() {
        return Err(Error::new(
            StatusCode::CONFLICT,
            "image_in_use",
            "Live resources use this image",
        )
        .with_references(
            users
                .into_iter()
                .map(|id| ("resourceId".to_owned(), id.to_string())),
        ));
    }
    cleanup(&s.worker, id).await?;
    sqlx::query("DELETE FROM resource.images WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
/// Promote a project image into the platform catalog. Promotion is not a delete:
/// resources already using the image keep working and are not refused.
pub async fn promote(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<Uuid>,
    _: crate::api::EmptyMutation,
) -> Result<Json<Image>, Error> {
    admin(&a)?;
    let mut tx = s.store.pool.begin().await?;
    let row =
        sqlx::query("SELECT name,project_id,status FROM resource.images WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(Error::not_found)?;
    let status: String = row.try_get("status")?;
    if !matches!(status.as_str(), "ready" | "disabled") {
        return Err(Error::conflict(
            "Only ready or disabled images can be promoted",
        ));
    }
    let Some(project) = row.try_get::<Option<Uuid>, _>("project_id")? else {
        tx.rollback().await?;
        return Ok(Json(load(&s.store.pool, id).await?));
    };
    let name: String = row.try_get("name")?;
    sqlx::query("UPDATE resource.images SET project_id=NULL,revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit_promotion(&s, &a, id, &name, project).await?;
    tx.commit().await?;
    Ok(Json(load(&s.store.pool, id).await?))
}
async fn audit_promotion(
    s: &ApiState,
    a: &Actor,
    id: Uuid,
    name: &str,
    project: Uuid,
) -> Result<(), Error> {
    let target = s
        .identity
        .supervisor
        .join("/internal/v1/audit-events")
        .map_err(|_| Error::invalid("Invalid Supervisor audit URL"))?;
    let mut headers = HeaderMap::new();
    s.identity
        .tokens
        .bearer_auth_for(
            &mut headers,
            "labweaver-supervisor",
            &std::collections::BTreeSet::from(["invoke".into()]),
        )
        .await
        .map_err(|_| Error::unavailable("Audit authentication unavailable"))?;
    let event = contracts::platform::ConnectionAuditEvent {
        event_id: Uuid::now_v7(),
        at: crate::now()?,
        kind: contracts::platform::ConnectionEventKind::ImagePromote,
        actor_issuer: a.issuer.clone(),
        actor_subject: a.subject.clone(),
        actor_client_id: a.client_id.clone(),
        actor_kind: None,
        client_ip: None,
        project_id: Some(project),
        resource_id: None,
        object: id.to_string(),
        detail: json!({"imageId": id, "name": truncate(name, 128)}),
    };
    let response = s
        .identity
        .http
        .post(target)
        .headers(headers)
        .json(&event)
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Error::unavailable(
            "Supervisor refused the image promotion audit event",
        ));
    }
    Ok(())
}
pub async fn seed(worker: &Worker) -> Result<(), Error> {
    for builtin in &worker.platform.builtin_images {
        sqlx::query("INSERT INTO resource.images(id,name,kind,source,status,digest,created_by,import_state) VALUES($1,$2,$3,$4,'verifying',$5,'{\"kind\":\"deployment\"}','{\"step\":\"selftest\"}') ON CONFLICT ((source->'builtin'->>'name')) WHERE source ? 'builtin' DO UPDATE SET digest=EXCLUDED.digest,kind=EXCLUDED.kind,status='verifying',capabilities=NULL,failure=NULL,size_bytes=NULL,import_state=EXCLUDED.import_state,revision=resource.images.revision+1,updated_at=now() WHERE resource.images.digest IS DISTINCT FROM EXCLUDED.digest OR resource.images.status='failed'")
            .bind(Uuid::now_v7())
            .bind(&builtin.name)
            .bind(builtin.kind.as_str())
            .bind(json!({"builtin":{"name":builtin.name}}))
            .bind(&builtin.reference)
            .execute(&worker.store.pool)
            .await?;
    }
    Ok(())
}
pub async fn run(worker: &Worker, stop: watch::Receiver<bool>) {
    let mut harbor = None;
    let mut seeded = false;
    let mut timer = tokio::time::interval(Duration::from_secs(3));
    loop {
        timer.tick().await;
        if !seeded {
            match seed(worker).await {
                Ok(()) => seeded = true,
                Err(e) => tracing::error!(
                    event = "resource.catalog.seed.failed",
                    diagnostic_code = e.code
                ),
            }
        }
        if harbor.is_none() {
            if let Ok(client) = harbor_client(&worker.platform) {
                harbor = Some(client);
            } else {
                tracing::error!(event = "resource.catalog.harbor.unavailable");
                continue;
            }
        }
        let Some(client) = &harbor else { continue };
        if let Err(e) = tick(worker, client, &stop).await {
            tracing::error!(
                event = "resource.catalog.tick.failed",
                diagnostic_code = e.code
            );
        }
    }
}
async fn tick(
    worker: &Worker,
    harbor: &reqwest::Client,
    stop: &watch::Receiver<bool>,
) -> Result<(), Error> {
    crate::catalog_import::expire_uploads(worker).await?;
    let rows = sqlx::query("SELECT id,kind,project_id,source,status,digest,revision,import_state,updated_at FROM resource.images WHERE status IN ('importing','verifying') AND import_state->>'step' IS DISTINCT FROM 'awaitingUpload' ORDER BY updated_at,id LIMIT 8")
        .fetch_all(&worker.store.pool)
        .await?;
    for row in rows {
        let id: Uuid = row.try_get("id")?;
        let revision: i64 = row.try_get("revision")?;
        if let Err(error) = advance(worker, harbor, stop, &row).await {
            let updated: time::OffsetDateTime = row.try_get("updated_at")?;
            let expired = time::OffsetDateTime::now_utc() - updated > STEP_DEADLINE;
            if !error.status.is_server_error() {
                fail(worker, id, revision, &error.code, &error.detail).await?;
            } else if expired {
                fail(
                    worker,
                    id,
                    revision,
                    "resource_creation_failed",
                    &format!("Import step timed out: {}", error.detail),
                )
                .await?;
            } else {
                tracing::warn!(
                    event = "resource.catalog.step.retry",
                    diagnostic_code = error.code
                );
            }
        }
    }
    crate::catalog_scan::tick(worker, harbor).await?;
    sweep(worker).await
}
async fn advance(
    worker: &Worker,
    harbor: &reqwest::Client,
    stop: &watch::Receiver<bool>,
    row: &PgRow,
) -> Result<(), Error> {
    let status: String = row.try_get("status")?;
    let state: Value = row.try_get("import_state")?;
    if status == "verifying" {
        return selftest_step(worker, row).await;
    }
    if state["step"] == "harbor" {
        return harbor_step(worker, harbor, row).await;
    }
    crate::catalog_import::advance(worker, harbor, stop, row).await
}
async fn harbor_step(worker: &Worker, harbor: &reqwest::Client, row: &PgRow) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let ImageSource::Harbor(source) = serde_json::from_value(row.try_get("source")?)? else {
        return Err(Error::invalid("Image source is not Harbor"));
    };
    let (location, digest) = harbor_reference(&worker.platform, &source.reference)?;
    let size = images::verify_platform_manifest(harbor, &location, &digest)
        .await
        .map_err(image_error)?;
    sqlx::query("UPDATE resource.images SET status='verifying',digest=$3,size_bytes=$4,import_state='{\"step\":\"selftest\"}',revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='importing'")
        .bind(id)
        .bind(row.try_get::<i64, _>("revision")?)
        .bind(&source.reference)
        .bind(i64::try_from(size).unwrap_or(i64::MAX))
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
pub(crate) fn pods(worker: &Worker) -> Api<DynamicObject> {
    Api::namespaced_with(
        worker.kube.clone(),
        &images_namespace(worker.stage),
        &network::api_resource("v1", "Pod"),
    )
}
const DESKTOP_IMAGE: &str = "ubuntu-24.04-desktop";

fn trusted_desktop(platform: &Platform, reference: &str) -> bool {
    platform.builtin_images.iter().any(|image|
        image.name == DESKTOP_IMAGE && image.reference == reference)
}

pub(crate) async fn require_desktop(worker: &Worker, id: Uuid, reference: &str) -> Result<(), Error> {
    if trusted_desktop(&worker.platform, reference) && sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM resource.images WHERE id=$1 AND digest=$2
         AND source->'builtin'->>'name'=$3 AND project_id IS NULL AND status='ready'
         AND capabilities->'desktop'='true'::jsonb)",
    ).bind(id).bind(reference).bind(DESKTOP_IMAGE).fetch_one(&worker.store.pool).await? {
        return Ok(());
    }
    Err(Error::unprocessable("capability_unavailable", "Select a verified desktop image"))
}

async fn selftest_step(worker: &Worker, row: &PgRow) -> Result<(), Error> {
    let id: Uuid = row.try_get("id")?;
    let revision: i64 = row.try_get("revision")?;
    let kind: String = row.try_get("kind")?;
    if kind != ImageKind::Container.as_str() {
        return Err(Error::invalid("Only container images are self-tested"));
    }
    let reference: String = row
        .try_get::<Option<String>, _>("digest")?
        .ok_or_else(|| Error::invalid("Verified image has no digest"))?;
    let updated: time::OffsetDateTime = row.try_get("updated_at")?;
    let late = time::OffsetDateTime::now_utc() - updated > SELFTEST_DEADLINE;
    let name = selftest_name(id, revision);
    let api = pods(worker);
    let Some(pod) = api.get_opt(&name).await.map_err(CoreError::from)? else {
        if late {
            return Err(Error::unprocessable(
                "runtime_error",
                "Selftest Pod could not be started",
            ));
        }
        let pod = render_selftest(&worker.platform, worker.stage, id, revision, &reference)?;
        return match api.create(&PostParams::default(), &pod).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 409 => Ok(()),
            Err(kube::Error::Api(e)) if (400..500).contains(&e.code) => Err(Error::unprocessable(
                "capability_unavailable",
                format!("Selftest Pod rejected: {}", truncate(&e.message, 300)),
            )),
            Err(e) => Err(CoreError::from(e).into()),
        };
    };
    let pod = serde_json::to_value(&pod)?;
    let outcome = match selftest_outcome(&pod) {
        Outcome::NeedLogs => {
            let typed: Api<Pod> =
                Api::namespaced(worker.kube.clone(), &images_namespace(worker.stage));
            let logs = typed
                .logs(
                    &name,
                    &LogParams {
                        container: Some("selftest".into()),
                        tail_lines: Some(5),
                        limit_bytes: Some(8192),
                        ..LogParams::default()
                    },
                )
                .await
                .map_err(CoreError::from)?;
            capabilities_line(&logs)
        }
        other => other,
    };
    match outcome {
        Outcome::Pending(reason) if late => {
            delete_ignoring_missing(&api, &name).await?;
            Err(Error::unprocessable(
                "runtime_error",
                format!("Selftest did not finish in time ({reason})"),
            ))
        }
        Outcome::Pending(_) | Outcome::NeedLogs => Ok(()),
        Outcome::Ready(mut capabilities) => {
            capabilities.desktop &= trusted_desktop(&worker.platform, &reference)
                && row.try_get::<Value, _>("source")?["builtin"]["name"] == DESKTOP_IMAGE;
            sqlx::query("UPDATE resource.images SET status='ready',capabilities=$3,failure=NULL,import_state='{}',revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status='verifying'")
                .bind(id)
                .bind(revision)
                .bind(serde_json::to_value(capabilities)?)
                .execute(&worker.store.pool)
                .await?;
            delete_ignoring_missing(&api, &name).await
        }
        Outcome::Failed(detail) => {
            delete_ignoring_missing(&api, &name).await?;
            Err(Error::unprocessable("runtime_error", detail))
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending(String),
    NeedLogs,
    Ready(ImageCapabilities),
    Failed(String),
}
fn capabilities_line(text: &str) -> Outcome {
    text.lines()
        .rev()
        .find_map(|line| serde_json::from_str::<ImageCapabilities>(line.trim()).ok())
        .map_or_else(
            || Outcome::Failed("Selftest output is not valid capabilities JSON".into()),
            Outcome::Ready,
        )
}
#[must_use]
pub fn selftest_outcome(pod: &Value) -> Outcome {
    let status = &pod["status"];
    if status["reason"] == "DeadlineExceeded" {
        return Outcome::Failed(format!(
            "Selftest timed out after {SELFTEST_SECONDS} seconds"
        ));
    }
    let find = |list: &str, name: &str| {
        status[list]
            .as_array()
            .and_then(|items| items.iter().find(|c| c["name"] == name))
            .map(|c| &c["state"])
    };
    let terminated = find("containerStatuses", "selftest")
        .map(|state| &state["terminated"])
        .filter(|t| t.is_object());
    let toolbox = find("initContainerStatuses", "toolbox")
        .map(|state| &state["terminated"])
        .filter(|t| t.is_object() && t["exitCode"] != 0);
    if toolbox.is_some() {
        return Outcome::Failed("Toolbox installation into the selftest Pod failed".into());
    }
    if let Some(terminated) = terminated {
        return match terminated["exitCode"].as_i64() {
            Some(0) => terminated["message"]
                .as_str()
                .filter(|m| !m.trim().is_empty())
                .map_or(Outcome::NeedLogs, capabilities_line),
            Some(code) => Outcome::Failed(format!("lw-runtime selftest exited with code {code}")),
            None => Outcome::Failed("Selftest container terminated without exit code".into()),
        };
    }
    if status["phase"] == "Failed" {
        return Outcome::Failed(format!(
            "Selftest Pod failed: {}",
            status["reason"].as_str().unwrap_or("unknown")
        ));
    }
    let waiting = ["initContainerStatuses", "containerStatuses"]
        .iter()
        .filter_map(|list| status[*list].as_array())
        .flatten()
        .find_map(|c| c["state"]["waiting"]["reason"].as_str());
    Outcome::Pending(waiting.unwrap_or("Scheduling").to_owned())
}
pub fn render_selftest(
    platform: &Platform,
    stage: Stage,
    id: Uuid,
    revision: i64,
    reference: &str,
) -> Result<DynamicObject, Error> {
    if !images::digest_image(reference) || !images::digest_image(&platform.toolbox_image) {
        return Err(Error::invalid("Selftest images must be digest-pinned"));
    }
    let desktop = trusted_desktop(platform, reference);
    let uid = if desktop { 1000 } else { 0 };
    let memory = if desktop { "1Gi" } else { "256Mi" };
    let quantities = json!({"cpu":"250m","memory":memory,"ephemeral-storage":"1Gi"});
    Ok(network::dynamic(
        "v1",
        "Pod",
        json!({
            "metadata":{"name":selftest_name(id, revision),"namespace":images_namespace(stage),
                "labels":{"labweaver.io/stage":stage.as_str(),"labweaver.io/image-id":id.to_string(),
                    "labweaver.io/component":"image-selftest"}},
            "spec":{"runtimeClassName":USER_RUNTIME_CLASS,"hostUsers":false,
                "automountServiceAccountToken":false,"enableServiceLinks":false,
                "restartPolicy":"Never","activeDeadlineSeconds":SELFTEST_SECONDS,
                "nodeSelector":{"labweaver.io/user-runtime":"true"},
                "securityContext":{"seccompProfile":{"type":"RuntimeDefault"}},
                "initContainers":[{"name":"toolbox","image":platform.toolbox_image,
                    "command":[RUNTIME_BINARY,"install-toolbox","/toolbox"],
                    "securityContext":init_security(&["CHOWN","DAC_OVERRIDE","FOWNER"]),
                    "resources":init_resources(),
                    "volumeMounts":[{"name":"toolbox","mountPath":"/toolbox"}]}],
                "containers":[{"name":"selftest","image":reference,"command":[RUNTIME_BINARY,"selftest"],
                    "securityContext":{"runAsUser":uid,"runAsGroup":uid,"runAsNonRoot":desktop,"privileged":false,
                        "allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},
                        "seccompProfile":{"type":"RuntimeDefault"}},
                    "resources":{"requests":quantities.clone(),"limits":quantities},
                    "volumeMounts":[{"name":"toolbox","mountPath":"/opt/labweaver","readOnly":true}]}],
                "volumes":[{"name":"toolbox","emptyDir":{"sizeLimit":"256Mi"}}]}
        }),
    )?)
}
pub(crate) async fn delete_ignoring_missing(
    api: &Api<DynamicObject>,
    name: &str,
) -> Result<(), Error> {
    match api.delete(name, &DeleteParams::background()).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
        Err(e) => Err(CoreError::from(e).into()),
    }
}
fn labeled(worker: &Worker, api_version: &str, kind: &str) -> Api<DynamicObject> {
    Api::namespaced_with(
        worker.kube.clone(),
        &images_namespace(worker.stage),
        &network::api_resource(api_version, kind),
    )
}
pub(crate) async fn cleanup_native(
    worker: &Worker,
    id: Uuid,
    keep_volume: bool,
) -> Result<(), Error> {
    let selector = format!("labweaver.io/image-id={id}");
    let mut kinds = vec![("batch/v1", "Job"), ("v1", "Secret"), ("v1", "Pod")];
    if !keep_volume {
        kinds.extend([
            ("cdi.kubevirt.io/v1beta1", "DataSource"),
            ("cdi.kubevirt.io/v1beta1", "DataVolume"),
        ]);
    }
    for (api_version, kind) in kinds {
        let api = labeled(worker, api_version, kind);
        let items = api
            .list(&ListParams::default().labels(&selector))
            .await
            .map_err(CoreError::from)?;
        for item in items {
            if let Some(name) = &item.metadata.name {
                delete_ignoring_missing(&api, name).await?;
            }
        }
    }
    Ok(())
}
pub(crate) async fn cleanup(worker: &Worker, id: Uuid) -> Result<(), Error> {
    cleanup_native(worker, id, false).await?;
    crate::catalog_import::delete_staged(worker, id).await
}
pub(crate) async fn fail(
    worker: &Worker,
    id: Uuid,
    revision: i64,
    code: &str,
    detail: &str,
) -> Result<(), Error> {
    cleanup(worker, id).await?;
    sqlx::query("UPDATE resource.images SET status='failed',failure=$3,import_state='{}',revision=revision+1,updated_at=now() WHERE id=$1 AND revision=$2 AND status IN ('importing','verifying')")
        .bind(id)
        .bind(revision)
        .bind(json!({"code":code,"detail":truncate(detail, 512)}))
        .execute(&worker.store.pool)
        .await?;
    Ok(())
}
async fn sweep(worker: &Worker) -> Result<(), Error> {
    let api = pods(worker);
    let items = api
        .list(&ListParams::default().labels("labweaver.io/component=image-selftest"))
        .await
        .map_err(CoreError::from)?;
    for pod in items {
        let Some(name) = pod.metadata.name.clone() else {
            continue;
        };
        let id = pod
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("labweaver.io/image-id"))
            .and_then(|v| v.parse::<Uuid>().ok());
        let current = match id {
            Some(id) => sqlx::query(
                "SELECT revision FROM resource.images WHERE id=$1 AND status='verifying'",
            )
            .bind(id)
            .fetch_optional(&worker.store.pool)
            .await?
            .map(|row| {
                row.try_get::<i64, _>("revision")
                    .map(|rev| selftest_name(id, rev))
            })
            .transpose()?,
            None => None,
        };
        if current.as_deref() != Some(name.as_str()) {
            delete_ignoring_missing(&api, &name).await?;
        }
    }
    Ok(())
}
pub async fn builtin(
    State(s): State<Arc<ApiState>>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> Result<Json<contracts::resource::BuiltinImageRef>, Error> {
    let sandbox = a
        .service
        .as_ref()
        .and_then(|client| s.identity.scenarios.get(client))
        .is_some_and(|endpoint| {
            endpoint.owner_service == contracts::resource::OwnerService::Sandbox
        });
    if !sandbox {
        return Err(Error::forbidden());
    }
    let image_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM resource.images WHERE source->'builtin'->>'name'=$1 AND status='ready'",
    )
    .bind(&name)
    .fetch_optional(&s.store.pool)
    .await?
    .ok_or_else(Error::not_found)?;
    Ok(Json(contracts::resource::BuiltinImageRef { image_id }))
}
