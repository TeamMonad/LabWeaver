use auth::{ServiceAuthConfig, ServiceTokenVerifier, TransportSecurityMode};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
};
use http::{HeaderValue, Request, StatusCode, header::AUTHORIZATION};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use supervisor_service::{
    api::{ApiState, router},
    store::Store,
};
use test_support::{TestResult, postgres};
use tower::ServiceExt;
use uuid::Uuid;
struct Fixture {
    app: Router,
    keys: auth::KeyRing,
    a: String,
    b: String,
    admin: String,
    issuer: String,
    subject_b: String,
}
impl Fixture {
    async fn new(pool: sqlx::PgPool) -> TestResult<Self> {
        let issuer = test_support::issuer()?;
        let clients = test_support::allowed_client_ids()?;
        let services = test_support::set("LABWEAVER_TEST_SERVICE_CLIENT_IDS")?;
        let http = test_support::http()?;
        let callers = test_support::caller_verifier(http.clone()).await?;
        let services = ServiceTokenVerifier::discover(
            ServiceAuthConfig::new(
                &issuer,
                "labweaver-supervisor".into(),
                services,
                BTreeSet::from(["invoke".into()]),
                BTreeSet::from(["RS256".into()]),
                600,
                5,
                TransportSecurityMode::Strict,
            )?,
            http.clone(),
        )
        .await?;
        let a = test_support::secret("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let b = test_support::secret("LABWEAVER_TEST_USER_B_TOKEN_FILE")?;
        let admin = test_support::secret("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
        let subject_b = callers
            .authenticate(&test_support::bearer(&b)?)
            .await?
            .claims
            .sub;
        let directory = supervisor_service::directory::Directory {
            http: http.clone(),
            tokens: test_support::realm_management_tokens(
                &http,
                &issuer,
                "LABWEAVER_TEST_DIRECTORY_CLIENT_ID",
                "LABWEAVER_TEST_DIRECTORY_SECRET_FILE",
            )
            .await?,
            admin_base: test_support::var("LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE")?.parse()?,
            issuer: issuer.clone(),
        };
        let keys = test_keys()?;
        // The verification configuration mounts the sandbox client's secret, and the
        // sandbox client is the available service identity with the
        // `labweaver-resource` audience. The directory client only has
        // `realm-management`, so it cannot mint tokens for the Resource calls; this
        // is still a real Keycloak-issued service token, just through another client.
        let sandbox_secret =
            std::path::Path::new(&test_support::var("LABWEAVER_TEST_RESOURCE_CONFIG")?)
                .with_file_name("sandbox-client-secret");
        let resource_tokens = auth::ServiceTokenClient::discover(
            auth::ServiceTokenClientConfig::new(
                &issuer,
                "labweaver-sandbox".into(),
                test_support::protected(&sandbox_secret)?,
                "labweaver-resource".into(),
                BTreeSet::new(),
                30,
                TransportSecurityMode::Strict,
            )?,
            http.clone(),
        )
        .await?;
        let (resource_base, resource_http) = resource_stub().await?;
        Ok(Self {
            keys: keys.clone(),
            app: router(Arc::new(ApiState {
                store: Store { pool, smtp: false },
                credential_keys: keys,
                directory,
                callers,
                services,
                interactive_clients: clients,
                operation_sources: BTreeMap::new(),
                resource_service_client_id: test_support::var("LABWEAVER_TEST_RESOURCE_CLIENT_ID")?,
                resource: supervisor_service::accounts::ResourceClient {
                    http: resource_http,
                    tokens: resource_tokens,
                    base: resource_base,
                },
                platform_stage: "test".into(),
            })),
            a,
            b,
            admin,
            issuer,
            subject_b,
        })
    }
    async fn request(
        &self,
        token: &str,
        method: &str,
        path: &str,
        key: Option<&str>,
        revision: Option<u64>,
        body: Value,
    ) -> TestResult<(StatusCode, Value)> {
        let mut credential = HeaderValue::from_str(&format!("Bearer {token}"))?;
        credential.set_sensitive(true);
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, credential)
            .header("content-type", "application/json");
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        if let Some(revision) = revision {
            request = request.header("if-match", revision.to_string());
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(serde_json::to_vec(&body)?))?)
            .await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1_048_576).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }
    async fn create(&self, name: &str, key: &str) -> TestResult<Value> {
        let (status, body) = self
            .request(
                &self.a,
                "POST",
                "/api/v1/projects",
                Some(key),
                None,
                json!({"name":name,"description":null}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        Ok(body)
    }
}
#[tokio::test]
async fn site_settings_concurrent_writes_and_guarded_idle_restore() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let path = "/api/v1/admin/site-settings";
        let (status, original) = f.request(&f.admin, "GET", path, None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK);
        let revision = original["revision"].as_u64().ok_or("missing settings revision")?;
        let mut body = json!({
            "siteName": original["siteName"],
            "footerContact": original["footerContact"],
            "teacherClaimValues": original["teacherClaimValues"],
            "courseIdleSeconds": 600
        });
        let put = |key, rev, body| f.request(&f.admin, "PUT", path, Some(key), rev, body);
        assert_eq!(put("missing", None, body.clone()).await?.0, StatusCode::BAD_REQUEST);
        assert_eq!(f.request(&f.a, "PUT", path, Some("denied"), Some(revision), body.clone()).await?.0, StatusCode::FORBIDDEN);
        let (status, temporary) = put("temporary", Some(revision), body.clone()).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(temporary["courseIdleSeconds"], 600);
        let temp_rev = temporary["revision"].as_u64().ok_or("missing temporary revision")?;
        assert!(temp_rev > revision);
        assert_eq!(put("temporary", Some(temp_rev), body.clone()).await?.1["diagnosticCode"], "idempotency_conflict");
        let mut restore = body.clone();
        restore["courseIdleSeconds"] = original["courseIdleSeconds"].clone();
        let (status, restored) = put("restore", Some(temp_rev), restore.clone()).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(restored["courseIdleSeconds"], original["courseIdleSeconds"]);
        let restored_rev = restored["revision"].as_u64().ok_or("missing restored revision")?;
        assert!(restored_rev > temp_rev);
        assert_eq!(put("temporary", Some(revision), body.clone()).await?.1, temporary);
        assert_eq!(f.request(&f.admin, "GET", path, None, None, Value::Null).await?.1, restored);

        // A non-editable flag must not invalidate a site settings snapshot.
        sqlx::query("UPDATE platform.site_settings SET revision=revision+1 WHERE key='root_pool_configured'")
            .execute(&pool).await?;
        let (_, second) = put("second", Some(restored_rev), body.clone()).await?;
        let current = second["revision"].as_u64().ok_or("missing second revision")?;
        let mut competing = body.clone();
        body["teacherClaimValues"] = json!(["faculty"]);
        competing["teacherClaimValues"] = json!(["instructor"]);
        let (a, b) = tokio::try_join!(
            put("admin-a", Some(current), body),
            put("admin-b", Some(current), competing)
        )?;
        let (winner, loser) = if a.0 == StatusCode::OK { (a,b) } else { (b,a) };
        assert_eq!(winner.0, StatusCode::OK);
        assert_eq!(loser.0, StatusCode::CONFLICT);
        assert_eq!(loser.1["diagnosticCode"], "conflict");
        assert_eq!(put("stale-restore", Some(current), restore).await?.0, StatusCode::CONFLICT);
        assert_eq!(f.request(&f.admin, "GET", path, None, None, Value::Null).await?.1, winner.1);
        Ok(())
    }).await
}

async fn register_cluster(pool: &sqlx::PgPool) -> TestResult<Uuid> {
    let cluster = Uuid::now_v7();
    sqlx::query("INSERT INTO resource.clusters(id,name,api_server,credential_secret_ref,ca_secret_ref,access_base_url) VALUES($1,$2,'https://api.invalid','credential','ca','https://access.invalid')").bind(cluster).bind(cluster.to_string()).execute(pool).await?;
    Ok(cluster)
}
#[tokio::test]
async fn project_create_replay_scope_and_reference_protected_delete() -> TestResult {
    postgres::run(|pool|async move{
        let f=Fixture::new(pool.clone()).await?;let project=f.create("project-a","create-a").await?;
        let repeated=f.create("project-a","create-a").await?;assert_eq!(project,repeated);
        let(status,body)=f.request(&f.a,"POST","/api/v1/projects",Some("create-a"),None,json!({"name":"changed","description":null})).await?;assert_eq!(status,StatusCode::CONFLICT);assert_eq!(body["diagnosticCode"],"idempotency_conflict");
        let path=format!("/api/v1/projects/{}",project["id"].as_str().ok_or("project ID missing")?);
        let(status,_)=f.request(&f.b,"GET",&path,None,None,Value::Null).await?;assert_eq!(status,StatusCode::NOT_FOUND);
        let(status,_)=f.request(&f.a,"POST",&format!("{path}/members"),Some("member-b"),None,json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"viewer"})).await?;assert_eq!(status,StatusCode::OK);
        let(status,_)=f.request(&f.b,"PATCH",&path,Some("viewer-write"),Some(1),json!({"name":"forbidden","description":null})).await?;assert_eq!(status,StatusCode::FORBIDDEN);
        let cluster = register_cluster(&pool).await?;
        let(status,_) = f.request(&f.admin,"POST","/api/v1/admin/clients",Some("client-reference"),None,json!({"clientId":format!("verification-{}",Uuid::now_v7().simple()),"allowedTenants":["test"],"allowedProfiles":["ubuntu-24.04"],"defaultClusterId":cluster,"billingProjectId":project["id"],"canDelegateSubject":true,"enabled":true})).await?;assert_eq!(status,StatusCode::ACCEPTED);
        let(status,problem)=f.request(&f.a,"DELETE",&path,Some("delete-nonempty"),Some(1),Value::Null).await?;assert_eq!(status,StatusCode::CONFLICT);assert!(problem["violations"].as_array().is_some_and(|r|r.iter().any(|r|r["field"]=="projectReference"&&r["message"].as_str().is_some_and(|m|m.starts_with("supervisor consumer ")))));
        let empty=f.create("empty","empty-create").await?;let empty_path=format!("/api/v1/projects/{}",empty["id"].as_str().ok_or("empty ID missing")?);
        let(status,_)=f.request(&f.a,"DELETE",&empty_path,Some("empty-delete"),Some(1),Value::Null).await?;assert_eq!(status,StatusCode::OK);
        let(status,_)=f.request(&f.a,"GET",&empty_path,None,None,Value::Null).await?;assert_eq!(status,StatusCode::NOT_FOUND);
        let membership_count:i64=sqlx::query_scalar("SELECT count(*) FROM platform.memberships WHERE project_id=$1").bind(Uuid::parse_str(project["id"].as_str().ok_or("ID")?)?).fetch_one(&pool).await?;assert_eq!(membership_count,2);
        Ok(())
    }).await
}
#[tokio::test]
async fn v0_shaped_project_receipts_replay_in_the_current_shape() -> TestResult {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let billing = f.create("v0-billing", "v0-billing").await?;
        let consumer = test_support::secret("LABWEAVER_TEST_CONSUMER_A_TOKEN_FILE")?;
        let azp = |token: &str| -> TestResult<String> {
            let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token.split('.').nth(1).ok_or("payload")?)?)?;
            Ok(claims["azp"].as_str().ok_or("azp")?.to_owned())
        };
        let client = azp(&consumer)?;
        assert_ne!(azp(&f.a)?, client, "consumer and project creator must be distinct clients");
        let cluster = register_cluster(&pool).await?;
        sqlx::query("INSERT INTO platform.service_clients(consumer_id,client_id,allowed_tenants,allowed_profiles,default_cluster_id,billing_project_id,can_delegate_subject,enabled,provisioning_state) VALUES($1,$2,ARRAY[$2],ARRAY['ubuntu-24.04'],$3,$4,false,true,'ready')")
            .bind(Uuid::now_v7()).bind(client).bind(cluster).bind(Uuid::parse_str(billing["id"].as_str().ok_or("id")?)?).execute(&pool).await?;
        let resolve = || async {
            let mut service = HeaderValue::from_str(&format!("Bearer {}", service_token()?))?;
            service.set_sensitive(true);
            let mut caller = HeaderValue::from_str(&consumer)?;
            caller.set_sensitive(true);
            let response = f.app.clone().oneshot(Request::builder().method("POST").uri("/internal/v1/external-subjects/resolve")
                .header(AUTHORIZATION, service).header(auth::caller::CALLER_TOKEN, caller)
                .header("idempotency-key", "resource-resolve-v0").body(Body::empty())?).await?;
            let status = response.status();
            let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await?)?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((status, body))
        };
        let (status, first) = resolve().await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        let project: contracts::platform::Project = serde_json::from_value(first.clone())?;
        let created = f.create("v0-created", "v0-create").await?;
        let v0 = |p: &Value| json!({"status": 0, "body": {"id": p["id"], "name": p["name"], "revision": p["revision"], "createdAt": p["createdAt"], "updatedAt": p["updatedAt"], "description": p["description"], "effectiveRole": p["effectiveRole"], "billingProjectId": p["billingProjectId"]}});
        for (operation, key, body, status) in [("resolveExternalSubject", "resource-resolve-v0", &first, 200), ("createProject", "v0-create", &created, 201)] {
            let mut stored = v0(body);
            stored["status"] = json!(status);
            let updated = sqlx::query("UPDATE platform.mutation_receipts SET response=$3 WHERE operation=$1 AND idempotency_key=$2").bind(operation).bind(key).bind(&stored).execute(&pool).await?;
            assert_eq!(updated.rows_affected(), 1, "{operation}");
        }
        let (status, replayed) = resolve().await?;
        assert_eq!((status, &replayed), (StatusCode::OK, &first));
        let decoded: contracts::platform::Project = serde_json::from_value(replayed)?;
        assert_eq!(decoded.id, project.id);
        let (status, replayed) = f.request(&f.a, "POST", "/api/v1/projects", Some("v0-create"), None, json!({"name":"v0-created","description":null})).await?;
        assert_eq!((status, &replayed), (StatusCode::CREATED, &created));
        assert!(replayed["dnsLabel"].is_string() && replayed["access"]["role"] == "owner", "{replayed}");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn deleted_resources_release_project_and_soft_delete_keeps_history() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let project = f.create("soft-delete", "soft-create").await?;
        let id = Uuid::parse_str(project["id"].as_str().ok_or("project ID missing")?)?;
        let revision = project["revision"].as_u64().ok_or("revision missing")?;
        let path = format!("/api/v1/projects/{id}");
        let (status, _) = f
            .request(&f.a, "POST", &format!("{path}/members"), Some("soft-member"), None,
                json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"viewer"}))
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (cluster, container) = (register_cluster(&pool).await?, Uuid::now_v7());
        sqlx::query("INSERT INTO resource.resource_locations(resource_id,project_id,billing_project_id,cluster_id,owner_service,owner_id,kind,lifecycle) VALUES($1,$2,$2,$3,'project',$2,'container','ready')").bind(container).bind(id).bind(cluster).execute(&pool).await?;
        sqlx::query("INSERT INTO resource.usage_intervals(id,resource_id,project_id,billing_project_id,incarnation,sequence,meter,resource_class,quantity,starts_at,ends_at,measurement_status,allocated,settled) VALUES($1,$2,$3,$3,'1',1,'vcpu_hour','container',1,now()-interval '1 hour',now(),'known',1,true)").bind(Uuid::now_v7()).bind(container).bind(id).execute(&pool).await?;
        let (status, problem) = f
            .request(&f.a, "DELETE", &path, Some("soft-delete-live"), Some(revision), Value::Null)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        let kinds: BTreeSet<&str> = problem["violations"]
            .as_array()
            .ok_or("violations missing")?
            .iter()
            .filter(|v| v["field"] == "projectReference")
            .filter_map(|v| v["message"].as_str())
            .filter_map(|m| {
                let mut parts = m.split(' ').skip(1);
                let kind = parts.next()?;
                (parts.next()? == container.to_string()).then_some(kind)
            })
            .collect();
        assert_eq!(kinds, BTreeSet::from(["container", "billing_resource"]), "{problem}");
        sqlx::query("UPDATE resource.resource_locations SET lifecycle='deleted' WHERE resource_id=$1").bind(container).execute(&pool).await?;
        let (status, body) = f
            .request(&f.a, "DELETE", &path, Some("soft-delete-empty"), Some(revision), Value::Null)
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        for token in [&f.a, &f.b, &f.admin] {
            let (status, _) = f.request(token, "GET", &path, None, None, Value::Null).await?;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        let (status, _) = f
            .request(&f.b, "GET", &format!("{path}/members"), None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = f
            .request(&f.a, "PATCH", &path, Some("soft-patch"), Some(revision + 1),
                json!({"name":"revived","description":null}))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for token in [&f.a, &f.admin] {
            let (status, page) = f
                .request(token, "GET", "/api/v1/projects?limit=100", None, None, Value::Null)
                .await?;
            assert_eq!(status, StatusCode::OK);
            assert!(
                !page["items"].as_array().ok_or("items")?.iter().any(|p| p["id"] == id.to_string()),
                "{page}"
            );
        }
        let history: (bool, i64, i64) = sqlx::query_as("SELECT (SELECT deleted_at IS NOT NULL FROM platform.projects WHERE id=$1),(SELECT count(*) FROM resource.resource_locations WHERE resource_id=$2),(SELECT count(*) FROM resource.usage_intervals WHERE resource_id=$2)").bind(id).bind(container).fetch_one(&pool).await?;
        assert_eq!(history, (true, 1, 1));
        let memberships: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.memberships WHERE project_id=$1").bind(id).fetch_one(&pool).await?;
        assert_eq!(memberships, 0);
        let reused = f.create("soft-delete", "soft-reuse").await?;
        assert_ne!(reused["id"], project["id"]);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn only_owner_cannot_be_demoted_or_removed() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let project = f.create("last-owner", "last-owner-create").await?;
        let id = Uuid::parse_str(project["id"].as_str().ok_or("project ID missing")?)?;
        let (issuer, owner): (String, String) = sqlx::query_as(
            "SELECT issuer,subject_id FROM platform.memberships WHERE project_id=$1 AND role='owner'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
        let members = format!("/api/v1/projects/{id}/members");
        let member = format!("{members}/{owner}");
        let (status, problem) = f
            .request(&f.a, "PATCH", &member, Some("last-owner-demote"), None,
                json!({"issuer":issuer,"subjectId":owner,"role":"viewer"}))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "last_owner_required");
        assert_eq!(problem["detail"], "Project must keep at least one owner");
        let (status, problem) = f
            .request(&f.a, "DELETE", &format!("{member}?issuer={issuer}"), Some("last-owner-remove"), None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "last_owner_required");
        let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.memberships WHERE project_id=$1 AND role='owner'").bind(id).fetch_one(&pool).await?;
        assert_eq!(owners, 1);
        let (status, _) = f
            .request(&f.a, "POST", &members, Some("last-owner-second"), None,
                json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"owner"}))
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (status, problem) = f
            .request(&f.a, "PATCH", &member, Some("last-owner-demote-allowed"), None,
                json!({"issuer":issuer,"subjectId":owner,"role":"viewer"}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{problem}");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn consumer_default_cluster_must_be_registered() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let project = f.create("cluster-catalog", "cluster-catalog-project").await?;
        let settings = |cluster: Uuid| json!({"allowedTenants":["test"],"allowedProfiles":["ubuntu-24.04"],"defaultClusterId":cluster,"billingProjectId":project["id"],"canDelegateSubject":false,"enabled":true});
        let client_id = format!("verification-{}", Uuid::now_v7().simple());
        let create = |cluster: Uuid| {
            let mut body = settings(cluster);
            body["clientId"] = json!(client_id);
            body
        };
        let (status, problem) = f
            .request(&f.admin, "POST", "/api/v1/admin/clients", Some("cluster-unknown-create"), None, create(Uuid::now_v7()))
            .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["diagnosticCode"], "cluster_not_found");
        assert_eq!(problem["detail"], "defaultClusterId is not a registered cluster");
        let cluster = register_cluster(&pool).await?;
        let (status, problem) = f
            .request(&f.admin, "POST", "/api/v1/admin/clients", Some("cluster-known-create"), None, create(cluster))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{problem}");
        let consumer: Uuid = sqlx::query_scalar("UPDATE platform.service_clients SET provisioning_state='ready' WHERE client_id=$1 RETURNING consumer_id")
            .bind(&client_id)
            .fetch_one(&pool)
            .await?;
        let path = format!("/api/v1/admin/clients/{consumer}");
        let (status, problem) = f
            .request(&f.admin, "PATCH", &path, Some("cluster-unknown-update"), Some(1), settings(Uuid::now_v7()))
            .await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["diagnosticCode"], "cluster_not_found");
        let (status, problem) = f
            .request(&f.admin, "PATCH", &path, Some("cluster-known-update"), Some(1), settings(cluster))
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{problem}");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn pagination_rechecks_scope_and_rejects_invalid_cursor() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        for n in 0..3 {
            f.create(&format!("project-{n}"), &format!("create-{n}"))
                .await?;
        }
        let (status, page) = f
            .request(
                &f.a,
                "GET",
                "/api/v1/projects?limit=2",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["items"].as_array().ok_or("items")?.len(), 2);
        let cursor = page["nextCursor"].as_str().ok_or("cursor missing")?;
        let (status, next) = f
            .request(
                &f.a,
                "GET",
                &format!("/api/v1/projects?limit=2&cursor={cursor}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(next["items"].as_array().ok_or("items")?.len(), 1);
        assert!(next["nextCursor"].is_null());
        let (status, foreign) = f
            .request(
                &f.b,
                "GET",
                &format!("/api/v1/projects?cursor={cursor}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(foreign["items"], json!([]));
        let (status, problem) = f
            .request(
                &f.a,
                "GET",
                "/api/v1/projects?cursor=invalid",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(problem["diagnosticCode"], "invalid_argument");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn ordinary_user_cannot_override_tenant_or_subject() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        let response = f
            .app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/projects")
                    .header(AUTHORIZATION, format!("Bearer {}", f.a))
                    .header("x-labweaver-tenant", "other")
                    .header("x-labweaver-subject", "victim")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        Ok(())
    })
    .await
}
fn test_keys() -> TestResult<auth::KeyRing> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
    Ok(auth::KeyRing::parse(
        "test".into(),
        &format!(
            "test:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        ),
    )?)
}
#[tokio::test]
async fn directory_requires_current_project_owner_or_platform_admin() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (status, _) = f.request(&f.b, "GET", "/api/v1/directory/users?query=verification", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let project = f.create("directory-owner", "directory-owner").await?;
        let path = format!("/api/v1/projects/{}/members", project["id"].as_str().ok_or("project ID")?);
        f.request(&f.a, "POST", &path, Some("directory-editor"), None, json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"editor"})).await?;
        let (status, _) = f.request(&f.b, "GET", "/api/v1/directory/users?query=verification", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for token in [&f.a, &f.admin] {
            let (status, users) = f.request(token, "GET", "/api/v1/directory/users?query=verification", None, None, Value::Null).await?;
            assert_eq!(status, StatusCode::OK);
            let users = users.as_array().ok_or("directory array")?;
            assert!(users.len() <= 50);
            for user in users { assert_eq!(user["issuer"], f.issuer); assert!(user["subjectId"].is_string()); assert!(user["username"].is_string()); }
        }
        sqlx::query("UPDATE platform.memberships SET role='viewer' WHERE project_id=$1 AND issuer=$2 AND subject_id<>$3").bind(Uuid::parse_str(project["id"].as_str().ok_or("ID")?)?).bind(&f.issuer).bind(&f.subject_b).execute(&pool).await?;
        let (status, _) = f.request(&f.a, "GET", "/api/v1/directory/users?query=verification", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        Ok(())
    }).await
}
#[tokio::test]
async fn consumer_create_and_rotate_reveal_secret_once() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let http = test_support::http()?;
        let directory = std::env::temp_dir().join(format!("lw-credentials-{}", Uuid::now_v7()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&directory)?;
        let admin = supervisor_service::keycloak::KeycloakAdmin {
            tokens: test_support::realm_management_tokens(&http, &f.issuer, "LABWEAVER_TEST_KEYCLOAK_ADMIN_CLIENT_ID", "LABWEAVER_TEST_KEYCLOAK_ADMIN_SECRET_FILE").await?,
            http, admin_base: test_support::var("LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE")?.parse()?,
            credential_directory: directory.clone(), credential_keys: f.keys.clone(),
        };
        admin.validate()?;
        let project = f.create("secret-delivery", "secret-project").await?;
        let (status, accepted) = f.request(&f.admin, "POST", "/api/v1/admin/clients", Some("secret-client"), None,
            json!({"clientId":format!("verification-{}",Uuid::now_v7().simple()),"allowedTenants":["test"],"allowedProfiles":["ubuntu-24.04"],"defaultClusterId":register_cluster(&pool).await?,"billingProjectId":project["id"],"canDelegateSubject":false,"enabled":true})).await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        let path = accepted["statusUrl"].as_str().ok_or("status URL")?;
        let (_, pending) = f.request(&f.admin,"GET",path,None,None,Value::Null).await?;
        assert!(pending["result"]["clientSecret"].is_null());
        assert!(admin.tick(&pool).await?);
        let (_, first) = f.request(&f.admin,"GET",path,None,None,Value::Null).await?;
        assert_eq!(first["status"], "succeeded");
        let first_secret = first["result"]["clientSecret"].as_str().ok_or("first delivery missing secret")?;
        assert!(!first_secret.is_empty());
        let consumer = first["result"]["consumerId"].as_str().ok_or("consumer ID")?;
        let (_, second) = f.request(&f.admin,"GET",path,None,None,Value::Null).await?;
        assert!(second["result"].get("clientSecret").is_none());
        let file: Value = serde_json::from_slice(&std::fs::read(first["result"]["credentialFile"].as_str().ok_or("credentialFile")?)?)?;
        let credential_file_matches = file["clientSecret"].as_str() == Some(first_secret);
        assert!(credential_file_matches);
        let (status, rotate) = f.request(&f.admin,"POST",&format!("/api/v1/admin/clients/{consumer}/rotate"),Some("secret-rotate"),None,Value::Null).await?;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(admin.tick(&pool).await?);
        let path = rotate["statusUrl"].as_str().ok_or("rotate status URL")?;
        let (a,b) = tokio::join!(f.request(&f.admin,"GET",path,None,None,Value::Null),f.request(&f.admin,"GET",path,None,None,Value::Null));
        let a=a?.1; let b=b?.1;
        assert_ne!(a["result"].get("clientSecret").is_some(), b["result"].get("clientSecret").is_some());
        let delivered = a["result"]["clientSecret"].as_str().or_else(|| b["result"]["clientSecret"].as_str()).ok_or("rotation secret missing")?;
        let secret_changed = delivered != first_secret;
        assert!(secret_changed);
        let (purged, delivered_at):(bool,bool)=sqlx::query_as("SELECT credential_ciphertext IS NULL AND credential_key_id IS NULL,credential_delivered_at IS NOT NULL FROM platform.operations WHERE operation_id=$1").bind(Uuid::parse_str(rotate["operationId"].as_str().ok_or("operation ID")?)?).fetch_one(&pool).await?;
        assert!(purged && delivered_at);
        f.request(&f.admin,"DELETE",&format!("/api/v1/admin/clients/{consumer}"),Some("secret-disable"),None,Value::Null).await?;
        assert!(admin.tick(&pool).await?);
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }).await
}
fn service_token() -> TestResult<String> {
    test_support::secret("LABWEAVER_TEST_SUPERVISOR_SERVICE_TOKEN_FILE")
}
async fn subject_of(f: &Fixture, token: &str) -> TestResult<String> {
    let (status, me) = f
        .request(token, "GET", "/api/v1/me", None, None, Value::Null)
        .await?;
    assert_eq!(status, StatusCode::OK, "{me}");
    Ok(me["subject"].as_str().ok_or("subject")?.to_owned())
}
#[tokio::test]
async fn account_csv_import_reports_duplicate_rows() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let tag = Uuid::now_v7().simple().to_string();
        let csv = format!("username,name,email,role\nm8a{tag},Alice,alice@example.edu,student\nM8A{tag},Again,,\nm8b{tag},Bob,,admin\nm8c{tag},Carol,,teacher\n");
        let (status, problem) = f.request(&f.a, "POST", "/api/v1/admin/accounts/import", Some("m8-import-user"), None, json!({"csv":csv})).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, body) = f.request(&f.admin, "POST", "/api/v1/admin/accounts/import", Some("m8-import"), None, json!({"csv":csv})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["rows"].as_array().ok_or("rows")?;
        let summary: Vec<(u64, &str, Option<&str>)> = rows.iter().map(|r| (r["row"].as_u64().unwrap_or(0), r["status"].as_str().unwrap_or(""), r["diagnosticCode"].as_str())).collect();
        assert_eq!(summary, vec![(1, "accepted", None), (2, "rejected", Some("username_taken")), (3, "rejected", Some("invalid_argument")), (4, "accepted", None)], "{body}");
        assert!(rows[1]["detail"].as_str().is_some_and(|d| d.contains("row 1")), "{body}");
        let (status, replay) = f.request(&f.admin, "POST", "/api/v1/admin/accounts/import", Some("m8-import"), None, json!({"csv":csv})).await?;
        assert_eq!((status, &replay), (StatusCode::OK, &body));
        let operation = Uuid::parse_str(body["operationId"].as_str().ok_or("operationId")?)?;
        let commands: Vec<(String, String, i32)> = sqlx::query_as("SELECT c.kind,a.status,c.row_number FROM platform.account_commands c JOIN platform.accounts a ON a.id=c.account_id WHERE c.operation_id=$1 AND c.completed_at IS NULL ORDER BY c.row_number")
            .bind(operation).fetch_all(&pool).await?;
        assert_eq!(commands, vec![("create".into(), "provisioning".into(), 1), ("create".into(), "provisioning".into(), 4)]);
        let teacher: bool = sqlx::query_scalar("SELECT teacher FROM platform.accounts WHERE username=$1").bind(format!("m8c{tag}")).fetch_one(&pool).await?;
        assert!(teacher);
        let (status, body) = f.request(&f.admin, "POST", "/api/v1/admin/accounts/import", Some("m8-import-again"), None, json!({"csv":format!("m8a{tag},Alice,,")})).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["rows"][0]["diagnosticCode"], "username_taken");
        let (status, problem) = f.request(&f.admin, "POST", "/api/v1/admin/accounts", Some("m8-create-taken"), None, json!({"username":format!("M8A{tag}"),"displayName":"Alice","email":null,"role":"student"})).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "username_taken");
        assert_eq!(problem["violations"][0]["field"], "username", "{problem}");
        let (status, problem) = f.request(&f.admin, "POST", "/api/v1/admin/accounts/import", Some("m8-import-big"), None, json!({"csv":"x\n".repeat(2001)})).await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["diagnosticCode"], "csv_invalid");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn account_disable_queues_offboarding_and_blocks_requests() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let subject_b = subject_of(&f, &f.b).await?;
        let project = f.create("m8-offboard", "m8-offboard-project").await?;
        let path = format!("/api/v1/projects/{}/members", project["id"].as_str().ok_or("id")?);
        let (status, _) = f.request(&f.a, "POST", &path, Some("m8-offboard-member"), None, json!({"issuer":f.issuer,"subjectId":subject_b,"role":"viewer"})).await?;
        assert_eq!(status, StatusCode::OK);
        let (status, before) = f.request(&service_token()?, "GET", "/internal/v1/access-snapshot?since=0", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{before}");
        let revision = before["revision"].as_u64().ok_or("revision")?;
        let account: Uuid = sqlx::query_scalar("SELECT id FROM platform.accounts WHERE issuer=$1 AND subject=$2").bind(&f.issuer).bind(&subject_b).fetch_one(&pool).await?;
        let (status, problem) = f.request(&f.a, "POST", &format!("/api/v1/admin/accounts/{account}/disable"), Some("m8-disable-user"), None, Value::Null).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
        let (status, accepted) = f.request(&f.admin, "POST", &format!("/api/v1/admin/accounts/{account}/disable"), Some("m8-disable"), None, Value::Null).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
        let operation = Uuid::parse_str(accepted["operationId"].as_str().ok_or("operationId")?)?;
        let command: (String, i16, bool, Option<Uuid>) = sqlx::query_as("SELECT kind,step,completed_at IS NULL,account_id FROM platform.account_commands WHERE operation_id=$1")
            .bind(operation).fetch_one(&pool).await?;
        assert_eq!(command, ("disable".into(), 0, true, Some(account)));
        let status_now: String = sqlx::query_scalar("SELECT status FROM platform.accounts WHERE id=$1").bind(account).fetch_one(&pool).await?;
        assert_eq!(status_now, "disabled");
        let seen: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM platform.disabled_accounts WHERE issuer=$1 AND subject=$2)").bind(&f.issuer).bind(&subject_b).fetch_one(&pool).await?;
        assert!(seen, "disable is visible to the gateway when the command is accepted");
        let (status, problem) = f.request(&f.b, "GET", "/api/v1/projects", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{problem}");
        assert_eq!(problem["diagnosticCode"], "account_disabled");
        let (status, snapshot) = f.request(&service_token()?, "GET", &format!("/internal/v1/access-snapshot?since={revision}"), None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{snapshot}");
        assert_eq!(snapshot["full"], false);
        assert!(snapshot["subjects"].as_array().ok_or("subjects")?.iter().any(|s| s["subjectId"] == subject_b.as_str() && s["accountStatus"] == "disabled"), "{snapshot}");
        let (status, problem) = f.request(&f.admin, "POST", &format!("/api/v1/admin/accounts/{account}/disable"), Some("m8-disable-twice"), None, Value::Null).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn consent_query_tracks_current_policy_versions() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        let subject_b = subject_of(&f, &f.b).await?;
        let consent = format!(
            "/internal/v1/consent?issuer={}&subject={subject_b}",
            f.issuer
        );
        let (status, _) = f
            .request(&f.a, "GET", &consent, None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, state) = f
            .request(&service_token()?, "GET", &consent, None, None, Value::Null)
            .await?;
        assert_eq!(status, StatusCode::OK, "{state}");
        assert_eq!(
            state,
            json!({"accepted":true,"terms":null,"privacy":null,"accountStatus":"active"})
        );
        let (status, published) = f
            .request(
                &f.admin,
                "POST",
                "/api/v1/admin/policies",
                Some("m8-terms"),
                None,
                json!({"kind":"terms","body":"使用规范 v1"}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{published}");
        let version = published["version"].as_u64().ok_or("version")?;
        let (_, state) = f
            .request(&service_token()?, "GET", &consent, None, None, Value::Null)
            .await?;
        assert_eq!(
            state,
            json!({"accepted":false,"terms":version,"privacy":null,"accountStatus":"active"})
        );
        let (status, problem) = f
            .request(
                &f.b,
                "POST",
                "/api/v1/policies/accept",
                None,
                None,
                json!({"terms":version + 1}),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        let (status, accepted) = f
            .request(
                &f.b,
                "POST",
                "/api/v1/policies/accept",
                None,
                None,
                json!({"terms":version}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{accepted}");
        assert_eq!(accepted["accepted"], true);
        let (_, state) = f
            .request(&service_token()?, "GET", &consent, None, None, Value::Null)
            .await?;
        assert_eq!(state["accepted"], true);
        let (status, current) = f
            .request(
                &f.b,
                "GET",
                "/api/v1/policies/current",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(current["terms"]["body"], "使用规范 v1");
        Ok(())
    })
    .await
}
#[tokio::test]
async fn internal_notifications_are_idempotent_by_dedupe_key() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let subject_b = subject_of(&f, &f.b).await?;
        let key = format!("m8-test:{}", Uuid::now_v7());
        let body = json!({"issuer":f.issuer,"subject":subject_b,"kind":"resource.retention","title":"环境将被停止","body":"详情","link":"/resources","dedupeKey":key,"email":true});
        let (status, first) = f.request(&service_token()?, "POST", "/internal/v1/notifications", None, None, body.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(first["created"], true);
        let (status, second) = f.request(&service_token()?, "POST", "/internal/v1/notifications", None, None, body.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{second}");
        assert_eq!((second["created"].clone(), second["id"].clone()), (json!(false), first["id"].clone()));
        let mut other = body.clone();
        other["subject"] = json!("someone-else");
        let (status, _) = f.request(&service_token()?, "POST", "/internal/v1/notifications", None, None, other).await?;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = f.request(&f.a, "POST", "/internal/v1/notifications", None, None, body).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let outbox: i64 = sqlx::query_scalar("SELECT count(*) FROM platform.email_outbox").fetch_one(&pool).await?;
        assert_eq!(outbox, 0);
        let (status, page) = f.request(&f.b, "GET", "/api/v1/notifications?unread=true", None, None, Value::Null).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["unreadCount"], 1);
        let (status, marked) = f.request(&f.b, "POST", "/api/v1/notifications/read", None, None, json!({"ids":[first["id"]]})).await?;
        assert_eq!((status, marked["updated"].clone()), (StatusCode::OK, json!(1)));
        let (_, page) = f.request(&f.b, "GET", "/api/v1/notifications?unread=true", None, None, Value::Null).await?;
        assert_eq!(page["unreadCount"], 0);
        Ok(())
    })
    .await
}
const ED25519: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKSd6iw/WmUN+dltG9KFk60v0TgL9jJhBRtUc6phkUuq ed25519@example";
const RSA_1024: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDe9om8iXlqKoNnWw+AVI+UK9cMKKnvQPkCVlq+5yftYA6Ybamqzm8KIkhp0rO/YUK9uGyEnxzTH/cBm+b+LpiVoZsPZDU3AmpbS7ARLeYeHHpGWvulTFlXfSDjuthJEUuK9STd4bHtqzSBXZxWbqgPAq5vKvAKHLPA0JEp9EAYvQ== rsab1024@example";
#[tokio::test]
async fn ssh_keys_admit_only_strong_algorithms() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        let (status, key) = f
            .request(
                &f.a,
                "POST",
                "/api/v1/me/ssh-keys",
                Some("m8-ssh-1"),
                None,
                json!({"publicKey":ED25519}),
            )
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{key}");
        assert!(
            key["fingerprint"]
                .as_str()
                .is_some_and(|v| v.starts_with("SHA256:"))
        );
        let (status, problem) = f
            .request(
                &f.a,
                "POST",
                "/api/v1/me/ssh-keys",
                Some("m8-ssh-dup"),
                None,
                json!({"publicKey":ED25519}),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{problem}");
        assert_eq!(problem["diagnosticCode"], "ssh_key_duplicate");
        assert_eq!(
            problem["violations"][0]["message"], key["fingerprint"],
            "{problem}"
        );
        for (n, bad) in [RSA_1024, "ssh-ed25519 AAAA", "not a key"]
            .iter()
            .enumerate()
        {
            let (status, problem) = f
                .request(
                    &f.a,
                    "POST",
                    "/api/v1/me/ssh-keys",
                    Some(&format!("m8-ssh-bad-{n}")),
                    None,
                    json!({"publicKey":bad}),
                )
                .await?;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
            assert_eq!(problem["diagnosticCode"], "ssh_key_invalid");
        }
        let path = format!("/api/v1/me/ssh-keys/{}", key["id"].as_str().ok_or("id")?);
        let (status, _) = f
            .request(
                &f.b,
                "DELETE",
                &path,
                Some("m8-ssh-foreign"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, keys) = f
            .request(&f.a, "GET", "/api/v1/me/ssh-keys", None, None, Value::Null)
            .await?;
        assert_eq!(
            (status, keys.as_array().map(Vec::len)),
            (StatusCode::OK, Some(1))
        );
        let (status, _) = f
            .request(
                &f.a,
                "DELETE",
                &path,
                Some("m8-ssh-delete"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn access_snapshot_revision_is_monotonic() -> TestResult {
    postgres::run(|pool| async move {
        let f = Fixture::new(pool).await?;
        let service = service_token()?;
        let (status, _) = f
            .request(
                &f.admin,
                "GET",
                "/internal/v1/access-snapshot?since=0",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, full) = f
            .request(
                &service,
                "GET",
                "/internal/v1/access-snapshot?since=0",
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{full}");
        assert_eq!(full["full"], true);
        let r0 = full["revision"].as_u64().ok_or("revision")?;
        assert!(r0 >= 1, "{full}");
        let project = f.create("m8-snapshot", "m8-snapshot-project").await?;
        let id = project["id"].as_str().ok_or("id")?.to_owned();
        let (status, _) = f
            .request(
                &f.a,
                "POST",
                &format!("/api/v1/projects/{id}/members"),
                Some("m8-snapshot-member"),
                None,
                json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"editor"}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (_, delta) = f
            .request(
                &service,
                "GET",
                &format!("/internal/v1/access-snapshot?since={r0}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        let r1 = delta["revision"].as_u64().ok_or("revision")?;
        assert!(r1 > r0, "{delta}");
        assert_eq!(delta["full"], false);
        let state = delta["projects"]
            .as_array()
            .ok_or("projects")?
            .iter()
            .find(|p| p["projectId"] == id.as_str())
            .ok_or("project missing from delta")?;
        let roles: BTreeSet<&str> = state["members"]
            .as_array()
            .ok_or("members")?
            .iter()
            .filter_map(|m| m["role"].as_str())
            .collect();
        assert_eq!(roles, BTreeSet::from(["owner", "editor"]));
        let (_, idle) = f
            .request(
                &service,
                "GET",
                &format!("/internal/v1/access-snapshot?since={r1}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(idle["revision"].as_u64(), Some(r1));
        assert_eq!(idle["projects"], json!([]));
        let (status, _) = f
            .request(
                &f.a,
                "DELETE",
                &format!(
                    "/api/v1/projects/{id}/members/{}?issuer={}",
                    f.subject_b, f.issuer
                ),
                Some("m8-snapshot-remove"),
                None,
                Value::Null,
            )
            .await?;
        assert_eq!(status, StatusCode::OK);
        let (_, after) = f
            .request(
                &service,
                "GET",
                &format!("/internal/v1/access-snapshot?since={r1}"),
                None,
                None,
                Value::Null,
            )
            .await?;
        assert!(
            after["revision"].as_u64().ok_or("revision")? > r1,
            "{after}"
        );
        Ok(())
    })
    .await
}

/// A Resource stand-in for the two internal calls Supervisor makes while creating
/// a project or an organization. These tests exercise Supervisor; the real client
/// requires TLS and a live Resource service, so a loopback HTTP server answers the
/// quota reservation, the organization pool creation and the platform root lookup.
async fn resource_stub() -> TestResult<(reqwest::Url, reqwest::Client)> {
    let app = Router::new().fallback(resource_stub_answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    Ok((reqwest::Url::parse(&format!("http://{address}/"))?, http))
}

async fn resource_stub_answer(
    method: http::Method,
    uri: http::Uri,
    _: Bytes,
) -> (StatusCode, axum::Json<Value>) {
    let answer = |status: StatusCode, body: Value| (status, axum::Json(body));
    if method == http::Method::GET && uri.path() == "/internal/v1/pools" {
        if uri
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == "kind=platform"))
        {
            return answer(
                StatusCode::OK,
                json!({
                    "items": [{"id": "00000000-0000-0000-0000-000000000001", "kind": "platform"}],
                    "nextCursor": null
                }),
            );
        }
        return answer(StatusCode::OK, json!({"items": [], "nextCursor": null}));
    }
    if method == http::Method::POST && uri.path() == "/internal/v1/pools" {
        return answer(
            StatusCode::CREATED,
            json!({"id": Uuid::now_v7(), "kind": "organization"}),
        );
    }
    if method == http::Method::POST && uri.path() == "/internal/v1/pools/reserve-project" {
        return answer(StatusCode::OK, json!({"reserved": {}}));
    }
    answer(StatusCode::NOT_FOUND, json!({"title": "not_found"}))
}
