//! Supervisor behavior with real Keycloak identities and an isolated `PostgreSQL` database.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use auth::{
    ServiceAuthConfig, ServiceTokenVerifier, TransportSecurityMode, caller::CallerTokenVerifier,
};
use axum::{
    Router,
    body::{Body, to_bytes},
};
use http::{HeaderMap, HeaderValue, Request, StatusCode, header::AUTHORIZATION};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use supervisor_service::{
    api::{ApiState, router},
    store::Store,
};
use support::TestResult;
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    app: Router,
    a: String,
    b: String,
    admin: String,
    issuer: String,
    subject_b: String,
}
impl Fixture {
    async fn new(pool: sqlx::PgPool) -> TestResult<Self> {
        let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
        let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
        let clients = set("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?;
        let services = set("LABWEAVER_TEST_SERVICE_CLIENT_IDS")?;
        let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
        let caller_config = ServiceAuthConfig::new(
            &issuer,
            "labweaver-api".into(),
            clients.clone(),
            BTreeSet::new(),
            BTreeSet::from(["RS256".into()]),
            600,
            5,
            TransportSecurityMode::Strict,
        )?;
        let callers = CallerTokenVerifier::discover(&caller_config, http.clone()).await?;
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
            http,
        )
        .await?;
        let a = token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let b = token("LABWEAVER_TEST_USER_B_TOKEN_FILE")?;
        let admin = token("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {b}"))?,
        );
        let subject_b = callers.authenticate(&headers).await?.claims.sub;
        Ok(Self {
            app: router(Arc::new(ApiState {
                store: Store { pool },
                callers,
                services,
                interactive_clients: clients,
                operation_sources: BTreeMap::new(),
                resource_service_client_id: std::env::var("LABWEAVER_TEST_RESOURCE_CLIENT_ID")?,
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
fn token(name: &str) -> TestResult<String> {
    Ok(std::fs::read_to_string(std::env::var(name)?)?
        .trim()
        .to_owned())
}
fn set(name: &str) -> TestResult<BTreeSet<String>> {
    Ok(std::env::var(name)?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

#[tokio::test]
async fn project_create_replay_scope_and_reference_protected_delete() -> TestResult {
    support::run(|pool|async move{
        let f=Fixture::new(pool.clone()).await?;let project=f.create("project-a","create-a").await?;
        let repeated=f.create("project-a","create-a").await?;assert_eq!(project,repeated);
        let(status,body)=f.request(&f.a,"POST","/api/v1/projects",Some("create-a"),None,json!({"name":"changed","description":null})).await?;assert_eq!(status,StatusCode::CONFLICT);assert_eq!(body["diagnosticCode"],"idempotency_conflict");
        let path=format!("/api/v1/projects/{}",project["id"].as_str().ok_or("project ID missing")?);
        let(status,_)=f.request(&f.b,"GET",&path,None,None,Value::Null).await?;assert_eq!(status,StatusCode::NOT_FOUND);
        let(status,_)=f.request(&f.a,"POST",&format!("{path}/members"),Some("member-b"),None,json!({"issuer":f.issuer,"subjectId":f.subject_b,"role":"viewer"})).await?;assert_eq!(status,StatusCode::OK);
        let(status,_)=f.request(&f.b,"PATCH",&path,Some("viewer-write"),Some(1),json!({"name":"forbidden","description":null})).await?;assert_eq!(status,StatusCode::FORBIDDEN);
        let(status,_) = f.request(&f.admin,"POST","/api/v1/admin/clients",Some("client-reference"),None,json!({"clientId":format!("verification-{}",Uuid::now_v7().simple()),"allowedTenants":["test"],"allowedProfiles":["python-data"],"defaultClusterId":Uuid::now_v7(),"billingProjectId":project["id"],"canDelegateSubject":true,"enabled":true})).await?;assert_eq!(status,StatusCode::ACCEPTED);
        let(status,problem)=f.request(&f.a,"DELETE",&path,Some("delete-nonempty"),Some(1),Value::Null).await?;assert_eq!(status,StatusCode::CONFLICT);assert!(problem["references"].as_array().is_some_and(|r|r.iter().any(|r|r["kind"]=="consumer")));
        let empty=f.create("empty","empty-create").await?;let empty_path=format!("/api/v1/projects/{}",empty["id"].as_str().ok_or("empty ID missing")?);
        let(status,_)=f.request(&f.a,"DELETE",&empty_path,Some("empty-delete"),Some(1),Value::Null).await?;assert_eq!(status,StatusCode::OK);
        let(status,_)=f.request(&f.a,"GET",&empty_path,None,None,Value::Null).await?;assert_eq!(status,StatusCode::NOT_FOUND);
        let membership_count:i64=sqlx::query_scalar("SELECT count(*) FROM platform.memberships WHERE project_id=$1").bind(Uuid::parse_str(project["id"].as_str().ok_or("ID")?)?).fetch_one(&pool).await?;assert_eq!(membership_count,2);
        Ok(())
    }).await
}
#[tokio::test]
async fn pagination_rechecks_scope_and_rejects_invalid_cursor() -> TestResult {
    support::run(|pool| async move {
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
    support::run(|pool| async move {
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
