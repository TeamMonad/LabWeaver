//! Cluster-only transaction behavior. Uses real stage `PostgreSQL` and signed OIDC callers.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use contracts::sandbox::{CreateSandbox, SandboxProfile};
use http::{HeaderMap, HeaderValue};
use sandbox_service::{profiles::Profiles, store::Store, upstream::Actor};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeSet;
use support::TestResult;
use uuid::Uuid;

async fn caller() -> TestResult<(auth::caller::VerifiedCaller, HeaderMap)> {
    caller_from("LABWEAVER_TEST_USER_A_TOKEN_FILE").await
}
async fn caller_from(token_file: &str) -> TestResult<(auth::caller::VerifiedCaller, HeaderMap)> {
    let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
    let clients: BTreeSet<String> = std::env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
        .split(',')
        .map(str::to_owned)
        .collect();
    let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
    let verifier = CallerTokenVerifier::discover(
        &ServiceAuthConfig::new(
            &issuer,
            "labweaver-api".into(),
            clients,
            BTreeSet::new(),
            BTreeSet::from(["RS256".into()]),
            600,
            5,
            TransportSecurityMode::Strict,
        )?,
        auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?,
    )
    .await?;
    let token = std::fs::read_to_string(std::env::var(token_file)?)?;
    let mut headers = HeaderMap::new();
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
    value.set_sensitive(true);
    headers.insert("authorization", value);
    Ok((verifier.authenticate(&headers).await?, headers))
}
async fn project(pool: &PgPool) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO platform.projects(id,name,billing_project_id) VALUES($1,'sandbox-transaction-case',$1)").bind(id).execute(pool).await?;
    Ok(id)
}
fn profile() -> SandboxProfile {
    SandboxProfile {
        name: "python-data".into(),
        revision: 1,
        image_digest: format!("registry.invalid/python-data@sha256:{}", "a".repeat(64)),
        cpu: "1".into(),
        memory: "2Gi".into(),
        disk_gi_b: 5,
        runtime_class: "labweaver-sandbox".into(),
        max_timeout_seconds: 3600,
        idle_default_seconds: 1800,
        idle_max_seconds: 7200,
        lifetime_default_seconds: 14400,
        lifetime_max_seconds: 86400,
        max_active_per_subject: 2,
        enabled: true,
    }
}
async fn create(
    store: &Store,
    actor: &Actor,
    project: Uuid,
    cluster: Uuid,
    key: &str,
    external: &str,
    profile: &SandboxProfile,
) -> TestResult<persistence::mutation::MutationResponse> {
    let body = json!({"externalSessionId":external,"projectId":project,"clusterId":cluster,"profile":profile.name});
    Ok(store
        .create(
            actor,
            key,
            &body,
            &serde_json::from_value::<CreateSandbox>(body.clone())?,
            project,
            project,
            cluster,
            profile,
        )
        .await?)
}
#[tokio::test]
async fn binding_reuse_mismatch_deleting_generation_and_old_key() -> TestResult {
    support::run(|pool|async move{
        let (caller,headers)=caller().await?;let actor=Actor::from_caller(&caller,None,&headers)?;
        let project=project(&pool).await?;let cluster=Uuid::now_v7();let store=Store{pool:pool.clone()};let profile=profile();
        let first=create(&store,&actor,project,cluster,"first","same",&profile).await?;
        let again=create(&store,&actor,project,cluster,"first","same",&profile).await?;assert_eq!(first.body,again.body);
        let reused=create(&store,&actor,project,cluster,"reuse","same",&profile).await?;assert_eq!(first.body["sandboxId"],reused.body["sandboxId"]);
        let id:Uuid=serde_json::from_value(first.body["sandboxId"].clone())?;
        let body=json!({"externalSessionId":"same","projectId":project,"clusterId":cluster,"profile":"other"});let mut changed=profile.clone();changed.name="other".into();
        let error=store.create(&actor,"mismatch",&body,&serde_json::from_value(body.clone())?,project,project,cluster,&changed).await.err().ok_or("expected profile conflict")?;assert_eq!(error.status,http::StatusCode::CONFLICT);
        store.mutate(&actor,id,"delete","deleteSandbox",&Value::Null).await?;
        let error=create(&store,&actor,project,cluster,"deleting","same",&profile).await.err().ok_or("expected deleting conflict")?;assert!(error.to_string().contains("deleting"));
        // This store-only test supplies the worker's observed deletion checkpoint;
        // physical Resource cleanup is covered by the cluster end-to-end suite.
        sqlx::query("UPDATE sandbox.sessions SET status='deleted',deleted_at=now() WHERE id=$1").bind(id).execute(&pool).await?;
        let next=create(&store,&actor,project,cluster,"next","same",&profile).await?;assert_ne!(first.body["sandboxId"],next.body["sandboxId"]);assert_eq!(next.body["generation"],2);assert_eq!(next.body["previousSandboxId"],first.body["sandboxId"]);assert_eq!(next.body["workspaceReset"],true);
        let old=create(&store,&actor,project,cluster,"first","same",&profile).await?;assert_eq!(old.body,first.body);
        Ok(())
    }).await
}
#[tokio::test]
async fn ten_concurrent_creates_have_one_generation_and_resource_intent() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let project = project(&pool).await?;
        let cluster = Uuid::now_v7();
        let store = Store { pool: pool.clone() };
        let profile = profile();
        let requests = (0..10).map(|_| {
            create(
                &store,
                &actor,
                project,
                cluster,
                "concurrent",
                "one",
                &profile,
            )
        });
        let results = futures_util::future::join_all(requests).await;
        let mut id = None;
        for result in results {
            let value = result?;
            if let Some(id) = &id {
                assert_eq!(&value.body["sandboxId"], id);
            } else {
                id = Some(value.body["sandboxId"].clone());
            }
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox.sessions")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 1);
        let operations: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sandbox.operations WHERE action='createSandbox'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(operations, 1);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn creating_execution_cancel_never_dispatches_and_delete_has_reason() -> TestResult {
    support::run(|pool|async move{
        let (caller,headers)=caller().await?;let actor=Actor::from_caller(&caller,None,&headers)?;let project=project(&pool).await?;let cluster=Uuid::now_v7();let store=Store{pool:pool.clone()};
        let created=create(&store,&actor,project,cluster,"create","queue",&profile()).await?;let id=serde_json::from_value(created.body["sandboxId"].clone())?;
        let command=json!({"argv":["bash","-lc","echo must-not-run"],"cwd":"/workspace","timeoutSeconds":120});
        let accepted=store.mutate(&actor,id,"execute","executeSandbox",&command).await?;assert_eq!(accepted.body["state"],"queued");
        let execution=serde_json::from_value(accepted.body["executionId"].clone())?;
        let cancelled=store.cancel_queued(&actor,id,execution,"cancel",&json!({})).await?;assert_eq!(cancelled.body["state"],"cancelled");
        let operation=store.operation(serde_json::from_value(accepted.body["operationId"].clone())?).await?;assert_eq!(operation["status"],"cancelled");
        store.mutate(&actor,id,"delete","deleteSandbox",&Value::Null).await?;
        let reason:String=sqlx::query_scalar("SELECT cancel_reason FROM sandbox.sessions WHERE id=$1").bind(id).fetch_one(&pool).await?;assert_eq!(reason,"session_deleted");
        Ok(())
    }).await
}
#[tokio::test]
async fn immutable_profiles_and_renew_never_extend_max_lifetime() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let profiles = Profiles { pool: pool.clone() };
        let profile = profile();
        profiles
            .change(
                &actor.scope,
                &actor.subject,
                &actor.issuer,
                &actor.client_id,
                "profile-create",
                None,
                None,
                &serde_json::to_value(&profile)?,
            )
            .await?;
        let mut changed = profile.clone();
        changed.idle_default_seconds = 20;
        profiles
            .change(
                &actor.scope,
                &actor.subject,
                &actor.issuer,
                &actor.client_id,
                "profile-update",
                Some("python-data"),
                Some(1),
                &serde_json::to_value(&changed)?,
            )
            .await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox.profile_versions")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 2);
        let immutable =
            sqlx::query("UPDATE sandbox.profile_versions SET snapshot='{}' WHERE revision=1")
                .execute(&pool)
                .await;
        assert!(immutable.is_err());
        let project = project(&pool).await?;
        let store = Store { pool: pool.clone() };
        let created = create(
            &store,
            &actor,
            project,
            Uuid::now_v7(),
            "create",
            "ttl",
            &profile,
        )
        .await?;
        let id = serde_json::from_value(created.body["sandboxId"].clone())?;
        let renewed = store
            .mutate(
                &actor,
                id,
                "renew",
                "renewSandbox",
                &json!({"idleTimeoutSeconds":3600}),
            )
            .await?;
        assert_eq!(created.body["maxExpiresAt"], renewed.body["maxExpiresAt"]);
        assert_eq!(renewed.body["effectiveProfile"]["revision"], 1);
        let before = store.get(id).await?;
        let after = store.get(id).await?;
        assert_eq!(before.last_activity_at, after.last_activity_at);
        Ok(())
    })
    .await
}
#[tokio::test]
async fn ordinary_caller_cannot_override_tenant_subject() -> TestResult {
    let (caller, mut headers) = caller().await?;
    headers.insert(auth::caller::TENANT, HeaderValue::from_static("other"));
    headers.insert(
        auth::caller::SUBJECT,
        HeaderValue::from_static("impersonated"),
    );
    let error = Actor::from_caller(&caller, None, &headers)
        .err()
        .ok_or("expected forbidden")?;
    assert_eq!(error.status, http::StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn consumer_limit_counts_unreleased_sessions_across_subjects() -> TestResult {
    support::run(|pool| async move {
        let (caller, mut headers) = caller_from("LABWEAVER_TEST_CONSUMER_A_TOKEN_FILE").await?;
        let ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
        let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
        let token =
            std::fs::read_to_string(std::env::var("LABWEAVER_TEST_CONSUMER_A_TOKEN_FILE")?)?;
        let service = std::fs::read_to_string(std::env::var(
            "LABWEAVER_TEST_SUPERVISOR_SERVICE_TOKEN_FILE",
        )?)?;
        let base = url::Url::parse(&std::env::var("LABWEAVER_TEST_SUPERVISOR_BASE")?)?;
        if base.scheme() != "https" {
            return Err("Supervisor TLS required".into());
        }
        let consumer: contracts::platform::Consumer = http
            .get(base.join("/internal/v1/consumer")?)
            .bearer_auth(service.trim())
            .header(auth::caller::CALLER_TOKEN, token.trim())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if !consumer.settings.can_delegate_subject || consumer.settings.max_active_sandboxes != 2 {
            return Err(
                "verification consumer A must permit delegation with maxActiveSandboxes=2".into(),
            );
        }
        let tenant = consumer
            .settings
            .allowed_tenants
            .first()
            .ok_or("consumer tenant missing")?;
        headers.insert(auth::caller::TENANT, HeaderValue::from_str(tenant)?);
        let store = Store { pool: pool.clone() };
        let profile = profile();
        let cluster = consumer.settings.default_cluster_id;
        for subject in ["subject-a", "subject-b"] {
            headers.insert(auth::caller::SUBJECT, HeaderValue::from_str(subject)?);
            let actor = Actor::from_caller(&caller, Some(consumer.clone()), &headers)?;
            create(
                &store,
                &actor,
                project(&pool).await?,
                cluster,
                "same-key",
                "same-external",
                &profile,
            )
            .await?;
        }
        headers.insert(auth::caller::SUBJECT, HeaderValue::from_static("subject-c"));
        let actor = Actor::from_caller(&caller, Some(consumer.clone()), &headers)?;
        let project = project(&pool).await?;
        let body = json!({"externalSessionId":"same-external","profile":"python-data"});
        let error = store
            .create(
                &actor,
                "same-key",
                &body,
                &serde_json::from_value(body.clone())?,
                project,
                project,
                cluster,
                &profile,
            )
            .await
            .err()
            .ok_or("expected cross-subject quota error")?;
        assert_eq!(error.code, "quota_exceeded");
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sandbox.sessions WHERE status<>'deleted'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(count, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn filters_intersect_permissions_on_every_keyset_page() -> TestResult {
    use contracts::sandbox::{SandboxListQuery, SandboxStatus};
    support::run(|pool| async move {
        let (a, ah) = caller().await?;
        let a = Actor::from_caller(&a, None, &ah)?;
        let (b, bh) = caller_from("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let b = Actor::from_caller(&b, None, &bh)?;
        let (admin, h) = caller_from("LABWEAVER_TEST_ADMIN_TOKEN_FILE").await?;
        let admin = Actor::from_caller(&admin, None, &h)?;
        assert!(admin.admin);
        let store = Store { pool: pool.clone() };
        let pa = project(&pool).await?;
        let pb = project(&pool).await?;
        let cluster = Uuid::now_v7();
        let profile = profile();
        let first = create(&store, &a, pa, cluster, "filter-a1", "a1", &profile).await?;
        create(&store, &a, pa, cluster, "filter-a2", "a2", &profile).await?;
        create(&store, &b, pb, cluster, "filter-b", "b1", &profile).await?;
        assert_eq!(first.body["subjectId"], a.subject);
        assert_eq!(first.body["issuer"], a.issuer);
        let q = SandboxListQuery {
            limit: Some(1),
            subject_id: Some(a.subject.clone()),
            ..Default::default()
        };
        let page = store.list(&a, &[pa], &q).await?;
        assert_eq!(page.items.len(), 1);
        let cursor = page.next_cursor.ok_or("missing keyset cursor")?;
        let q = SandboxListQuery {
            cursor: Some(cursor.clone()),
            project_id: Some(pb),
            ..q
        };
        assert!(store.list(&a, &[pa], &q).await?.items.is_empty());
        let q = SandboxListQuery {
            cursor: Some(cursor.clone()),
            ..Default::default()
        };
        assert!(store.list(&a, &[], &q).await?.items.is_empty());
        let q = SandboxListQuery {
            subject_id: Some(b.subject.clone()),
            ..Default::default()
        };
        assert_eq!(
            store
                .list(&a, &[pa], &q)
                .await
                .err()
                .ok_or("expected subject restriction")?
                .status,
            http::StatusCode::FORBIDDEN
        );
        let page = store.list(&admin, &[pa, pb], &q).await?;
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].project_id, pb);
        let q = SandboxListQuery {
            project_id: Some(pa),
            status: Some(SandboxStatus::Ready),
            ..Default::default()
        };
        assert!(store.list(&admin, &[pa, pb], &q).await?.items.is_empty());
        let id: Uuid = serde_json::from_value(first.body["sandboxId"].clone())?;
        sqlx::query("UPDATE sandbox.sessions SET status='ready' WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await?;
        let page = store.list(&admin, &[pa, pb], &q).await?;
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].sandbox_id, id);
        Ok(())
    })
    .await
}
