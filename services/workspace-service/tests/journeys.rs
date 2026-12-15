//! Real TLS/OIDC/Resource journeys, executed by the Workspace cluster suite.
use futures_util::FutureExt as _;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;
type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
struct Fixture {
    http: reqwest::Client,
    base: url::Url,
    user: String,
    viewer: String,
    admin: String,
    issuer: String,
    viewer_sub: String,
    cluster: Uuid,
    workspaces: Mutex<Vec<Uuid>>,
    project: Uuid,
}
fn secret(name: &str) -> Result<String> {
    Ok(std::fs::read_to_string(std::env::var(name)?)?
        .trim()
        .to_owned())
}
impl Fixture {
    async fn new() -> Result<Arc<Self>> {
        let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
        let http = auth::no_redirect_http_client(Some(&ca), auth::TransportSecurityMode::Strict)?;
        let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
        let user = secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let viewer = secret("LABWEAVER_TEST_USER_B_TOKEN_FILE")?;
        let admin = secret("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
        let verifier = auth::caller::CallerTokenVerifier::discover(
            &auth::ServiceAuthConfig::new(
                &issuer,
                "labweaver-api".into(),
                std::env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
                    .split(',')
                    .map(str::to_owned)
                    .collect(),
                std::collections::BTreeSet::new(),
                std::collections::BTreeSet::from(["RS256".into()]),
                600,
                5,
                auth::TransportSecurityMode::Strict,
            )?,
            http.clone(),
        )
        .await?;
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_str(&format!("Bearer {viewer}"))?,
        );
        let viewer_sub = verifier.authenticate(&headers).await?.claims.sub;
        let base = url::Url::parse(&std::env::var("LABWEAVER_TEST_BASE_URL")?)?;
        let response = http
            .post(base.join("/api/v1/projects")?)
            .bearer_auth(&user)
            .header("Idempotency-Key", Uuid::now_v7().to_string())
            .json(&json!({"name":format!("workspace-verification-{}",Uuid::now_v7())}))
            .send()
            .await?;
        if response.status() != StatusCode::CREATED {
            return Err(format!("Project creation failed: {}", response.status()).into());
        }
        let project: Value = response.json().await?;
        let project = serde_json::from_value(project["id"].clone())?;
        Ok(Arc::new(Self {
            http,
            base,
            user,
            viewer,
            admin,
            issuer,
            viewer_sub,
            cluster: std::env::var("LABWEAVER_TEST_CLUSTER_ID")?.parse()?,
            workspaces: Mutex::new(Vec::new()),
            project,
        }))
    }
    async fn request(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Value,
        revision: Option<String>,
    ) -> Result<(StatusCode, Value)> {
        let mut request = self
            .http
            .request(method, self.base.join(path)?)
            .bearer_auth(token)
            .header("Idempotency-Key", Uuid::now_v7().to_string())
            .timeout(Duration::from_secs(45));
        if !body.is_null() {
            request = request.json(&body);
        }
        if let Some(revision) = revision {
            request = request.header("If-Match", revision);
        }
        let response = request.send().await?;
        let status = response.status();
        Ok((status, response.json().await?))
    }
    async fn expect(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Value,
        expected: StatusCode,
    ) -> Result<Value> {
        let (status, value) = self.request(token, method, path, body, None).await?;
        if status != expected {
            return Err(format!("{path}: expected {expected}, got {status}: {value}").into());
        }
        Ok(value)
    }
    async fn wait(&self, url: &str) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(240);
        loop {
            let value = self
                .expect(&self.user, Method::GET, url, Value::Null, StatusCode::OK)
                .await?;
            if matches!(
                value["status"].as_str(),
                Some("succeeded" | "failed" | "cancelled")
            ) {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err(format!("Operation timed out: {url}").into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    async fn create(&self, template: Option<Uuid>) -> Result<(Uuid, Value)> {
        let value=self.expect(&self.user,Method::POST,"/api/v1/workspaces",json!({"projectId":self.project,"clusterId":self.cluster,"name":"verification","templateVersionId":template,"parameters":{}}),StatusCode::ACCEPTED).await?;
        let id = serde_json::from_value(value["workspaceId"].clone())?;
        self.workspaces
            .lock()
            .map_err(|_| "fixture lock poisoned")?
            .push(id);
        let operation = self
            .wait(value["statusUrl"].as_str().ok_or("missing statusUrl")?)
            .await?;
        Ok((id, operation))
    }
    async fn publish(
        &self,
        name: &str,
        version: &str,
        resources: Value,
        family: Option<Uuid>,
    ) -> Result<Uuid> {
        let path = family.map_or_else(
            || "/api/v1/templates".to_owned(),
            |id| format!("/api/v1/templates/{id}/versions"),
        );
        let value=self.expect(&self.admin,Method::POST,&path,json!({"name":name,"version":version,"parameters":{},"sharedDirectory":null,"resources":resources}),StatusCode::CREATED).await?;
        Ok(serde_json::from_value(value["id"].clone())?)
    }
    async fn workspace(&self, id: Uuid) -> Result<Value> {
        self.expect(&self.user, Method::GET, &format!("/api/v1/workspaces/{id}"),
            Value::Null, StatusCode::OK).await
    }
    async fn delete_workspace(&self, id: Uuid) -> Result {
        let accepted = self.expect(
            &self.user, Method::DELETE,
            &format!("/api/v1/workspaces/{id}?confirmName=verification"),
            Value::Null, StatusCode::ACCEPTED,
        ).await?;
        let operation = self.wait(accepted["statusUrl"].as_str().ok_or("missing cleanup statusUrl")?).await?;
        if operation["status"] != "succeeded" {
            return Err(format!("Workspace cleanup failed: {operation}").into());
        }
        Ok(())
    }
    async fn cleanup(&self) -> Result {
        let ids = self
            .workspaces
            .lock()
            .map_err(|_| "fixture lock poisoned")?
            .clone();
        for id in &ids {
            if self.workspace(*id).await?["status"] != "deleted" {
                self.delete_workspace(*id).await?;
            }
        }
        // A retained shared project directory outlives its workspaces, so the
        // project stays referenced until the fixture reclaims it explicitly.
        let volumes = self
            .expect(
                &self.user,
                Method::GET,
                &format!("/api/v1/resources?projectId={}&kind=volume", self.project),
                Value::Null,
                StatusCode::OK,
            )
            .await?;
        for item in volumes["items"].as_array().cloned().unwrap_or_default() {
            if item["status"] == "deleted" {
                continue;
            }
            let Some(volume) = item["resourceId"].as_str() else {
                continue;
            };
            // A retained shared directory is owned by its workspace, so only the
            // workspace resource action may reclaim it once no workspace uses it.
            for id in &ids {
                let (status, value) = self
                    .request(
                        &self.user,
                        Method::DELETE,
                        &format!("/api/v1/workspaces/{id}/resources/{volume}"),
                        Value::Null,
                        None,
                    )
                    .await?;
                if status == StatusCode::NOT_FOUND {
                    continue;
                }
                if status != StatusCode::ACCEPTED {
                    return Err(format!("Project volume reclaim failed: {status}: {value}").into());
                }
                let operation = self
                    .wait(
                        value["statusUrl"]
                            .as_str()
                            .ok_or("missing volume cleanup statusUrl")?,
                    )
                    .await?;
                if operation["status"] != "succeeded" {
                    return Err(format!("Project volume cleanup failed: {operation}").into());
                }
                break;
            }
        }
        let project = self
            .expect(
                &self.user,
                Method::GET,
                &format!("/api/v1/projects/{}", self.project),
                Value::Null,
                StatusCode::OK,
            )
            .await?;
        let (status, value) = self
            .request(
                &self.user,
                Method::DELETE,
                &format!("/api/v1/projects/{}", self.project),
                Value::Null,
                Some(project["revision"].to_string()),
            )
            .await?;
        if status != StatusCode::OK {
            return Err(format!("Project cleanup failed: {value}").into());
        }
        Ok(())
    }
}
async fn run<F, Fut>(body: F) -> Result
where
    F: FnOnce(Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result>,
{
    let fixture = Fixture::new().await?;
    let result = AssertUnwindSafe(body(fixture.clone())).catch_unwind().await;
    let cleanup = fixture.cleanup().await;
    match result {
        Ok(result) => {
            result?;
            cleanup?;
            Ok(())
        }
        Err(error) => {
            cleanup?;
            std::panic::resume_unwind(error)
        }
    }
}
fn container(name: &str, spec: Value) -> Value {
    json!({"name":name,"kind":"container","spec":spec,"dependsOn":[],"deletePolicy":"delete","guestSupportsVirtiofs":false})
}
#[tokio::test]
async fn template_errors_are_422_with_paths_and_viewer_pi_start_is_403() -> Result {
    run(|fixture|async move{
    let invalid=json!({"name":format!("invalid-{}",Uuid::now_v7()),"version":"1","parameters":{},"sharedDirectory":null,"resources":[{"name":"worker","kind":"container","spec":{},"dependsOn":["missing"],"deletePolicy":"delete","guestSupportsVirtiofs":false}]});
    let error=fixture.expect(&fixture.admin,Method::POST,"/api/v1/templates",invalid,StatusCode::UNPROCESSABLE_ENTITY).await?;assert_eq!(error["violations"][0]["field"],"/resources/0/dependsOn/0");
    fixture.expect(&fixture.user,Method::POST,&format!("/api/v1/projects/{}/members",fixture.project),json!({"issuer":fixture.issuer,"subjectId":fixture.viewer_sub,"role":"viewer"}),StatusCode::OK).await?;
    let (id,operation)=fixture.create(None).await?;assert_eq!(operation["status"],"succeeded");fixture.expect(&fixture.viewer,Method::POST,&format!("/api/v1/workspaces/{id}/pi-sessions"),json!({"mode":"rpc"}),StatusCode::FORBIDDEN).await?;Ok(())}).await
}
#[tokio::test]
async fn last_deleted_workspace_can_reclaim_the_original_shared_volume_once() -> Result {
    run(|f| async move {
        let (owner, created) = f.create(None).await?;
        assert_eq!(created["status"], "succeeded");
        let (alias, created) = f.create(None).await?;
        assert_eq!(created["status"], "succeeded");
        let shared = |ws: &Value| -> Result<Uuid> {
            let binding = ws["resources"].as_array().ok_or("missing bindings")?
                .iter().find(|item| item["logicalName"] == "project-work"
                    && item["shared"] == true && item["deletePolicy"] == "retain")
                .ok_or("missing retained project binding")?;
            Ok(serde_json::from_value(binding["resourceId"].clone())?)
        };
        let volume = shared(&f.workspace(owner).await?)?;
        let path = |id| format!("/api/v1/workspaces/{id}/resources/{volume}");
        assert_eq!(shared(&f.workspace(alias).await?)?, volume);
        f.expect(&f.user, Method::DELETE, &path(owner), Value::Null, StatusCode::CONFLICT).await?;
        f.delete_workspace(owner).await?;
        f.expect(&f.user, Method::DELETE, &path(owner), Value::Null, StatusCode::CONFLICT).await?;
        f.delete_workspace(alias).await?;
        let tombstone = f.workspace(alias).await?;
        assert_eq!(tombstone["status"], "deleted");
        assert_eq!(shared(&tombstone)?, volume);
        let volume_url = f.base.join(&format!("/api/v1/resources/{volume}"))?;
        let get_volume = || f.http.get(volume_url.clone()).bearer_auth(&f.user);
        let retained: Value = get_volume().send().await?.error_for_status()?.json().await?;
        assert_eq!(retained["status"], "ready");
        assert_eq!(retained["owner"]["ownerId"], json!(owner));
        f.expect(&f.user, Method::POST, &format!("{}/start", path(alias)),
            Value::Null, StatusCode::CONFLICT).await?;
        f.expect(&f.user, Method::POST, &format!("/api/v1/projects/{}/members", f.project),
            json!({"issuer":f.issuer,"subjectId":f.viewer_sub,"role":"viewer"}), StatusCode::OK).await?;
        f.expect(&f.viewer, Method::DELETE, &path(alias), Value::Null, StatusCode::FORBIDDEN).await?;
        let (status, _) = f.request(&f.user, Method::DELETE, &path(alias), Value::Null,
            Some((tombstone["revision"].as_u64().ok_or("missing revision")? + 1).to_string())).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let key = Uuid::now_v7().to_string();
        let url = f.base.join(&path(alias))?;
        let reclaim = || f.http.delete(url.clone()).bearer_auth(&f.user).header("Idempotency-Key", &key).send();
        let (a, b) = tokio::try_join!(reclaim(), reclaim())?;
        assert_eq!(a.status(), StatusCode::ACCEPTED);
        assert_eq!(b.status(), StatusCode::ACCEPTED);
        let accepted: Value = a.json().await?;
        assert_eq!(accepted, b.json::<Value>().await?);
        assert_eq!(accepted["workspaceId"], json!(alias));
        let operation = f.wait(accepted["statusUrl"].as_str().ok_or("missing statusUrl")?).await?;
        assert_eq!(operation["status"], "succeeded", "{operation}");
        for id in [owner, alias] {
            let ws = f.workspace(id).await?;
            assert_eq!(ws["status"], "deleted");
            assert!(ws["resources"].as_array().ok_or("missing resources")?.is_empty());
        }
        assert_eq!(get_volume().send().await?.error_for_status()?.json::<Value>().await?["status"], "deleted");
        let (next, created) = f.create(None).await?;
        assert_eq!(created["status"], "succeeded");
        let replacement = shared(&f.workspace(next).await?)?;
        assert_ne!(replacement, volume);
        let replay = reclaim().await?;
        assert_eq!(replay.status(), StatusCode::ACCEPTED);
        assert_eq!(replay.json::<Value>().await?, accepted);
        assert_eq!(shared(&f.workspace(next).await?)?, replacement);
        Ok(())
    }).await
}
#[tokio::test]
async fn same_named_project_templates_have_isolated_versions_and_destinations() -> Result {
    run(|first| async move {
        run(|second| async move {
            let name = format!("private-{}", Uuid::now_v7());
            let publish = |owner| json!({
                "name":name,"version":"1","resources":[],
                "visibility":"project","ownerId":owner
            });
            let versions = "/api/v1/templates";
            first.expect(&first.user, Method::POST, versions,
                json!({"name":name,"version":"1","resources":[]}), StatusCode::FORBIDDEN).await?;
            let a = first.expect(&first.user, Method::POST, versions,
                publish(first.project), StatusCode::CREATED).await?;
            let b = second.expect(&second.user, Method::POST, versions,
                publish(second.project), StatusCode::CREATED).await?;
            let a_id: Uuid = serde_json::from_value(a["id"].clone())?;
            let b_id: Uuid = serde_json::from_value(b["id"].clone())?;
            let a_path = format!("{versions}/{a_id}/versions");
            let b_path = format!("{versions}/{b_id}/versions");
            let mut moved = publish(second.project);
            moved["version"] = json!("2");
            first.expect(&first.user, Method::POST, &a_path, moved, StatusCode::CONFLICT).await?;
            let next = json!({"name":name,"version":"2","resources":[]});
            let a2 = first.expect(&first.user, Method::POST, &a_path,
                next.clone(), StatusCode::CREATED).await?;
            assert_eq!(a2["ownerId"], json!(first.project));
            assert_eq!(a2["visibility"], "project");
            first.expect(&first.user, Method::POST, versions,
                json!({"name":name,"version":"3","resources":[],
                       "visibility":"project","ownerId":first.project}), StatusCode::CONFLICT).await?;
            let b2 = second.expect(&second.user, Method::POST, &b_path,
                next.clone(), StatusCode::CREATED).await?;
            first.expect(&first.user, Method::POST,
                &format!("/api/v1/projects/{}/members", first.project),
                json!({"issuer":first.issuer,"subjectId":first.viewer_sub,"role":"viewer"}),
                StatusCode::OK).await?;
            first.expect(&first.viewer, Method::POST, &a_path, next.clone(), StatusCode::FORBIDDEN).await?;
            first.expect(&first.viewer, Method::POST, &b_path, next, StatusCode::NOT_FOUND).await?;
            let read = first.expect(&first.viewer, Method::GET, &format!("{a_path}/2"),
                Value::Null, StatusCode::OK).await?;
            assert_eq!(read["id"], a2["id"]);
            for suffix in ["2", "2/export"] {
                first.expect(&first.viewer, Method::GET, &format!("{b_path}/{suffix}"),
                    Value::Null, StatusCode::NOT_FOUND).await?;
            }
            let exported = first.http.get(first.base.join(&format!("{a_path}/2/export"))?)
                .bearer_auth(&first.viewer).send().await?;
            assert_eq!(exported.status(), StatusCode::OK);
            let yaml: contracts::workspace::TemplateInput = serde_yaml::from_slice(&exported.bytes().await?)?;
            assert_eq!(yaml.owner_id, Some(first.project));
            let mut page = format!("{versions}?limit=1");
            let mut seen = Vec::new();
            loop {
                let response = first.expect(&first.viewer, Method::GET, &page,
                    Value::Null, StatusCode::OK).await?;
                let item = &response["items"][0];
                assert_ne!(item["id"], b["id"]);
                assert_ne!(item["id"], b2["id"]);
                if item["name"] == name {
                    seen.push(item["id"].clone());
                }
                if item["id"] == a["id"] {
                    break;
                }
                let cursor = response["nextCursor"].as_str().ok_or("visible version was skipped")?;
                page = format!("{versions}?limit=1&cursor={cursor}");
            }
            assert_eq!(seen, vec![a2["id"].clone(), a["id"].clone()]);
            // Even an editor of both projects may not instantiate B in A.
            first.expect(&first.user, Method::POST, "/api/v1/workspaces",
                json!({"name":"verification","projectId":first.project,
                    "clusterId":first.cluster,"templateVersionId":b_id}), StatusCode::NOT_FOUND).await?;
            let (id, operation) = first.create(Some(a_id)).await?;
            assert_eq!(operation["status"], "succeeded");
            let ws = first.expect(&first.user, Method::GET,
                &format!("/api/v1/workspaces/{id}"), Value::Null, StatusCode::OK).await?;
            first.expect(&first.user, Method::POST, &format!("/api/v1/workspaces/{id}/upgrade-preview"),
                json!({"targetTemplateVersionId":b_id,"expectedRevision":ws["revision"]}),
                StatusCode::NOT_FOUND).await?;
            Ok(())
        }).await
    }).await
}
#[tokio::test]
async fn failed_only_retry_preserves_successful_resource_ids() -> Result {
    run(|fixture| async move {
        let spec: Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "LABWEAVER_TEST_WORKSPACE_CONTAINER_SPEC_FILE",
        )?)?)?;
        let mut invalid = spec.clone();
        invalid["profile"]["cpu"] = json!("invalid-cpu-quantity");
        let template = fixture
            .publish(
                &format!("partial-{}", Uuid::now_v7()),
                "1",
                json!([container("successful", spec), container("failed", invalid)]),
                None,
            )
            .await?;
        let (id, operation) = fixture.create(Some(template)).await?;
        assert_eq!(operation["status"], "failed");
        let successful = operation["results"]
            .as_array()
            .ok_or("missing results")?
            .iter()
            .find(|result| result["logicalName"] == "successful")
            .ok_or("missing successful resource")?;
        assert_eq!(successful["status"], "succeeded");
        let resource = successful["resourceId"].clone();
        assert!(resource.is_string());
        let accepted = fixture
            .expect(
                &fixture.user,
                Method::POST,
                &format!(
                    "/api/v1/workspaces/operations/{}/retry",
                    operation["operationId"]
                        .as_str()
                        .ok_or("missing operationId")?
                ),
                Value::Null,
                StatusCode::ACCEPTED,
            )
            .await?;
        let retry = fixture
            .wait(accepted["statusUrl"].as_str().ok_or("missing retry URL")?)
            .await?;
        assert_eq!(retry["status"], "failed");
        let successful = retry["results"]
            .as_array()
            .ok_or("missing retry results")?
            .iter()
            .find(|result| result["logicalName"] == "successful")
            .ok_or("missing successful retry result")?;
        assert_eq!(successful["resourceId"], resource);
        assert_eq!(successful["status"], "succeeded");
        let workspace = fixture
            .expect(
                &fixture.user,
                Method::GET,
                &format!("/api/v1/workspaces/{id}"),
                Value::Null,
                StatusCode::OK,
            )
            .await?;
        assert_eq!(
            workspace["resources"]
                .as_array()
                .ok_or("missing bindings")?
                .iter()
                .filter(|binding| binding["shared"] != json!(true))
                .count(),
            1
        );
        Ok(())
    })
    .await
}
#[tokio::test]
async fn upgrade_resolves_a_template_subnet_and_cannot_rewire_a_bound_machine() -> Result {
    run(|fixture| async move {
        let name = format!("managed-network-{}", Uuid::now_v7());
        let subnet = |name: &str, cidr: &str| json!({
            "name":name,"kind":"network","deletePolicy":"delete","spec":{"subnet":{"cidr":cidr}}
        });
        let a = subnet("lan-a", "192.168.40.0/24");
        let b = subnet("lan-b", "192.168.50.0/24");
        let root = fixture.publish(&name, "1", json!([a,b]), None).await?;
        let (id, created) = fixture.create(Some(root)).await?;
        assert_eq!(created["status"], "succeeded", "{created}");
        let ws = fixture.workspace(id).await?;
        let binding = |ws: &Value, name: &str| -> Result<Uuid> {
            let item = ws["resources"].as_array().ok_or("no bindings")?.iter()
                .find(|r| r["logicalName"] == name).ok_or("no matching binding")?;
            Ok(serde_json::from_value(item["resourceId"].clone())?)
        };
        let network_id = binding(&ws, "lan-a")?;
        let spec: Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "LABWEAVER_TEST_WORKSPACE_CONTAINER_SPEC_FILE",
        )?)?)?;
        let machine = |network: &str| {
            let mut worker = container("worker", spec.clone());
            worker["dependsOn"] = json!([network]);
            worker["spec"]["interfaces"] = json!([{"name":"net1","networkName":network}]);
            worker
        };
        let next = fixture.publish(&name, "2", json!([machine("lan-a"),a,b]), Some(root)).await?;
        let preview_path = format!("/api/v1/workspaces/{id}/upgrade-preview");
        let preview = fixture.expect(&fixture.user, Method::POST, &preview_path,
            json!({"targetTemplateVersionId":next,"expectedRevision":ws["revision"]}), StatusCode::OK).await?;
        let accepted = fixture.expect(&fixture.user, Method::POST, &format!("/api/v1/workspaces/{id}/upgrade"),
            json!({"previewId":preview["previewId"],"expectedRevision":ws["revision"]}), StatusCode::ACCEPTED).await?;
        let upgraded = fixture.wait(accepted["statusUrl"].as_str().ok_or("missing statusUrl")?).await?;
        assert_eq!(upgraded["status"], "succeeded", "{upgraded}");
        let ws = fixture.workspace(id).await?;
        let worker = binding(&ws, "worker")?;
        let actual = fixture.expect(&fixture.user, Method::GET, &format!("/api/v1/resources/{worker}"),
            Value::Null, StatusCode::OK).await?;
        assert_eq!(actual["spec"]["interfaces"], json!([{"name":"net1","networkId":network_id}]));
        let changed = fixture.publish(&name, "3", json!([machine("lan-b"),a,b]), Some(root)).await?;
        fixture.expect(&fixture.user, Method::POST, &preview_path,
            json!({"targetTemplateVersionId":changed,"expectedRevision":ws["revision"]}),
            StatusCode::CONFLICT).await?;
        Ok(())
    }).await
}
#[tokio::test]
async fn native_spec_change_invalidates_upgrade_preview_with_409() -> Result {
    run(|fixture| async move {
        let spec: Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "LABWEAVER_TEST_WORKSPACE_CONTAINER_SPEC_FILE",
        )?)?)?;
        let name = format!("upgrade-{}", Uuid::now_v7());
        let first = fixture
            .publish(&name, "1", json!([container("worker", spec.clone())]), None)
            .await?;
        let mut changed = spec;
        changed["env"]["WORKSPACE_UPGRADE_TEST"] = json!("2");
        let second = fixture
            .publish(
                &name,
                "2",
                json!([container("worker", changed)]),
                Some(first),
            )
            .await?;
        let (id, operation) = fixture.create(Some(first)).await?;
        assert_eq!(operation["status"], "succeeded");
        let workspace = fixture.workspace(id).await?;
        let revision = workspace["revision"].clone();
        let resource = workspace["resources"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["shared"] != json!(true)))
            .and_then(|item| item["resourceId"].as_str())
            .ok_or("missing binding")?;
        let preview_path = format!("/api/v1/workspaces/{id}/upgrade-preview");
        let preview = fixture
            .expect(
                &fixture.user,
                Method::POST,
                &preview_path,
                json!({"targetTemplateVersionId": second, "expectedRevision": revision}),
                StatusCode::OK,
            )
            .await?;
        let path = format!("/api/v1/workspaces/{id}/resources/{resource}/manifest");
        let mut manifest = fixture
            .expect(
                &fixture.user,
                Method::GET,
                &path,
                Value::Null,
                StatusCode::OK,
            )
            .await?;
        let version = manifest["resourceVersion"]
            .as_str()
            .ok_or("missing resourceVersion")?
            .to_owned();
        let container = &mut manifest["manifest"]["spec"]["template"]["spec"]["containers"][0];
        let existing_ports = container["ports"].as_array().cloned().unwrap_or_default();
        let port = (8080u16..=u16::MAX)
            .find(|port| {
                !existing_ports
                    .iter()
                    .any(|entry| entry["containerPort"].as_u64() == Some(u64::from(*port)))
            })
            .ok_or("no unused TCP port")?;
        let ports = json!([{"containerPort": port, "protocol": "TCP"}]);
        assert_ne!(container["ports"], ports);
        container["ports"] = ports.clone();
        let (status, accepted) = fixture
            .request(&fixture.user, Method::PUT, &path, manifest, Some(version))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        let applied = fixture
            .wait(
                accepted["statusUrl"]
                    .as_str()
                    .ok_or("missing manifest operation URL")?,
            )
            .await?;
        assert_eq!(applied["status"], "succeeded", "{applied}");
        let current = fixture
            .expect(
                &fixture.user,
                Method::GET,
                &path,
                Value::Null,
                StatusCode::OK,
            )
            .await?;
        assert_eq!(
            current["manifest"]["spec"]["template"]["spec"]["containers"][0]["ports"], ports,
            "{current}"
        );
        fixture
            .expect(
                &fixture.user,
                Method::POST,
                &format!("/api/v1/workspaces/{id}/upgrade"),
                json!({"previewId": preview["previewId"], "expectedRevision": revision}),
                StatusCode::CONFLICT,
            )
            .await?;
        Ok(())
    })
    .await
}
