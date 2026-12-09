//! Immutable template publication and upgrade preview/acceptance.
use super::{api::*, *};
use crate::store::{Step, Store, accepted, timestamp};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use contracts::{
    platform::{ListQuery, Page},
    workspace::*,
};
use http::HeaderMap;
use resource_client::Authorization;
use serde_json::{Value, json};
use sqlx::Row;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
fn admin(context: &Context) -> Result<(), Error> {
    if context.admin {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
fn check_upgrade_placement(
    workspace: &Workspace,
    target: &TemplateVersion,
    resources: &[TemplateResource],
) -> Result<(), Error> {
    let target_backing = target
        .template
        .shared_directory
        .as_ref()
        .map_or(contracts::resource::VolumeBacking::Local, |directory| {
            directory.backing
        });
    let current = workspace.shared_directory_backing.unwrap_or_default();
    if target_backing != current {
        let label = |backing: contracts::resource::VolumeBacking| match backing {
            contracts::resource::VolumeBacking::Local => "local",
            contracts::resource::VolumeBacking::Network => "network",
        };
        return Err(Error::placement_conflict(
            format!(
                "The shared directory backing cannot change from {} to {} during an upgrade",
                label(current),
                label(target_backing)
            ),
            &["project-work".to_owned()],
        ));
    }
    check_placement(resources, target_backing)
}
pub async fn list_templates(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Page<TemplateVersion>>, Error> {
    caller(&context)?;
    Ok(Json(state.store.templates(&query).await?))
}
pub async fn get_template_version(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, version)): Path<(Uuid, String)>,
) -> Result<Json<TemplateVersion>, Error> {
    caller(&context)?;
    Ok(Json(state.store.template_version(id, &version).await?))
}
pub async fn export_template(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path((id, version)): Path<(Uuid, String)>,
) -> Result<axum::response::Response, Error> {
    caller(&context)?;
    let version = state.store.template_version(id, &version).await?;
    let yaml = serde_yaml::to_string(&version.template)
        .map_err(|_| Error::invalid("Template YAML export failed"))?;
    Ok(([(http::header::CONTENT_TYPE, "application/yaml")], yaml).into_response())
}
pub async fn create_template(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Result<axum::response::Response, Error> {
    publish(&state, &context, &headers, &bytes, None).await
}
pub async fn create_template_version(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Result<axum::response::Response, Error> {
    publish(&state, &context, &headers, &bytes, Some(id)).await
}
async fn publish(
    state: &ApiState,
    context: &Context,
    headers: &HeaderMap,
    bytes: &[u8],
    family: Option<Uuid>,
) -> Result<axum::response::Response, Error> {
    admin(context)?;
    let raw: Value = if headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.starts_with("application/yaml") || value.starts_with("text/yaml")
        }) {
        serde_yaml::from_slice(bytes).map_err(|_| Error::invalid("Invalid template YAML"))?
    } else {
        contracts::parse_strict_json(bytes)
            .map_err(|_| Error::invalid("Invalid or duplicate-key template JSON"))?
    };
    let template: TemplateInput = serde_json::from_value(raw.clone())?;
    template::validate(&template)?;
    let route = if family.is_some() {
        "/api/v1/templates/{id}/versions"
    } else {
        "/api/v1/templates"
    };
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(headers)?,
            "POST",
            route,
            &json!({"id":family}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let id = Uuid::now_v7();
    let family = if let Some(existing) = family {
        let row =
            sqlx::query("SELECT template_id,name FROM workspace.template_versions WHERE id=$1")
                .bind(existing)
                .fetch_one(&mut *tx)
                .await?;
        if row.try_get::<String, _>("name")? != template.name {
            return Err(Error::conflict("Template family name is immutable"));
        }
        row.try_get("template_id")?
    } else {
        id
    };
    let created:time::OffsetDateTime=sqlx::query_scalar("INSERT INTO workspace.template_versions(id,template_id,name,version,parameters,shared_directory,resources) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING created_at").bind(id).bind(family).bind(&template.name).bind(&template.version).bind(json!(template.parameters)).bind(json!(template.shared_directory)).bind(json!(template.resources)).fetch_one(&mut *tx).await?;
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        None,
        None,
        "publish_template",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    let result = persistence::mutation::MutationResponse {
        status: 201,
        body: json!(TemplateVersion {
            id,
            template,
            visibility: None,
            owner_id: None,
            created_at: timestamp(created)?
        }),
    };
    Store::receipt(
        &mut tx,
        &context.actor,
        key(headers)?,
        "POST",
        route,
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub async fn preview_upgrade(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<axum::response::Response, Error> {
    let workspace = workspace(&state, &context, id, true).await?;
    let body: UpgradePreviewRequest = serde_json::from_value(raw.clone())?;
    let payer = billing(&state, &context, workspace.project_id).await?;
    if workspace.revision != body.expected_revision {
        return Err(Error::conflict("Workspace revision changed"));
    }
    let target = state
        .store
        .template(body.target_template_version_id)
        .await?;
    let resources = template::instantiate(&target.template, &workspace.parameters)?;
    check_upgrade_placement(&workspace, &target, &resources)?;
    let mut fingerprints = BTreeMap::new();
    let mut changes = Vec::new();
    for binding in workspace.resources.iter().filter(|binding| !binding.shared) {
        let native = state
            .resource
            .manifest(
                binding.resource_id,
                Authorization::Caller(caller(&context)?),
            )
            .await?;
        fingerprints.insert(
            binding.logical_name.clone(),
            template::fingerprint(&native.manifest).map_err(|error| vec![error])?,
        );
        if let Some(target) = resources
            .iter()
            .find(|resource| resource.name == binding.logical_name)
        {
            let current = state
                .resource
                .get(
                    binding.resource_id,
                    Authorization::Caller(caller(&context)?),
                )
                .await?;
            if current.spec != target.spec {
                changes.push(UpgradeChange {
                    logical_name: binding.logical_name.clone(),
                    action: "patch".into(),
                    restart_required: matches!(
                        target.kind,
                        ResourceKind::Container | ResourceKind::Vm
                    ),
                    deletes_resource: false,
                });
            }
        } else {
            changes.push(UpgradeChange {
                logical_name: binding.logical_name.clone(),
                action: if binding.delete_policy == DeletePolicy::Delete {
                    "delete"
                } else {
                    "unbind"
                }
                .into(),
                restart_required: false,
                deletes_resource: binding.delete_policy == DeletePolicy::Delete,
            });
        }
    }
    for resource in resources.iter().filter(|resource| {
        !workspace
            .resources
            .iter()
            .any(|binding| binding.logical_name == resource.name)
    }) {
        changes.push(UpgradeChange {
            logical_name: resource.name.clone(),
            action: "create".into(),
            restart_required: false,
            deletes_resource: false,
        });
    }
    let expires = time::OffsetDateTime::now_utc() + time::Duration::minutes(15);
    let preview = UpgradePreview {
        preview_id: Uuid::now_v7(),
        workspace_id: id,
        target_template_version_id: body.target_template_version_id,
        expected_revision: body.expected_revision,
        expires_at: timestamp(expires)?,
        resource_fingerprints: fingerprints,
        changes,
    };
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/upgrade-preview",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM workspace.workspaces WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if u64::try_from(revision).ok() != Some(body.expected_revision) {
        return Err(Error::conflict("Workspace revision changed"));
    }
    sqlx::query("INSERT INTO workspace.upgrade_previews(id,workspace_id,target_template_version_id,expected_revision,resource_fingerprints,diff,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(preview.preview_id).bind(id).bind(body.target_template_version_id).bind(revision).bind(json!(preview.resource_fingerprints)).bind(json!(preview)).bind(expires).execute(&mut *tx).await?;
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(workspace.project_id),
        Some(payer),
        "upgrade_preview",
        &[],
    )
    .await?;
    sqlx::query("UPDATE workspace.operations SET status='succeeded' WHERE operation_id=$1")
        .bind(operation)
        .execute(&mut *tx)
        .await?;
    let result = persistence::mutation::MutationResponse {
        status: 200,
        body: json!(preview),
    };
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/{id}/upgrade-preview",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
pub async fn upgrade(
    State(state): State<Arc<ApiState>>,
    Extension(context): Extension<Context>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    MutationJson(raw): MutationJson,
) -> Result<axum::response::Response, Error> {
    let workspace = workspace(&state, &context, id, true).await?;
    let body: UpgradeRequest = serde_json::from_value(raw.clone())?;
    let payer = billing(&state, &context, workspace.project_id).await?;
    let row = sqlx::query(
        "SELECT diff,expires_at FROM workspace.upgrade_previews WHERE id=$1 AND workspace_id=$2",
    )
    .bind(body.preview_id)
    .bind(id)
    .fetch_one(&state.store.pool)
    .await?;
    let preview: UpgradePreview = serde_json::from_value(row.try_get("diff")?)?;
    let (tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/upgrade",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    tx.rollback().await?;
    if row.try_get::<time::OffsetDateTime, _>("expires_at")? < time::OffsetDateTime::now_utc() {
        return Err(Error::conflict("Upgrade preview has expired"));
    }
    if workspace.revision != body.expected_revision
        || preview.expected_revision != body.expected_revision
    {
        return Err(Error::conflict("Workspace revision changed"));
    }
    for (name, before) in &preview.resource_fingerprints {
        let binding = workspace
            .resources
            .iter()
            .find(|binding| &binding.logical_name == name)
            .ok_or_else(|| Error::conflict("Resource bindings changed"))?;
        let manifest = state
            .resource
            .manifest(
                binding.resource_id,
                Authorization::Caller(caller(&context)?),
            )
            .await?;
        if &template::fingerprint(&manifest.manifest).map_err(|error| vec![error])? != before {
            return Err(Error::conflict(
                "Native spec or generation changed; create another preview",
            ));
        }
    }
    let target = state
        .store
        .template(preview.target_template_version_id)
        .await?;
    let resources = template::instantiate(&target.template, &workspace.parameters)?;
    check_upgrade_placement(&workspace, &target, &resources)?;
    let mut steps = Vec::new();
    for resource in &resources {
        if let Some(change) = preview
            .changes
            .iter()
            .find(|change| change.logical_name == resource.name)
        {
            let mut step = if change.action == "create" {
                create_step(id, workspace.project_id, workspace.cluster_id, resource)?
            } else {
                Step {
                    name: resource.name.clone(),
                    action: "patch".into(),
                    resource_id: workspace
                        .resources
                        .iter()
                        .find(|binding| binding.logical_name == resource.name)
                        .map(|binding| binding.resource_id),
                    request: json!({"spec":resource.spec}),
                    before: preview.resource_fingerprints.get(&resource.name).cloned(),
                }
            };
            step.request["targetTemplateVersionId"] = json!(preview.target_template_version_id);
            steps.push(step);
        }
    }
    for change in preview
        .changes
        .iter()
        .rev()
        .filter(|change| matches!(change.action.as_str(), "delete" | "unbind"))
    {
        let binding = workspace
            .resources
            .iter()
            .find(|binding| binding.logical_name == change.logical_name)
            .ok_or_else(Error::not_found)?;
        steps.push(Step {
            name: change.logical_name.clone(),
            action: change.action.clone(),
            resource_id: Some(binding.resource_id),
            request: json!({"targetTemplateVersionId":preview.target_template_version_id}),
            before: preview
                .resource_fingerprints
                .get(&change.logical_name)
                .cloned(),
        });
    }
    // The final durable step changes the template pointer only after every resource succeeded.
    steps.push(Step {
        name: "$finalize-upgrade".into(),
        action: "finalizeUpgrade".into(),
        resource_id: None,
        request: json!({"targetTemplateVersionId":preview.target_template_version_id}),
        before: None,
    });
    let (mut tx, replay) = state
        .store
        .begin(
            &context.actor,
            key(&headers)?,
            "POST",
            "/api/v1/workspaces/{id}/upgrade",
            &json!({"id":id}),
            &raw,
        )
        .await?;
    if let Some(replay) = replay {
        return response(replay);
    }
    let changed=sqlx::query("UPDATE workspace.workspaces SET status='upgrading' WHERE id=$1 AND revision=$2 AND status NOT IN ('creating','upgrading','deleting','deleted')").bind(id).bind(i64::try_from(body.expected_revision).map_err(|_|Error::invalid("Invalid revision"))?).execute(&mut *tx).await?.rows_affected();
    if changed != 1 {
        return Err(Error::conflict("Workspace changed or is busy"));
    }
    let operation = Store::accept(
        &mut tx,
        &context.actor,
        id,
        Some(workspace.project_id),
        Some(payer),
        "upgrade",
        &steps,
    )
    .await?;
    let result = accepted(id, operation)?;
    Store::receipt(
        &mut tx,
        &context.actor,
        key(&headers)?,
        "POST",
        "/api/v1/workspaces/{id}/upgrade",
        id,
        operation,
        &result,
    )
    .await?;
    tx.commit().await?;
    response(result)
}
