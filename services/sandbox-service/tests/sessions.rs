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
        assert_eq!((busy.status, busy.code), (http::StatusCode::CONFLICT, "profile_in_use"));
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
        assert_eq!((stale.status, stale.code), (http::StatusCode::CONFLICT, "conflict"));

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
        assert_eq!((recreate.status, recreate.code, recreate.detail.as_str()),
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

#[path = "../../http_transport.rs"]
mod http_transport;
#[path = "../../service_runtime.rs"]
mod service_runtime;
fn protected(path: &std::path::Path) -> TestResult<String> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        return Err("Verification secrets must be protected".into());
    }
    Ok(std::fs::read_to_string(path)?
        .trim_end_matches(['\n', '\r'])
        .into())
}
/// The sandbox REST router in front of a real in-process Supervisor (this branch)
/// serving TLS on the case database, so authorization reads Supervisor's own
/// `access.role`. Resource is configured but never reached by these cases.
struct ApiFixture {
    state: std::sync::Arc<sandbox_service::api::ApiState>,
    app: axum::Router,
    http: reqwest::Client,
    supervisor: url::Url,
    _task: tokio_util::task::AbortOnDropHandle<Result<(), http_transport::HttpTransportError>>,
    _tls: tempfile::TempDir,
}
/// Stage OIDC facts shared by the in-process Supervisor and the sandbox API.
struct Oidc {
    issuer: String,
    clients: BTreeSet<String>,
    http: reqwest::Client,
    callers: CallerTokenVerifier,
}
impl Oidc {
    async fn verifier(
        &self,
        audience: &str,
        allowed: &str,
    ) -> TestResult<auth::ServiceTokenVerifier> {
        Ok(auth::ServiceTokenVerifier::discover(
            ServiceAuthConfig::new(
                &self.issuer,
                audience.into(),
                BTreeSet::from([allowed.to_owned()]),
                BTreeSet::from(["invoke".to_owned()]),
                BTreeSet::from(["RS256".to_owned()]),
                600,
                5,
                TransportSecurityMode::Strict,
            )?,
            self.http.clone(),
        )
        .await?)
    }
    async fn tokens(
        &self,
        client: String,
        secret: &std::path::Path,
        audience: &str,
        scopes: BTreeSet<String>,
    ) -> TestResult<auth::ServiceTokenClient> {
        Ok(auth::ServiceTokenClient::discover(
            auth::ServiceTokenClientConfig::new(
                &self.issuer,
                client,
                protected(secret)?,
                audience.into(),
                scopes,
                30,
                TransportSecurityMode::Strict,
            )?,
            self.http.clone(),
        )
        .await?)
    }
}
/// Supervisor's production router on the case database; it accepts callers
/// forwarded by the sandbox service client.
async fn supervisor_router(pool: &PgPool, oidc: &Oidc) -> TestResult<axum::Router> {
    let directory = oidc
        .tokens(
            std::env::var("LABWEAVER_TEST_DIRECTORY_CLIENT_ID")?,
            std::path::Path::new(&std::env::var("LABWEAVER_TEST_DIRECTORY_SECRET_FILE")?),
            "realm-management",
            BTreeSet::new(),
        )
        .await?;
    Ok(supervisor_service::api::router(std::sync::Arc::new(
        supervisor_service::api::ApiState {
            store: supervisor_service::store::Store {
                pool: pool.clone(),
                smtp: false,
            },
            // Test-only credential key: 32 bytes of 0x0b, base64url.
            credential_keys: auth::KeyRing::parse(
                "test".into(),
                "test:CwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCws",
            )?,
            directory: supervisor_service::directory::Directory {
                http: oidc.http.clone(),
                tokens: directory,
                admin_base: std::env::var("LABWEAVER_TEST_KEYCLOAK_ADMIN_BASE")?.parse()?,
                issuer: oidc.issuer.clone(),
            },
            callers: oidc.callers.clone(),
            services: oidc
                .verifier("labweaver-supervisor", "labweaver-sandbox")
                .await?,
            interactive_clients: oidc.clients.clone(),
            operation_sources: std::collections::BTreeMap::new(),
            resource_service_client_id: "labweaver-resource".into(),
        },
    )))
}
/// The sandbox API state as `main.rs` wires it, with its Supervisor at `supervisor`.
async fn sandbox_state(
    pool: &PgPool,
    oidc: Oidc,
    supervisor: url::Url,
) -> TestResult<sandbox_service::api::ApiState> {
    // The verification configuration mount holds the sandbox service client
    // secret next to the Resource config (as `containers/cluster_auth.py` reads it).
    let secret = std::path::Path::new(&std::env::var("LABWEAVER_TEST_RESOURCE_CONFIG")?)
        .with_file_name("sandbox-client-secret");
    let tokens = oidc
        .tokens(
            "labweaver-sandbox".into(),
            &secret,
            "labweaver-supervisor",
            BTreeSet::from(["invoke".to_owned()]),
        )
        .await?;
    let resource: url::Url = std::env::var("LABWEAVER_TEST_RESOURCE_BASE_URL")?.parse()?;
    let services = oidc
        .verifier("labweaver-sandbox", "labweaver-resource")
        .await?;
    let unreachable: url::Url = "https://sandbox.invalid/".parse()?;
    let Oidc {
        issuer,
        clients,
        http,
        callers,
    } = oidc;
    Ok(sandbox_service::api::ApiState {
        store: store(pool),
        profiles: Profiles { pool: pool.clone() },
        callers,
        services,
        interactive_clients: clients,
        resource_services: BTreeSet::from(["labweaver-resource".to_owned()]),
        supervisor: sandbox_service::upstream::Upstream {
            http: http.clone(),
            tokens: tokens.clone(),
            base: supervisor,
            audience: "labweaver-supervisor".into(),
        },
        resource: resource_client::ResourceClient::new(
            http.clone(),
            resource.clone(),
            tokens.clone(),
        )?,
        resource_internal: sandbox_service::upstream::Upstream {
            http,
            tokens,
            base: resource,
            audience: "labweaver-resource".into(),
        },
        default_cluster_id: Uuid::now_v7(),
        issuer,
        public_base: unreachable.clone(),
        internal_base: unreachable,
    })
}
impl ApiFixture {
    async fn new(pool: &PgPool) -> TestResult<Self> {
        use std::{os::unix::fs::PermissionsExt, sync::Arc};
        let issuer = std::env::var("LABWEAVER_TEST_OIDC_ISSUER")?;
        let clients: BTreeSet<String> = std::env::var("LABWEAVER_TEST_ALLOWED_CLIENT_IDS")?
            .split(',')
            .map(str::to_owned)
            .collect();
        let tls = tempfile::tempdir()?;
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
        let certificate = tls.path().join("certificate.pem");
        let key = tls.path().join("key.pem");
        std::fs::write(&certificate, certified.cert.pem())?;
        std::fs::write(&key, certified.signing_key.serialize_pem())?;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        let mut ca = std::fs::read(std::env::var("LABWEAVER_TEST_CA_FILE")?)?;
        ca.extend_from_slice(certified.cert.pem().as_bytes());
        let http = auth::no_redirect_http_client(Some(&ca), TransportSecurityMode::Strict)?;
        let callers = CallerTokenVerifier::discover(
            &ServiceAuthConfig::new(
                &issuer,
                "labweaver-api".into(),
                clients.clone(),
                BTreeSet::new(),
                BTreeSet::from(["RS256".into()]),
                600,
                5,
                TransportSecurityMode::Strict,
            )?,
            http.clone(),
        )
        .await?;
        let oidc = Oidc {
            issuer,
            clients,
            http: http.clone(),
            callers,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let supervisor = url::Url::parse(&format!(
            "https://localhost:{}/",
            listener.local_addr()?.port()
        ))?;
        let task =
            tokio_util::task::AbortOnDropHandle::new(tokio::spawn(http_transport::serve_tls(
                listener,
                supervisor_router(pool, &oidc).await?,
                http_transport::load_server_config(&certificate, &key)?,
            )));
        let state = Arc::new(sandbox_state(pool, oidc, supervisor.clone()).await?);
        Ok(Self {
            app: sandbox_service::api::rest_router(Arc::clone(&state)),
            state,
            http,
            supervisor,
            _task: task,
            _tls: tls,
        })
    }
    async fn call(
        &self,
        token: &str,
        method: http::Method,
        path: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> TestResult<(http::StatusCode, Value)> {
        use tower::ServiceExt;
        let mut credential = HeaderValue::from_str(&format!("Bearer {token}"))?;
        credential.set_sensitive(true);
        let request = http::Request::builder()
            .method(method)
            .uri(path)
            .header(http::header::AUTHORIZATION, credential)
            .header("Idempotency-Key", Uuid::now_v7().to_string())
            .header(http::header::CONTENT_TYPE, content_type)
            .body(axum::body::Body::from(body))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }
    async fn json(
        &self,
        token: &str,
        method: http::Method,
        path: &str,
        body: &Value,
    ) -> TestResult<(http::StatusCode, Value)> {
        self.call(
            token,
            method,
            path,
            "application/json",
            serde_json::to_vec(body)?,
        )
        .await
    }
    async fn supervisor_post(&self, token: &str, path: &str, body: &Value) -> TestResult<Value> {
        let response = self
            .http
            .post(self.supervisor.join(path)?)
            .bearer_auth(token)
            .header("Idempotency-Key", Uuid::now_v7().to_string())
            .json(body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        assert!(status.is_success(), "Supervisor {path}: {status} {text}");
        Ok(serde_json::from_str(&text)?)
    }
}
fn token(name: &str) -> TestResult<String> {
    protected(std::path::Path::new(&std::env::var(name)?))
}
/// A session (store-created, never provisioned) in a fresh organization project
/// owned by the platform administrator, with user A as a viewer member.
/// Returns (organization, project, session).
async fn organization_session(f: &ApiFixture, admin: &str) -> TestResult<(String, Uuid, Uuid)> {
    let (admin_caller, admin_headers) = caller_from("LABWEAVER_TEST_ADMIN_TOKEN_FILE").await?;
    let actor = Actor::from_caller(&admin_caller, None, &admin_headers)?;
    let (viewer, _) = caller().await?;
    let organization = f
        .supervisor_post(
            admin,
            "/api/v1/admin/organizations",
            &json!({"parentId":null,"name":"sandbox-org-admin","kind":"college"}),
        )
        .await?;
    let organization = organization["id"]
        .as_str()
        .ok_or("Organization ID missing")?
        .to_owned();
    let project = f
        .supervisor_post(
            admin,
            "/api/v1/projects",
            &json!({"name":"sandbox-org-admin","description":null,"organizationId":organization}),
        )
        .await?;
    let project_id: Uuid = serde_json::from_value(project["id"].clone())?;
    let billing: Uuid = serde_json::from_value(project["billingProjectId"].clone())?;
    f.supervisor_post(
        admin,
        &format!("/api/v1/projects/{project_id}/members"),
        &json!({"issuer":viewer.issuer,"subjectId":viewer.claims.sub,"role":"viewer"}),
    )
    .await?;
    let profile = profile();
    f.state
        .profiles
        .change(
            &actor.scope,
            &actor.subject,
            &actor.issuer,
            &actor.client_id,
            "org-admin-profile",
            None,
            None,
            &serde_json::to_value(&profile)?,
            async |_: &SandboxProfile| Ok(()),
        )
        .await?;
    let cluster = Uuid::now_v7();
    let body = json!({"externalSessionId":"org-admin","projectId":project_id,"clusterId":cluster,"profile":profile.name});
    let created = f
        .state
        .store
        .create(
            &actor,
            "org-admin-create",
            &body,
            &serde_json::from_value(body.clone())?,
            project_id,
            billing,
            cluster,
            &profile,
        )
        .await?;
    let id = serde_json::from_value(created.body["sandboxId"].clone())?;
    Ok((organization, project_id, id))
}
/// Organization administrators (real Supervisor `access.role = org_admin`) operate a
/// project's sessions — execute, cancel executions, write files, open terminals — but
/// never create, renew, publish artifacts or delete; viewers only read.
#[tokio::test]
async fn organization_admin_operates_but_never_mutates_sessions() -> TestResult {
    use http::{Method, StatusCode};
    support::run(|pool| async move {
        let f = ApiFixture::new(&pool).await?;
        let admin = token("LABWEAVER_TEST_ADMIN_TOKEN_FILE")?;
        let user_a = token("LABWEAVER_TEST_USER_A_TOKEN_FILE")?;
        let user_b = token("LABWEAVER_TEST_USER_B_TOKEN_FILE")?;
        let (organization_admin, _) = caller_from("LABWEAVER_TEST_USER_B_TOKEN_FILE").await?;
        let (organization, project, id) = organization_session(&f, &admin).await?;
        let path = format!("/api/v1/sandboxes/{id}");
        let (status, _) = f.json(&user_b, Method::GET, &path, &Value::Null).await?;
        assert!(
            matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN),
            "an unrelated user sees the session: {status}"
        );
        f.supervisor_post(
            &admin,
            &format!("/api/v1/admin/organizations/{organization}/admins"),
            &json!({"issuer":organization_admin.issuer,"subjectId":organization_admin.claims.sub}),
        )
        .await?;
        let command = json!({"argv":["true"],"cwd":"/workspace","timeoutSeconds":60});
        let executions = format!("{path}/executions");
        // Viewer: reads only.
        let (status, read) = f.json(&user_a, Method::GET, &path, &Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        let (status, denied) = f.json(&user_a, Method::POST, &executions, &command).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "viewer executes: {denied}");
        // Organization administrator: View and Operate.
        let (status, read) = f.json(&user_b, Method::GET, &path, &Value::Null).await?;
        assert_eq!(status, StatusCode::OK, "{read}");
        let (status, accepted) = f.json(&user_b, Method::POST, &executions, &command).await?;
        assert!(status.is_success(), "execute: {status} {accepted}");
        assert_eq!(accepted["state"], "queued", "{accepted}");
        let execution = accepted["executionId"]
            .as_str()
            .ok_or("executionId missing")?;
        let cancel = format!("{executions}/{execution}/cancel");
        let (status, cancelled) = f.json(&user_b, Method::POST, &cancel, &json!({})).await?;
        assert!(status.is_success(), "cancel: {status} {cancelled}");
        assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
        // Authorized file writes and terminals reach the readiness check: the session
        // is still creating (no worker runs here), which is a conflict, not a denial.
        let files = format!("{path}/files?path=notes.txt");
        let octets = "application/octet-stream";
        let (status, problem) = f
            .call(&user_b, Method::PUT, &files, octets, b"operate".to_vec())
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "file write: {problem}");
        let terminals = format!("{path}/terminals");
        let (status, problem) = f.json(&user_b, Method::POST, &terminals, &json!({})).await?;
        assert_eq!(status, StatusCode::CONFLICT, "terminal: {problem}");
        let mutations = [
            (
                Method::POST,
                "/api/v1/sandboxes".to_owned(),
                json!({"externalSessionId":"org-admin-second","projectId":project,"profile":"ubuntu-24.04"}),
            ),
            (
                Method::POST,
                format!("{path}/renew"),
                json!({"idleTimeoutSeconds":600}),
            ),
            (
                Method::POST,
                format!("{path}/artifacts"),
                json!({"paths":["notes.txt"]}),
            ),
            (Method::DELETE, path.clone(), Value::Null),
        ];
        for (method, target, request) in mutations {
            let (status, problem) = f.json(&user_b, method.clone(), &target, &request).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {target}: {problem}");
        }
        assert_eq!(
            f.state.store.get(id).await?.status,
            contracts::sandbox::SandboxStatus::Creating
        );
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sandbox.sessions")
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 1, "a denied create left a session");
        Ok(())
    })
    .await
}
