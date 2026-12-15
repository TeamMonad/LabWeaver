//! Fixed topology claims for the restricted routing exercise. Image approval
//! and guest evidence are Resource decisions, never inferred from a report.
use crate::{Error, api::ApiState};
use axum::{Json, extract::{Path, State}};
use contracts::{resource::VolumeBacking, workspace::*};
use http::HeaderMap;
use serde_json::{Value, json};
use sqlx::Row;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

const NAME: &str = "三节点路由 · Ubuntu 24.04";
const MEMBERS: [&str; 6] = ["lan-a", "lan-b", "client", "router", "server", "report"];

pub(super) fn images(template: &TemplateInput) -> Option<(Uuid, Uuid)> {
    if template.visibility != TemplateVisibility::Platform || template.owner_id.is_some()
        || template.name != NAME || !matches!(template.version.as_str(), "1" | "2")
        || !template.parameters.is_empty()
        || !template.shared_directory.as_ref().is_some_and(|d| d.backing == VolumeBacking::Local && d.size_gi_b == 5)
    {
        return None;
    }
    let [a, b, client, router, server, report] = template.resources.as_slice() else { return None };
    if template.resources.iter().zip(MEMBERS).any(|(member, name)| {
        member.name != name || member.delete_policy != DeletePolicy::Delete || member.guest_supports_virtiofs
    }) {
        return None;
    }
    for (network, octet) in [(a, 40), (b, 50)] {
        if network.kind != ResourceKind::Network || !network.depends_on.is_empty()
            || network.spec != json!({"subnet": {
                "cidr":format!("192.168.{octet}.0/24"), "gateway":format!("192.168.{octet}.1")
            }})
        {
            return None;
        }
    }
    let image: Uuid = client.spec["imageId"].as_str()?.parse().ok()?;
    let report_image: Uuid = report.spec["profile"]["imageId"].as_str()?.parse().ok()?;
    if image.is_nil() || report_image.is_nil() || image == report_image {
        return None;
    }
    for (vm, networks) in [(client, &["lan-a"][..]), (router, &["lan-a", "lan-b"]), (server, &["lan-b"])] {
        if vm.kind != ResourceKind::Vm || vm.depends_on != networks
            || vm.spec != json!({
                "imageId":image,"cpu":1,"memory":"2Gi","systemDiskGiB":20,"firmware":"bios",
                "start":true,"sshAuthorizedKeys":[],"egressPolicy":"offline",
                "interfaces":networks.iter().map(|name| json!({"name":name,"networkName":name})).collect::<Vec<_>>()
            })
        {
            return None;
        }
    }
    if report.kind != ResourceKind::Container || !report.depends_on.is_empty()
        || report.spec != json!({"profile":{
            "name":"ubuntu-24.04","imageId":report_image,"cpu":"1","memory":"1Gi","diskGiB":5,
            "maxTimeoutSeconds":3600,"sudo":false,"dockerMode":"none","egressPolicy":"offline"
        }})
    {
        return None;
    }
    Some((image, report_image))
}

pub(super) fn creation_grant(
    version: &TemplateVersion,
    continuation: &Value,
    request: &CreateWorkspace,
) -> Result<Option<Value>, Error> {
    let approved = continuation["intent"]["routingSample"] == true;
    match (approved, images(&version.template)) {
        (false, None) => Ok(None),
        (true, Some((image, _))) if request.parameters.is_empty() && request.ssh_endpoints.is_empty()
            && continuation["intent"]["piEnabled"] == false => {
            let assignment: Uuid = serde::Deserialize::deserialize(&continuation["objectId"])
                .map_err(|_| Error::forbidden())?;
            Ok(Some(json!({"assignmentId":assignment,"templateVersionId":version.id,"imageId":image})))
        }
        _ => Err(Error::new(http::StatusCode::FORBIDDEN, "forbidden",
            "This topology requires an approved routing exercise assignment")),
    }
}

async fn service(state: &ApiState, headers: &HeaderMap) -> Result<(), Error> {
    let identity = state.services.authenticate_with_permission(headers, "invoke")
        .await.map_err(|_| Error::forbidden())?;
    if (identity.client_id != state.resource_client_id && identity.client_id != "labweaver-experiment")
        || headers.contains_key(auth::caller::CALLER_TOKEN)
        || headers.contains_key("x-labweaver-on-behalf-of-operation")
    {
        return Err(Error::forbidden());
    }
    Ok(())
}

async fn proof(state: &ApiState, id: Uuid) -> Result<RoutingTemplate, Error> {
    let version = state.store.template(id, None, None).await?;
    let (image_id, report_image_id) = images(&version.template).ok_or_else(Error::not_found)?;
    Ok(RoutingTemplate { template_version_id: id, image_id, report_image_id })
}

pub(super) async fn template_proof(
    State(state): State<Arc<ApiState>>, Path(id): Path<Uuid>, headers: HeaderMap,
) -> Result<Json<RoutingTemplate>, Error> {
    service(&state, &headers).await?;
    Ok(Json(proof(&state, id).await?))
}

pub(super) async fn workspace_proof(
    State(state): State<Arc<ApiState>>, Path(id): Path<Uuid>, headers: HeaderMap,
) -> Result<Json<RoutingWorkspace>, Error> {
    service(&state, &headers).await?;
    // Bind all six names to their original create step IDs. A later add,
    // replacement or upgrade must not acquire a previous assignment's proof.
    let row = sqlx::query(
        "SELECT w.project_id,w.cluster_id,w.template_version_id,
             (s.request->'routingSample'->>'assignmentId')::uuid AS assignment_id,
             jsonb_object_agg(b.logical_name,b.resource_id) AS resources
         FROM workspace.workspaces w
         JOIN workspace.operations o ON o.object_id=w.id AND o.project_id=w.project_id
             AND o.action='create' AND o.status='succeeded'
         JOIN workspace.operation_steps s ON s.operation_id=o.operation_id AND s.logical_name='client'
             AND s.request->'routingSample'->>'templateVersionId'=w.template_version_id::text
             AND s.request->'routingSample'->>'role'='client'
             AND s.request->'routingPreview'='false'::jsonb
         JOIN workspace.resource_bindings b ON b.workspace_id=w.id AND NOT b.shared
         LEFT JOIN workspace.operation_steps member ON member.operation_id=o.operation_id
             AND member.logical_name=b.logical_name AND member.resource_id=b.resource_id
             AND member.action='create' AND member.status='succeeded'
         WHERE w.id=$1 AND w.status='ready' AND NOT w.pi_enabled
             AND w.origin_service_client='labweaver-experiment' AND w.origin_operation_id IS NOT NULL
         GROUP BY w.id,o.operation_id,s.request
         HAVING count(*)=6 AND count(member.resource_id)=6 AND count(DISTINCT b.resource_id)=6",
    ).bind(id).fetch_optional(&state.store.pool).await?.ok_or_else(Error::not_found)?;
    let resources: BTreeMap<String, Uuid> = serde_json::from_value(row.try_get("resources")?)?;
    if !MEMBERS.iter().all(|name| resources.contains_key(*name)) {
        return Err(Error::not_found());
    }
    let template = proof(&state, row.try_get("template_version_id")?).await?;
    Ok(Json(RoutingWorkspace {
        workspace_id: id,
        assignment_id: row.try_get("assignment_id")?,
        project_id: row.try_get("project_id")?,
        cluster_id: row.try_get("cluster_id")?,
        template,
        resources,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template;

    #[test]
    fn restricted_disks_need_both_the_exact_platform_topology_and_assignment_approval()
    -> Result<(), Box<dyn std::error::Error>> {
        let image = Uuid::from_u128(1);
        let report = Uuid::from_u128(2);
        let template_id = Uuid::from_u128(3);
        let network = |name, octet| json!({
            "name":name, "kind":"network", "deletePolicy":"delete",
            "spec":{"subnet":{"cidr":format!("192.168.{octet}.0/24"),"gateway":format!("192.168.{octet}.1")}}
        });
        let vm = |name: &str, networks: &[&str]| json!({
            "name":name,"kind":"vm","deletePolicy":"delete","dependsOn":networks,
            "spec":{"imageId":image,"cpu":1,"memory":"2Gi","systemDiskGiB":20,
                    "egressPolicy":"offline","firmware":"bios","start":true,"sshAuthorizedKeys":[],
                    "interfaces":networks.iter().map(|n| json!({"name":n,"networkName":n})).collect::<Vec<_>>()}
        });
        let mut version: TemplateVersion = serde_json::from_value(json!({
            "id":template_id,"createdAt":"2026-01-01T00:00:00Z",
            "name":NAME,"version":"1","visibility":"platform","ownerId":null,
            "sharedDirectory":{"sizeGiB":5,"backing":"local"},"parameters":{},
            "resources":[network("lan-a",40),network("lan-b",50),
                vm("client",&["lan-a"]),vm("router",&["lan-a","lan-b"]),vm("server",&["lan-b"]),
                {"name":"report","kind":"container","deletePolicy":"delete","spec":{"profile":{
                    "name":"ubuntu-24.04","imageId":report,"cpu":"1","memory":"1Gi","diskGiB":5,
                    "maxTimeoutSeconds":3600,"sudo":false,"dockerMode":"none","egressPolicy":"offline"}}}]
        }))?;
        let request: CreateWorkspace = serde_json::from_value(json!({
            "projectId":Uuid::from_u128(4),"clusterId":Uuid::from_u128(5),"name":"assignment",
            "templateVersionId":template_id
        }))?;
        let assignment = Uuid::from_u128(6);
        let facts = json!({"objectId":assignment,"intent":{"routingSample":true,"piEnabled":false}});
        assert_eq!(images(&version.template), Some((image, report)));
        version.template.version = "unreviewed".into();
        assert!(images(&version.template).is_none());
        version.template.version = "2".into();
        assert_eq!(images(&version.template), Some((image, report)));
        let members = template::instantiate(&version.template, &request.parameters)
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(members[2].name, "client");
        assert!(creation_grant(&version, &Value::Null, &request).is_err());
        let grant = creation_grant(&version, &facts, &request)?.ok_or("missing assignment grant")?;
        assert_eq!(grant["assignmentId"], json!(assignment));
        version.template.visibility = TemplateVisibility::Project;
        assert!(creation_grant(&version, &facts, &request).is_err());
        version.template.visibility = TemplateVisibility::Platform;
        version.template.resources[2].spec["sshAuthorizedKeys"] = json!(["unapproved"]);
        assert!(creation_grant(&version, &facts, &request).is_err());
        assert!(template::validate(&version.template).is_err());
        Ok(())
    }
}
