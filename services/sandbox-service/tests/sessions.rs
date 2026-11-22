//! Cluster-only transaction behavior. Uses real stage `PostgreSQL` and signed OIDC callers.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;
use auth::{ServiceAuthConfig, TransportSecurityMode, caller::CallerTokenVerifier};
use contracts::sandbox::{CreateSandbox, SandboxProfile};
use http::{HeaderMap, HeaderValue};
use sandbox_service::{
    profiles::{BuiltinProfile, Profiles},
    secrets::SecretKeys,
    store::Store,
    upstream::Actor,
};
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
fn keys() -> SecretKeys {
    // Test-only keys: 32 bytes of 0x07 (AEAD) and 0x09 (HMAC), base64url.
    SecretKeys::load(
        "v1:BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc",
        "v1".into(),
        "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk",
    )
    .unwrap_or_else(|_| unreachable!("valid test keys"))
}
fn store(pool: &PgPool) -> Store {
    Store {
        pool: pool.clone(),
        secrets: keys(),
    }
}
fn profile() -> SandboxProfile {
    SandboxProfile {
        name: "ubuntu-24.04".into(),
        revision: 1,
        image_id: Uuid::now_v7(),
        cpu: "1".into(),
        memory: "2Gi".into(),
        disk_gib: 5,
        sudo: true,
        docker_mode: contracts::resource::DockerMode::None,
        gpu: None,
        node_group: None,
        egress_policy: "public-web".into(),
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
/// Supervisor's project DELETE reads `sandbox.project_references`: a live session
/// (and its billing binding) blocks deletion, a deleted session does not.
#[tokio::test]
async fn only_undeleted_sessions_reference_their_project() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let project = project(&pool).await?;
        let store = store(&pool);
        let created = create(&store, &actor, project, Uuid::now_v7(), "refs", "refs", &profile()).await?;
        let id: Uuid = serde_json::from_value(created.body["sandboxId"].clone())?;
        let references = || async {
            sqlx::query_as::<_, (Uuid, String)>("SELECT object_id,kind FROM sandbox.project_references WHERE project_id=$1 ORDER BY kind")
                .bind(project)
                .fetch_all(&pool)
                .await
        };
        assert_eq!(
            references().await?,
            vec![(id, "billing_sandbox".to_owned()), (id, "sandbox".to_owned())]
        );
        store.mutate(&actor, id, "refs-delete", "deleteSandbox", &Value::Null).await?;
        assert_eq!(references().await?.len(), 2, "a deleting session still holds its Resource");
        // The worker's observed-deletion checkpoint (Resource cleanup is cluster-tested).
        sqlx::query("UPDATE sandbox.sessions SET status='deleted',deleted_at=now() WHERE id=$1").bind(id).execute(&pool).await?;
        assert!(references().await?.is_empty());
        Ok(())
    })
    .await
}
#[tokio::test]
async fn binding_reuse_mismatch_deleting_generation_and_old_key() -> TestResult {
    support::run(|pool|async move{
        let (caller,headers)=caller().await?;let actor=Actor::from_caller(&caller,None,&headers)?;
        let project=project(&pool).await?;let cluster=Uuid::now_v7();let store=store(&pool);let profile=profile();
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
        let store = store(&pool);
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
        let (caller,headers)=caller().await?;let actor=Actor::from_caller(&caller,None,&headers)?;let project=project(&pool).await?;let cluster=Uuid::now_v7();let store=store(&pool);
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
                async |_: &SandboxProfile| Ok(()),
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
                Some("ubuntu-24.04"),
                Some(1),
                &serde_json::to_value(&changed)?,
                async |_: &SandboxProfile| Ok(()),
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
        let store = store(&pool);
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
        let store = store(&pool);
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
        let body = json!({"externalSessionId":"same-external","profile":"ubuntu-24.04"});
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
        let store = store(&pool);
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

#[tokio::test]
async fn builtin_seeding_is_idempotent_and_keeps_admin_revisions() -> TestResult {
    support::run(|pool| async move {
        let profiles = Profiles { pool: pool.clone() };
        let builtin: BuiltinProfile = serde_json::from_value(json!({
            "name":"ubuntu-24.04","builtinImage":"ubuntu-24.04","cpu":"1","memory":"2Gi","diskGiB":5,
            "sudo":true,"dockerMode":"none","egressPolicy":"public-web","maxTimeoutSeconds":3600,
            "idleDefaultSeconds":1800,"idleMaxSeconds":7200,"lifetimeDefaultSeconds":14400,
            "lifetimeMaxSeconds":86400,"maxActivePerSubject":2
        }))?;
        let first = builtin.profile(Uuid::now_v7());
        assert!(profiles.seed(&first).await?);
        // A second replica or restart, even with a different resolved image, inserts nothing.
        assert!(!profiles.seed(&builtin.profile(Uuid::now_v7())).await?);
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let mut changed = first.clone();
        changed.idle_default_seconds = 60;
        profiles
            .change(&actor.scope, &actor.subject, &actor.issuer, &actor.client_id, "admin-edit",
                Some("ubuntu-24.04"), Some(1), &serde_json::to_value(&changed)?, async |_: &SandboxProfile| Ok(()))
            .await?;
        assert!(!profiles.seed(&first).await?);
        let current = profiles.get("ubuntu-24.04").await?;
        assert_eq!((current.revision, current.idle_default_seconds, current.image_id), (2, 60, first.image_id));
        assert!(sandbox_service::profiles::pending(std::slice::from_ref(&builtin), &profiles.names().await?).is_empty());
        Ok(())
    })
    .await
}

/// Soft delete: refused while a session that is not deleted snapshots the profile, then the
/// name leaves reads, revisions and new sessions but stays reserved and is never re-seeded.
#[tokio::test]
async fn profile_delete_requires_no_live_session_and_reserves_the_name() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let profiles = Profiles { pool: pool.clone() };
        let profile = profile();
        let body = serde_json::to_value(&profile)?;
        let accept = async |_: &SandboxProfile| Ok(());
        profiles
            .change(&actor.scope, &actor.subject, &actor.issuer, &actor.client_id, "create",
                None, None, &body, accept)
            .await?;
        let delete = |key: &'static str, revision: u64| {
            profiles.delete(&actor.scope, &actor.subject, &actor.issuer, &actor.client_id, key,
                "ubuntu-24.04", revision)
        };
        let project = project(&pool).await?;
        let store = store(&pool);
        let created = create(&store, &actor, project, Uuid::now_v7(), "session", "live", &profile).await?;
        let id: Uuid = serde_json::from_value(created.body["sandboxId"].clone())?;

        let busy = delete("busy", 1).await.err().ok_or("expected profile_in_use")?;
        assert_eq!((busy.status, busy.code.as_str()), (http::StatusCode::CONFLICT, "profile_in_use"));
        assert_eq!(
            busy.violations.iter().map(|v| (v.field.clone(), v.message.clone())).collect::<Vec<_>>(),
            vec![("sandboxId".to_owned(), id.to_string())]
        );
        // A deleting (not yet deleted) session still blocks.
        store.mutate(&actor, id, "session-delete", "deleteSandbox", &Value::Null).await?;
        let deleting = delete("deleting", 1).await.err().ok_or("expected profile_in_use")?;
        assert_eq!(deleting.code, "profile_in_use");
        sqlx::query("UPDATE sandbox.sessions SET status='deleted',deleted_at=now() WHERE id=$1").bind(id).execute(&pool).await?;
        let stale = delete("stale", 2).await.err().ok_or("expected revision conflict")?;
        assert_eq!((stale.status, stale.code.as_str()), (http::StatusCode::CONFLICT, "conflict"));

        let deleted = delete("delete", 1).await?;
        assert_eq!(deleted.status, 204);
        assert_eq!(delete("delete", 1).await?.status, 204, "same key replays the receipt");
        let (status, enabled): (bool, bool) = sqlx::query_as("SELECT deleted_at IS NOT NULL,enabled FROM sandbox.profiles WHERE name='ubuntu-24.04'").fetch_one(&pool).await?;
        assert_eq!((status, enabled), (true, false));
        assert_eq!(delete("again", 1).await.err().ok_or("expected 404")?.status, http::StatusCode::NOT_FOUND);
        assert_eq!(profiles.get("ubuntu-24.04").await.err().ok_or("expected 404")?.status, http::StatusCode::NOT_FOUND);
        assert!(profiles.list(&contracts::platform::ListQuery::default()).await?.items.is_empty());
        let patch = profiles
            .change(&actor.scope, &actor.subject, &actor.issuer, &actor.client_id, "patch",
                Some("ubuntu-24.04"), Some(1), &body, accept)
            .await.err().ok_or("expected 404")?;
        assert_eq!(patch.status, http::StatusCode::NOT_FOUND);
        let recreate = profiles
            .change(&actor.scope, &actor.subject, &actor.issuer, &actor.client_id, "recreate",
                None, None, &body, accept)
            .await.err().ok_or("expected conflict")?;
        assert_eq!((recreate.status, recreate.code.as_str(), recreate.detail.as_str()),
            (http::StatusCode::CONFLICT, "conflict", "Profile name was used by a deleted profile"));
        let session = create(&store, &actor, project, Uuid::now_v7(), "after", "after", &profile).await.err().ok_or("expected 404")?;
        assert!(session.to_string().starts_with("not_found"));
        // Builtin seeding counts the tombstone as existing.
        let builtin: BuiltinProfile = serde_json::from_value(json!({
            "name":"ubuntu-24.04","builtinImage":"ubuntu-24.04","cpu":"1","memory":"2Gi","diskGiB":5,
            "sudo":true,"dockerMode":"none","egressPolicy":"public-web","maxTimeoutSeconds":3600,
            "idleDefaultSeconds":1800,"idleMaxSeconds":7200,"lifetimeDefaultSeconds":14400,
            "lifetimeMaxSeconds":86400,"maxActivePerSubject":2
        }))?;
        assert!(sandbox_service::profiles::pending(std::slice::from_ref(&builtin), &profiles.names().await?).is_empty());
        assert!(!profiles.seed(&builtin.profile(Uuid::now_v7())).await?);
        assert!(profiles.get("ubuntu-24.04").await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secret_env_never_reaches_digest_intent_session_or_response() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let project = project(&pool).await?;
        let cluster = Uuid::now_v7();
        let store = store(&pool);
        let profile = profile();
        let body = json!({"externalSessionId":"secret","projectId":project,"clusterId":cluster,"profile":profile.name,"env":{"A":"1"},"secretEnv":{"TOKEN":"s3cr3t"}});
        let request: CreateSandbox = serde_json::from_value(body.clone())?;
        let created = store.create(&actor, "secret", &body, &request, project, project, cluster, &profile).await?;
        let replay = store.create(&actor, "secret", &body, &request, project, project, cluster, &profile).await?;
        assert_eq!(created.body, replay.body);
        assert_eq!(created.body["env"], json!({"A":"1"}));
        assert_eq!(created.body["secretEnvNames"], json!(["TOKEN"]));
        let id: Uuid = serde_json::from_value(created.body["sandboxId"].clone())?;
        let operation = store.operation(serde_json::from_value(created.body["operationId"].clone())?).await?;
        assert_eq!(operation["intent"]["create"]["spec"]["env"], json!({"A":"1"}));
        let session: Value = sqlx::query_scalar("SELECT to_jsonb(s) FROM sandbox.sessions s WHERE id=$1").bind(id).fetch_one(&pool).await?;
        let receipts: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(r) FROM sandbox.mutation_receipts r WHERE object_id=$1").bind(id).fetch_all(&pool).await?;
        for text in [created.body.to_string(), operation.to_string(), session.to_string(), serde_json::to_string(&receipts)?] {
            assert!(!text.contains("s3cr3t"), "secret leaked: {text}");
        }
        let sealed: Vec<u8> = sqlx::query_scalar("SELECT payload FROM sandbox.secret_env WHERE sandbox_id=$1").bind(id).fetch_one(&pool).await?;
        assert!(!String::from_utf8_lossy(&sealed).contains("s3cr3t"));
        // Same key with a different secret value is a different request.
        let changed = json!({"externalSessionId":"secret","projectId":project,"clusterId":cluster,"profile":profile.name,"env":{"A":"1"},"secretEnv":{"TOKEN":"other"}});
        let error = store.create(&actor, "secret", &changed, &serde_json::from_value(changed.clone())?, project, project, cluster, &profile).await.err().ok_or("expected idempotency conflict")?;
        assert_eq!(error.code, "idempotency_conflict");
        // A new key reusing the binding with a different secret value conflicts with the live sandbox.
        let error = store.create(&actor, "secret-2", &changed, &serde_json::from_value(changed.clone())?, project, project, cluster, &profile).await.err().ok_or("expected binding conflict")?;
        assert_eq!(error.status, http::StatusCode::CONFLICT);
        Ok(())
    })
    .await
}

/// A session whose create Resource refused (no `resourceId`, create operation failed)
/// finishes deletion without any Resource call; one still creating does not.
#[tokio::test]
async fn deleting_a_never_provisioned_failed_session_completes() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let project = project(&pool).await?;
        let store = store(&pool);
        let cluster = Uuid::now_v7();
        let failed = create(&store, &actor, project, cluster, "failed", "failed", &profile()).await?;
        let failed: Uuid = serde_json::from_value(failed.body["sandboxId"].clone())?;
        // The worker's creation_failed checkpoint after Resource refused the create.
        sqlx::query("UPDATE sandbox.sessions SET status='failed',failure='{\"diagnosticCode\":\"resource_creation_failed\",\"detail\":\"Egress policy does not exist\"}' WHERE id=$1").bind(failed).execute(&pool).await?;
        sqlx::query("UPDATE sandbox.operations SET status='failed' WHERE object_id=$1 AND action='createSandbox'").bind(failed).execute(&pool).await?;
        let accepted = store.mutate(&actor, failed, "delete-failed", "deleteSandbox", &Value::Null).await?;
        assert_eq!(accepted.status, 202);
        let operation: Uuid = serde_json::from_value(accepted.body["operationId"].clone())?;
        assert!(store.complete_unprovisioned_deletion(failed).await?);
        assert_eq!(store.get(failed).await?.status, contracts::sandbox::SandboxStatus::Deleted);
        assert_eq!(store.operation(operation).await?["status"], "succeeded");
        assert!(!store.complete_unprovisioned_deletion(failed).await?, "already deleted");
        let again = store.mutate(&actor, failed, "delete-again", "deleteSandbox", &Value::Null).await?;
        assert_eq!((again.status, &again.body["operationId"]), (200, &accepted.body["operationId"]));

        // Still creating: its create may have reached Resource, so the worker must replay it.
        let creating = create(&store, &actor, project, cluster, "creating", "creating", &profile()).await?;
        let creating: Uuid = serde_json::from_value(creating.body["sandboxId"].clone())?;
        store.mutate(&actor, creating, "delete-creating", "deleteSandbox", &Value::Null).await?;
        assert!(!store.complete_unprovisioned_deletion(creating).await?);
        assert_eq!(store.get(creating).await?.status, contracts::sandbox::SandboxStatus::Deleting);
        Ok(())
    })
    .await
}

/// Submitting an execution is user activity: it restarts the idle window at request time,
/// not only once Resource dispatches the run.
#[tokio::test]
async fn execution_request_restarts_the_idle_window() -> TestResult {
    support::run(|pool| async move {
        let (caller, headers) = caller().await?;
        let actor = Actor::from_caller(&caller, None, &headers)?;
        let project = project(&pool).await?;
        let store = store(&pool);
        let created = create(&store, &actor, project, Uuid::now_v7(), "create", "idle", &profile()).await?;
        let id: Uuid = serde_json::from_value(created.body["sandboxId"].clone())?;
        sqlx::query("UPDATE sandbox.sessions SET last_activity_at=last_activity_at-interval '20 minutes',idle_expires_at=idle_expires_at-interval '20 minutes' WHERE id=$1").bind(id).execute(&pool).await?;
        let before = store.get(id).await?;
        let command = json!({"argv":["true"],"cwd":"/workspace","timeoutSeconds":60});
        store.mutate(&actor, id, "execute", "executeSandbox", &command).await?;
        let after = store.get(id).await?;
        assert!(after.last_activity_at.get() > before.last_activity_at.get() + time::Duration::minutes(19));
        assert_eq!(
            after.idle_expires_at.get() - after.last_activity_at.get(),
            time::Duration::seconds(i64::from(after.idle_timeout_seconds))
        );
        Ok(())
    })
    .await
}
