//! PostgreSQL integration tests for Resource authority and pending Lease semantics.

#![allow(
    clippy::doc_markdown,
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "integration fixtures intentionally keep the full transactional scenario visible"
)]

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rcgen::KeyPair;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use testcontainers::{ImageExt, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;
use tokio::{net::TcpListener, sync::oneshot};
use tower::ServiceExt;
use uuid::Uuid;

use auth::{ServiceAuthConfig, ServiceIdentity, ServiceTokenVerifier, TransportSecurityMode};
use contracts::authoring::{
    CandidateApproval, CandidateDecision, EnvironmentCandidate, EnvironmentSpec, RuntimeKind,
};
use contracts::environment::{
    ActivateEnvironmentResourceReservationRequest, EnvironmentResourceReservationState,
    ReleaseEnvironmentResourceReservationRequest, ResolveEnvironmentResourceReservationRequest,
    SuspendEnvironmentResourceReservationRequest,
};
use contracts::http::{
    CreateResourceRateRequest, EndResourceRateRequest, InternalCreateTaskResourceRequest,
    RecordResourceUsageRequest, ResourceRequestListQuery, UpsertResourceBudgetRequest,
};
use contracts::platform_configuration::{
    PlatformConfigurationAppliedState, PlatformConfigurationDesired, PlatformConfigurationStatus,
    PlatformConfigurationVersion,
};
use contracts::resource::{
    CapacityClaim, FixedDecimal, GpuAllocationMode, GpuCatalogEntry, GpuRequest, Money,
    ResourceApproval, ResourceBillingUnit, ResourceRequest, ResourceRequestState, ResourceTarget,
    ResourceUsageKind, ResourceUsageQuantities, UsageMeasurement, WorkloadResources,
};
use contracts::supply_chain::{EnvironmentTemplateRelease, ImageArtifact};
use contracts::{
    ActorId, AgentRunId, ApprovalId, ArtifactId, BuildRequestId, CandidateId, CapacityClaimId,
    CourseId, EnvironmentId, EventId, GpuCatalogEntryId, ImageArtifactId, LeaseId, OperationId,
    PlatformRole, ProjectId, ReleaseId, ResourceApprovalId, ResourceRequestId, Revision, TaskRunId,
    UtcTimestamp,
};
use persistence::Sha256Digest;
use resource_service::ApprovalPolicy;
use resource_service::LifecycleError;
use resource_service::capacity::{
    CapacityProviderError, GpuCatalogSeed, ResourceCapacityConfiguration,
};
use resource_service::outbox::{ResourceOutboxDispatcher, ResourceOutboxOutcome};
use resource_service::store::{PendingAllocation, PgResourceStore, ResourceStoreError};
use testcontainers::GenericImage;
use testcontainers::core::{IntoContainerPort, WaitFor};

#[path = "support/task_lifecycle.rs"]
mod task_lifecycle;

#[path = "support/resource_pagination.rs"]
mod resource_pagination;

#[tokio::test]
async fn resource_migrations_preserve_pending_terminal_lease_and_claim_quota_invariants()
-> Result<(), Box<dyn std::error::Error>> {
    let container = Postgres::default().with_tag("17.5-alpine").start().await?;
    let url = format!(
        "postgres://postgres:postgres@127.0.0.1:{}/postgres",
        container.get_host_port_ipv4(5432).await?
    );
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA resource; SET search_path TO resource;\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        include_str!("../../../migrations/legacy/resource/0001_platform_baseline.sql"),
        include_str!("../../../migrations/legacy/resource/0002_resource_request_capacity_lease.sql"),
        include_str!("../../../migrations/legacy/resource/0003_resource_contract_snapshots.sql"),
        include_str!("../../../migrations/legacy/resource/0004_resource_claim_quota_resources.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0005_resource_lease_pending_terminal_states.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0006_resource_lease_reconciliation.sql"),
        include_str!("../../../migrations/legacy/resource/0007_resource_outbox_trigger_fix.sql"),
        include_str!("../../../migrations/legacy/resource/0008_v3_project_gpu_billing.sql"),
        include_str!("../../../migrations/legacy/resource/0009_settlement_retry.sql"),
        include_str!("../../../migrations/legacy/resource/0010_task_run_identity.sql"),
        include_str!("../../../migrations/legacy/resource/0011_gpu_catalog_pool_uniqueness.sql"),
        include_str!("../../../migrations/legacy/resource/0012_environment_gpu_reservations.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0013_environment_resource_usage_attribution.sql"
        ),
        include_str!(
            "../../../migrations/legacy/resource/0014_environment_resource_reservation_lifecycle.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0015_task_approval_deadline.sql"),
    )))
    .execute(&pool)
    .await?;
    for migration in [
        include_str!("../../../migrations/legacy/resource/0016_project_credits.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0017_project_request_pagination_indexes.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0018_cost_estimates.sql"),
        include_str!("../../../migrations/legacy/resource/0019_unknown_usage_deadline.sql"),
        include_str!("../../../migrations/legacy/resource/0020_build_metering.sql"),
        include_str!("../../../migrations/legacy/resource/0021_environment_funding.sql"),
        include_str!("../../../migrations/legacy/resource/0022_model_token_rates.sql"),
        include_str!("../../../migrations/legacy/resource/0023_outbox_publication_claims.sql"),
        include_str!("../../../migrations/legacy/resource/0024_resource_list_ordinals.sql"),
        include_str!("../../../migrations/legacy/resource/0025_gpu_observation_generations.sql"),
        include_str!("../../../migrations/legacy/resource/0026_retained_storage_consumer.sql"),
    ] {
        sqlx::raw_sql(migration).execute(&pool).await?;
    }

    let request_id = Uuid::now_v7();
    let approval_id = Uuid::now_v7();
    let claim_id = Uuid::now_v7();
    let lease_id = Uuid::now_v7();
    sqlx::query("INSERT INTO resource.resource_requests (request_id,generation,request_key,requester_id,course_id,project_id,environment_id,release_id,release_version,requested_cpu_millicores,requested_memory_bytes,requested_storage_bytes,requested_duration_seconds,state,revision,contract) VALUES ($1,1,'request-1',$2,$3,$4,$5,$6,1,1,1,1,60,'allocating',2,$7)")
        .bind(request_id).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(serde_json::json!({"request": "snapshot"})).execute(&pool).await?;
    sqlx::query("INSERT INTO resource.resource_approvals (approval_id,request_id,request_revision,approver_id,provider_binding,approved_cpu_millicores,approved_memory_bytes,approved_storage_bytes,approved_duration_seconds,reason,valid_until,contract) VALUES ($1,$2,1,$3,'kubernetes-standard',1,1,1,60,'approved',now()+interval '1 hour',$4)")
        .bind(approval_id).bind(request_id).bind(Uuid::now_v7()).bind(serde_json::json!({"approval": "snapshot"})).execute(&pool).await?;
    sqlx::query("INSERT INTO resource.capacity_claims (claim_id,request_id,approval_id,provider_binding,state,revision,workload_cpu_millicores,workload_memory_bytes,workload_storage_bytes,quota_cpu_millicores,quota_memory_bytes,quota_storage_bytes,contract) VALUES ($1,$2,$3,'kubernetes-standard','reserved',1,1,1,1,2,2,2,$4)")
        .bind(claim_id).bind(request_id).bind(approval_id).bind(serde_json::json!({"claim": "snapshot"})).execute(&pool).await?;
    sqlx::query("INSERT INTO resource.resource_leases (lease_id,request_id,claim_id,state,revision,contract) VALUES ($1,$2,$3,'revoked',1,$4)")
        .bind(lease_id).bind(request_id).bind(claim_id).bind(serde_json::json!({"lease": "pending-terminal"})).execute(&pool).await?;
    let synced_revision: i64 = sqlx::query_scalar(
        "SELECT lease_synced_revision FROM resource.capacity_claims WHERE claim_id=$1",
    )
    .bind(claim_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(synced_revision, 0);

    assert!(sqlx::query("INSERT INTO resource.capacity_claims (claim_id,request_id,approval_id,provider_binding,state,revision,workload_cpu_millicores,workload_memory_bytes,workload_storage_bytes,workload_gpu_class,quota_cpu_millicores,quota_memory_bytes,quota_storage_bytes,contract) VALUES ($1,$2,$3,'kubernetes-standard','reserved',1,1,1,1,'gpu-a100',2,2,2,$4)")
        .bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(serde_json::json!({})).execute(&pool).await.is_err());
    Ok(())
}

#[tokio::test]
async fn resource_store_commits_request_approval_claim_lease_and_renewal_as_fenced_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone())
        .with_environment_credit_owner(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let now = store.current_time().await?;
    let resources = WorkloadResources {
        cpu_millicores: 500,
        memory_bytes: 512 * 1024 * 1024,
        storage_bytes: 1024 * 1024 * 1024,
        gpu: None,
    };
    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: "workbench-1".into(),
        requester_id: ActorId::new(),
        course_id: Some(CourseId::new()),
        project_id: ProjectId::new(),
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: resources.clone(),
        requested_duration_seconds: 600,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    store
        .create("resource-create-1", &request, "trace-resource-create")
        .await?;
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: Revision::new(1)?,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".into(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 600,
        reason: "capacity approved".into(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::days(1))?,
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: request.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1)?,
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    let allocating = store
        .approve(
            "resource-approve-1",
            request.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-resource-approve",
        )
        .await?;
    assert_eq!(
        store.load(allocating.request_id).await?.state,
        ResourceRequestState::Allocating
    );
    let provisioning = store
        .claim_next_capacity_shell()
        .await?
        .expect("one reserved capacity claim");
    assert_eq!(
        provisioning.claim.state,
        contracts::resource::CapacityClaimState::Provisioning
    );
    assert!(
        store.claim_next_capacity_shell().await?.is_none(),
        "a fresh provisioning fence must not be reclaimed concurrently"
    );
    sqlx::query(
        "UPDATE resource.capacity_claims SET updated_at=clock_timestamp()-interval '2 minutes' WHERE claim_id=$1",
    )
    .bind(provisioning.claim.id.as_uuid())
    .execute(&pool)
    .await?;
    let recovered = store
        .claim_next_capacity_shell()
        .await?
        .expect("a stale provisioning fence must be reclaimed after restart");
    assert_eq!(
        recovered.claim.state,
        contracts::resource::CapacityClaimState::Provisioning
    );
    assert_eq!(
        recovered.claim.revision.get(),
        provisioning.claim.revision.get() + 2
    );
    let ready = store
        .mark_capacity_shell_ready(
            recovered.claim.id,
            recovered.claim.revision,
            "lw-work-test",
            "namespace-uid",
            "quota-uid",
        )
        .await?;
    assert_eq!(ready.state, contracts::resource::CapacityClaimState::Ready);
    assert!(store.claim_next_capacity_shell().await?.is_none());
    let active = activate_synthetic_environment(
        &pool,
        &store,
        allocation.lease_id,
        approval.approver_id,
        request.project_id,
        now,
        600,
        false,
    )
    .await?;
    assert_eq!(
        store.load(request.id).await?.state,
        ResourceRequestState::Active
    );
    let handoff = store
        .next_ready_capacity_handoff()
        .await?
        .expect("ready shell remains Resource-owned until Environment acknowledges");
    assert_eq!(handoff.lease.id, active.id);
    let retrying = store
        .retry_or_block_capacity_handoff(
            handoff.claim.id,
            handoff.claim.revision,
            "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
            approval.approver_id,
            "trace-resource-handoff-failed",
        )
        .await?;
    assert_eq!(
        retrying.state,
        contracts::resource::CapacityClaimState::Ready
    );
    let (step, state, diagnostic): (String, String, String) = sqlx::query_as(
        "SELECT step,state,diagnostic_code FROM resource.capacity_attempts WHERE claim_id=$1 AND attempt=1",
    )
    .bind(handoff.claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(step, "handoff_environment");
    assert_eq!(state, "retry");
    assert_eq!(diagnostic, "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE");
    assert_eq!(
        store
            .mark_capacity_handed_off(
                retrying.id,
                retrying.revision,
                handoff.lease.id,
                handoff.lease.revision,
            )
            .await?
            .state,
        contracts::resource::CapacityClaimState::HandedOff
    );
    let handoff_synced_revision: i64 = sqlx::query_scalar(
        "SELECT lease_synced_revision FROM resource.capacity_claims WHERE claim_id=$1",
    )
    .bind(retrying.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        handoff_synced_revision,
        i64::try_from(handoff.lease.revision.get())?
    );
    assert!(store.next_ready_capacity_handoff().await?.is_none());
    let renewed_expires = UtcTimestamp::from_utc(
        active.active_from.ok_or("active start")?.get() + time::Duration::minutes(15),
    )?;
    let renewed = store
        .renew_lease(
            "resource-renew-1",
            active.id,
            active.revision,
            renewed_expires,
            "resource-renew-trace",
        )
        .await?;
    assert!(renewed.expires_at > active.expires_at);
    assert_eq!(store.load_lease(active.id).await?, renewed);

    let unsynced = store
        .next_unsynced_active_lease()
        .await?
        .expect("a renewed Environment lease needs an owner sync");
    assert_eq!(unsynced.lease.revision, renewed.revision);
    assert_eq!(unsynced.lease_synced_revision, Some(handoff.lease.revision));
    let expiring = store
        .begin_lease_expiry(
            renewed.id,
            renewed.revision,
            Some("researcher requested reclaim".to_owned()),
            approval.approver_id,
            "trace-resource-expire",
        )
        .await?;
    assert_eq!(
        expiring.revision.get(),
        renewed.revision.get() + 1,
        "Resource advances its own release fence when expiry begins"
    );

    // The owner may acknowledge the revision sent before the revoke raced with the
    // Resource update. The durable scalar must retain that exact acknowledged revision.
    store
        .mark_lease_synced(handoff.claim.id, renewed.revision)
        .await?;
    let synced_after_race: i64 = sqlx::query_scalar(
        "SELECT lease_synced_revision FROM resource.capacity_claims WHERE claim_id=$1",
    )
    .bind(handoff.claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(synced_after_race, i64::try_from(renewed.revision.get())?);
    assert!(
        store
            .mark_lease_synced(handoff.claim.id, Revision::new(5)?)
            .await
            .is_err(),
        "an acknowledgement newer than the Resource lease must remain fenced"
    );
    assert!(
        store
            .mark_lease_synced(handoff.claim.id, handoff.lease.revision)
            .await
            .is_err(),
        "a lease acknowledgement cannot roll back"
    );

    let cleanup = store
        .next_lease_cleanup(approval.approver_id)
        .await?
        .expect("the expiring Environment lease remains pending cleanup");
    assert_eq!(cleanup.lease.revision, expiring.revision);
    assert_eq!(cleanup.lease_synced_revision, Some(renewed.revision));
    let releasing = store
        .mark_capacity_releasing(cleanup.claim.id, cleanup.claim.revision)
        .await?;
    assert!(
        store
            .complete_capacity_release(
                cleanup.claim.id,
                releasing.revision,
                cleanup.lease.id,
                renewed.revision,
                approval.approver_id,
                "trace-resource-release-stale-fence",
            )
            .await
            .is_err(),
        "a stale Environment fence cannot complete Resource release"
    );
    let finalized = store
        .complete_capacity_release(
            cleanup.claim.id,
            releasing.revision,
            cleanup.lease.id,
            cleanup.lease.revision,
            approval.approver_id,
            "trace-resource-release",
        )
        .await?;
    assert_eq!(
        finalized.state,
        contracts::resource::ResourceLeaseState::Revoked
    );
    let final_claim_state: String =
        sqlx::query_scalar("SELECT state FROM resource.capacity_claims WHERE claim_id=$1")
            .bind(cleanup.claim.id.as_uuid())
            .fetch_one(&pool)
            .await?;
    assert_eq!(final_claim_state, "released");

    let request_subjects: Vec<String> = sqlx::query_scalar(
        "SELECT subject FROM resource.outbox_events WHERE aggregate_id=$1 ORDER BY aggregate_sequence",
    )
    .bind(request.id.as_uuid())
    .fetch_all(&pool)
    .await?;
    assert!(
        request_subjects
            .iter()
            .any(|subject| { subject == contracts::events::subjects::RESOURCE_REQUEST_SUBMITTED })
    );
    assert!(
        request_subjects
            .iter()
            .any(|subject| { subject == contracts::events::subjects::RESOURCE_REQUEST_APPROVED })
    );
    assert!(
        request_subjects.iter().any(|subject| {
            subject == contracts::events::subjects::RESOURCE_REQUEST_STATE_CHANGED
        })
    );

    let lease_subjects: Vec<String> = sqlx::query_scalar(
        "SELECT subject FROM resource.outbox_events WHERE aggregate_id=$1 ORDER BY aggregate_sequence",
    )
    .bind(active.id.as_uuid())
    .fetch_all(&pool)
    .await?;
    assert!(
        lease_subjects
            .iter()
            .any(|subject| subject == contracts::events::subjects::RESOURCE_LEASE_ACTIVATED)
    );
    assert!(
        lease_subjects
            .iter()
            .any(|subject| subject == contracts::events::subjects::RESOURCE_LEASE_RENEWED)
    );

    let before_failed_renewal: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource.outbox_events WHERE aggregate_id=$1")
            .bind(active.id.as_uuid())
            .fetch_one(&pool)
            .await?;
    assert!(
        store
            .renew_lease(
                "resource-renew-invalid-revision",
                active.id,
                Revision::new(1)?,
                renewed_expires,
                "resource-renew-invalid-trace",
            )
            .await
            .is_err()
    );
    let after_failed_renewal: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource.outbox_events WHERE aggregate_id=$1")
            .bind(active.id.as_uuid())
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        before_failed_renewal, after_failed_renewal,
        "a failed fenced transition must not leave an outbox row"
    );
    Ok(())
}

#[tokio::test]
async fn resource_cleanup_reclaims_lease_after_failed_attempt_backoff()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone())
        .with_environment_credit_owner(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let now = store.current_time().await?;
    let resources = WorkloadResources {
        cpu_millicores: 500,
        memory_bytes: 512 * 1024 * 1024,
        storage_bytes: 1024 * 1024 * 1024,
        gpu: None,
    };
    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: "cleanup-retry-1".into(),
        requester_id: ActorId::new(),
        course_id: Some(CourseId::new()),
        project_id: ProjectId::new(),
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: resources.clone(),
        requested_duration_seconds: 600,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    store
        .create("resource-create-cleanup", &request, "trace-create-cleanup")
        .await?;
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: Revision::new(1)?,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".into(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 600,
        reason: "capacity approved".into(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::days(1))?,
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: request.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1)?,
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    store
        .approve(
            "resource-approve-cleanup",
            request.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-approve-cleanup",
        )
        .await?;
    let provisioning = store
        .claim_next_capacity_shell()
        .await?
        .expect("one reserved capacity claim");
    let _ready = store
        .mark_capacity_shell_ready(
            provisioning.claim.id,
            provisioning.claim.revision,
            "lw-work-test",
            "namespace-uid",
            "quota-uid",
        )
        .await?;
    let active = activate_synthetic_environment(
        &pool,
        &store,
        allocation.lease_id,
        approval.approver_id,
        request.project_id,
        now,
        600,
        false,
    )
    .await?;
    let handoff = store
        .next_ready_capacity_handoff()
        .await?
        .expect("ready shell remains Resource-owned until Environment acknowledges");
    let handed_off = store
        .mark_capacity_handed_off(
            handoff.claim.id,
            handoff.claim.revision,
            handoff.lease.id,
            handoff.lease.revision,
        )
        .await?;
    let expiring = store
        .begin_lease_expiry(
            active.id,
            active.revision,
            Some("researcher requested reclaim".to_owned()),
            approval.approver_id,
            "trace-expire-cleanup",
        )
        .await?;

    // Three transient cleanup rejections move the attempt ledger past its retry budget
    // into the terminal-looking "failed" row that used to permanently suppress the claim.
    for _ in 0..3 {
        store
            .record_reconciliation_failure(
                handed_off.id,
                "expire_environment",
                "LW_RESOURCE_ENVIRONMENT_CLEANUP_REJECTED",
            )
            .await?;
    }
    let failed_state: String = sqlx::query_scalar(
        "SELECT state FROM resource.capacity_attempts WHERE claim_id=$1 AND step='expire_environment' ORDER BY attempt DESC LIMIT 1",
    )
    .bind(handed_off.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(failed_state, "failed");

    // While the failed attempt's backoff has not elapsed, the claim is legitimately
    // suppressed so the driver does not hot-loop it.
    assert!(
        store
            .next_lease_cleanup(approval.approver_id)
            .await?
            .is_none(),
        "a cleanup attempt still inside its backoff must not be re-picked"
    );

    // Once the backoff elapses (the Environment may have become deletable in the
    // meantime), cleanup must be re-attempted instead of permanently leaking the lease.
    sqlx::query(
        "UPDATE resource.capacity_attempts SET next_attempt_at=clock_timestamp()-interval '1 minute' \
         WHERE claim_id=$1 AND step='expire_environment'",
    )
    .bind(handed_off.id.as_uuid())
    .execute(&pool)
    .await?;
    let retried = store
        .next_lease_cleanup(approval.approver_id)
        .await?
        .expect("cleanup must re-pick after the failed attempt backoff elapses");
    assert_eq!(retried.lease.id, expiring.id);
    Ok(())
}

#[tokio::test]
async fn task_resource_lifecycle_returns_owner_scope_and_confirms_fenced_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    for unit in [
        ResourceBillingUnit::CpuMillicoreSecond,
        ResourceBillingUnit::MemoryByteSecond,
        ResourceBillingUnit::StorageByteSecond,
    ] {
        store
            .create_rate(
                &Uuid::now_v7().to_string(),
                &CreateResourceRateRequest {
                    builder_binding: None,
                    model_binding: None,
                    max_preauthorization: None,
                    unit,
                    unit_quantity: 1,
                    gpu_class: None,
                    gpu_mode: None,
                    unit_price: Money {
                        currency: "CREDITS".into(),
                        amount: FixedDecimal::zero(),
                    },
                    effective_from: now,
                    effective_until: None,
                },
            )
            .await?;
    }

    let owner_id = ActorId::new();
    let project_id = ProjectId::new();
    let task_run_id = TaskRunId::new();
    let resources = WorkloadResources {
        cpu_millicores: 250,
        memory_bytes: 256 * 1024 * 1024,
        storage_bytes: 512 * 1024 * 1024,
        gpu: None,
    };
    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: "task-resource-1".into(),
        requester_id: owner_id,
        course_id: None,
        project_id,
        target: ResourceTarget::Task { task_run_id },
        requested_resources: resources.clone(),
        requested_duration_seconds: 300,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    store
        .create_task(
            "task-resource-create-1",
            &request,
            30_000,
            "trace-task-create",
        )
        .await?;
    assert_eq!(store.load_task_request(task_run_id).await?, request);
    assert_eq!(
        store
            .create_task(
                "task-resource-create-1",
                &request,
                30_000,
                "trace-task-replay"
            )
            .await?,
        request
    );
    let mut conflicting_request = request.clone();
    conflicting_request.request_key = "task-resource-conflict".into();
    assert!(matches!(
        store
            .create_task(
                "task-resource-create-conflict",
                &conflicting_request,
                30_000,
                "trace-task-conflict",
            )
            .await,
        Err(resource_service::store::ResourceStoreError::Database(_))
    ));
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: Revision::new(1)?,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".into(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 60,
        reason: "task approved".into(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: request.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1)?,
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    let _approved = store
        .approve(
            "task-resource-approve-1",
            request.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-task-approve",
        )
        .await?;

    let claimed = store
        .claim_task_resource(task_run_id, "trace-task-claim")
        .await?;
    assert_eq!(claimed.task_run_id, task_run_id);
    assert_eq!(claimed.project_id, project_id);
    assert_eq!(claimed.owner_id, owner_id);
    assert_eq!(
        claimed.claim.state,
        contracts::resource::CapacityClaimState::Provisioning
    );
    assert_eq!(claimed.claim_revision, claimed.claim.revision);
    assert_eq!(claimed.lease_revision, claimed.lease.revision);
    assert!(!claimed.cleanup_confirmed);

    let stale_ack = store
        .acknowledge_funded_task_resource(
            task_run_id,
            &contracts::http::AcknowledgeTaskResourceRequest {
                expected_claim_revision: Revision::new(1)?,
                expected_lease_revision: claimed.lease_revision,
                execution_namespace: "labweaver-evaluation-runs".into(),
            },
            "synthetic-task-owner",
            "trace-task-stale-ack",
        )
        .await;
    assert!(matches!(
        stale_ack,
        Err(resource_service::store::ResourceStoreError::CapacityClaimStateConflict)
    ));
    let acknowledged = store
        .acknowledge_funded_task_resource(
            task_run_id,
            &contracts::http::AcknowledgeTaskResourceRequest {
                expected_claim_revision: claimed.claim_revision,
                expected_lease_revision: claimed.lease_revision,
                execution_namespace: "labweaver-evaluation-runs".into(),
            },
            "synthetic-task-owner",
            "trace-task-ack",
        )
        .await?;
    assert_eq!(acknowledged.task_run_id, task_run_id);
    assert_eq!(acknowledged.project_id, project_id);
    assert_eq!(acknowledged.owner_id, owner_id);
    assert_eq!(
        acknowledged.execution_namespace.as_deref(),
        Some("labweaver-evaluation-runs")
    );
    assert_eq!(
        acknowledged.claim.state,
        contracts::resource::CapacityClaimState::HandedOff
    );
    assert_eq!(acknowledged.claim_revision, acknowledged.claim.revision);
    assert_eq!(acknowledged.lease_revision, acknowledged.lease.revision);
    assert!(!acknowledged.cleanup_confirmed);
    assert_eq!(store.load_task_resource(task_run_id).await?, acknowledged);
    // A committed handoff whose HTTP response was lost must replay the same
    // namespace and lease without extending its window or advancing revisions.
    assert_eq!(
        store
            .acknowledge_funded_task_resource(
                task_run_id,
                &contracts::http::AcknowledgeTaskResourceRequest {
                    expected_claim_revision: claimed.claim_revision,
                    expected_lease_revision: claimed.lease_revision,
                    execution_namespace: "labweaver-evaluation-runs".into(),
                },
                "synthetic-task-owner",
                "trace-task-ack-response-lost",
            )
            .await?,
        acknowledged
    );
    assert!(matches!(
        store
            .acknowledge_funded_task_resource(
                task_run_id,
                &contracts::http::AcknowledgeTaskResourceRequest {
                    expected_claim_revision: claimed.claim_revision,
                    expected_lease_revision: claimed.lease_revision,
                    execution_namespace: "another-namespace".into(),
                },
                "synthetic-task-owner",
                "trace-task-ack-wrong-namespace",
            )
            .await,
        Err(ResourceStoreError::CapacityClaimStateConflict)
    ));
    let lease_window = acknowledged
        .lease
        .expires_at
        .expect("active task lease has an expiry")
        .get()
        - acknowledged
            .lease
            .active_from
            .expect("active task lease has a start")
            .get();
    assert!(lease_window <= time::Duration::seconds(60));

    let stale_release = store
        .release_task_resource(
            task_run_id,
            acknowledged.request.revision,
            claimed.claim_revision,
            acknowledged.lease_revision,
            "trace-task-stale-release",
        )
        .await;
    assert!(matches!(
        stale_release,
        Err(resource_service::store::ResourceStoreError::CapacityClaimStateConflict)
    ));
    let released = store
        .release_task_resource(
            task_run_id,
            acknowledged.request.revision,
            acknowledged.claim_revision,
            acknowledged.lease_revision,
            "trace-task-release",
        )
        .await?;
    assert_eq!(released.task_run_id, task_run_id);
    assert_eq!(released.project_id, project_id);
    assert_eq!(released.owner_id, owner_id);
    assert_eq!(released.request.state, ResourceRequestState::Expired);
    assert_eq!(
        released.claim.state,
        contracts::resource::CapacityClaimState::Released
    );
    assert_eq!(
        released.lease.state,
        contracts::resource::ResourceLeaseState::Revoked
    );
    assert_eq!(released.claim_revision, released.claim.revision);
    assert_eq!(released.lease_revision, released.lease.revision);
    assert!(released.cleanup_confirmed);
    assert_eq!(store.load_task_resource(task_run_id).await?, released);
    assert_eq!(
        store
            .release_task_resource(
                task_run_id,
                acknowledged.request.revision,
                acknowledged.claim_revision,
                acknowledged.lease_revision,
                "trace-task-release-response-lost",
            )
            .await?,
        released
    );
    assert!(matches!(
        store
            .release_task_resource(
                task_run_id,
                request.revision,
                claimed.claim_revision,
                claimed.lease_revision,
                "trace-task-stale-worker",
            )
            .await,
        Err(ResourceStoreError::CapacityClaimStateConflict)
    ));
    assert!(matches!(
        store
            .retry(
                "task-resource-retry-old-identity",
                request.id,
                released.request.revision,
                owner_id,
                "trace-task-retry-old-identity",
            )
            .await,
        Err(ResourceStoreError::Lifecycle(LifecycleError::StateConflict))
    ));
    Ok(())
}

#[tokio::test]
async fn task_resource_reviewing_cancel_is_idempotent_and_rejects_approval_race()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let owner_id = ActorId::new();
    let project_id = ProjectId::new();
    let resources = WorkloadResources {
        cpu_millicores: 250,
        memory_bytes: 256 * 1024 * 1024,
        storage_bytes: 512 * 1024 * 1024,
        gpu: None,
    };
    let make_request = |task_run_id: TaskRunId, request_key: &str| ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: request_key.to_owned(),
        requester_id: owner_id,
        course_id: None,
        project_id,
        target: ResourceTarget::Task { task_run_id },
        requested_resources: resources.clone(),
        requested_duration_seconds: 300,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1).expect("fixed revision"),
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };

    let pending = make_request(TaskRunId::new(), "task-cancel");
    store
        .create_task(
            "task-cancel-create",
            &pending,
            30_000,
            "trace-task-cancel-create",
        )
        .await?;
    let cancelled = store
        .reject_or_cancel(
            "task-cancel-mutation",
            pending.id,
            pending.revision,
            ResourceRequestState::Cancelled,
            owner_id,
            "trace-task-cancel",
        )
        .await?;
    assert_eq!(cancelled.state, ResourceRequestState::Cancelled);
    assert_eq!(cancelled.revision.get(), 2);
    assert_eq!(
        store
            .reject_or_cancel(
                "task-cancel-mutation",
                pending.id,
                pending.revision,
                ResourceRequestState::Cancelled,
                owner_id,
                "trace-task-cancel-replay",
            )
            .await?,
        cancelled,
        "repeating the same cancellation key replays the durable result"
    );

    let approving = make_request(TaskRunId::new(), "task-approval-race");
    store
        .create_task(
            "task-approval-race-create",
            &approving,
            30_000,
            "trace-task-approval-race-create",
        )
        .await?;
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: approving.id,
        request_revision: approving.revision,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".into(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 60,
        reason: "task approval race".into(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: approving.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1)?,
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    store
        .approve(
            "task-approval-race-approve",
            approving.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-task-approval-race-approve",
        )
        .await?;
    assert!(matches!(
        store
            .reject_or_cancel(
                "task-approval-race-cancel",
                approving.id,
                approving.revision,
                ResourceRequestState::Cancelled,
                owner_id,
                "trace-task-approval-race-cancel",
            )
            .await,
        Err(resource_service::store::ResourceStoreError::Lifecycle(
            LifecycleError::StateConflict
        ))
    ));
    Ok(())
}

#[tokio::test]
async fn gpu_catalog_rejects_cross_mode_binding_collision() -> Result<(), Box<dyn std::error::Error>>
{
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let exclusive = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-exclusive".into(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "kubernetes-standard".into(),
        capacity_units: 4,
        allocation_binding: "nvidia.com/gpu".into(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-catalog-exclusive-1", &exclusive)
        .await?;
    let shared = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-shared".into(),
        mode: GpuAllocationMode::ContainerTimeSlice,
        provider_binding: exclusive.provider_binding.clone(),
        capacity_units: 8,
        allocation_binding: exclusive.allocation_binding.clone(),
        revision: Revision::new(1)?,
        active: true,
    };
    let result = store
        .create_gpu_catalog_entry("gpu-catalog-shared-1", &shared)
        .await;
    assert!(matches!(
        result,
        Err(resource_service::store::ResourceStoreError::GpuCatalogModeCollision)
    ));
    Ok(())
}

#[tokio::test]
async fn gpu_catalog_rejects_cross_provider_active_alias() -> Result<(), Box<dyn std::error::Error>>
{
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let first = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-provider-one".into(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "kubernetes-one".into(),
        capacity_units: 4,
        allocation_binding: "nvidia.com/gpu".into(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-catalog-provider-one", &first)
        .await?;
    let alias = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-provider-two".into(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "kubernetes-two".into(),
        capacity_units: 4,
        allocation_binding: first.allocation_binding.clone(),
        revision: Revision::new(1)?,
        active: true,
    };
    let result = store
        .create_gpu_catalog_entry("gpu-catalog-provider-two", &alias)
        .await;
    assert!(matches!(
        result,
        Err(resource_service::store::ResourceStoreError::GpuCatalogPoolCollision)
    ));
    Ok(())
}

fn review_seed(class: &str) -> GpuCatalogSeed {
    GpuCatalogSeed {
        class: class.to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "gpu-primary-v1".to_owned(),
        capacity_units: 1,
        allocation_binding: "nvidia-cuda-primary-v1".to_owned(),
    }
}

fn capacity_configuration_json(seeds: &Value) -> Value {
    json!({
        "pollIntervalMilliseconds": 1000,
        "environmentHandoff": {
            "baseUri": "https://environment-service:9446/",
            "caFile": "/etc/labweaver/secrets/mtls-ca.pem",
            "timeoutMilliseconds": 5000,
            "systemActorId": "00000000-0000-7000-8000-000000000001"
        },
        "gpuCatalogSeed": seeds
    })
}

fn reviewed_seed_json() -> Value {
    json!({
        "class": "nvidia-cuda",
        "mode": "exclusive",
        "providerBinding": "gpu-primary-v1",
        "capacityUnits": 1,
        "allocationBinding": "nvidia-cuda-primary-v1"
    })
}

#[tokio::test]
async fn gpu_catalog_seed_provisions_reviewed_class_once() -> Result<(), Box<dyn std::error::Error>>
{
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let seed = review_seed("nvidia-cuda");

    let created = store.seed_gpu_catalog(std::slice::from_ref(&seed)).await?;
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].class, seed.class);
    assert_eq!(created[0].mode, seed.mode);
    assert_eq!(created[0].provider_binding, seed.provider_binding);
    assert_eq!(created[0].capacity_units, seed.capacity_units);
    assert_eq!(created[0].allocation_binding, seed.allocation_binding);
    assert_eq!(created[0].revision, Revision::new(1)?);
    assert!(created[0].active);

    let catalog = store
        .list_gpu_catalog(&contracts::http::ResourceListQuery::default())
        .await?
        .items;
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id, created[0].id);
    Ok(())
}

#[tokio::test]
async fn gpu_catalog_seed_is_idempotent_and_never_bumps_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let seed = review_seed("nvidia-cuda");

    let first = store.seed_gpu_catalog(std::slice::from_ref(&seed)).await?;
    let second = store.seed_gpu_catalog(std::slice::from_ref(&seed)).await?;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].id, first[0].id);
    assert_eq!(second[0].revision, first[0].revision);
    assert_eq!(second[0].revision, Revision::new(1)?);

    let catalog = store
        .list_gpu_catalog(&contracts::http::ResourceListQuery::default())
        .await?
        .items;
    assert_eq!(catalog.len(), 1);
    Ok(())
}

#[tokio::test]
async fn gpu_catalog_seed_conflict_fails_and_leaves_existing_row_untouched()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let seed = review_seed("nvidia-cuda");
    store.seed_gpu_catalog(std::slice::from_ref(&seed)).await?;

    let provider_conflict = GpuCatalogSeed {
        provider_binding: "gpu-secondary-v1".to_owned(),
        ..seed.clone()
    };
    assert!(matches!(
        store
            .seed_gpu_catalog(std::slice::from_ref(&provider_conflict))
            .await,
        Err(resource_service::store::ResourceStoreError::GpuCatalogSeedConflict)
    ));
    let capacity_conflict = GpuCatalogSeed {
        capacity_units: 8,
        ..seed.clone()
    };
    assert!(matches!(
        store
            .seed_gpu_catalog(std::slice::from_ref(&capacity_conflict))
            .await,
        Err(resource_service::store::ResourceStoreError::GpuCatalogSeedConflict)
    ));

    let catalog = store
        .list_gpu_catalog(&contracts::http::ResourceListQuery::default())
        .await?
        .items;
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].provider_binding, seed.provider_binding);
    assert_eq!(catalog[0].capacity_units, seed.capacity_units);
    assert_eq!(catalog[0].revision, Revision::new(1)?);
    Ok(())
}

#[tokio::test]
async fn gpu_catalog_seed_does_not_reactivate_disabled_class()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let disabled = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "nvidia-cuda".to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "gpu-primary-v1".to_owned(),
        capacity_units: 1,
        allocation_binding: "nvidia-cuda-primary-v1".to_owned(),
        revision: Revision::new(1)?,
        active: false,
    };
    store
        .create_gpu_catalog_entry("gpu-catalog-seed-disabled", &disabled)
        .await?;
    let seed = GpuCatalogSeed {
        class: disabled.class.clone(),
        mode: disabled.mode,
        provider_binding: disabled.provider_binding.clone(),
        capacity_units: disabled.capacity_units,
        allocation_binding: disabled.allocation_binding.clone(),
    };

    let seeded = store.seed_gpu_catalog(std::slice::from_ref(&seed)).await?;
    assert_eq!(seeded.len(), 1);
    assert_eq!(seeded[0].id, disabled.id);
    assert!(!seeded[0].active);
    assert_eq!(seeded[0].revision, Revision::new(1)?);

    let catalog = store
        .list_gpu_catalog(&contracts::http::ResourceListQuery::default())
        .await?
        .items;
    assert_eq!(catalog.len(), 1);
    assert!(!catalog[0].active);
    Ok(())
}

#[test]
fn gpu_catalog_seed_rejects_duplicate_class_at_configuration_parse() {
    let entry = reviewed_seed_json();
    let single = capacity_configuration_json(&json!([entry.clone()]));
    assert!(ResourceCapacityConfiguration::parse(single.to_string().as_bytes()).is_ok());

    let duplicate = capacity_configuration_json(&json!([entry.clone(), entry]));
    assert!(matches!(
        ResourceCapacityConfiguration::parse(duplicate.to_string().as_bytes()),
        Err(CapacityProviderError::Configuration)
    ));
}

#[test]
fn gpu_catalog_seed_rejects_invalid_seed_at_configuration_parse() {
    let mut zero_units = reviewed_seed_json();
    zero_units["capacityUnits"] = json!(0);
    assert!(matches!(
        ResourceCapacityConfiguration::parse(
            capacity_configuration_json(&json!([zero_units]))
                .to_string()
                .as_bytes()
        ),
        Err(CapacityProviderError::Configuration)
    ));

    let mut over_long_binding = reviewed_seed_json();
    over_long_binding["providerBinding"] = json!("p".repeat(121));
    assert!(matches!(
        ResourceCapacityConfiguration::parse(
            capacity_configuration_json(&json!([over_long_binding]))
                .to_string()
                .as_bytes()
        ),
        Err(CapacityProviderError::Configuration)
    ));
}

#[test]
fn gpu_catalog_seed_parses_the_shipped_capacity_example() {
    let configuration = ResourceCapacityConfiguration::parse(
        include_str!("../../../deploy/config/resource-capacity.json.example").as_bytes(),
    )
    .expect("the shipped capacity example must parse");
    assert!(!configuration.gpu_catalog_seed.is_empty());
    for seed in &configuration.gpu_catalog_seed {
        seed.validate()
            .expect("every shipped seed must materialize a valid catalog entry");
    }
}

#[tokio::test]
async fn gpu_time_slice_approval_rejects_count_above_one_with_stable_catalog_error()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let project_id = ProjectId::new();
    let course_id = Some(CourseId::new());
    let provider_binding = "kubernetes-standard".to_owned();
    let resources = WorkloadResources {
        cpu_millicores: 1,
        memory_bytes: 1,
        storage_bytes: 1,
        gpu: Some(GpuRequest {
            class: "a100-shared".to_owned(),
            count: 2,
        }),
    };
    let catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-shared".to_owned(),
        mode: GpuAllocationMode::ContainerTimeSlice,
        provider_binding: provider_binding.clone(),
        capacity_units: 8,
        allocation_binding: "nvidia.com/gpu".to_owned(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-time-slice-catalog", &catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            catalog.id,
            catalog.capacity_units,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;

    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: "time-slice-count".to_owned(),
        requester_id: ActorId::new(),
        course_id,
        project_id,
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: resources.clone(),
        requested_duration_seconds: 60,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    store
        .create("gpu-time-slice-request", &request, "gpu-time-slice-create")
        .await?;
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: request.revision,
        approver_id: ActorId::new(),
        provider_binding,
        approved_resources: resources.clone(),
        approved_duration_seconds: 60,
        reason: "time slice count regression".to_owned(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: request.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1)?,
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    let result = store
        .approve(
            "gpu-time-slice-approve",
            request.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "gpu-time-slice-approve-trace",
        )
        .await;
    assert!(
        matches!(
            &result,
            Err(resource_service::store::ResourceStoreError::GpuCatalogInvalid)
        ),
        "unexpected result: {result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn gpu_reservation_counts_across_catalog_revisions_for_one_physical_pool()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let project_id = ProjectId::new();
    let provider_binding = "kubernetes-standard".to_owned();
    let allocation_binding = "nvidia.com/gpu".to_owned();
    let first_catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-exclusive".to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: provider_binding.clone(),
        capacity_units: 1,
        allocation_binding: allocation_binding.clone(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-revision-catalog-1", &first_catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            first_catalog.id,
            1,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;

    let (first_request, first_approval, first_allocation) = gpu_bundle(
        now,
        project_id,
        "gpu-revision-request-1",
        "a100-exclusive",
        1,
    );
    store
        .create(
            "gpu-revision-create-1",
            &first_request,
            "gpu-revision-trace-1",
        )
        .await?;
    store
        .approve(
            "gpu-revision-approve-1",
            first_request.id,
            &first_approval,
            &first_allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "gpu-revision-approve-trace-1",
        )
        .await?;

    let remapped_catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: first_catalog.class.clone(),
        mode: first_catalog.mode,
        provider_binding: "kubernetes-other".to_owned(),
        capacity_units: 1,
        allocation_binding: first_catalog.allocation_binding.clone(),
        revision: Revision::new(2)?,
        active: true,
    };
    let remapped = store
        .create_gpu_catalog_entry("gpu-revision-catalog-remapped", &remapped_catalog)
        .await;
    assert!(matches!(
        remapped,
        Err(resource_service::store::ResourceStoreError::GpuCatalogMappingConflict)
    ));

    let second_catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: first_catalog.class.clone(),
        mode: first_catalog.mode,
        provider_binding,
        capacity_units: 1,
        allocation_binding,
        revision: Revision::new(2)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-revision-catalog-2", &second_catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            second_catalog.id,
            1,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;

    let (second_request, second_approval, second_allocation) = gpu_bundle(
        now,
        project_id,
        "gpu-revision-request-2",
        "a100-exclusive",
        1,
    );
    store
        .create(
            "gpu-revision-create-2",
            &second_request,
            "gpu-revision-trace-2",
        )
        .await?;
    let result = store
        .approve(
            "gpu-revision-approve-2",
            second_request.id,
            &second_approval,
            &second_allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "gpu-revision-approve-trace-2",
        )
        .await;
    assert!(matches!(
        result,
        Err(resource_service::store::ResourceStoreError::GpuCapacityExhausted)
    ));
    Ok(())
}

#[tokio::test]
async fn environment_gpu_reservation_is_idempotent_exhausts_and_releases()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let provider_binding = "kubernetes-standard".to_owned();
    let allocation_binding = "nvidia.com/gpu".to_owned();
    let catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-exclusive".to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: provider_binding.clone(),
        capacity_units: 1,
        allocation_binding,
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("environment-gpu-catalog", &catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            catalog.id,
            1,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;

    let project_id = ProjectId::new();
    let owner_actor_id = ActorId::new();
    let first_environment = EnvironmentId::new();
    let operation_id = OperationId::new();
    let resolve = |environment_id: EnvironmentId, class: &str, count: u32| {
        let gpu = GpuRequest {
            class: class.to_owned(),
            count,
        };
        ResolveEnvironmentResourceReservationRequest {
            version: 1,
            environment_id,
            project_id,
            course_id: None,
            owner_actor_id,
            provider_binding: provider_binding.clone(),
            approved_resources: WorkloadResources {
                cpu_millicores: 1,
                memory_bytes: 1,
                storage_bytes: 1,
                gpu: Some(gpu.clone()),
            },
            gpu: Some(gpu),
            operation_id,
            environment_generation: 1,
            trace_id: format!("environment-gpu-{environment_id}"),
        }
    };

    let first = store
        .resolve_environment_resource_reservation(&resolve(first_environment, "a100-exclusive", 1))
        .await?;
    assert_eq!(
        first.allocation.as_ref().map(|value| value.class.as_str()),
        Some("a100-exclusive")
    );
    assert_eq!(first.allocation.as_ref().map(|value| value.count), Some(1));

    // The same Environment identity replays the durable reservation instead of double counting.
    let replayed = store
        .resolve_environment_resource_reservation(&resolve(first_environment, "a100-exclusive", 1))
        .await?;
    assert_eq!(replayed.allocation, first.allocation);
    assert_eq!(
        replayed.reservation_generation,
        first.reservation_generation
    );
    assert!(!replayed.applied);

    // Rotate the live catalog row after admission.  Settlement must use the immutable
    // allocation captured in the Environment reservation, including its original class/mode.
    sqlx::query(
        "UPDATE resource.gpu_catalog_entries SET class=$2, mode='vm_vgpu', \
         contract=contract || jsonb_build_object('class',$2,'mode','vm_vgpu') \
         WHERE entry_id=$1",
    )
    .bind(catalog.id.as_uuid())
    .bind("catalog-rotated")
    .execute(&pool)
    .await?;
    let base_rate = |unit| CreateResourceRateRequest {
        builder_binding: None,
        model_binding: None,
        max_preauthorization: None,
        unit,
        unit_quantity: 1,
        gpu_class: None,
        gpu_mode: None,
        unit_price: Money {
            currency: "CREDITS".to_owned(),
            amount: FixedDecimal::parse("1.000000").expect("fixed GPU test rate"),
        },
        effective_from: now,
        effective_until: None,
    };
    store
        .create_rate(
            "environment-gpu-rate-cpu",
            &base_rate(ResourceBillingUnit::CpuMillicoreSecond),
        )
        .await?;
    store
        .create_rate(
            "environment-gpu-rate-memory",
            &base_rate(ResourceBillingUnit::MemoryByteSecond),
        )
        .await?;
    let gpu_rate = store
        .create_rate(
            "environment-gpu-rate-gpu",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::GpuUnitSecond,
                unit_quantity: 1,
                gpu_class: Some(catalog.class.clone()),
                gpu_mode: Some(catalog.mode),
                unit_price: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("1.000000")?,
                },
                effective_from: now,
                effective_until: None,
            },
        )
        .await?;
    let storage_rate = store
        .create_rate(
            "environment-gpu-rate-storage",
            &base_rate(ResourceBillingUnit::StorageByteSecond),
        )
        .await?;
    let environment_identity = ServiceIdentity {
        issuer: "https://keycloak.example.test/realms/workloads".to_owned(),
        subject: "service-account-environment".to_owned(),
        client_id: "environment-service".to_owned(),
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        permissions: BTreeSet::new(),
    };
    let task_clients = BTreeSet::new();
    let usage_start = UtcTimestamp::from_utc(now.get() + time::Duration::seconds(1))?;
    let usage_end = UtcTimestamp::from_utc(usage_start.get() + time::Duration::seconds(1))?;
    let gpu_usage = store
        .record_usage_internal(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ExperimentEnvironment {
                    environment_id: first_environment,
                },
                source_event_id: EventId::new(),
                measured_from: usage_start,
                measured_until: usage_end,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 1,
                        memory_byte_seconds: 1,
                        storage_byte_seconds: 0,
                        gpu_unit_seconds: 1,
                    },
                },
            },
            usage_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    let gpu_charge = store
        .settle_usage(gpu_usage.id)
        .await?
        .ok_or("GPU Experiment usage was not priced")?;
    let gpu_charge_replay = store
        .settle_usage(gpu_usage.id)
        .await?
        .ok_or("GPU Experiment charge replay was not returned")?;
    assert_eq!(gpu_charge, gpu_charge_replay);
    assert_eq!(gpu_charge.total.amount.as_str(), "3.000000");
    let gpu_line = gpu_charge
        .lines
        .iter()
        .find(|line| line.unit == ResourceBillingUnit::GpuUnitSecond)
        .ok_or("GPU charge line missing")?;
    assert_eq!(gpu_line.rate_id, gpu_rate.id);
    assert_eq!(gpu_line.quantity, 1);
    let gpu_charge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges \
         WHERE usage_record_id=$1 AND adjustment_of IS NULL",
    )
    .bind(gpu_usage.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(gpu_charge_count, 1);

    // Restore the catalog fixture before exercising the capacity assertions below.  The
    // usage settlement above must prove the immutable allocation binding, while the
    // admission checks intentionally exercise the original catalog contract.
    sqlx::query(
        "UPDATE resource.gpu_catalog_entries SET class=$2, mode=$3, contract=$4 \
         WHERE entry_id=$1",
    )
    .bind(catalog.id.as_uuid())
    .bind(&catalog.class)
    .bind("exclusive")
    .bind(serde_json::to_value(&catalog)?)
    .execute(&pool)
    .await?;

    // A different class or count for the same identity is a conflict, not a silent re-allocation.
    let mismatched = store
        .resolve_environment_resource_reservation(&resolve(first_environment, "a100-exclusive", 2))
        .await;
    assert!(matches!(
        mismatched,
        Err(resource_service::store::ResourceStoreError::EnvironmentResourceReservationConflict)
    ));

    // An unknown class fails closed before any capacity is reserved.
    let unknown = store
        .resolve_environment_resource_reservation(&resolve(
            EnvironmentId::new(),
            "unknown-class",
            1,
        ))
        .await;
    assert!(matches!(
        unknown,
        Err(resource_service::store::ResourceStoreError::GpuCatalogMissing)
    ));

    // Stop the first provider before releasing capacity.  The original allocation remains fixed
    // on the suspended row for usage accounting and a later fenced resume.
    let first_allocation = first.allocation.clone();
    let suspend_request = SuspendEnvironmentResourceReservationRequest {
        version: 1,
        environment_id: first_environment,
        project_id,
        owner_actor_id,
        operation_id: OperationId::new(),
        environment_generation: 2,
        trace_id: "environment-gpu-suspend-first".to_owned(),
    };
    let suspended = store
        .suspend_environment_resource_reservation(&suspend_request)
        .await?;
    assert_eq!(
        suspended.state,
        EnvironmentResourceReservationState::Suspended
    );
    assert!(suspended.applied);

    // A stopped Experiment releases active GPU capacity but retains its immutable allocation and
    // storage authorization, so storage remains billable while the provider is stopped.
    let suspended_usage_start = store.current_time().await?;
    let suspended_usage_end =
        UtcTimestamp::from_utc(suspended_usage_start.get() + time::Duration::seconds(1))?;
    let storage_usage = store
        .record_usage_internal(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Storage,
                target: contracts::resource::ResourceUsageTarget::ExperimentEnvironment {
                    environment_id: first_environment,
                },
                source_event_id: EventId::new(),
                measured_from: suspended_usage_start,
                measured_until: suspended_usage_end,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 0,
                        memory_byte_seconds: 0,
                        storage_byte_seconds: 1,
                        gpu_unit_seconds: 0,
                    },
                },
            },
            suspended_usage_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    let storage_charge = store
        .settle_usage(storage_usage.id)
        .await?
        .ok_or("suspended Experiment storage usage was not priced")?;
    assert_eq!(storage_charge.total.amount.as_str(), "1.000000");
    assert_eq!(storage_charge.lines[0].rate_id, storage_rate.id);

    // A second Environment may use the released GPU while the first remains resumable.
    let second_environment = EnvironmentId::new();
    let second = store
        .resolve_environment_resource_reservation(&resolve(second_environment, "a100-exclusive", 1))
        .await?;
    assert_eq!(second.allocation.as_ref().map(|value| value.count), Some(1));

    // Resume must use the fixed original allocation and deny while the other Environment owns
    // the only observed unit.
    let activate_request = ActivateEnvironmentResourceReservationRequest {
        version: 1,
        environment_id: first_environment,
        project_id,
        course_id: None,
        owner_actor_id,
        provider_binding: provider_binding.clone(),
        approved_resources: WorkloadResources {
            cpu_millicores: 1,
            memory_bytes: 1,
            storage_bytes: 1,
            gpu: Some(GpuRequest {
                class: "a100-exclusive".to_owned(),
                count: 1,
            }),
        },
        gpu: Some(GpuRequest {
            class: "a100-exclusive".to_owned(),
            count: 1,
        }),
        expected_allocation: first_allocation.clone(),
        operation_id: OperationId::new(),
        environment_generation: 3,
        trace_id: "environment-gpu-activate-first".to_owned(),
    };
    let denied = store
        .activate_environment_resource_reservation(&activate_request)
        .await;
    assert!(matches!(
        denied,
        Err(resource_service::store::ResourceStoreError::GpuCapacityExhausted)
    ));

    let release = |environment_id: EnvironmentId, generation: u64| {
        ReleaseEnvironmentResourceReservationRequest {
            version: 1,
            environment_id,
            project_id,
            owner_actor_id,
            operation_id: OperationId::new(),
            environment_generation: generation,
            trace_id: format!("environment-gpu-release-{environment_id}"),
        }
    };
    assert!(
        store
            .release_environment_resource_reservation(&release(second_environment, 2))
            .await?
    );
    // Once the other Environment releases capacity, the same fenced resume succeeds.
    let resumed = store
        .activate_environment_resource_reservation(&activate_request)
        .await?;
    assert_eq!(resumed.state, EnvironmentResourceReservationState::Reserved);
    assert!(resumed.applied);

    // A later resolve replay returns the persisted reservation generation rather than an
    // endpoint-local default after the fenced resume.
    let mut resolve_after_resume = resolve(first_environment, "a100-exclusive", 1);
    resolve_after_resume.environment_generation = activate_request.environment_generation;
    let resumed_resolution = store
        .resolve_environment_resource_reservation(&resolve_after_resume)
        .await?;
    assert_eq!(
        resumed_resolution.reservation_generation,
        resumed.reservation_generation
    );
    assert_eq!(
        resumed_resolution.environment_generation,
        activate_request.environment_generation
    );

    // A delayed stop from the previous generation cannot suspend the resumed reservation.
    let stale_stop = store
        .suspend_environment_resource_reservation(&suspend_request)
        .await?;
    assert_eq!(
        stale_stop.state,
        EnvironmentResourceReservationState::Reserved
    );
    assert!(!stale_stop.applied);

    assert!(
        store
            .release_environment_resource_reservation(&release(first_environment, 4))
            .await?
    );
    // Release is idempotent.
    assert!(
        !store
            .release_environment_resource_reservation(&release(first_environment, 4))
            .await?
    );
    let resurrected = store
        .activate_environment_resource_reservation(&activate_request)
        .await;
    assert!(matches!(
        resurrected,
        Err(resource_service::store::ResourceStoreError::EnvironmentResourceReservationConflict)
    ));

    // Releasing the first Environment makes the unit available to a new Environment, while a
    // terminal Released identity can never be resurrected.
    let admitted = store
        .resolve_environment_resource_reservation(&resolve(
            EnvironmentId::new(),
            "a100-exclusive",
            1,
        ))
        .await?;
    assert_eq!(
        admitted.allocation.as_ref().map(|value| value.count),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn resource_migration_backfills_cpu_only_experiment_and_canonicalizes_usage()
-> Result<(), Box<dyn std::error::Error>> {
    let container = Postgres::default().with_tag("17.5-alpine").start().await?;
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .connect(&format!(
            "postgres://postgres:postgres@127.0.0.1:{}/postgres",
            container.get_host_port_ipv4(5432).await?
        ))
        .await?;
    let environment_id = EnvironmentId::new();
    let project_id = ProjectId::new();
    let course_id = CourseId::new();
    let owner_actor_id = ActorId::new();
    let release_id = ReleaseId::new();
    let provider_binding = "kubernetes-standard";
    let approved_resources = WorkloadResources {
        cpu_millicores: 250,
        memory_bytes: 1024 * 1024 * 1024,
        storage_bytes: 8 * 1024 * 1024 * 1024,
        gpu: None,
    };
    let accepted_at = "2026-07-14T00:00:00.000Z";
    let environment_contract = serde_json::json!({
        "environmentId": environment_id,
        "displayLabel": "legacy CPU-only experiment",
        "projectId": project_id,
        "courseId": course_id,
        "ownerId": owner_actor_id,
        "class": "experiment",
        "runtimeKind": "container",
        "releaseId": release_id,
        "releaseVersion": 1,
        "leaseId": null,
        "capacityBinding": null,
        "resourceReservationReleased": false,
        "providerBinding": provider_binding,
        "desiredState": "running",
        "observedState": "ready",
        "revision": 2,
        "generation": 1,
        "observedGeneration": 1,
        "operation": {
            "id": contracts::OperationId::new(),
            "kind": "create",
            "state": "succeeded",
            "acceptedRevision": 2,
            "attempt": 1,
            "providerStep": 4,
            "maxAttempts": 3,
            "nextAttemptAt": accepted_at,
            "actorId": owner_actor_id,
            "traceId": "legacy-cpu-only-experiment",
            "acceptedAt": accepted_at,
            "deadlineAt": "2026-07-14T00:10:00.000Z",
            "cleanupStartedAt": null,
            "diagnosticCode": null,
            "preserveMutableDisk": false,
            "accessRevocationRevision": null,
            "retryFromPhase": null,
            "resetTarget": null,
            "leaseAuthorization": null
        },
        "eligibilityExpiresAt": "2027-07-15T00:00:00.000Z",
        "endpoints": [],
        "lastDiagnosticCode": null,
        "failedPhase": null,
        "cleanupEvidence": null,
        "gpuAllocation": null
    });
    let environment_schema = format!(
        "CREATE SCHEMA environment; SET search_path TO environment;\n{}\n{}",
        include_str!("../../../migrations/legacy/environment/0001_platform_baseline.sql"),
        include_str!("../../../migrations/legacy/environment/0002_project_ownership.sql")
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(&*environment_schema))
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO environment.release_projections \
         (release_id,project_id,course_id,release_version,provider_binding,projection_sha256,contract,projected_event_id) \
         VALUES ($1,$2,$3,1,$4,$5,$6,$7)",
    )
    .bind(release_id.as_uuid())
    .bind(project_id.as_uuid())
    .bind(course_id.as_uuid())
    .bind(provider_binding)
    .bind("a".repeat(64))
    .bind(serde_json::json!({
        "environmentSpec": {
            "resources": {
                "cpuMillicores": approved_resources.cpu_millicores,
                "memoryBytes": approved_resources.memory_bytes,
                "storageBytes": approved_resources.storage_bytes,
                "gpu": null
            }
        }
    }))
    .bind(EventId::new().as_uuid())
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO environment.environment_instances \
         (environment_id,project_id,course_id,owner_actor_id,release_id,generation,observed_generation,\
          desired_state,observed_state,provider_binding,lease_id,capacity_binding,revision,terminal_diagnostic,\
          failed_phase,eligibility_expires_at,contract) \
         VALUES ($1,$2,$3,$4,$5,1,1,'running','ready',$6,NULL,NULL,2,NULL,NULL,$7,$8)",
    )
    .bind(environment_id.as_uuid())
    .bind(project_id.as_uuid())
    .bind(course_id.as_uuid())
    .bind(owner_actor_id.as_uuid())
    .bind(release_id.as_uuid())
    .bind(provider_binding)
    .bind(time::OffsetDateTime::parse(
        "2027-07-15T00:00:00.000Z",
        &time::format_description::well_known::Rfc3339,
    )?)
    .bind(environment_contract)
    .execute(&pool)
    .await?;

    let resource_schema = format!(
        "CREATE SCHEMA resource; SET search_path TO resource;\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        include_str!("../../../migrations/legacy/resource/0001_platform_baseline.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0002_resource_request_capacity_lease.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0003_resource_contract_snapshots.sql"),
        include_str!("../../../migrations/legacy/resource/0004_resource_claim_quota_resources.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0005_resource_lease_pending_terminal_states.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0006_resource_lease_reconciliation.sql"),
        include_str!("../../../migrations/legacy/resource/0007_resource_outbox_trigger_fix.sql"),
        include_str!("../../../migrations/legacy/resource/0008_v3_project_gpu_billing.sql"),
        include_str!("../../../migrations/legacy/resource/0009_settlement_retry.sql"),
        include_str!("../../../migrations/legacy/resource/0010_task_run_identity.sql"),
        include_str!("../../../migrations/legacy/resource/0011_gpu_catalog_pool_uniqueness.sql"),
        include_str!("../../../migrations/legacy/resource/0012_environment_gpu_reservations.sql")
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(&*resource_schema))
        .execute(&pool)
        .await?;
    let migration = include_str!(
        "../../../migrations/legacy/resource/0013_environment_resource_usage_attribution.sql"
    );
    sqlx::raw_sql(migration).execute(&pool).await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0014_environment_resource_reservation_lifecycle.sql"
    ))
    .execute(&pool)
    .await?;

    let reservation_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.environment_resource_reservations WHERE environment_id=$1",
    )
    .bind(environment_id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(reservation_count, 1);
    let reservation_contract: Value = sqlx::query_scalar(
        "SELECT contract FROM resource.environment_resource_reservations WHERE environment_id=$1",
    )
    .bind(environment_id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        reservation_contract["approvedResources"],
        serde_json::to_value(&approved_resources)?
    );
    assert!(reservation_contract["allocation"].is_null());

    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0016_project_credits.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0018_cost_estimates.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0019_unknown_usage_deadline.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0020_build_metering.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0021_environment_funding.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0022_model_token_rates.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0026_retained_storage_consumer.sql"
    ))
    .execute(&pool)
    .await?;
    let store = PgResourceStore::new(pool.clone());
    let resolve_request = ResolveEnvironmentResourceReservationRequest {
        version: 1,
        environment_id,
        project_id,
        course_id: Some(course_id),
        owner_actor_id,
        provider_binding: provider_binding.to_owned(),
        approved_resources: approved_resources.clone(),
        gpu: None,
        operation_id: OperationId::new(),
        environment_generation: 1,
        trace_id: "legacy-cpu-only-resolve-replay".to_owned(),
    };
    assert_eq!(
        store
            .resolve_environment_resource_reservation(&resolve_request)
            .await?
            .allocation,
        None
    );

    let environment_identity = ServiceIdentity {
        issuer: "https://keycloak.example.test/realms/workloads".to_owned(),
        subject: "service-account-environment".to_owned(),
        client_id: "environment-service".to_owned(),
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        permissions: BTreeSet::new(),
    };
    let task_identity = ServiceIdentity {
        client_id: "evaluation-service".to_owned(),
        ..environment_identity.clone()
    };
    let usage_start = store.current_time().await?;
    let usage_end = UtcTimestamp::from_utc(usage_start.get() + time::Duration::seconds(1))?;
    let compute_quantities = ResourceUsageQuantities {
        quantity_divisor: 1,
        cpu_millicore_seconds: u64::from(approved_resources.cpu_millicores),
        memory_byte_seconds: approved_resources.memory_bytes,
        storage_byte_seconds: 0,
        gpu_unit_seconds: 0,
    };
    let compute_input = RecordResourceUsageRequest {
        kind: ResourceUsageKind::Compute,
        target: contracts::resource::ResourceUsageTarget::ExperimentEnvironment { environment_id },
        source_event_id: contracts::EventId::new(),
        measured_from: usage_start,
        measured_until: usage_end,
        measurement: UsageMeasurement::Known {
            quantities: compute_quantities,
        },
    };
    let rate_input = |unit, unit_quantity, amount| CreateResourceRateRequest {
        builder_binding: None,
        model_binding: None,
        max_preauthorization: None,
        unit,
        unit_quantity,
        gpu_class: None,
        gpu_mode: None,
        unit_price: Money {
            currency: "CREDITS".to_owned(),
            amount: FixedDecimal::parse(amount).expect("fixed test rate"),
        },
        effective_from: usage_start,
        effective_until: None,
    };
    let cpu_rate = store
        .create_rate(
            "legacy-cpu-only-rate-cpu",
            &rate_input(
                ResourceBillingUnit::CpuMillicoreSecond,
                compute_quantities.cpu_millicore_seconds,
                "1.000000",
            ),
        )
        .await?;
    let memory_rate = store
        .create_rate(
            "legacy-cpu-only-rate-memory",
            &rate_input(
                ResourceBillingUnit::MemoryByteSecond,
                compute_quantities.memory_byte_seconds,
                "2.000000",
            ),
        )
        .await?;
    let storage_rate = store
        .create_rate(
            "legacy-cpu-only-rate-storage",
            &rate_input(
                ResourceBillingUnit::StorageByteSecond,
                approved_resources.storage_bytes,
                "3.000000",
            ),
        )
        .await?;
    let task_clients = BTreeSet::from(["evaluation-service".to_owned()]);
    assert!(matches!(
        store
            .record_usage_internal(
                &compute_input,
                usage_end,
                &task_identity,
                "environment-service",
                &task_clients,
            )
            .await,
        Err(ResourceStoreError::ScopeConflict)
    ));
    let mut wrong_quantity = compute_input.clone();
    wrong_quantity.source_event_id = contracts::EventId::new();
    if let UsageMeasurement::Known { quantities } = &mut wrong_quantity.measurement {
        quantities.cpu_millicore_seconds = 1;
    }
    assert!(matches!(
        store
            .record_usage_internal(
                &wrong_quantity,
                usage_end,
                &environment_identity,
                "environment-service",
                &task_clients,
            )
            .await,
        Err(ResourceStoreError::ScopeConflict)
    ));
    let first_usage = store
        .record_usage_internal(
            &compute_input,
            usage_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    let replayed_usage = store
        .record_usage_internal(
            &compute_input,
            usage_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    assert_eq!(replayed_usage.id, first_usage.id);
    let first_charge = store
        .settle_usage(first_usage.id)
        .await?
        .ok_or("CPU-only known usage was not priced")?;
    let first_charge_replay = store
        .settle_usage(first_usage.id)
        .await?
        .ok_or("CPU-only charge replay was not returned")?;
    assert_eq!(first_charge, first_charge_replay);
    assert_eq!(first_charge.total.amount.as_str(), "3.000000");
    assert!(
        first_charge
            .lines
            .iter()
            .any(|line| line.rate_id == cpu_rate.id)
    );
    assert!(
        first_charge
            .lines
            .iter()
            .any(|line| line.rate_id == memory_rate.id)
    );
    let first_charge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges \
         WHERE usage_record_id=$1 AND adjustment_of IS NULL",
    )
    .bind(first_usage.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(first_charge_count, 1);
    let overlap_start =
        UtcTimestamp::from_utc(usage_start.get() + time::Duration::milliseconds(500))?;
    let overlap_end = UtcTimestamp::from_utc(overlap_start.get() + time::Duration::seconds(1))?;
    let overlap_input = RecordResourceUsageRequest {
        source_event_id: contracts::EventId::new(),
        measured_from: overlap_start,
        measured_until: overlap_end,
        ..compute_input.clone()
    };
    assert!(matches!(
        store
            .record_usage_internal(
                &overlap_input,
                overlap_end,
                &environment_identity,
                "environment-service",
                &task_clients,
            )
            .await,
        Err(ResourceStoreError::UsageOverlap)
    ));
    let earlier_start = UtcTimestamp::from_utc(usage_start.get() - time::Duration::seconds(2))?;
    let earlier_end = UtcTimestamp::from_utc(usage_start.get() - time::Duration::seconds(1))?;
    let earlier_input = RecordResourceUsageRequest {
        source_event_id: contracts::EventId::new(),
        measured_from: earlier_start,
        measured_until: earlier_end,
        ..compute_input.clone()
    };
    store
        .record_usage_internal(
            &earlier_input,
            earlier_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    let storage_start = usage_end;
    let storage_end = UtcTimestamp::from_utc(storage_start.get() + time::Duration::seconds(1))?;
    let storage_input = RecordResourceUsageRequest {
        kind: ResourceUsageKind::Storage,
        source_event_id: contracts::EventId::new(),
        measured_from: storage_start,
        measured_until: storage_end,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 0,
                memory_byte_seconds: 0,
                storage_byte_seconds: approved_resources.storage_bytes,
                gpu_unit_seconds: 0,
            },
        },
        ..compute_input.clone()
    };
    let storage_usage = store
        .record_usage_internal(
            &storage_input,
            storage_end,
            &environment_identity,
            "environment-service",
            &task_clients,
        )
        .await?;
    let storage_charge = store
        .settle_usage(storage_usage.id)
        .await?
        .ok_or("CPU-only storage usage was not priced")?;
    assert_eq!(storage_charge.total.amount.as_str(), "3.000000");
    assert_eq!(storage_charge.lines.len(), 1);
    assert_eq!(storage_charge.lines[0].rate_id, storage_rate.id);

    let release_request = ReleaseEnvironmentResourceReservationRequest {
        version: 1,
        environment_id,
        project_id,
        owner_actor_id,
        operation_id: OperationId::new(),
        environment_generation: 2,
        trace_id: "legacy-cpu-only-release".to_owned(),
    };
    assert!(
        store
            .release_environment_resource_reservation(&release_request)
            .await?
    );
    assert!(matches!(
        store
            .resolve_environment_resource_reservation(&resolve_request)
            .await,
        Err(ResourceStoreError::EnvironmentResourceReservationConflict)
    ));
    let reservation_state: String = sqlx::query_scalar(
        "SELECT state FROM resource.environment_resource_reservations WHERE environment_id=$1",
    )
    .bind(environment_id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(reservation_state, "released");
    Ok(())
}

#[tokio::test]
async fn environment_gpu_resolution_fails_closed_without_a_fresh_observation()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let provider_binding = "kubernetes-standard".to_owned();
    let catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-exclusive".to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: provider_binding.clone(),
        capacity_units: 1,
        allocation_binding: "nvidia.com/gpu".to_owned(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("environment-gpu-stale-catalog", &catalog)
        .await?;
    let request = ResolveEnvironmentResourceReservationRequest {
        version: 1,
        environment_id: EnvironmentId::new(),
        project_id: ProjectId::new(),
        course_id: None,
        owner_actor_id: ActorId::new(),
        provider_binding,
        approved_resources: WorkloadResources {
            cpu_millicores: 1,
            memory_bytes: 1,
            storage_bytes: 1,
            gpu: Some(GpuRequest {
                class: "a100-exclusive".to_owned(),
                count: 1,
            }),
        },
        gpu: Some(GpuRequest {
            class: "a100-exclusive".to_owned(),
            count: 1,
        }),
        operation_id: OperationId::new(),
        environment_generation: 1,
        trace_id: "environment-gpu-stale".to_owned(),
    };
    let result = store
        .resolve_environment_resource_reservation(&request)
        .await;
    assert!(matches!(
        result,
        Err(resource_service::store::ResourceStoreError::GpuObservationStale)
    ));
    Ok(())
}

#[tokio::test]
async fn concurrent_gpu_approvals_serialize_on_the_shared_admission_lock()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "a100-exclusive".to_owned(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "kubernetes-standard".to_owned(),
        capacity_units: 1,
        allocation_binding: "nvidia.com/gpu".to_owned(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("gpu-concurrent-catalog", &catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            catalog.id,
            1,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;
    let project_id = ProjectId::new();
    let (first_request, first_approval, first_allocation) = gpu_bundle(
        now,
        project_id,
        "gpu-concurrent-request-1",
        "a100-exclusive",
        1,
    );
    let (second_request, second_approval, second_allocation) = gpu_bundle(
        now,
        project_id,
        "gpu-concurrent-request-2",
        "a100-exclusive",
        1,
    );
    store
        .create(
            "gpu-concurrent-create-1",
            &first_request,
            "gpu-concurrent-trace-1",
        )
        .await?;
    store
        .create(
            "gpu-concurrent-create-2",
            &second_request,
            "gpu-concurrent-trace-2",
        )
        .await?;

    let first_store = store.clone();
    let second_store = store.clone();
    let first = first_store.approve(
        "gpu-concurrent-approve-1",
        first_request.id,
        &first_approval,
        &first_allocation,
        ApprovalPolicy {
            min_duration_seconds: 60,
            max_duration_seconds: 3600,
        },
        "gpu-concurrent-approve-trace-1",
    );
    let second = second_store.approve(
        "gpu-concurrent-approve-2",
        second_request.id,
        &second_approval,
        &second_allocation,
        ApprovalPolicy {
            min_duration_seconds: 60,
            max_duration_seconds: 3600,
        },
        "gpu-concurrent-approve-trace-2",
    );
    let (first, second) = tokio::join!(first, second);
    assert!(first.is_ok() ^ second.is_ok());
    assert!(
        matches!(
            &first,
            Err(resource_service::store::ResourceStoreError::GpuCapacityExhausted)
        ) || matches!(
            &second,
            Err(resource_service::store::ResourceStoreError::GpuCapacityExhausted)
        )
    );
    Ok(())
}

#[tokio::test]
async fn resource_billing_uses_valid_leases_and_is_idempotent_across_rates_unknowns_and_adjustments()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let project_id = ProjectId::new();
    let actor_id = ActorId::new();
    let now = store.current_time().await?;

    let budget = store
        .upsert_budget(
            "billing-budget-1",
            &UpsertResourceBudgetRequest {
                project_id,
                course_id: None,
                limit: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("10.000000")?,
                },
                warning_at: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("5.000000")?,
                },
            },
            now,
        )
        .await?;
    assert_eq!(budget.spent.amount.as_str(), "0.000000");

    let (request, lease) =
        create_active_request(&pool, &store, now, project_id, actor_id, "billing-workload").await?;
    assert_eq!(lease.state, contracts::resource::ResourceLeaseState::Active);

    let boundary = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    let end = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(2))?;
    let first_rate = store
        .create_rate(
            "billing-rate-cpu-1",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::CpuMillicoreSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                unit_price: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("0.100000")?,
                },
                effective_from: now,
                effective_until: None,
            },
        )
        .await?;

    let first_input = RecordResourceUsageRequest {
        kind: ResourceUsageKind::Compute,
        target: contracts::resource::ResourceUsageTarget::ResourceRequest {
            request_id: request.id,
            lease_id: Some(lease.id),
        },
        source_event_id: contracts::EventId::new(),
        measured_from: now,
        measured_until: boundary,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 10,
                memory_byte_seconds: 0,
                storage_byte_seconds: 0,
                gpu_unit_seconds: 0,
            },
        },
    };
    let first_usage = store.record_usage(&first_input, boundary).await?;
    let replayed_usage = store.record_usage(&first_input, boundary).await?;
    assert_eq!(replayed_usage.id, first_usage.id);

    let second_rate = store
        .create_rate(
            "billing-rate-cpu-2",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::CpuMillicoreSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                unit_price: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("0.200000")?,
                },
                effective_from: boundary,
                effective_until: None,
            },
        )
        .await?;

    let second_input = RecordResourceUsageRequest {
        source_event_id: contracts::EventId::new(),
        measured_from: boundary,
        measured_until: end,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 5,
                memory_byte_seconds: 0,
                storage_byte_seconds: 0,
                gpu_unit_seconds: 0,
            },
        },
        ..first_input.clone()
    };
    let second_usage = store.record_usage(&second_input, end).await?;
    let (crossing_request, crossing_lease) = create_active_request(
        &pool,
        &store,
        now,
        project_id,
        actor_id,
        "billing-crossing-workload",
    )
    .await?;
    let crossing_input = RecordResourceUsageRequest {
        target: contracts::resource::ResourceUsageTarget::ResourceRequest {
            request_id: crossing_request.id,
            lease_id: Some(crossing_lease.id),
        },
        source_event_id: contracts::EventId::new(),
        measured_from: now,
        measured_until: end,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 10,
                memory_byte_seconds: 0,
                storage_byte_seconds: 0,
                gpu_unit_seconds: 0,
            },
        },
        ..first_input.clone()
    };
    let crossing_usage = store.record_usage(&crossing_input, end).await?;
    let first_charge = store
        .settle_usage(first_usage.id)
        .await
        .map_err(|error| format!("first settle: {error}"))?
        .ok_or("first known usage was not priced")?;
    let first_charge_replay = store
        .settle_usage(first_usage.id)
        .await
        .map_err(|error| format!("first replay settle: {error}"))?
        .ok_or("first charge replay was not returned")?;
    let second_charge = store
        .settle_usage(second_usage.id)
        .await
        .map_err(|error| format!("second settle: {error}"))?
        .ok_or("successor usage was not priced")?;
    assert_eq!(first_charge, first_charge_replay);
    assert_eq!(first_charge.total.amount.as_str(), "1.000000");
    assert_eq!(second_charge.total.amount.as_str(), "1.000000");
    assert_eq!(first_charge.lines[0].rate_id, first_rate.id);
    assert_eq!(second_charge.lines[0].rate_id, second_rate.id);
    let crossing_charge = store
        .settle_usage(crossing_usage.id)
        .await
        .map_err(|error| format!("crossing settle: {error}"))?
        .ok_or("crossing usage was not priced")?;
    assert_eq!(crossing_charge.lines.len(), 2);
    assert_eq!(crossing_charge.lines[0].rate_id, first_rate.id);
    assert_eq!(crossing_charge.lines[0].quantity, 5);
    assert_eq!(crossing_charge.lines[0].amount.amount.as_str(), "0.500000");
    assert_eq!(crossing_charge.lines[1].rate_id, second_rate.id);
    assert_eq!(crossing_charge.lines[1].quantity, 5);
    assert_eq!(crossing_charge.lines[1].amount.amount.as_str(), "1.000000");
    assert_eq!(crossing_charge.total.amount.as_str(), "1.500000");
    let base_charge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges
         WHERE usage_record_id=$1 AND adjustment_of IS NULL",
    )
    .bind(first_usage.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(base_charge_count, 1);

    let unknown_input = RecordResourceUsageRequest {
        source_event_id: contracts::EventId::new(),
        kind: ResourceUsageKind::Storage,
        measured_from: end,
        measured_until: UtcTimestamp::from_utc(end.get() + time::Duration::minutes(1))?,
        measurement: UsageMeasurement::Unknown {
            reason: "provider did not report retained storage".to_owned(),
        },
        ..first_input.clone()
    };
    let unknown = store
        .record_usage(&unknown_input, unknown_input.measured_until)
        .await?;
    assert_eq!(
        unknown.settlement,
        contracts::resource::UsageSettlementState::Unsettled
    );
    assert!(
        store
            .settle_usage(unknown.id)
            .await
            .map_err(|error| format!("unknown settle: {error}"))?
            .is_none()
    );
    let unknown_charge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges WHERE usage_record_id=$1",
    )
    .bind(unknown.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(unknown_charge_count, 0);

    let unconfigured_input = RecordResourceUsageRequest {
        source_event_id: contracts::EventId::new(),
        kind: ResourceUsageKind::Storage,
        measured_from: unknown_input.measured_until,
        measured_until: UtcTimestamp::from_utc(
            unknown_input.measured_until.get() + time::Duration::minutes(1),
        )?,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 0,
                memory_byte_seconds: 0,
                storage_byte_seconds: 7,
                gpu_unit_seconds: 0,
            },
        },
        ..first_input.clone()
    };
    let unconfigured = store
        .record_usage(&unconfigured_input, unconfigured_input.measured_until)
        .await?;
    assert!(
        store
            .settle_pending_usage_once()
            .await
            .map_err(|error| format!("pending settle: {error}"))?
    );
    let unconfigured_settlement: String = sqlx::query_scalar(
        "SELECT settlement FROM resource.resource_usage_records WHERE usage_record_id=$1",
    )
    .bind(unconfigured.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(unconfigured_settlement, "pending");
    let unconfigured_charge_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges WHERE usage_record_id=$1",
    )
    .bind(unconfigured.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(unconfigured_charge_count, 0);

    let adjustment_amount = Money {
        currency: "CREDITS".to_owned(),
        amount: FixedDecimal::parse("-0.250000")?,
    };
    let adjustment = store
        .create_adjustment(
            "billing-adjustment-1",
            project_id,
            first_charge.id,
            adjustment_amount.clone(),
            "corrected provider overcount".to_owned(),
            actor_id,
            end,
        )
        .await
        .map_err(|error| format!("create adjustment: {error}"))?;
    let adjustment_replay = store
        .create_adjustment(
            "billing-adjustment-1",
            project_id,
            first_charge.id,
            adjustment_amount,
            "corrected provider overcount".to_owned(),
            actor_id,
            end,
        )
        .await
        .map_err(|error| format!("replay adjustment: {error}"))?;
    assert_eq!(adjustment, adjustment_replay);
    assert_eq!(adjustment.total.amount.as_str(), "-0.250000");
    let charges = store
        .list_charges(project_id, &contracts::http::ResourceListQuery::default())
        .await
        .map_err(|error| format!("list charges: {error}"))?;
    assert_eq!(charges.items.len(), 4);
    let budget = store.get_budget(project_id).await?;
    assert_eq!(budget.spent.amount.as_str(), "3.250000");
    let adjustment_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_charges
         WHERE adjustment_of=$1",
    )
    .bind(first_charge.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(adjustment_count, 1);
    Ok(())
}

#[tokio::test]
async fn ending_resource_rates_is_idempotent_and_preserves_settled_charges()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let cutoff = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(5))?;
    let project_id = ProjectId::new();
    let actor_id = ActorId::new();

    store
        .upsert_budget(
            "rate-end-budget",
            &UpsertResourceBudgetRequest {
                project_id,
                course_id: None,
                limit: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("100.000000")?,
                },
                warning_at: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("50.000000")?,
                },
            },
            now,
        )
        .await?;

    let rate_input = |unit, price| CreateResourceRateRequest {
        builder_binding: None,
        model_binding: None,
        max_preauthorization: None,
        unit,
        unit_quantity: 1,
        gpu_class: None,
        gpu_mode: None,
        unit_price: Money {
            currency: "CREDITS".to_owned(),
            amount: FixedDecimal::parse(price).expect("fixed test price"),
        },
        effective_from: now,
        effective_until: None,
    };
    let cpu_rate = store
        .create_rate(
            "rate-end-cpu",
            &rate_input(ResourceBillingUnit::CpuMillicoreSecond, "0.100000"),
        )
        .await?;
    let memory_rate = store
        .create_rate(
            "rate-end-memory",
            &rate_input(ResourceBillingUnit::MemoryByteSecond, "0.010000"),
        )
        .await?;
    let storage_rate = store
        .create_rate(
            "rate-end-storage",
            &rate_input(ResourceBillingUnit::StorageByteSecond, "0.020000"),
        )
        .await?;
    let replay_rate = store
        .create_rate(
            "rate-end-replay",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::GpuUnitSecond,
                unit_quantity: 1,
                gpu_class: Some("replay-gpu".to_owned()),
                gpu_mode: Some(GpuAllocationMode::ContainerTimeSlice),
                unit_price: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("0.030000")?,
                },
                effective_from: now,
                effective_until: None,
            },
        )
        .await?;

    let end = EndResourceRateRequest {
        effective_until: cutoff,
    };
    let ended = store
        .end_rate(cpu_rate.id, "rate-end-cpu-close", &end)
        .await?;
    assert_eq!(ended.id, cpu_rate.id);
    assert_eq!(ended.revision, cpu_rate.revision);
    assert_eq!(ended.effective_until, Some(cutoff));
    assert_eq!(
        store
            .end_rate(cpu_rate.id, "rate-end-cpu-close", &end)
            .await?,
        ended
    );
    assert!(matches!(
        store
            .end_rate(cpu_rate.id, "rate-end-cpu-other", &end)
            .await,
        Err(ResourceStoreError::RateAlreadyEnded)
    ));

    let replay_cutoff = UtcTimestamp::from_utc(now.get() + time::Duration::seconds(2))?;
    let replay_input = EndResourceRateRequest {
        effective_until: replay_cutoff,
    };
    let replayed = store
        .end_rate(replay_rate.id, "rate-end-after-cutoff", &replay_input)
        .await?;
    let mut after_cutoff = false;
    for _ in 0..50 {
        if store.current_time().await? > replay_cutoff {
            after_cutoff = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(after_cutoff, "database clock did not pass the test cutoff");
    assert_eq!(
        store
            .end_rate(replay_rate.id, "rate-end-after-cutoff", &replay_input)
            .await?,
        replayed
    );

    // A key is bound to the path rate ID as well as the body.  Reusing it for
    // another rate is a conflict even when the cutoff is identical.
    store
        .end_rate(storage_rate.id, "rate-end-path", &end)
        .await?;
    assert!(matches!(
        store.end_rate(memory_rate.id, "rate-end-path", &end).await,
        Err(ResourceStoreError::IdempotencyConflict)
    ));

    let (request, lease) = create_active_request(
        &pool,
        &store,
        now,
        project_id,
        actor_id,
        "rate-end-workload",
    )
    .await?;
    let usage_until = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(2))?;
    let usage = store
        .record_usage(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                    request_id: request.id,
                    lease_id: Some(lease.id),
                },
                source_event_id: contracts::EventId::new(),
                measured_from: now,
                measured_until: usage_until,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 0,
                        memory_byte_seconds: 2,
                        storage_byte_seconds: 0,
                        gpu_unit_seconds: 0,
                    },
                },
            },
            usage_until,
        )
        .await?;
    let charge = store
        .settle_usage(usage.id)
        .await?
        .ok_or("known usage did not produce a charge")?;
    assert_eq!(charge.lines[0].rate_id, memory_rate.id);
    assert_eq!(charge.total.amount.as_str(), "0.020000");

    let crossing_cutoff = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    assert!(matches!(
        store
            .end_rate(
                memory_rate.id,
                "rate-end-settled",
                &EndResourceRateRequest {
                    effective_until: crossing_cutoff,
                },
            )
            .await,
        Err(ResourceStoreError::RateSettledConflict)
    ));
    assert_eq!(
        store
            .list_charges(project_id, &contracts::http::ResourceListQuery::default())
            .await?
            .items
            .len(),
        1
    );
    assert!(matches!(
        store
            .end_rate(
                memory_rate.id,
                "rate-end-past",
                &EndResourceRateRequest {
                    effective_until: UtcTimestamp::from_utc(
                        now.get() - time::Duration::seconds(1),
                    )?,
                },
            )
            .await,
        Err(ResourceStoreError::RateEndInvalid)
    ));
    Ok(())
}

#[tokio::test]
async fn concurrent_usage_and_lease_revoke_keep_foreign_key_lock_order()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let now = store.current_time().await?;
    let project_id = ProjectId::new();
    let actor_id = ActorId::new();
    let (request, lease) = create_active_request(
        &pool,
        &store,
        now,
        project_id,
        actor_id,
        "usage-revoke-lock-order",
    )
    .await?;
    let measured_until = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    let usage_input = RecordResourceUsageRequest {
        kind: ResourceUsageKind::Compute,
        target: contracts::resource::ResourceUsageTarget::ResourceRequest {
            request_id: request.id,
            lease_id: Some(lease.id),
        },
        source_event_id: EventId::new(),
        measured_from: now,
        measured_until,
        measurement: UsageMeasurement::Known {
            quantities: ResourceUsageQuantities {
                quantity_divisor: 1,
                cpu_millicore_seconds: 1,
                memory_byte_seconds: 0,
                storage_byte_seconds: 0,
                gpu_unit_seconds: 0,
            },
        },
    };
    let usage_store = store.clone();
    let revoke_store = store.clone();
    let (usage_result, revoked_result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            usage_store.record_usage(&usage_input, measured_until),
            revoke_store.revoke_lease(
                "usage-revoke-lock-order",
                lease.id,
                lease.revision,
                "owner stopped the workload".to_owned(),
                actor_id,
                "usage-revoke-lock-order-trace",
            ),
        )
    })
    .await?;
    let usage = usage_result?;
    let revoked = revoked_result?;
    assert_eq!(usage.target, usage_input.target);
    assert_eq!(revoked.id, lease.id);
    assert_eq!(
        revoked.state,
        contracts::resource::ResourceLeaseState::Expiring
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_rate_end_and_settlement_preserve_the_rate_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let project_id = ProjectId::new();
    let actor_id = ActorId::new();
    let now = store.current_time().await?;

    store
        .upsert_budget(
            "rate-concurrent-budget",
            &UpsertResourceBudgetRequest {
                project_id,
                course_id: None,
                limit: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("100.000000")?,
                },
                warning_at: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("50.000000")?,
                },
            },
            now,
        )
        .await?;
    let rate = store
        .create_rate(
            "rate-concurrent-create",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::MemoryByteSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                unit_price: Money {
                    currency: "CREDITS".to_owned(),
                    amount: FixedDecimal::parse("0.010000")?,
                },
                effective_from: now,
                effective_until: None,
            },
        )
        .await?;
    let (request, lease) = create_active_request(
        &pool,
        &store,
        now,
        project_id,
        actor_id,
        "rate-concurrent-workload",
    )
    .await?;
    let measured_until = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(2))?;
    let usage = store
        .record_usage(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                    request_id: request.id,
                    lease_id: Some(lease.id),
                },
                source_event_id: contracts::EventId::new(),
                measured_from: now,
                measured_until,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 0,
                        memory_byte_seconds: 2,
                        storage_byte_seconds: 0,
                        gpu_unit_seconds: 0,
                    },
                },
            },
            measured_until,
        )
        .await?;
    let cutoff = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    let end_input = EndResourceRateRequest {
        effective_until: cutoff,
    };
    let end_store = store.clone();
    let settle_store = store.clone();
    let (end_result, settle_result) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            end_store.end_rate(rate.id, "rate-concurrent-end", &end_input),
            settle_store.settle_usage(usage.id),
        )
    })
    .await
    .map_err(|_| "concurrent rate end and settlement exceeded 10 seconds")?;

    match (end_result, settle_result) {
        (Ok(ended), Err(ResourceStoreError::RateUnconfigured)) => {
            assert_eq!(ended.effective_until, Some(cutoff));
            let settlement: String = sqlx::query_scalar(
                "SELECT settlement FROM resource.resource_usage_records
                 WHERE usage_record_id=$1",
            )
            .bind(usage.id.as_uuid())
            .fetch_one(&pool)
            .await?;
            assert_eq!(settlement, "pending");
            let charge_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM resource.resource_charges
                 WHERE usage_record_id=$1 AND adjustment_of IS NULL",
            )
            .bind(usage.id.as_uuid())
            .fetch_one(&pool)
            .await?;
            assert_eq!(charge_count, 0);
        }
        (Err(ResourceStoreError::RateSettledConflict), Ok(Some(charge))) => {
            assert_eq!(charge.lines[0].rate_id, rate.id);
            assert_eq!(charge.total.amount.as_str(), "0.020000");
            assert_eq!(
                store
                    .list_charges(project_id, &contracts::http::ResourceListQuery::default())
                    .await?
                    .items
                    .len(),
                1
            );
            let current_rate = store
                .list_rates(&contracts::http::ResourceListQuery::default())
                .await?
                .items
                .into_iter()
                .find(|candidate| candidate.id == rate.id)
                .ok_or("concurrent rate disappeared")?;
            assert_eq!(current_rate.effective_until, None);
        }
        other => return Err(format!("unexpected concurrent rate outcome: {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn settlement_retry_caps_exponent_before_integer_cast_for_large_attempts()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool.clone());
    let project_id = ProjectId::new();
    let actor_id = ActorId::new();
    let now = store.current_time().await?;
    let (request, lease) = create_active_request(
        &pool,
        &store,
        now,
        project_id,
        actor_id,
        "settlement-large-attempts",
    )
    .await?;
    let measured_until = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    let usage = store
        .record_usage(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                    request_id: request.id,
                    lease_id: Some(lease.id),
                },
                source_event_id: contracts::EventId::new(),
                measured_from: now,
                measured_until,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 1,
                        memory_byte_seconds: 0,
                        storage_byte_seconds: 0,
                        gpu_unit_seconds: 0,
                    },
                },
            },
            measured_until,
        )
        .await?;

    for (attempts_before, expected_attempts) in
        [(31_i32, 32_i32), (1024, 1025), (i32::MAX, i32::MAX)]
    {
        sqlx::query(
            "UPDATE resource.resource_usage_records
             SET settlement_attempts=$2,
                 settlement_next_attempt_at=clock_timestamp() - interval '1 second'
             WHERE usage_record_id=$1",
        )
        .bind(usage.id.as_uuid())
        .bind(attempts_before)
        .execute(&pool)
        .await?;

        assert!(store.settle_pending_usage_once().await?);

        let (attempts, next_attempt_at, diagnostic): (i32, time::OffsetDateTime, Option<String>) =
            sqlx::query_as(
                "SELECT settlement_attempts, settlement_next_attempt_at,
                        settlement_diagnostic_code
                 FROM resource.resource_usage_records
                 WHERE usage_record_id=$1",
            )
            .bind(usage.id.as_uuid())
            .fetch_one(&pool)
            .await?;
        let delay = next_attempt_at - store.current_time().await?.get();
        assert_eq!(attempts, expected_attempts);
        assert_eq!(diagnostic.as_deref(), Some("LW_RESOURCE_RATE_UNCONFIGURED"));
        assert!(
            delay >= time::Duration::seconds(59) && delay <= time::Duration::seconds(61),
            "retry delay should remain capped at 60 seconds, got {delay}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn project_request_cursor_pagination_enforces_actor_scope_and_snapshot_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    let (_postgres, pool) = migrated_pool().await?;
    let store = PgResourceStore::new(pool);
    let project_id = ProjectId::new();
    let member = ActorId::new();
    let other_member = ActorId::new();
    let mut member_requests = Vec::new();
    for index in 0..3 {
        let mut request = outbox_request()?;
        request.project_id = project_id;
        request.requester_id = member;
        request.request_key = format!("cursor-member-{index}");
        store
            .create(&request.request_key, &request, "cursor-member-trace")
            .await?;
        member_requests.push(request.id);
    }
    let mut other_request = outbox_request()?;
    other_request.project_id = project_id;
    other_request.requester_id = other_member;
    other_request.request_key = "cursor-other".to_owned();
    store
        .create(
            &other_request.request_key,
            &other_request,
            "cursor-other-trace",
        )
        .await?;

    let query = ResourceRequestListQuery {
        course_id: None,
        state: Some(vec![ResourceRequestState::Reviewing]),
        cursor: None,
        limit: Some(2),
    };
    let member_first = store
        .list_project_requests_page(project_id, Some(member), &query)
        .await
        .map_err(|error| format!("member first: {error}"))?;
    assert_eq!(member_first.items.len(), 2);
    assert!(
        member_first
            .items
            .iter()
            .all(|request| request.requester_id == member)
    );
    assert!(member_first.next_cursor.is_some());
    let wrong_project = store
        .list_project_requests_page(
            ProjectId::new(),
            Some(member),
            &ResourceRequestListQuery {
                cursor: member_first.next_cursor.clone(),
                ..query.clone()
            },
        )
        .await;
    assert!(matches!(
        wrong_project,
        Err(ResourceStoreError::InvalidCursor)
    ));
    let wrong_actor = store
        .list_project_requests_page(
            project_id,
            Some(other_member),
            &ResourceRequestListQuery {
                cursor: member_first.next_cursor.clone(),
                ..query.clone()
            },
        )
        .await;
    assert!(matches!(
        wrong_actor,
        Err(ResourceStoreError::InvalidCursor)
    ));
    let wrong_filter = store
        .list_project_requests_page(
            project_id,
            Some(member),
            &ResourceRequestListQuery {
                state: Some(vec![ResourceRequestState::Active]),
                cursor: member_first.next_cursor.clone(),
                ..query.clone()
            },
        )
        .await;
    assert!(matches!(
        wrong_filter,
        Err(ResourceStoreError::InvalidCursor)
    ));
    let mut tampered_cursor = member_first.next_cursor.clone().ok_or("cursor missing")?;
    let last = tampered_cursor.pop().ok_or("cursor empty")?;
    tampered_cursor.push(if last == 'A' { 'B' } else { 'A' });
    let tampered = store
        .list_project_requests_page(
            project_id,
            Some(member),
            &ResourceRequestListQuery {
                cursor: Some(tampered_cursor),
                ..query.clone()
            },
        )
        .await;
    assert!(matches!(tampered, Err(ResourceStoreError::InvalidCursor)));
    let old_store = store
        .clone()
        .with_cursor_signing_keys(b"old-cursor-key-012345678901234567".to_vec(), None);
    let old_page = old_store
        .list_project_requests_page(project_id, Some(member), &query)
        .await
        .map_err(|error| format!("old page: {error}"))?;
    let rotated_store = store.clone().with_cursor_signing_keys(
        b"new-cursor-key-012345678901234567".to_vec(),
        Some(b"old-cursor-key-012345678901234567".to_vec()),
    );
    assert!(
        rotated_store
            .list_project_requests_page(
                project_id,
                Some(member),
                &ResourceRequestListQuery {
                    cursor: old_page.next_cursor.clone(),
                    ..query.clone()
                },
            )
            .await
            .map_err(|error| format!("rotated page: {error}"))
            .is_ok()
    );
    let removed_previous = store
        .clone()
        .with_cursor_signing_keys(b"new-cursor-key-012345678901234567".to_vec(), None);
    assert!(matches!(
        removed_previous
            .list_project_requests_page(
                project_id,
                Some(member),
                &ResourceRequestListQuery {
                    cursor: old_page.next_cursor,
                    ..query.clone()
                },
            )
            .await,
        Err(ResourceStoreError::InvalidCursor)
    ));

    let non_member = store
        .list_project_requests_page(project_id, Some(ActorId::new()), &query)
        .await
        .map_err(|error| format!("non-member: {error}"))?;
    assert!(non_member.items.is_empty());

    let admin_first = store
        .list_project_requests_page(project_id, None, &query)
        .await
        .map_err(|error| format!("admin first: {error}"))?;
    let admin_second = store
        .list_project_requests_page(
            project_id,
            None,
            &ResourceRequestListQuery {
                cursor: admin_first.next_cursor,
                ..query.clone()
            },
        )
        .await
        .map_err(|error| format!("admin second: {error}"))?;
    assert_eq!(admin_first.items.len() + admin_second.items.len(), 4);

    let mut inserted = outbox_request()?;
    inserted.project_id = project_id;
    inserted.requester_id = member;
    inserted.request_key = "cursor-member-concurrent".to_owned();
    inserted.created_at =
        UtcTimestamp::from_utc(inserted.created_at.get() + time::Duration::hours(1))?;
    inserted.updated_at = inserted.created_at;
    store
        .create(
            &inserted.request_key,
            &inserted,
            "cursor-member-concurrent-trace",
        )
        .await?;

    let member_second = store
        .list_project_requests_page(
            project_id,
            Some(member),
            &ResourceRequestListQuery {
                cursor: member_first.next_cursor,
                ..query.clone()
            },
        )
        .await?;
    assert_eq!(member_second.items.len(), 1);
    assert_eq!(member_second.items[0].requester_id, member);
    assert!(member_requests.contains(&member_second.items[0].id));
    assert!(member_first.items.iter().all(|first| {
        !member_second
            .items
            .iter()
            .any(|second| second.id == first.id)
    }));
    assert!(
        !member_second
            .items
            .iter()
            .any(|request| request.id == inserted.id)
    );
    Ok(())
}

async fn create_allocating_request(
    store: &PgResourceStore,
    now: UtcTimestamp,
    project_id: ProjectId,
    requester_id: ActorId,
    request_key: &str,
) -> Result<(ResourceRequest, LeaseId), Box<dyn std::error::Error>> {
    let resources = WorkloadResources {
        cpu_millicores: 1000,
        memory_bytes: 1024 * 1024 * 1024,
        storage_bytes: 1024 * 1024 * 1024,
        gpu: None,
    };
    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: request_key.to_owned(),
        requester_id,
        course_id: None,
        project_id,
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: resources.clone(),
        requested_duration_seconds: 3600,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    let create_key = format!("billing-request-{request_key}");
    store
        .create(&create_key, &request, "billing-request-trace")
        .await
        .map_err(|error| format!("create: {error}"))?;
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: Revision::new(1)?,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".to_owned(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 3600,
        reason: "billing test approval".to_owned(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::hours(2))?,
        created_at: now,
    };
    let lease_id = LeaseId::new();
    let approve_key = format!("billing-approve-{request_key}");
    let approved = store
        .approve(
            &approve_key,
            request.id,
            &approval,
            &PendingAllocation {
                claim: CapacityClaim {
                    id: CapacityClaimId::new(),
                    request_id: request.id,
                    approval_id: approval.id,
                    provider_binding: approval.provider_binding.clone(),
                    workload_resources: resources.clone(),
                    quota_resources: resources,
                    gpu_allocation: None,
                    state: contracts::resource::CapacityClaimState::Reserved,
                    revision: Revision::new(1)?,
                    updated_at: Some(now),
                },
                lease_id,
            },
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 7200,
            },
            "billing-approve-trace",
        )
        .await
        .map_err(|error| format!("approve: {error}"))?;
    assert_eq!(
        store.load(approved.request_id).await?.state,
        ResourceRequestState::Allocating
    );
    store
        .claim_next_capacity_shell()
        .await?
        .ok_or("reserved billing claim")?;
    Ok((request, lease_id))
}

async fn create_active_request(
    pool: &sqlx::PgPool,
    store: &PgResourceStore,
    now: UtcTimestamp,
    project_id: ProjectId,
    requester_id: ActorId,
    request_key: &str,
) -> Result<(ResourceRequest, contracts::resource::ResourceLease), Box<dyn std::error::Error>> {
    let (request, lease_id) =
        create_allocating_request(store, now, project_id, requester_id, request_key).await?;
    let lease = activate_synthetic_environment(
        pool,
        store,
        lease_id,
        requester_id,
        project_id,
        now,
        3600,
        true,
    )
    .await?;
    Ok((request, lease))
}

// Prices here are explicit isolated fixture data, not an unconfigured free-execution fallback.
// Remove fixture-only coverage after activation so existing missing-rate tests retain that behavior.
#[allow(
    clippy::too_many_arguments,
    reason = "explicit isolated finance fixture inputs"
)]
async fn activate_synthetic_environment(
    pool: &sqlx::PgPool,
    store: &PgResourceStore,
    lease_id: LeaseId,
    actor: ActorId,
    project: ProjectId,
    usage_boundary: UtcTimestamp,
    seconds: i64,
    end_fixture_rates: bool,
) -> Result<contracts::resource::ResourceLease, Box<dyn std::error::Error>> {
    let store = store
        .clone()
        .with_environment_credit_owner(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let from = store.current_time().await?;
    let until = UtcTimestamp::from_utc(from.get() + time::Duration::seconds(seconds))?;
    let rates = store
        .list_rates(&contracts::http::ResourceListQuery::default())
        .await?
        .items;
    let mut synthetic_rates = Vec::new();
    for (unit, gpu_class, gpu_mode) in [
        (ResourceBillingUnit::CpuMillicoreSecond, None, None),
        (ResourceBillingUnit::MemoryByteSecond, None, None),
        (ResourceBillingUnit::StorageByteSecond, None, None),
        (
            ResourceBillingUnit::GpuUnitSecond,
            Some("handoff-gpu".to_owned()),
            Some(GpuAllocationMode::Exclusive),
        ),
    ] {
        let dimension = rates
            .iter()
            .filter(|r| r.unit == unit && r.gpu_class == gpu_class && r.gpu_mode == gpu_mode)
            .collect::<Vec<_>>();
        if dimension
            .iter()
            .any(|r| r.effective_until.is_none_or(|end| end >= until))
        {
            continue;
        }
        let effective_from = dimension
            .iter()
            .filter_map(|r| r.effective_until)
            .max()
            .unwrap_or(UtcTimestamp::from_utc(
                usage_boundary.get() - time::Duration::days(1),
            )?);
        synthetic_rates.push(
            store
                .create_rate(
                    &Uuid::now_v7().to_string(),
                    &CreateResourceRateRequest {
                        unit,
                        unit_quantity: 1,
                        gpu_class,
                        gpu_mode,
                        builder_binding: None,
                        model_binding: None,
                        max_preauthorization: None,
                        unit_price: Money {
                            currency: "CREDITS".into(),
                            amount: FixedDecimal::zero(),
                        },
                        effective_from,
                        effective_until: None,
                    },
                )
                .await?,
        );
    }
    // Existing nonzero prices also require real synthetic funds; never relax the production guard.
    let original = store.load_lease(lease_id).await?;
    let request = store.load(original.request_id).await?;
    let quote = store
        .estimate_cost(
            project,
            &contracts::resource::costing::ResourceCostEstimateRequest {
                resources: request.requested_resources,
                compute_from: from,
                compute_until: until,
                storage_from: from,
                storage_until: until,
            },
        )
        .await?;
    let credits = resource_service::credits::PgCreditStore::new(pool.clone());
    if quote.total.amount.scaled() > credits.account(project).await?.available.scaled() {
        credits
            .admin(
                &Uuid::now_v7().to_string(),
                actor,
                &[PlatformRole::PlatformAdmin],
                &contracts::resource::credits::CreditAdminOperation::Grant {
                    project_id: project,
                    amount: quote.total.amount,
                    reason: "isolated legacy fixture priced allowance".into(),
                },
            )
            .await?;
    }
    let lease = store
        .activate_lease(
            lease_id,
            Revision::new(1)?,
            from,
            until,
            actor,
            "synthetic-financed-activation",
        )
        .await?;
    for rate in synthetic_rates.into_iter().filter(|_| end_fixture_rates) {
        let ended_from = if rate.effective_from < usage_boundary {
            UtcTimestamp::from_utc(usage_boundary.get() - time::Duration::milliseconds(1))?
        } else {
            let current = store.current_time().await?;
            if rate.effective_from > current {
                continue;
            }
            current
        };
        let ended_until = if ended_from < usage_boundary {
            usage_boundary
        } else {
            UtcTimestamp::from_utc(ended_from.get() + time::Duration::milliseconds(1))?
        };
        store
            .create_rate(
                &Uuid::now_v7().to_string(),
                &CreateResourceRateRequest {
                    unit: rate.unit,
                    unit_quantity: rate.unit_quantity,
                    gpu_class: rate.gpu_class,
                    gpu_mode: rate.gpu_mode,
                    builder_binding: rate.builder_binding,
                    model_binding: rate.model_binding,
                    max_preauthorization: rate.max_preauthorization,
                    unit_price: rate.unit_price,
                    effective_from: ended_from,
                    effective_until: Some(ended_until),
                },
            )
            .await?;
    }
    Ok(lease)
}

// A real GPU reservation makes cleanup/admission assertions exercise the pool authority.
async fn work_handoff_fixture(
    pool: &sqlx::PgPool,
) -> Result<
    (
        PgResourceStore,
        ResourceRequest,
        CapacityClaim,
        contracts::resource::ResourceLease,
        ActorId,
    ),
    Box<dyn std::error::Error>,
> {
    work_handoff_fixture_with_storage(pool, 1).await
}

async fn work_handoff_fixture_with_storage(
    pool: &sqlx::PgPool,
    storage_bytes: u64,
) -> Result<
    (
        PgResourceStore,
        ResourceRequest,
        CapacityClaim,
        contracts::resource::ResourceLease,
        ActorId,
    ),
    Box<dyn std::error::Error>,
> {
    let store = PgResourceStore::new(pool.clone())
        .with_environment_credit_owner(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let now = store.current_time().await?;
    let catalog = GpuCatalogEntry {
        id: GpuCatalogEntryId::new(),
        class: "handoff-gpu".into(),
        mode: GpuAllocationMode::Exclusive,
        provider_binding: "kubernetes-standard".into(),
        capacity_units: 1,
        allocation_binding: "nvidia.com/gpu".into(),
        revision: Revision::new(1)?,
        active: true,
    };
    store
        .create_gpu_catalog_entry("handoff-catalog", &catalog)
        .await?;
    store
        .record_gpu_capacity_observation(
            catalog.id,
            1,
            "test-observer",
            now,
            UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))?,
        )
        .await?;
    let (mut request, mut approval, mut allocation) =
        gpu_bundle(now, ProjectId::new(), "handoff-work", "handoff-gpu", 1);
    request.requested_resources.storage_bytes = storage_bytes;
    approval.approved_resources.storage_bytes = storage_bytes;
    allocation.claim.workload_resources.storage_bytes = storage_bytes;
    allocation.claim.quota_resources.storage_bytes = storage_bytes;
    store
        .create("handoff-create", &request, "trace-create")
        .await?;
    store
        .approve(
            "handoff-approve",
            request.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-approve",
        )
        .await?;
    let claim = store
        .claim_next_capacity_shell()
        .await?
        .expect("reserved claim")
        .claim;
    let claim = store
        .mark_capacity_shell_ready(
            claim.id,
            claim.revision,
            "lw-work-handoff-test",
            "namespace-uid",
            "quota-uid",
        )
        .await?;
    let lease = activate_synthetic_environment(
        pool,
        &store,
        allocation.lease_id,
        approval.approver_id,
        request.project_id,
        now,
        60,
        false,
    )
    .await?;
    Ok((
        store.clone(),
        store.load(request.id).await?,
        claim,
        lease,
        approval.approver_id,
    ))
}

#[tokio::test]
async fn work_handoff_publishes_only_the_third_failure_as_one_consistent_request_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, request, mut claim, lease, actor) = work_handoff_fixture(&pool).await?;
    for attempt in 1..=3 {
        claim = store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-handoff-failure",
            )
            .await?;
        let current = store.load(request.id).await?;
        if attempt < 3 {
            assert_eq!(current, request);
        } else {
            assert_eq!(
                claim.state,
                contracts::resource::CapacityClaimState::Blocked
            );
            assert_eq!(current.state, ResourceRequestState::Active);
            assert_eq!(current.revision.get(), request.revision.get() + 1);
            assert_eq!(
                current.diagnostic_code.as_deref(),
                Some("LW_RESOURCE_WORK_ALLOCATION_BLOCKED")
            );
            assert_eq!(
                store
                    .list_project_requests_page(
                        request.project_id,
                        Some(request.requester_id),
                        &ResourceRequestListQuery {
                            course_id: request.course_id,
                            ..Default::default()
                        }
                    )
                    .await?
                    .items,
                vec![current.clone()]
            );
            assert_eq!(
                store
                    .list_all_requests(&contracts::http::ResourceListQuery::default())
                    .await?
                    .items,
                vec![current.clone()]
            );
            let (revision, diagnostic, contract): (i64, String, Value) = sqlx::query_as(
                "SELECT revision,diagnostic_code,contract FROM resource.resource_requests WHERE request_id=$1")
                .bind(request.id.as_uuid()).fetch_one(&pool).await?;
            assert_eq!(revision, i64::try_from(current.revision.get())?);
            assert_eq!(diagnostic, "LW_RESOURCE_WORK_ALLOCATION_BLOCKED");
            assert_eq!(
                serde_json::from_value::<ResourceRequest>(contract)?,
                current
            );
            let (subject, payload): (String, Value) = sqlx::query_as(
                "SELECT subject,payload FROM resource.outbox_events WHERE aggregate_id=$1 AND aggregate_sequence=$2")
                .bind(request.id.as_uuid()).bind(revision).fetch_one(&pool).await?;
            assert_eq!(
                subject,
                contracts::events::subjects::RESOURCE_REQUEST_STATE_CHANGED
            );
            assert_eq!(payload["data"]["request"], serde_json::to_value(&current)?);
            let (from, to, recorded_actor): (String, String, Uuid) = sqlx::query_as(
                "SELECT from_state,to_state,actor_id FROM resource.resource_request_transitions WHERE request_id=$1 AND sequence=$2")
                .bind(request.id.as_uuid()).bind(revision).fetch_one(&pool).await?;
            assert_eq!((from.as_str(), to.as_str()), ("active", "active"));
            assert_eq!(recorded_actor, actor.as_uuid());
        }
    }
    assert!(
        store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-duplicate"
            )
            .await
            .is_err()
    );
    let attempts: Vec<(String, String)> = sqlx::query_as(
        "SELECT state,diagnostic_code FROM resource.capacity_attempts WHERE claim_id=$1 AND step='handoff_environment' ORDER BY attempt")
        .bind(claim.id.as_uuid()).fetch_all(&pool).await?;
    assert_eq!(
        attempts.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(),
        vec!["retry", "retry", "failed"]
    );
    assert!(
        attempts
            .iter()
            .all(|a| a.1 == "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE")
    );
    let retained: String = sqlx::query_scalar(
        "SELECT last_diagnostic_code FROM resource.capacity_claims WHERE claim_id=$1",
    )
    .bind(claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(retained, "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE");
    assert_eq!(store.load_lease(lease.id).await?, lease);
    let reserved: String = sqlx::query_scalar(
        "SELECT state FROM resource.gpu_capacity_reservations WHERE claim_id=$1",
    )
    .bind(claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(reserved, "reserved");
    Ok(())
}

#[tokio::test]
async fn invalid_work_handoff_releases_the_pre_handoff_claim_without_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    store
        .fail_pre_handoff_capacity_handoff(resource_service::store::FailPreHandoffCapacityHandoff {
            claim_id: claim.id,
            expected_claim_revision: claim.revision,
            lease_id: lease.id,
            expected_lease_revision: lease.revision,
            diagnostic_code: "LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED".to_owned(),
            actor,
            trace_id: "trace-invalid-handoff".to_owned(),
        })
        .await?;

    let expired = store.load(request.id).await?;
    assert_eq!(expired.state, ResourceRequestState::Expired);
    assert_eq!(
        expired.diagnostic_code.as_deref(),
        Some("LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED")
    );
    let revoked = store.load_lease(lease.id).await?;
    assert_eq!(
        revoked.state,
        contracts::resource::ResourceLeaseState::Revoked
    );
    assert_eq!(
        revoked.revoke_reason_code.as_deref(),
        Some("LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED")
    );
    let (claim_state, claim_diagnostic): (String, String) = sqlx::query_as(
        "SELECT state,last_diagnostic_code FROM resource.capacity_claims WHERE claim_id=$1",
    )
    .bind(claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(claim_state, "released");
    assert_eq!(claim_diagnostic, "LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED");
    let reservation_state: String = sqlx::query_scalar(
        "SELECT state FROM resource.gpu_capacity_reservations WHERE claim_id=$1",
    )
    .bind(claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(reservation_state, "released");
    let attempts: Vec<(String, String)> = sqlx::query_as(
        "SELECT state,diagnostic_code FROM resource.capacity_attempts
         WHERE claim_id=$1 AND step='handoff_environment' ORDER BY attempt",
    )
    .bind(claim.id.as_uuid())
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        attempts,
        vec![(
            "failed".to_owned(),
            "LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED".to_owned()
        )]
    );
    assert!(
        store
            .fail_pre_handoff_capacity_handoff(
                resource_service::store::FailPreHandoffCapacityHandoff {
                    claim_id: claim.id,
                    expected_claim_revision: claim.revision,
                    lease_id: lease.id,
                    expected_lease_revision: lease.revision,
                    diagnostic_code: "LW_RESOURCE_ENVIRONMENT_HANDOFF_REJECTED".to_owned(),
                    actor,
                    trace_id: "trace-invalid-duplicate".to_owned(),
                },
            )
            .await
            .is_err()
    );
    Ok(())
}

fn gated_return_pool(
    pool: &sqlx::PgPool,
) -> (
    sqlx::PgPool,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
) {
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let (gate_entered, gate_resume) = (entered.clone(), resume.clone());
    let gated = PgPoolOptions::new()
        .max_connections(2)
        .after_release(move |_, _| {
            let (entered, resume) = (gate_entered.clone(), gate_resume.clone());
            Box::pin(async move {
                entered.notify_one();
                resume.notified().await;
                Ok(true)
            })
        })
        .connect_lazy_with((*pool.connect_options()).clone());
    (gated, entered, resume)
}

#[tokio::test]
async fn rejected_handoff_transactions_release_locks_before_returning()
-> Result<(), Box<dyn std::error::Error>> {
    for recovered_receipt in [false, true] {
        let (_container, pool) = migrated_pool().await?;
        let (store, _request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
        let expiring = store
            .begin_lease_expiry(lease.id, lease.revision, None, actor, "rejected-cleanup")
            .await?;
        let item = store
            .next_lease_cleanup(actor)
            .await?
            .ok_or("cleanup fixture")?;
        let releasing = if recovered_receipt {
            Some(
                store
                    .mark_capacity_releasing_with_ack(&item, lease.revision)
                    .await?,
            )
        } else {
            None
        };

        // SQLx flushes a dropped transaction on its background pool-return task, not
        // before the store method returns. Pause that task before its ping: an explicit
        // rollback must already have released every row lock when rejection is observed.
        let (rejecting_pool, entered, resume) = gated_return_pool(&pool);
        let rejecting = PgResourceStore::new(rejecting_pool.clone());
        let rejected = if let Some(releasing) = releasing {
            rejecting
                .complete_pre_handoff_release(
                    claim.id,
                    releasing.revision,
                    lease.id,
                    expiring.revision,
                    actor,
                    "receipt-is-not-absence",
                )
                .await
                .map(|_| ())
        } else {
            let mut stale = item;
            stale.lease.revision = lease.revision;
            rejecting
                .mark_capacity_releasing_with_ack(&stale, lease.revision)
                .await
                .map(|_| ())
        };
        assert!(matches!(
            rejected,
            Err(ResourceStoreError::CapacityClaimStateConflict)
        ));
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await?;
        let cleanup = store.next_lease_cleanup(actor).await;
        resume.notify_one();
        rejecting_pool.close().await;
        let cleanup = cleanup?.ok_or("rejected transaction retained cleanup row locks")?;
        assert_eq!(cleanup.claim.id, claim.id);
    }
    Ok(())
}

#[tokio::test]
async fn scanner_snapshot_errors_release_locks_before_returning()
-> Result<(), Box<dyn std::error::Error>> {
    for cleanup_scanner in [false, true] {
        let (_container, pool) = migrated_pool().await?;
        let (store, _request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
        if cleanup_scanner {
            store
                .begin_lease_expiry(lease.id, lease.revision, None, actor, "decode-cleanup")
                .await?;
        } else {
            // The shell scanner only recovers provisioning work after its persisted timeout.
            sqlx::query("UPDATE resource.capacity_claims SET state='provisioning',updated_at=clock_timestamp()-interval '2 minutes' WHERE claim_id=$1")
                .bind(claim.id.as_uuid())
                .execute(&pool)
                .await?;
        }
        // A malformed stored snapshot is decoded with `?` after FOR UPDATE succeeds.
        sqlx::query("UPDATE resource.capacity_claims SET contract='{}'::jsonb WHERE claim_id=$1")
            .bind(claim.id.as_uuid())
            .execute(&pool)
            .await?;
        let (rejecting_pool, entered, resume) = gated_return_pool(&pool);
        let rejecting = PgResourceStore::new(rejecting_pool.clone());
        let rejected = if cleanup_scanner {
            rejecting.next_lease_cleanup(actor).await
        } else {
            rejecting.claim_next_capacity_shell().await
        };
        assert!(matches!(
            rejected,
            Err(ResourceStoreError::Serialization(_))
        ));
        tokio::time::timeout(Duration::from_secs(5), entered.notified()).await?;
        let claimable: Option<Uuid> = sqlx::query_scalar(
            "SELECT c.claim_id FROM resource.capacity_claims c
             JOIN resource.resource_leases l ON l.claim_id=c.claim_id
             WHERE c.claim_id=$1 FOR UPDATE OF c,l SKIP LOCKED",
        )
        .bind(claim.id.as_uuid())
        .fetch_optional(&pool)
        .await?;
        resume.notify_one();
        rejecting_pool.close().await;
        assert_eq!(claimable, Some(claim.id.as_uuid()));
    }
    Ok(())
}

#[tokio::test]
async fn recovered_handoff_receipt_cannot_use_the_unaccepted_release_path()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, _request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    let expiring = store
        .begin_lease_expiry(lease.id, lease.revision, None, actor, "receipt-expiry")
        .await?;
    let item = store
        .next_lease_cleanup(actor)
        .await?
        .ok_or("uncertain handoff cleanup")?;
    assert_eq!(item.lease.revision, expiring.revision);
    let mut stale = item.clone();
    stale.lease.revision = lease.revision;
    assert!(matches!(
        store
            .mark_capacity_releasing_with_ack(&stale, lease.revision)
            .await,
        Err(ResourceStoreError::CapacityClaimStateConflict)
    ));
    let releasing = store
        .mark_capacity_releasing_with_ack(&item, lease.revision)
        .await?;
    assert_eq!(
        releasing.state,
        contracts::resource::CapacityClaimState::Releasing
    );
    assert!(matches!(
        store
            .complete_pre_handoff_release(
                claim.id,
                releasing.revision,
                lease.id,
                expiring.revision,
                actor,
                "receipt-is-not-absence"
            )
            .await,
        Err(ResourceStoreError::CapacityClaimStateConflict)
    ));
    let observed = store
        .next_lease_cleanup(actor)
        .await?
        .ok_or("accepted owner cleanup still pending")?;
    assert_eq!(observed.lease_synced_revision, Some(lease.revision));
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state FROM resource.gpu_capacity_reservations WHERE claim_id=$1"
        )
        .bind(claim.id.as_uuid())
        .fetch_one(&pool)
        .await?,
        "reserved"
    );
    Ok(())
}

#[tokio::test]
async fn work_handoff_does_not_reactivate_a_request_when_revoke_has_won()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    for _ in 0..2 {
        store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-retry",
            )
            .await?;
    }
    store
        .revoke_lease(
            "revoke-before-failure",
            lease.id,
            lease.revision,
            "reclaim Work".into(),
            actor,
            "trace-revoke-first",
        )
        .await?;
    let expiring = store.load(request.id).await?;
    let blocked = store
        .retry_or_block_capacity_handoff(
            claim.id,
            claim.revision,
            "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
            actor,
            "trace-after-revoke",
        )
        .await?;
    assert_eq!(
        blocked.state,
        contracts::resource::CapacityClaimState::Blocked
    );
    assert_eq!(store.load(request.id).await?, expiring);
    assert_eq!(expiring.state, ResourceRequestState::Expiring);
    assert_eq!(expiring.diagnostic_code, None);
    let published: i64 = sqlx::query_scalar("SELECT count(*) FROM resource.outbox_events WHERE aggregate_id=$1 AND payload->'data'->'request'->>'diagnosticCode'='LW_RESOURCE_WORK_ALLOCATION_BLOCKED'")
        .bind(request.id.as_uuid()).fetch_one(&pool).await?;
    assert_eq!(published, 0);
    Ok(())
}

// Wait on a real PostgreSQL blocking relationship rather than a timing guess.
async fn wait_for_database_waiter(
    pool: &sqlx::PgPool,
    blocker: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let has_waiter: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(pool)
            .await?;
            if has_waiter {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn work_handoff_racing_revoke_and_cleanup_preserves_release_and_gpu_capacity()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    for _ in 0..2 {
        store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-retry",
            )
            .await?;
    }
    // Hold Claim while failure waits. The failure must already own Lease; revoke then
    // queues behind it instead of holding Lease and waiting for the same Claim.
    let mut guard = pool.begin().await?;
    let guard_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await?;
    sqlx::query("SELECT claim_id FROM resource.capacity_claims WHERE claim_id=$1 FOR UPDATE")
        .bind(claim.id.as_uuid())
        .execute(&mut *guard)
        .await?;
    let failure_store = store.clone();
    let failure = tokio::spawn(async move {
        failure_store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-racing-failure",
            )
            .await
    });
    wait_for_database_waiter(&pool, guard_pid).await?;
    let mut probe = pool.begin().await?;
    assert!(
        sqlx::query(
            "SELECT lease_id FROM resource.resource_leases WHERE lease_id=$1 FOR UPDATE NOWAIT"
        )
        .bind(lease.id.as_uuid())
        .execute(&mut *probe)
        .await
        .is_err(),
        "handoff must own Lease before waiting on Claim"
    );
    probe.rollback().await?;
    let revoke_store = store.clone();
    let revoke = tokio::spawn(async move {
        revoke_store
            .revoke_lease(
                "racing-revoke",
                lease.id,
                lease.revision,
                "reclaim failed Work".into(),
                actor,
                "trace-revoke",
            )
            .await
    });
    let handoff_pid: i32 =
        sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))")
            .bind(guard_pid)
            .fetch_one(&pool)
            .await?;
    wait_for_database_waiter(&pool, handoff_pid).await?;
    guard.commit().await?;
    let blocked = tokio::time::timeout(Duration::from_secs(10), failure).await???;
    let expiring = tokio::time::timeout(Duration::from_secs(10), revoke).await???;
    assert_eq!(
        store.load(request.id).await?.state,
        ResourceRequestState::Expiring
    );
    assert_eq!(store.load(request.id).await?.diagnostic_code, None);
    let releasing = store
        .mark_capacity_releasing(blocked.id, blocked.revision)
        .await?;
    let (next, approval, allocation) = gpu_bundle(
        store.current_time().await?,
        request.project_id,
        "new-work",
        "handoff-gpu",
        1,
    );
    store
        .create("new-work-create", &next, "trace-new-create")
        .await?;
    // Revoke has won: a stale handoff cannot republish Active while cleanup is blocked.
    let mut guard = pool.begin().await?;
    let guard_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await?;
    sqlx::query("SELECT claim_id FROM resource.capacity_claims WHERE claim_id=$1 FOR UPDATE")
        .bind(claim.id.as_uuid())
        .execute(&mut *guard)
        .await?;
    let cleanup_store = store.clone();
    let cleanup = tokio::spawn(async move {
        cleanup_store
            .complete_pre_handoff_release(
                releasing.id,
                releasing.revision,
                expiring.id,
                expiring.revision,
                actor,
                "trace-cleanup",
            )
            .await
    });
    wait_for_database_waiter(&pool, guard_pid).await?;
    // Admission runs while cleanup holds the owned Lease/Request but cannot yet
    // release its reservation. Shared-pool admission must still reject oversubscription.
    assert!(matches!(
        store
            .approve(
                "new-work-approve",
                next.id,
                &approval,
                &allocation,
                ApprovalPolicy {
                    min_duration_seconds: 60,
                    max_duration_seconds: 3600
                },
                "trace-new-approve"
            )
            .await,
        Err(resource_service::store::ResourceStoreError::GpuCapacityExhausted)
    ));
    let failure_store = store.clone();
    let stale_failure = tokio::spawn(async move {
        failure_store
            .retry_or_block_capacity_handoff(
                claim.id,
                claim.revision,
                "LW_RESOURCE_ENVIRONMENT_HANDOFF_UNAVAILABLE",
                actor,
                "trace-stale-failure",
            )
            .await
    });
    let cleanup_pid: i32 =
        sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))")
            .bind(guard_pid)
            .fetch_one(&pool)
            .await?;
    wait_for_database_waiter(&pool, cleanup_pid).await?;
    guard.commit().await?;
    let released = tokio::time::timeout(Duration::from_secs(10), cleanup).await???;
    assert!(
        tokio::time::timeout(Duration::from_secs(10), stale_failure)
            .await??
            .is_err()
    );
    assert_eq!(
        released.state,
        contracts::resource::ResourceLeaseState::Revoked
    );
    assert_eq!(
        store.load(request.id).await?.state,
        ResourceRequestState::Expired
    );
    assert_eq!(store.load(request.id).await?.diagnostic_code, None);
    let reservation: String = sqlx::query_scalar(
        "SELECT state FROM resource.gpu_capacity_reservations WHERE claim_id=$1",
    )
    .bind(claim.id.as_uuid())
    .fetch_one(&pool)
    .await?;
    assert_eq!(reservation, "released");
    // The same authoritative GPU pool is usable by a new request only after release.
    store
        .approve(
            "new-work-approve",
            next.id,
            &approval,
            &allocation,
            ApprovalPolicy {
                min_duration_seconds: 60,
                max_duration_seconds: 3600,
            },
            "trace-new-approve",
        )
        .await?;
    Ok(())
}

async fn migrated_pool()
-> Result<(testcontainers::ContainerAsync<Postgres>, sqlx::PgPool), Box<dyn std::error::Error>> {
    let container = Postgres::default().with_tag("17.5-alpine").start().await?;
    let url = format!(
        "postgres://postgres:postgres@127.0.0.1:{}/postgres",
        container.get_host_port_ipv4(5432).await?
    );
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA resource; SET search_path TO resource;\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}", 
        include_str!("../../../migrations/legacy/resource/0001_platform_baseline.sql"),
        include_str!("../../../migrations/legacy/resource/0002_resource_request_capacity_lease.sql"),
        include_str!("../../../migrations/legacy/resource/0003_resource_contract_snapshots.sql"),
        include_str!("../../../migrations/legacy/resource/0004_resource_claim_quota_resources.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0005_resource_lease_pending_terminal_states.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0006_resource_lease_reconciliation.sql"),
        include_str!("../../../migrations/legacy/resource/0007_resource_outbox_trigger_fix.sql"),
        include_str!("../../../migrations/legacy/resource/0008_v3_project_gpu_billing.sql"),
        include_str!("../../../migrations/legacy/resource/0009_settlement_retry.sql"),
        include_str!("../../../migrations/legacy/resource/0010_task_run_identity.sql"),
        include_str!("../../../migrations/legacy/resource/0011_gpu_catalog_pool_uniqueness.sql"),
        include_str!("../../../migrations/legacy/resource/0012_environment_gpu_reservations.sql"),
        include_str!(
            "../../../migrations/legacy/resource/0013_environment_resource_usage_attribution.sql"
        ),
        include_str!(
            "../../../migrations/legacy/resource/0014_environment_resource_reservation_lifecycle.sql"
        ),
        include_str!("../../../migrations/legacy/resource/0015_task_approval_deadline.sql"),
        include_str!("../../../migrations/legacy/resource/0017_project_request_pagination_indexes.sql")
    )))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0016_project_credits.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0018_cost_estimates.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0019_unknown_usage_deadline.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0020_build_metering.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0021_environment_funding.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0022_model_token_rates.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0023_outbox_publication_claims.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0024_resource_list_ordinals.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0025_gpu_observation_generations.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::raw_sql(include_str!(
        "../../../migrations/legacy/resource/0026_retained_storage_consumer.sql"
    ))
    .execute(&pool)
    .await?;
    Ok((container, pool))
}

fn gpu_bundle(
    now: UtcTimestamp,
    project_id: ProjectId,
    request_key: &str,
    class: &str,
    count: u32,
) -> (ResourceRequest, ResourceApproval, PendingAllocation) {
    let requester_id = ActorId::new();
    let course_id = Some(CourseId::new());
    let resources = WorkloadResources {
        cpu_millicores: 1,
        memory_bytes: 1,
        storage_bytes: 1,
        gpu: Some(GpuRequest {
            class: class.to_owned(),
            count,
        }),
    };
    let request = ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: request_key.to_owned(),
        requester_id,
        course_id,
        project_id,
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: resources.clone(),
        requested_duration_seconds: 60,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1).expect("fixed revision"),
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    };
    let approval = ResourceApproval {
        runtime_authorization: None,
        id: ResourceApprovalId::new(),
        request_id: request.id,
        request_revision: request.revision,
        approver_id: ActorId::new(),
        provider_binding: "kubernetes-standard".to_owned(),
        approved_resources: resources.clone(),
        approved_duration_seconds: 60,
        reason: "GPU capacity approved".to_owned(),
        valid_until: UtcTimestamp::from_utc(now.get() + time::Duration::hours(1))
            .expect("fixed approval window"),
        created_at: now,
    };
    let allocation = PendingAllocation {
        claim: CapacityClaim {
            id: CapacityClaimId::new(),
            request_id: request.id,
            approval_id: approval.id,
            provider_binding: approval.provider_binding.clone(),
            workload_resources: resources.clone(),
            quota_resources: resources,
            gpu_allocation: None,
            state: contracts::resource::CapacityClaimState::Reserved,
            revision: Revision::new(1).expect("fixed claim revision"),
            updated_at: Some(now),
        },
        lease_id: LeaseId::new(),
    };
    (request, approval, allocation)
}

#[allow(dead_code)]
fn digest() -> persistence::Sha256Digest {
    "a".repeat(64).parse().expect("fixed SHA-256 digest")
}

#[tokio::test]
async fn resource_outbox_waits_for_jetstream_ack_before_marking_published()
-> Result<(), Box<dyn std::error::Error>> {
    let (_postgres, pool) = migrated_pool().await?;
    let request = outbox_request()?;
    let event = contracts::events::CloudEvent {
        specversion: contracts::events::SPEC_VERSION.into(),
        id: contracts::EventId::new(),
        source: "urn:labweaver:resource-service".into(),
        event_type: contracts::events::subjects::RESOURCE_REQUEST_SUBMITTED.into(),
        subject: contracts::events::subjects::RESOURCE_REQUEST_SUBMITTED.into(),
        time: request.created_at,
        datacontenttype: "application/json".into(),
        dataschema: format!(
            "{}/resource-request-submitted.schema.json",
            contracts::events::DATA_SCHEMA_BASE
        ),
        project_id: request.project_id,
        course_id: request.course_id,
        aggregate_revision: request.revision,
        aggregate_sequence: contracts::Sequence(1),
        trace_id: "resource-outbox-jetstream".into(),
        data: contracts::events::ResourceRequestChanged { request },
    };
    let payload = serde_json::to_value(&event)?;
    sqlx::query("INSERT INTO resource.outbox_events (event_id,subject,event_type,aggregate_id,aggregate_sequence,payload,payload_sha256) VALUES ($1,$2,$2,$3,1,$4,$5)")
        .bind(event.id.as_uuid()).bind(&event.subject).bind(event.data.request.id.as_uuid()).bind(&payload).bind(persistence::Sha256Digest::of_canonical(&payload)?.to_string()).execute(&pool).await?;
    let nats = GenericImage::new("nats", "2.11.8-alpine")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start()
        .await?;
    let client = async_nats::connect(format!(
        "nats://127.0.0.1:{}",
        nats.get_host_port_ipv4(4222).await?
    ))
    .await?;
    let dispatcher =
        ResourceOutboxDispatcher::new(pool.clone(), client.clone(), Duration::from_secs(5))?;
    assert!(dispatcher.dispatch_once().await.is_err());
    assert!(!published(&pool, event.id).await?);
    let context = async_nats::jetstream::new(client);
    context
        .create_stream(async_nats::jetstream::stream::Config {
            name: "RESOURCE_EVENTS".into(),
            subjects: vec!["labweaver.resource.>".into()],
            ..Default::default()
        })
        .await?;
    assert!(
        matches!(dispatcher.dispatch_once().await?, ResourceOutboxOutcome::Published { event_id } if event_id == event.id)
    );
    assert!(published(&pool, event.id).await?);
    Ok(())
}

async fn published(pool: &sqlx::PgPool, event_id: contracts::EventId) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT published_at IS NOT NULL FROM resource.outbox_events WHERE event_id=$1",
    )
    .bind(event_id.as_uuid())
    .fetch_one(pool)
    .await
}

fn outbox_request() -> Result<ResourceRequest, Box<dyn std::error::Error>> {
    let now: UtcTimestamp = "2026-07-30T00:00:00.000Z".parse()?;
    Ok(ResourceRequest {
        id: ResourceRequestId::new(),
        generation: 1,
        request_key: "outbox-1".into(),
        requester_id: ActorId::new(),
        course_id: Some(CourseId::new()),
        project_id: ProjectId::new(),
        target: ResourceTarget::Environment {
            environment_id: EnvironmentId::new(),
            release_id: ReleaseId::new(),
            release_version: 1,
        },
        requested_resources: WorkloadResources {
            cpu_millicores: 1,
            memory_bytes: 1,
            storage_bytes: 1,
            gpu: None,
        },
        requested_duration_seconds: 60,
        state: ResourceRequestState::Reviewing,
        revision: Revision::new(1)?,
        created_at: now,
        updated_at: now,
        diagnostic_code: None,
    })
}

const RESOURCE_AUTH_AUDIENCE: &str = "labweaver-resource";
const RESOURCE_ACCESS_CLIENT_ID: &str = "labweaver-access-test";
const RESOURCE_ENVIRONMENT_CLIENT_ID: &str = "labweaver-environment-test";
const RESOURCE_EVALUATION_CLIENT_ID: &str = "labweaver-evaluation-test";
const RESOURCE_AGENT_CLIENT_ID: &str = "labweaver-agent-test";
const RESOURCE_TASK_PERMISSION: &str = "resource.task.create";

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn resource_http_auth_binds_task_routes_to_task_owner_clients()
-> Result<(), Box<dyn std::error::Error>> {
    let (_postgres, pool) = migrated_pool().await?;
    let authority =
        spawn_resource_auth_authority(resource_signing_material("resource-auth")?).await?;
    let verifier = build_resource_verifier(&authority.issuer).await?;
    let owner_id = ActorId::new();
    let project_id = ProjectId::new();
    let delegation_key = [7_u8; 32];
    let state = resource_service::api::ResourceApiState::new(PgResourceStore::new(pool.clone()))
        .with_service_verifier(Arc::new(verifier))
        .with_access_service_client_id(RESOURCE_ACCESS_CLIENT_ID.to_owned())
        .with_environment_service_client_id(RESOURCE_ENVIRONMENT_CLIENT_ID.to_owned())
        .with_task_service_client_ids(
            [
                RESOURCE_EVALUATION_CLIENT_ID.to_owned(),
                RESOURCE_AGENT_CLIENT_ID.to_owned(),
            ]
            .into_iter()
            .collect(),
        );
    let router = resource_service::api::with_delegation(
        resource_service::api::resource_api_router(state),
        Arc::new(delegation_key.to_vec()),
    );

    let environment_token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ENVIRONMENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &[RESOURCE_TASK_PERMISSION],
    )?;
    let environment_response = router
        .clone()
        .oneshot(task_request(
            &environment_token,
            &task_input(
                TaskRunId::new(),
                owner_id,
                project_id,
                "environment-forbidden",
            ),
            "resource-auth-environment",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(environment_response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        to_bytes(environment_response.into_body(), 1024 * 1024).await?,
        "LW_AUTH_TASK_CLIENT_ID_MISMATCH"
    );

    let missing_permission_token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_EVALUATION_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.task.read"],
    )?;
    let missing_permission_response = router
        .clone()
        .oneshot(task_request(
            &missing_permission_token,
            &task_input(TaskRunId::new(), owner_id, project_id, "missing-permission"),
            "resource-auth-missing-permission",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(missing_permission_response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        to_bytes(missing_permission_response.into_body(), 1024 * 1024).await?,
        "LW_AUTH_SERVICE_PERMISSION_DENIED"
    );

    let task_run_id = TaskRunId::new();
    let evaluation_token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_EVALUATION_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &[RESOURCE_TASK_PERMISSION],
    )?;
    let evaluation_response = router
        .clone()
        .oneshot(task_request(
            &evaluation_token,
            &task_input(task_run_id, owner_id, project_id, "evaluation-authorized"),
            "resource-auth-evaluation",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(evaluation_response.status(), StatusCode::CREATED);
    let created: ResourceRequest =
        serde_json::from_slice(&to_bytes(evaluation_response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(created.request_key, "evaluation-authorized");
    assert_eq!(created.state, ResourceRequestState::Reviewing);
    assert_eq!(created.target, ResourceTarget::Task { task_run_id });
    let persisted_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM resource.resource_requests WHERE request_key = 'evaluation-authorized'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(persisted_count, 1);

    let agent_task_run_id = TaskRunId::new();
    let agent_token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_AGENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &[RESOURCE_TASK_PERMISSION],
    )?;
    let agent_response = router
        .clone()
        .oneshot(task_request(
            &agent_token,
            &task_input(agent_task_run_id, owner_id, project_id, "agent-authorized"),
            "resource-auth-agent",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(agent_response.status(), StatusCode::CREATED);
    let agent_created: ResourceRequest =
        serde_json::from_slice(&to_bytes(agent_response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(
        agent_created.target,
        ResourceTarget::Task {
            task_run_id: agent_task_run_id
        }
    );

    let now = time::OffsetDateTime::now_utc();
    let session = auth::BffSession {
        session_id: Uuid::now_v7(),
        actor_id: owner_id.as_uuid(),
        roles: vec![PlatformRole::PlatformAdmin],
        authorization_revision: 1,
        expires_at: now + time::Duration::minutes(5),
        idle_expires_at: now + time::Duration::minutes(5),
        csrf_token: auth::CsrfToken::from_secret("resource-auth-csrf".to_owned()),
    };
    let delegation = auth::encode_resource_delegation(&delegation_key, &session, None, now)?;
    let access_token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ACCESS_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.api.invoke"],
    )?;
    let public_response = router
        .clone()
        .oneshot(public_list_request(&access_token, &delegation)?)
        .await
        .expect("resource router is infallible");
    assert_eq!(public_response.status(), StatusCode::OK);
    let public_requests: contracts::http::CursorPage<ResourceRequest> =
        serde_json::from_slice(&to_bytes(public_response.into_body(), 1024 * 1024).await?)?;
    let public_requests = public_requests.items;
    assert_eq!(public_requests.len(), 2);
    let keys = public_requests
        .iter()
        .map(|request| request.request_key.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        keys,
        std::collections::BTreeSet::from(["agent-authorized", "evaluation-authorized"])
    );

    let project_requests_response = router
        .clone()
        .oneshot(public_project_list_request(
            &access_token,
            &delegation,
            project_id,
            "resource-requests",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(project_requests_response.status(), StatusCode::OK);
    assert_eq!(
        project_requests_response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let project_page: contracts::http::ResourceRequestPage = serde_json::from_slice(
        &to_bytes(project_requests_response.into_body(), 1024 * 1024).await?,
    )?;
    let project_requests = project_page.items;
    assert_eq!(project_requests.len(), 2);

    let first_page_response = router
        .clone()
        .oneshot(public_project_list_page_request(
            &access_token,
            &delegation,
            project_id,
            "resource-requests",
            "limit=1",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(first_page_response.status(), StatusCode::OK);
    let first_page: contracts::http::ResourceRequestPage =
        serde_json::from_slice(&to_bytes(first_page_response.into_body(), 1024 * 1024).await?)?;
    let cursor = first_page.next_cursor.ok_or("missing project cursor")?;
    let wrong_project_response = router
        .clone()
        .oneshot(public_project_list_page_request(
            &access_token,
            &delegation,
            ProjectId::new(),
            "resource-requests",
            &format!("limit=1&cursor={cursor}"),
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(wrong_project_response.status(), StatusCode::BAD_REQUEST);
    let problem: contracts::ProblemDetails =
        serde_json::from_slice(&to_bytes(wrong_project_response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(
        problem.diagnostic_code.as_str(),
        "LW_RESOURCE_REQUEST_CURSOR_INVALID"
    );

    let project_leases_response = router
        .oneshot(public_project_list_request(
            &access_token,
            &delegation,
            project_id,
            "resource-leases",
        )?)
        .await
        .expect("resource router is infallible");
    assert_eq!(project_leases_response.status(), StatusCode::OK);
    assert_eq!(
        project_leases_response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let project_leases: contracts::http::CursorPage<contracts::resource::ResourceLease> =
        serde_json::from_slice(&to_bytes(project_leases_response.into_body(), 1024 * 1024).await?)?;
    assert!(project_leases.items.is_empty());
    Ok(())
}

#[derive(Clone)]
struct ResourceOidcState {
    issuer: String,
    jwk: Value,
    task_token: String,
}

struct ResourceAuthAuthority {
    issuer: String,
    material: ResourceSigningMaterial,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ResourceAuthAuthority {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        self.task.abort();
    }
}

struct ResourceSigningMaterial {
    kid: String,
    private_der: Vec<u8>,
    jwk: Value,
}

async fn build_resource_verifier(
    issuer: &str,
) -> Result<ServiceTokenVerifier, Box<dyn std::error::Error>> {
    let config = ServiceAuthConfig::new(
        issuer,
        RESOURCE_AUTH_AUDIENCE.to_owned(),
        BTreeSet::from([
            RESOURCE_ACCESS_CLIENT_ID.to_owned(),
            RESOURCE_ENVIRONMENT_CLIENT_ID.to_owned(),
            RESOURCE_EVALUATION_CLIENT_ID.to_owned(),
            RESOURCE_AGENT_CLIENT_ID.to_owned(),
        ]),
        BTreeSet::new(),
        BTreeSet::from(["ES256".to_owned()]),
        3_600,
        1,
        TransportSecurityMode::InsecureTestOnly,
    )?;
    let http = auth::no_redirect_http_client(None, TransportSecurityMode::InsecureTestOnly)?;
    Ok(ServiceTokenVerifier::discover(config, http).await?)
}

async fn spawn_resource_auth_authority(
    material: ResourceSigningMaterial,
) -> Result<ResourceAuthAuthority, Box<dyn std::error::Error>> {
    spawn_resource_auth_authority_for_client(material, RESOURCE_EVALUATION_CLIENT_ID).await
}

async fn spawn_resource_auth_authority_for_client(
    material: ResourceSigningMaterial,
    task_client_id: &str,
) -> Result<ResourceAuthAuthority, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let issuer = format!("http://localhost:{}/realms/test", address.port());
    let state = ResourceOidcState {
        issuer: issuer.clone(),
        jwk: material.jwk.clone(),
        task_token: signed_resource_token(
            &material,
            &issuer,
            task_client_id,
            RESOURCE_AUTH_AUDIENCE,
            task_execution::resource::required_scopes_for_diagnostics(),
        )?,
    };
    let router = Router::new()
        .route(
            "/realms/test/.well-known/openid-configuration",
            get(resource_oidc_discovery),
        )
        .route("/realms/test/jwks", get(resource_oidc_jwks))
        .route(
            "/realms/test/token",
            axum::routing::post(resource_oidc_token),
        )
        .with_state(state);
    let (shutdown, shutdown_signal) = oneshot::channel();
    let task = tokio::spawn(async move {
        tokio::select! {
            result = axum::serve(listener, router) => {
                let _ = result;
            }
            _ = shutdown_signal => {}
        }
    });
    tokio::task::yield_now().await;
    Ok(ResourceAuthAuthority {
        issuer,
        material,
        shutdown: Some(shutdown),
        task,
    })
}

async fn resource_oidc_discovery(State(state): State<ResourceOidcState>) -> Json<Value> {
    Json(json!({
        "issuer": state.issuer,
        "authorization_endpoint": format!("{}/authorize", state.issuer),
        "token_endpoint": format!("{}/token", state.issuer),
        "jwks_uri": format!("{}/jwks", state.issuer),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
        "grant_types_supported": ["authorization_code", "client_credentials"]
    }))
}

async fn resource_oidc_jwks(State(state): State<ResourceOidcState>) -> Json<Value> {
    Json(json!({"keys": [state.jwk]}))
}

async fn resource_oidc_token(State(state): State<ResourceOidcState>) -> Json<Value> {
    Json(json!({"access_token": state.task_token, "token_type": "Bearer", "expires_in": 300}))
}

fn resource_signing_material(
    kid: &str,
) -> Result<ResourceSigningMaterial, Box<dyn std::error::Error>> {
    let key = KeyPair::generate()?;
    let public = key.public_key_raw();
    if public.len() != 65 || public[0] != 4 {
        return Err("test P-256 key did not use an uncompressed public point".into());
    }
    let encode_component = |component: &[u8]| URL_SAFE_NO_PAD.encode(component);
    Ok(ResourceSigningMaterial {
        kid: kid.to_owned(),
        private_der: key.serialize_der(),
        jwk: json!({
            "kty": "EC",
            "crv": "P-256",
            "x": encode_component(&public[1..33]),
            "y": encode_component(&public[33..65]),
            "use": "sig",
            "alg": "ES256",
            "kid": kid
        }),
    })
}

fn signed_resource_token(
    material: &ResourceSigningMaterial,
    issuer: &str,
    client_id: &str,
    audience: &str,
    permissions: &[&str],
) -> Result<String, jsonwebtoken::errors::Error> {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(material.kid.clone());
    let roles = permissions
        .iter()
        .map(|permission| Value::String((*permission).to_owned()))
        .collect::<Vec<_>>();
    let mut resource_access = serde_json::Map::new();
    resource_access.insert(audience.to_owned(), json!({"roles": roles}));
    let claims = json!({
        "iss": issuer,
        "sub": "service-account",
        "azp": client_id,
        "aud": audience,
        "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 300,
        "nbf": time::OffsetDateTime::now_utc().unix_timestamp() - 1,
        "resource_access": resource_access,
    });
    encode(
        &header,
        &claims,
        &EncodingKey::from_ec_der(&material.private_der),
    )
}

fn task_input(
    task_run_id: TaskRunId,
    owner_id: ActorId,
    project_id: ProjectId,
    request_key: &str,
) -> InternalCreateTaskResourceRequest {
    InternalCreateTaskResourceRequest {
        task_run_id,
        project_id,
        course_id: None,
        owner_id,
        request_key: request_key.to_owned(),
        resources: WorkloadResources {
            cpu_millicores: 1,
            memory_bytes: 1,
            storage_bytes: 1,
            gpu: None,
        },
        duration_seconds: 60,
        approval_timeout_milliseconds: 30_000,
    }
}

fn task_request(
    token: &str,
    input: &InternalCreateTaskResourceRequest,
    idempotency_key: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    Ok(Request::builder()
        .method(Method::POST)
        .uri("/internal/v1/task-resources")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("idempotency-key", idempotency_key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(input)?))?)
}

fn public_list_request(
    token: &str,
    delegation: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    Ok(Request::builder()
        .method(Method::GET)
        .uri("/api/v1/resource-requests")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-labweaver-resource-delegation", delegation)
        .body(Body::empty())?)
}

fn public_project_list_request(
    token: &str,
    delegation: &str,
    project_id: ProjectId,
    resource_path: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    Ok(Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/projects/{project_id}/{resource_path}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-labweaver-resource-delegation", delegation)
        .body(Body::empty())?)
}

fn public_project_list_page_request(
    token: &str,
    delegation: &str,
    project_id: ProjectId,
    resource_path: &str,
    query: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    Ok(Request::builder()
        .method(Method::GET)
        .uri(format!(
            "/api/v1/projects/{project_id}/{resource_path}?{query}"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-labweaver-resource-delegation", delegation)
        .body(Body::empty())?)
}

#[tokio::test]
async fn credits_existing_usage_settlement_and_physical_cleanup_share_the_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    use contracts::resource::credits::{CreditAdminOperation, CreditHoldRequest};
    use resource_service::credits::PgCreditStore;
    let (_container, pool) = migrated_pool().await?;
    let resource = PgResourceStore::new(pool.clone());
    let credits = PgCreditStore::new(pool.clone());
    let project = ProjectId::new();
    let actor = ActorId::new();
    let now = resource.current_time().await?;
    credits
        .admin(
            "bridge-grant",
            actor,
            &[PlatformRole::PlatformAdmin],
            &CreditAdminOperation::Grant {
                project_id: project,
                amount: FixedDecimal::parse("10.000000")?,
                reason: "synthetic allowance".into(),
            },
        )
        .await?;
    let (request, lease_id) =
        create_allocating_request(&resource, now, project, actor, "credit-metered-work").await?;
    let _hold = credits
        .hold(
            "bridge-hold",
            RESOURCE_ENVIRONMENT_CLIENT_ID,
            &CreditHoldRequest {
                project_id: project,
                request_id: request.id,
                business_key: "metered-usage".into(),
                amount: FixedDecimal::parse("4.000000")?,
            },
        )
        .await?;
    let lease =
        activate_synthetic_environment(&pool, &resource, lease_id, actor, project, now, 3600, true)
            .await?;
    let rate = resource
        .create_rate(
            "bridge-rate",
            &CreateResourceRateRequest {
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit: ResourceBillingUnit::CpuMillicoreSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                unit_price: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("1.000000")?,
                },
                effective_from: now,
                effective_until: None,
            },
        )
        .await?;
    let end = UtcTimestamp::from_utc(now.get() + time::Duration::seconds(10))?;
    let usage = resource
        .record_usage(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                    request_id: request.id,
                    lease_id: Some(lease.id),
                },
                source_event_id: EventId::new(),
                measured_from: now,
                measured_until: end,
                measurement: UsageMeasurement::Known {
                    quantities: ResourceUsageQuantities {
                        quantity_divisor: 1,
                        cpu_millicore_seconds: 2,
                        memory_byte_seconds: 0,
                        storage_byte_seconds: 0,
                        gpu_unit_seconds: 0,
                    },
                },
            },
            end,
        )
        .await?;
    let charge = resource
        .settle_usage(usage.id)
        .await?
        .ok_or("charge missing")?;
    assert_eq!(charge.total.amount.as_str(), "2.000000");
    let ledger = resource
        .list_credit_ledger(project, &contracts::http::ResourceListQuery::default())
        .await?;
    let settlement = ledger
        .items
        .iter()
        .find(|entry| entry.kind == "settle" && entry.project_id == Some(project))
        .ok_or("settlement ledger missing")?;
    assert_eq!(settlement.charge_id, Some(charge.id));
    assert_eq!(settlement.usage_record_id, Some(usage.id));
    assert_eq!(settlement.rate_snapshots.len(), 1);
    assert_eq!(settlement.rate_snapshots[0].rate_id, rate.id);
    assert_eq!(settlement.rate_snapshots[0].rate_revision, rate.revision);
    resource.settle_usage(usage.id).await?;
    assert_eq!(credits.account(project).await?.balance.as_str(), "8.000000");
    assert_eq!(
        credits.account(project).await?.reserved.as_str(),
        "2.000000"
    );
    let unknown_end = UtcTimestamp::from_utc(end.get() + time::Duration::seconds(10))?;
    resource
        .record_usage(
            &RecordResourceUsageRequest {
                kind: ResourceUsageKind::Compute,
                target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                    request_id: request.id,
                    lease_id: Some(lease.id),
                },
                source_event_id: EventId::new(),
                measured_from: end,
                measured_until: unknown_end,
                measurement: UsageMeasurement::Unknown {
                    reason: "final interval is missing".into(),
                },
            },
            unknown_end,
        )
        .await?;
    let expiring = resource
        .revoke_lease(
            "bridge-revoke",
            lease.id,
            lease.revision,
            "synthetic cleanup".into(),
            actor,
            "bridge-trace",
        )
        .await?;
    // Marking expiring does not release funds before provider cleanup.
    assert_eq!(
        credits.account(project).await?.reserved.as_str(),
        "2.000000"
    );
    let cleanup = resource
        .next_lease_cleanup(actor)
        .await?
        .ok_or("cleanup missing")?;
    let releasing = resource
        .mark_capacity_releasing(cleanup.claim.id, cleanup.claim.revision)
        .await?;
    resource
        .complete_capacity_release(
            cleanup.claim.id,
            releasing.revision,
            expiring.id,
            expiring.revision,
            actor,
            "bridge-cleaned",
        )
        .await?;
    let account = credits.account(project).await?;
    assert_eq!(account.reserved.as_str(), "0.000000");
    assert_eq!(account.unknown_count, 1);
    assert!(
        resource
            .list_credit_holds(project, &contracts::http::ResourceListQuery::default())
            .await?
            .items[0]
            .measurement_unknown
    );
    Ok(())
}

#[tokio::test]
async fn credits_http_requires_signed_admin_and_exact_workload_owner()
-> Result<(), Box<dyn std::error::Error>> {
    use contracts::resource::credits::{CreditAdminOperation, CreditHold, CreditHoldRequest};
    let (_container, pool) = migrated_pool().await?;
    let authority =
        spawn_resource_auth_authority(resource_signing_material("credits-auth")?).await?;
    let verifier = build_resource_verifier(&authority.issuer).await?;
    let store = PgResourceStore::new(pool.clone());
    let key = [7_u8; 32];
    let actor = ActorId::new();
    let project = ProjectId::new();
    let now = store.current_time().await?;
    let (request, lease) =
        create_active_request(&pool, &store, now, project, actor, "credits-http-work").await?;
    let state = resource_service::api::ResourceApiState::new(store)
        .with_service_verifier(Arc::new(verifier))
        .with_access_service_client_id(RESOURCE_ACCESS_CLIENT_ID.into())
        .with_environment_service_client_id(RESOURCE_ENVIRONMENT_CLIENT_ID.into())
        .with_task_service_client_ids(
            [
                RESOURCE_EVALUATION_CLIENT_ID.into(),
                RESOURCE_AGENT_CLIENT_ID.into(),
            ]
            .into_iter()
            .collect(),
        );
    let router = resource_service::api::with_delegation(
        resource_service::api::resource_api_router(state),
        Arc::new(key.to_vec()),
    );
    let access = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ACCESS_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.api.invoke", "resource.credits.hold"],
    )?;
    let timestamp = time::OffsetDateTime::now_utc();
    let mut session = auth::BffSession {
        session_id: Uuid::now_v7(),
        actor_id: actor.as_uuid(),
        roles: vec![PlatformRole::Student],
        authorization_revision: 1,
        expires_at: timestamp + time::Duration::minutes(5),
        idle_expires_at: timestamp + time::Duration::minutes(5),
        csrf_token: auth::CsrfToken::from_secret("synthetic-credits-csrf".into()),
    };
    let member = auth::encode_resource_delegation(&key, &session, Some(project), timestamp)?;
    let grant = serde_json::to_value(CreditAdminOperation::Grant {
        project_id: project,
        amount: FixedDecimal::parse("5.000000")?,
        reason: "synthetic grant".into(),
    })?;
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &access,
            Some(&member),
            "/api/v1/resource/credits/operations",
            &grant,
            "http-member-grant",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    session.roles = vec![PlatformRole::PlatformAdmin];
    let admin = auth::encode_resource_delegation(&key, &session, None, timestamp)?;
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &access,
            Some(&admin),
            "/api/v1/resource/credits/operations",
            &grant,
            "http-admin-grant",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let mut nonmember_session = session.clone();
    nonmember_session.roles = vec![PlatformRole::Student];
    let nonmember = auth::encode_resource_delegation(&key, &nonmember_session, None, timestamp)?;
    for path in [
        format!("/api/v1/projects/{project}/credits"),
        format!("/api/v1/projects/{project}/credits/ledger"),
        format!("/api/v1/projects/{project}/credits/holds"),
    ] {
        let response = router
            .clone()
            .oneshot(credit_read_request(&access, Some(&member), &path)?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let response = router
            .clone()
            .oneshot(credit_read_request(&access, Some(&nonmember), &path)?)
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = router
            .clone()
            .oneshot(credit_read_request(&access, Some(&admin), &path)?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let hold = serde_json::to_value(CreditHoldRequest {
        project_id: project,
        request_id: request.id,
        business_key: "http-cost".into(),
        amount: FixedDecimal::parse("3.000000")?,
    })?;
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &access,
            None,
            "/internal/v1/credits/holds",
            &hold,
            "http-gateway-hold",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let missing = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ENVIRONMENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.usage.record"],
    )?;
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &missing,
            None,
            "/internal/v1/credits/holds",
            &hold,
            "http-missing-scope",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let env = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ENVIRONMENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.credits.hold", "resource.credits.resolve"],
    )?;
    let grant_path = format!("/internal/v1/environment-credit-grants/{}", lease.id);
    for (client, permissions, expected) in [
        (
            RESOURCE_ENVIRONMENT_CLIENT_ID,
            vec!["resource.environment.resolve"],
            StatusCode::OK,
        ),
        (
            RESOURCE_ACCESS_CLIENT_ID,
            vec!["resource.environment.resolve"],
            StatusCode::FORBIDDEN,
        ),
        (
            RESOURCE_AGENT_CLIENT_ID,
            vec!["resource.environment.resolve"],
            StatusCode::FORBIDDEN,
        ),
        (
            RESOURCE_ENVIRONMENT_CLIENT_ID,
            vec!["resource.usage.record"],
            StatusCode::FORBIDDEN,
        ),
    ] {
        let token = signed_resource_token(
            &authority.material,
            &authority.issuer,
            client,
            RESOURCE_AUTH_AUDIENCE,
            &permissions,
        )?;
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&grant_path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let grant: contracts::resource::environment_funding::EnvironmentCreditGrant =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
            assert_eq!(grant.request_id, request.id);
            assert_eq!(grant.lease_id, lease.id);
            assert_eq!(grant.lease_revision, lease.revision);
            assert_eq!(grant.hold.project_id, project);
            assert!(grant.can_authorize_execution);
        }
    }
    let anonymous = router
        .clone()
        .oneshot(Request::builder().uri(&grant_path).body(Body::empty())?)
        .await?;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let mut invalid_amount = hold.clone();
    invalid_amount["amount"] = json!("1.0");
    let malformed = router
        .clone()
        .oneshot(credit_http_request(
            &env,
            None,
            "/internal/v1/credits/holds",
            &invalid_amount,
            "http-invalid-amount",
        )?)
        .await?;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let problem: contracts::ProblemDetails =
        serde_json::from_slice(&to_bytes(malformed.into_body(), 1024 * 1024).await?)?;
    assert_eq!(problem.diagnostic_code.as_str(), "LW_CREDITS_INVALID");
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &env,
            None,
            "/internal/v1/credits/holds",
            &hold,
            "http-owner-hold",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let saved: CreditHold =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    let other = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_AGENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.credits.resolve"],
    )?;
    let path = format!("/internal/v1/credits/holds/{}/resolve", saved.id);
    let release = json!({"action":"release","reason":"cleanup confirmed"});
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &other,
            None,
            &path,
            &release,
            "http-other-owner",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = router
        .oneshot(credit_http_request(
            &env,
            None,
            &path,
            &release,
            "http-owner-release",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        resource_service::credits::PgCreditStore::new(pool)
            .account(project)
            .await?
            .available
            .as_str(),
        "5.000000"
    );
    Ok(())
}
fn credit_read_request(
    token: &str,
    delegation: Option<&str>,
    path: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(delegation) = delegation {
        request = request.header("x-labweaver-resource-delegation", delegation);
    }
    Ok(request.body(Body::empty())?)
}
fn credit_http_request(
    token: &str,
    delegation: Option<&str>,
    path: &str,
    body: &Value,
    key: &str,
) -> Result<Request<Body>, Box<dyn std::error::Error>> {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", key);
    if let Some(delegation) = delegation {
        request = request.header("x-labweaver-resource-delegation", delegation);
    }
    Ok(request.body(Body::from(serde_json::to_vec(body)?))?)
}

#[tokio::test]
async fn estimated_cost_http_uses_signed_user_preview_and_exact_service_scope()
-> Result<(), Box<dyn std::error::Error>> {
    use contracts::resource::costing::{EstimatedCreditHoldRequest, ResourceCostEstimateRequest};
    use contracts::resource::credits::CreditAdminOperation;
    let (_container, pool) = migrated_pool().await?;
    let authority =
        spawn_resource_auth_authority(resource_signing_material("estimate-auth")?).await?;
    let verifier = build_resource_verifier(&authority.issuer).await?;
    let store = PgResourceStore::new(pool.clone());
    let project = ProjectId::new();
    let actor = ActorId::new();
    let now = store.current_time().await?;
    let (request, _lease) =
        create_allocating_request(&store, now, project, actor, "estimate-http-work").await?;
    for unit in [
        ResourceBillingUnit::CpuMillicoreSecond,
        ResourceBillingUnit::MemoryByteSecond,
        ResourceBillingUnit::StorageByteSecond,
    ] {
        store
            .create_rate(
                &Uuid::now_v7().to_string(),
                &CreateResourceRateRequest {
                    builder_binding: None,
                    model_binding: None,
                    max_preauthorization: None,
                    unit,
                    unit_quantity: 1,
                    gpu_class: None,
                    gpu_mode: None,
                    unit_price: Money {
                        currency: "CREDITS".into(),
                        amount: FixedDecimal::parse("1.000000")?,
                    },
                    effective_from: now,
                    effective_until: None,
                },
            )
            .await?;
    }
    let from = UtcTimestamp::from_utc(now.get() + time::Duration::minutes(1))?;
    let until = UtcTimestamp::from_utc(
        from.get() + time::Duration::seconds(i64::try_from(request.requested_duration_seconds)?),
    )?;
    let input = ResourceCostEstimateRequest {
        resources: request.requested_resources.clone(),
        compute_from: from,
        compute_until: until,
        storage_from: from,
        storage_until: until,
    };
    let quote = store.estimate_cost(project, &input).await?;
    resource_service::credits::PgCreditStore::new(pool.clone())
        .admin(
            "http-estimate-grant",
            actor,
            &[PlatformRole::PlatformAdmin],
            &CreditAdminOperation::Grant {
                project_id: project,
                amount: quote.total.amount.clone(),
                reason: "synthetic estimate allowance".into(),
            },
        )
        .await?;
    let key = [9_u8; 32];
    let state = resource_service::api::ResourceApiState::new(store)
        .with_service_verifier(Arc::new(verifier))
        .with_access_service_client_id(RESOURCE_ACCESS_CLIENT_ID.into())
        .with_environment_service_client_id(RESOURCE_ENVIRONMENT_CLIENT_ID.into())
        .with_task_service_client_ids(
            [
                RESOURCE_AGENT_CLIENT_ID.into(),
                RESOURCE_EVALUATION_CLIENT_ID.into(),
            ]
            .into_iter()
            .collect(),
        );
    let router = resource_service::api::with_delegation(
        resource_service::api::resource_api_router(state),
        Arc::new(key.to_vec()),
    );
    let access = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ACCESS_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.api.invoke", "resource.credits.hold"],
    )?;
    let env = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ENVIRONMENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.credits.hold"],
    )?;
    let agent = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_AGENT_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.credits.hold"],
    )?;
    let timestamp = time::OffsetDateTime::now_utc();
    let session = auth::BffSession {
        session_id: Uuid::now_v7(),
        actor_id: actor.as_uuid(),
        roles: vec![PlatformRole::Student],
        authorization_revision: 1,
        expires_at: timestamp + time::Duration::minutes(5),
        idle_expires_at: timestamp + time::Duration::minutes(5),
        csrf_token: auth::CsrfToken::from_secret("synthetic-estimate-csrf".into()),
    };
    let delegation = auth::encode_resource_delegation(&key, &session, Some(project), timestamp)?;
    let preview_path = format!("/api/v1/projects/{project}/resource-cost-estimate");
    let response = router
        .clone()
        .oneshot(credit_http_request(
            &access,
            Some(&delegation),
            &preview_path,
            &serde_json::to_value(&input)?,
            "preview",
        )?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let preview: contracts::resource::costing::ResourceCostEstimate =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    assert_eq!(preview, quote);
    let body = serde_json::to_value(EstimatedCreditHoldRequest {
        request_id: request.id,
        expected_estimate: preview,
    })?;
    for (token, expected) in [
        (&access, StatusCode::FORBIDDEN),
        (&agent, StatusCode::FORBIDDEN),
        (&env, StatusCode::OK),
    ] {
        let response = router
            .clone()
            .oneshot(credit_http_request(
                token,
                None,
                "/internal/v1/credits/estimated-holds",
                &body,
                "estimated-http-hold",
            )?)
            .await?;
        assert_eq!(response.status(), expected);
    }
    let malformed = router
        .oneshot(credit_http_request(
            &env,
            None,
            "/internal/v1/credits/estimated-holds",
            &json!({"amount":"1.000000"}),
            "bad-estimate",
        )?)
        .await?;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    Ok(())
}

// Real TCP Resource routes, signed service JWT and signed BFF delegation; only OIDC is external.
struct MutationHttpFixture {
    _database: testcontainers::ContainerAsync<Postgres>,
    _authority: ResourceAuthAuthority,
    pool: sqlx::PgPool,
    store: PgResourceStore,
    request: ResourceRequest,
    client: reqwest::Client,
    base: String,
    token: String,
    delegation: String,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for MutationHttpFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl MutationHttpFixture {
    fn post(&self, path: &str, key: &str, body: &Value) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("x-labweaver-resource-delegation", &self.delegation)
            .header("idempotency-key", key)
            .json(body)
    }
    fn approval(&self) -> Value {
        json!({"expectedRevision":1,"providerBinding":"kubernetes-standard",
            "resources":self.request.requested_resources,"durationSeconds":600,"reason":"isolated HTTP approval"})
    }
    async fn activate(
        &self,
    ) -> Result<contracts::resource::ResourceLease, Box<dyn std::error::Error>> {
        let response = self
            .post(
                &format!("/api/v1/resource-requests/{}/approve", self.request.id),
                "initial-approval",
                &self.approval(),
            )
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let accepted: contracts::http::ResourceOperationAccepted = response.json().await?;
        let lease = accepted.lease_id.ok_or("accepted lease")?;
        self.store
            .claim_next_capacity_shell()
            .await?
            .ok_or("capacity claim")?;
        let now = self.store.current_time().await?;
        Ok(self
            .store
            .activate_lease(
                lease,
                Revision::new(1)?,
                now,
                UtcTimestamp::from_utc(now.get() + time::Duration::seconds(60))?,
                self.request.requester_id,
                "http-fixture-activate",
            )
            .await?)
    }
}
async fn seed_runtime_projection(
    pool: &sqlx::PgPool,
    request: &ResourceRequest,
    now: UtcTimestamp,
) -> Result<(), Box<dyn std::error::Error>> {
    let ResourceTarget::Environment {
        release_id,
        release_version,
        ..
    } = request.target
    else {
        return Err("runtime projection requires Environment target".into());
    };
    let candidate_id = CandidateId::new();
    let run_id = AgentRunId::new();
    let candidate_revision = Revision::new(1)?;
    let spec: EnvironmentSpec = serde_json::from_value(json!({
        "apiVersion":"environment.labweaver.io/v1","kind":"EnvironmentSpec","name":"code-server","class":"work",
        "resources":{"cpuMillicores":1000,"memoryBytes":1_073_741_824,"storageBytes":1_073_741_824},"network":{"mode":"deny_all"},
        "entries":[{"name":"code-server","protocol":"https","servicePort":8080}],
        "security":{"runAsUser":null,"readOnlyRootFilesystem":false,"allowPrivilegeEscalation":false,"publicExposurePolicy":"deny","securityProfileBinding":"restricted-v1"},
        "runtime":{"kind":"container","provider_binding":"container-primary-v1","build_context":{"artifactId":ArtifactId::new(),"storeBinding":"approved-context-v1","objectVersion":"version-1","sizeBytes":7,"mediaType":"application/vnd.oci.image.layer.v1.tar+gzip"},"service_port":8080},
        "retention":{"policyId":ApprovalId::new(),"policyRevision":1,"class":"run_evidence","retainUntil":"2030-08-16T08:00:00.000Z","disposition":"delete"}
    }))?;
    let candidate = EnvironmentCandidate {
        id: candidate_id,
        run_id,
        project_id: request.project_id,
        course_id: request.course_id,
        revision: candidate_revision,
        spec,
        policy_revision: Revision::new(1)?,
        model: "fixture-provider-v1".into(),
        created_at: now,
    };
    candidate.validate()?;
    let release = EnvironmentTemplateRelease {
        id: release_id,
        project_id: request.project_id,
        course_id: request.course_id,
        version: release_version,
        candidate_id: Some(candidate_id),
        agent_run_id: Some(run_id),
        candidate_revision: Some(candidate_revision),
        runtime_kind: RuntimeKind::Container,
        approval: Some(CandidateApproval {
            id: ApprovalId::new(),
            candidate_id,
            candidate_revision,
            policy_revision: Revision::new(1)?,
            trust_revision: Revision::new(1)?,
            actor_id: request.requester_id,
            decision: CandidateDecision::Approved,
            reason: "fixture".into(),
            decided_at: now,
        }),
        manual_approval: None,
        artifact: ImageArtifact::Container {
            id: ImageArtifactId::new(),
            build_request_id: BuildRequestId::new(),
            repository: "registry.invalid/fixture".into(),
            digest: format!("sha256:{}", Sha256Digest::of_bytes(b"fixture-image")),
        },
        published_by: request.requester_id,
        published_at: now,
    };
    release.validate()?;
    let desired = PlatformConfigurationDesired::default();
    let configuration_sha256 = Sha256Digest::of_canonical(&desired)?.to_string();
    let applied = PlatformConfigurationVersion {
        revision: Revision::new(1)?,
        configuration: desired,
        configuration_sha256,
        created_by: request.requester_id,
        created_at: now,
    };
    let status = PlatformConfigurationStatus {
        revision: 1,
        applied: Some(applied),
        applied_state: PlatformConfigurationAppliedState::Verified,
        ..Default::default()
    };
    // Exercise the actual view definitions and their source tables, not substitute projections.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let catalog = persistence::MigrationCatalog::load(&root.join("catalog.yaml"))?;
    sqlx::raw_sql("CREATE ROLE lw_control_runtime; CREATE SCHEMA access; CREATE SCHEMA control")
        .execute(pool)
        .await?;
    let mut connection = pool.acquire().await?;
    for name in [persistence::Domain::Access, persistence::Domain::Control] {
        let search_path = match name {
            persistence::Domain::Access => "SET search_path TO access, pg_catalog",
            _ => "SET search_path TO control, pg_catalog",
        };
        sqlx::query(search_path).execute(&mut *connection).await?;
        let domain = catalog
            .domains
            .iter()
            .find(|domain| domain.name == name)
            .ok_or("domain missing")?;
        for migration in &domain.migrations {
            let sql = persistence::MigrationCatalog::read_verified_sql(&root, migration)?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(&mut *connection)
                .await?;
        }
    }
    sqlx::query("RESET search_path")
        .execute(&mut *connection)
        .await?;
    drop(connection);
    sqlx::query("INSERT INTO access.actors(actor_id,issuer,subject_sha256) VALUES($1,'https://fixture.invalid',$2)")
        .bind(request.requester_id.as_uuid()).bind(Sha256Digest::of_bytes(b"fixture-actor").to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO control.project_memberships(project_id,actor_id,role,state,object_role,revision) VALUES($1,$2,'teacher','active','owner',1)")
        .bind(request.project_id.as_uuid()).bind(request.requester_id.as_uuid()).execute(pool).await?;
    if let Some(course_id) = request.course_id {
        sqlx::query("INSERT INTO control.course_memberships(course_id,actor_id,role,state,revision,object_role) VALUES($1,$2,'teacher','active',1,'instructor')")
            .bind(course_id.as_uuid()).bind(request.requester_id.as_uuid()).execute(pool).await?;
    }
    let spec_sha256 = Sha256Digest::of_canonical(&candidate.spec)?.to_string();
    sqlx::query("INSERT INTO control.candidates(candidate_id,candidate_kind,course_id,project_id,revision,state,content_sha256,contract) VALUES($1,'environment',$2,$3,$4,'validated',$5,$6)")
        .bind(candidate.id.as_uuid()).bind(request.course_id.map(CourseId::as_uuid)).bind(request.project_id.as_uuid()).bind(i64::try_from(candidate.revision.get())?).bind(&spec_sha256).bind(serde_json::to_value(&candidate)?).execute(pool).await?;
    sqlx::query("INSERT INTO control.environment_template_releases(release_id,version,project_id,course_id,environment_candidate_id,candidate_revision,spec_sha256,contract,published_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(release_id.as_uuid()).bind(i64::try_from(release_version)?).bind(request.project_id.as_uuid()).bind(request.course_id.map(CourseId::as_uuid)).bind(candidate.id.as_uuid()).bind(i64::try_from(candidate.revision.get())?).bind(spec_sha256).bind(serde_json::to_value(&release)?).bind(now.get()).execute(pool).await?;
    sqlx::query("INSERT INTO control.platform_configuration_state(singleton,revision,contract) VALUES(true,1,$1) ON CONFLICT(singleton) DO UPDATE SET revision=1,contract=excluded.contract")
        .bind(serde_json::to_value(status)?).execute(pool).await?;
    Ok(())
}
async fn mutation_http_fixture() -> Result<MutationHttpFixture, Box<dyn std::error::Error>> {
    mutation_http_fixture_with_projection(true).await
}

#[tokio::test]
async fn environment_approval_without_runtime_projection_has_no_financial_side_effects()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = mutation_http_fixture_with_projection(false).await?;
    let path = format!("/api/v1/resource-requests/{}/approve", fixture.request.id);
    let response = fixture
        .post(&path, "missing-runtime-projection", &fixture.approval())
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let problem: contracts::ProblemDetails = response.json().await?;
    assert_eq!(
        problem.diagnostic_code.as_str(),
        "LW_RUNTIME_AUTHORIZATION_INPUT_UNAVAILABLE"
    );
    assert_eq!(mutation_counts(&fixture.pool).await?, (0, 0, 0, 0, 0, 0));
    let account = resource_service::credits::PgCreditStore::new(fixture.pool.clone())
        .account(fixture.request.project_id)
        .await?;
    assert_eq!(account.spent, FixedDecimal::parse("0.000000")?);
    Ok(())
}

async fn mutation_http_fixture_with_projection(
    seed_projection: bool,
) -> Result<MutationHttpFixture, Box<dyn std::error::Error>> {
    let (database, pool) = migrated_pool().await?;
    let authority =
        spawn_resource_auth_authority(resource_signing_material("mutation-http")?).await?;
    let verifier = build_resource_verifier(&authority.issuer).await?;
    let store = PgResourceStore::new(pool.clone())
        .with_environment_credit_owner(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let now = store.current_time().await?;
    let mut request = outbox_request()?;
    request.created_at = now;
    request.updated_at = now;
    request.request_key = Uuid::now_v7().to_string();
    request.requested_resources = WorkloadResources {
        cpu_millicores: 1000,
        memory_bytes: 1,
        storage_bytes: 1,
        gpu: None,
    };
    request.requested_duration_seconds = 600;
    store
        .create(&Uuid::now_v7().to_string(), &request, "http-fixture-create")
        .await?;
    if seed_projection {
        seed_runtime_projection(&pool, &request, now).await?;
    }
    for (unit, unit_quantity, amount) in [
        (ResourceBillingUnit::CpuMillicoreSecond, 1000, "1.000000"),
        (ResourceBillingUnit::MemoryByteSecond, 1, "0.000000"),
        (ResourceBillingUnit::StorageByteSecond, 1, "0.000000"),
    ] {
        store
            .create_rate(
                &Uuid::now_v7().to_string(),
                &CreateResourceRateRequest {
                    unit,
                    unit_quantity,
                    gpu_class: None,
                    gpu_mode: None,
                    builder_binding: None,
                    model_binding: None,
                    max_preauthorization: None,
                    unit_price: Money {
                        currency: "CREDITS".into(),
                        amount: FixedDecimal::parse(amount)?,
                    },
                    effective_from: UtcTimestamp::from_utc(now.get() - time::Duration::hours(1))?,
                    effective_until: None,
                },
            )
            .await?;
    }
    if seed_projection {
        resource_service::credits::PgCreditStore::new(pool.clone())
            .admin(
                "http-fixture-grant",
                request.requester_id,
                &[PlatformRole::PlatformAdmin],
                &contracts::resource::credits::CreditAdminOperation::Grant {
                    project_id: request.project_id,
                    amount: FixedDecimal::parse("1000.000000")?,
                    reason: "isolated synthetic allowance".into(),
                },
            )
            .await?;
    }
    let key = [9_u8; 32];
    let session = auth::BffSession {
        session_id: Uuid::now_v7(),
        actor_id: request.requester_id.as_uuid(),
        roles: vec![PlatformRole::PlatformAdmin],
        authorization_revision: 1,
        expires_at: now.get() + time::Duration::minutes(5),
        idle_expires_at: now.get() + time::Duration::minutes(5),
        csrf_token: auth::CsrfToken::from_secret("synthetic-mutation-http".into()),
    };
    let delegation =
        auth::encode_resource_delegation(&key, &session, Some(request.project_id), now.get())?;
    let token = signed_resource_token(
        &authority.material,
        &authority.issuer,
        RESOURCE_ACCESS_CLIENT_ID,
        RESOURCE_AUTH_AUDIENCE,
        &["resource.api.invoke"],
    )?;
    let state = resource_service::api::ResourceApiState::new(store.clone())
        .with_service_verifier(Arc::new(verifier))
        .with_access_service_client_id(RESOURCE_ACCESS_CLIENT_ID.into())
        .with_environment_service_client_id(RESOURCE_ENVIRONMENT_CLIENT_ID.into());
    let router = resource_service::api::with_delegation(
        resource_service::api::resource_api_router(state),
        Arc::new(key.to_vec()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(MutationHttpFixture {
        _database: database,
        _authority: authority,
        pool,
        store,
        request,
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?,
        base,
        token,
        delegation,
        server,
    })
}
async fn mutation_counts(
    pool: &sqlx::PgPool,
) -> Result<(i64, i64, i64, i64, i64, i64), sqlx::Error> {
    sqlx::query_as("SELECT (SELECT count(*) FROM resource.resource_approvals),(SELECT count(*) FROM resource.capacity_claims),(SELECT count(*) FROM resource.resource_leases),(SELECT count(*) FROM resource.credit_holds),(SELECT count(*) FROM resource.credit_ledger_entries),(SELECT count(*) FROM resource.environment_credit_windows)").fetch_one(pool).await
}
async fn wait_for_http_waiters(
    pool: &sqlx::PgPool,
    blocker: i32,
    count: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "WITH RECURSIVE blocked(pid) AS (SELECT pid FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)) UNION SELECT a.pid FROM pg_stat_activity a JOIN blocked b ON b.pid=ANY(pg_blocking_pids(a.pid))) SELECT count(DISTINCT pid) FROM blocked",
            )
            .bind(blocker)
            .fetch_one(pool)
            .await?;
            if waiting >= count {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn http_renewal_lost_response_delayed_retry_replays_original_etag_and_funds()
-> Result<(), Box<dyn std::error::Error>> {
    let f = mutation_http_fixture().await?;
    let active = f.activate().await?;
    let path = format!("/api/v1/resource-leases/{}/renew", active.id);
    let input = json!({"expectedRevision":active.revision,"durationSeconds":120,"reason":"isolated duration renewal"});
    let first = f.post(&path, "lost-renewal", &input).send().await?;
    assert_eq!(first.status(), StatusCode::OK);
    let etag = first
        .headers()
        .get(header::ETAG)
        .ok_or("renewal ETag")?
        .clone();
    drop(first); // First response body is lost after the database commit.
    let committed = f.store.load_lease(active.id).await?;
    let credits = resource_service::credits::PgCreditStore::new(f.pool.clone());
    let balance = credits.account(f.request.project_id).await?;
    let counts = mutation_counts(&f.pool).await?;
    let until = f.store.current_time().await?.get() + time::Duration::milliseconds(60);
    while f.store.current_time().await?.get() < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let retry = f.post(&path, "lost-renewal", &input).send().await?;
    assert_eq!(
        retry.status(),
        StatusCode::OK,
        "same duration body/key must replay after clock advancement"
    );
    assert_eq!(retry.headers().get(header::ETAG), Some(&etag));
    assert_eq!(
        retry.json::<contracts::resource::ResourceLease>().await?,
        committed
    );
    for changed in [
        json!({"durationSeconds":121}),
        json!({"expectedRevision":committed.revision}),
        json!({"reason":"different reason"}),
    ] {
        let mut other = input.clone();
        for (k, v) in changed.as_object().ok_or("changed body")? {
            other[k] = v.clone();
        }
        assert_eq!(
            f.post(&path, "lost-renewal", &other).send().await?.status(),
            StatusCode::CONFLICT
        );
    }
    assert_eq!(mutation_counts(&f.pool).await?, counts);
    assert_eq!(credits.account(f.request.project_id).await?, balance);
    assert_eq!(f.store.load_lease(active.id).await?, committed);
    eprintln!(
        "synthetic renewal committed receipt: {} ETag={etag:?} rowCounts={counts:?}",
        serde_json::to_string(&committed)?
    );
    Ok(())
}
#[tokio::test]
async fn http_renewal_same_key_concurrent_requests_change_hold_and_lease_once()
-> Result<(), Box<dyn std::error::Error>> {
    let f = mutation_http_fixture().await?;
    let active = f.activate().await?;
    let before = mutation_counts(&f.pool).await?;
    let original_grant = f
        .store
        .environment_credit_grant(RESOURCE_ENVIRONMENT_CLIENT_ID, active.id)
        .await?;
    let credits = resource_service::credits::PgCreditStore::new(f.pool.clone());
    let original_balance = credits.account(f.request.project_id).await?;
    let path = format!("/api/v1/resource-leases/{}/renew", active.id);
    let input = json!({"expectedRevision":active.revision,"durationSeconds":120,"reason":"concurrent renewal"});
    let mut guard = f.pool.begin().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await?;
    sqlx::query("SELECT lease_id FROM resource.resource_leases WHERE lease_id=$1 FOR UPDATE")
        .bind(active.id.as_uuid())
        .execute(&mut *guard)
        .await?;
    let first = f.post(&path, "same-key-renewal", &input);
    let a = tokio::spawn(async move { first.send().await });
    wait_for_http_waiters(&f.pool, pid, 1).await?;
    tokio::time::sleep(Duration::from_millis(60)).await;
    let second = f.post(&path, "same-key-renewal", &input);
    let b = tokio::spawn(async move { second.send().await });
    wait_for_http_waiters(&f.pool, pid, 2).await?;
    guard.commit().await?;
    let one = a.await??;
    let two = b.await??;
    assert_eq!(one.status(), StatusCode::OK);
    assert_eq!(two.status(), StatusCode::OK);
    assert_eq!(
        one.headers().get(header::ETAG),
        two.headers().get(header::ETAG)
    );
    let actual = one.json::<contracts::resource::ResourceLease>().await?;
    assert_eq!(
        two.json::<contracts::resource::ResourceLease>().await?,
        actual
    );
    assert_eq!(f.store.load_lease(active.id).await?, actual);
    let after = mutation_counts(&f.pool).await?;
    assert_eq!(
        after,
        (
            before.0,
            before.1,
            before.2,
            before.3,
            before.4 + 1,
            before.5 + 1
        )
    );
    let grant = f
        .store
        .environment_credit_grant(RESOURCE_ENVIRONMENT_CLIENT_ID, active.id)
        .await?;
    assert_eq!(grant.lease_revision, actual.revision);
    assert_eq!(grant.hold.id, original_grant.hold.id);
    assert_eq!(actual.revision.get(), active.revision.get() + 1);
    let balance = credits.account(f.request.project_id).await?;
    assert_eq!(balance.reserved, grant.hold.remaining);
    assert!(balance.reserved.scaled() > original_balance.reserved.scaled());
    assert_eq!(balance.spent, original_balance.spent);
    assert_eq!(balance.balance, original_balance.balance);
    assert_eq!(grant.covered_until, actual.expires_at.ok_or("expiry")?);
    Ok(())
}
#[tokio::test]
async fn http_approval_lost_response_retry_returns_committed_lease_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    let f = mutation_http_fixture().await?;
    let path = format!("/api/v1/resource-requests/{}/approve", f.request.id);
    let input = f.approval();
    let first = f.post(&path, "lost-approval", &input).send().await?;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    drop(first);
    let counts = mutation_counts(&f.pool).await?;
    let actual: Uuid =
        sqlx::query_scalar("SELECT lease_id FROM resource.resource_leases WHERE request_id=$1")
            .bind(f.request.id.as_uuid())
            .fetch_one(&f.pool)
            .await?;
    let retry = f.post(&path, "lost-approval", &input).send().await?;
    assert_eq!(
        retry.status(),
        StatusCode::ACCEPTED,
        "successful approval replay must pass the revision fence"
    );
    let accepted = retry
        .json::<contracts::http::ResourceOperationAccepted>()
        .await?;
    let persisted:Value=sqlx::query_scalar("SELECT result FROM resource.idempotency_ledger WHERE operation='approve_resource_request' AND idempotency_key='lost-approval'").fetch_one(&f.pool).await?;
    assert_eq!(
        accepted,
        serde_json::from_value::<contracts::http::ResourceOperationAccepted>(persisted)?
    );
    assert_eq!(
        f.post(&path, "fresh-stale-approval", &input)
            .send()
            .await?
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    let now = f.store.current_time().await?;
    let student = auth::BffSession {
        session_id: Uuid::now_v7(),
        actor_id: f.request.requester_id.as_uuid(),
        roles: vec![PlatformRole::Student],
        authorization_revision: 1,
        expires_at: now.get() + time::Duration::minutes(5),
        idle_expires_at: now.get() + time::Duration::minutes(5),
        csrf_token: auth::CsrfToken::from_secret("synthetic-denied-replay".into()),
    };
    let denied = auth::encode_resource_delegation(
        &[9_u8; 32],
        &student,
        Some(f.request.project_id),
        now.get(),
    )?;
    assert_eq!(
        f.client
            .post(format!("{}{path}", f.base))
            .bearer_auth(&f.token)
            .header("x-labweaver-resource-delegation", denied)
            .header("idempotency-key", "lost-approval")
            .json(&input)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    assert_eq!(accepted.lease_id.ok_or("lease")?.as_uuid(), actual);
    assert_eq!(accepted.revision, Revision::new(2)?);
    for changed in [
        json!({"durationSeconds":601}),
        json!({"expectedRevision":2}),
        json!({"reason":"different decision"}),
    ] {
        let mut other = input.clone();
        for (k, v) in changed.as_object().ok_or("changed body")? {
            other[k] = v.clone();
        }
        assert_eq!(
            f.post(&path, "lost-approval", &other)
                .send()
                .await?
                .status(),
            StatusCode::CONFLICT
        );
    }
    assert_eq!(mutation_counts(&f.pool).await?, counts);
    assert_eq!(counts.0, 1);
    assert_eq!(counts.1, 1);
    assert_eq!(counts.2, 1);
    assert_eq!(counts.3, 0);
    eprintln!(
        "synthetic approval persisted receipt: {} rowCounts={counts:?}",
        serde_json::to_string(&accepted)?
    );
    Ok(())
}
#[tokio::test]
async fn http_approval_barrier_replays_one_real_lease_to_both_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let f = mutation_http_fixture().await?;
    let path = format!("/api/v1/resource-requests/{}/approve", f.request.id);
    let input = f.approval();
    let before = mutation_counts(&f.pool).await?;
    let mut guard = f.pool.begin().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await?;
    sqlx::query("SELECT request_id FROM resource.resource_requests WHERE request_id=$1 FOR UPDATE")
        .bind(f.request.id.as_uuid())
        .execute(&mut *guard)
        .await?;
    let first = f.post(&path, "same-key-approval", &input);
    let a = tokio::spawn(async move { first.send().await });
    wait_for_http_waiters(&f.pool, pid, 1).await?;
    let second = f.post(&path, "same-key-approval", &input);
    let b = tokio::spawn(async move { second.send().await });
    wait_for_http_waiters(&f.pool, pid, 2).await?;
    guard.commit().await?;
    let one = a.await??;
    let two = b.await??;
    assert_eq!(one.status(), StatusCode::ACCEPTED);
    assert_eq!(two.status(), StatusCode::ACCEPTED);
    let first = one
        .json::<contracts::http::ResourceOperationAccepted>()
        .await?;
    let second = two
        .json::<contracts::http::ResourceOperationAccepted>()
        .await?;
    assert_eq!(
        first, second,
        "both successful receipts must contain the committed lease ID"
    );
    let lease = first.lease_id.ok_or("accepted lease")?;
    assert_eq!(f.store.load_lease(lease).await?.request_id, f.request.id);
    let after = mutation_counts(&f.pool).await?;
    assert_eq!(
        after,
        (
            before.0 + 1,
            before.1 + 1,
            before.2 + 1,
            before.3,
            before.4,
            before.5
        )
    );
    Ok(())
}

#[tokio::test]
async fn http_approval_legacy_request_json_replays_original_approval_version()
-> Result<(), Box<dyn std::error::Error>> {
    let f = mutation_http_fixture().await?;
    let path = format!("/api/v1/resource-requests/{}/approve", f.request.id);
    let body = f.approval();
    let first = f.post(&path, "legacy-approval", &body).send().await?;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let original = first
        .json::<contracts::http::ResourceOperationAccepted>()
        .await?;
    let legacy = f.store.load(f.request.id).await?;
    let legacy_json = serde_json::to_value(&legacy)?;
    // Seed exactly the previous completed-result shape; preserve its stable hash and all facts.
    sqlx::query("UPDATE resource.idempotency_ledger SET result=$1 WHERE operation='approve_resource_request' AND idempotency_key='legacy-approval'").bind(&legacy_json).execute(&f.pool).await?;
    // A later approval for the same request must not replace the original version during replay.
    let old: Value =
        sqlx::query_scalar("SELECT contract FROM resource.resource_approvals WHERE request_id=$1")
            .bind(f.request.id.as_uuid())
            .fetch_one(&f.pool)
            .await?;
    let mut later: ResourceApproval = serde_json::from_value(old)?;
    later.id = ResourceApprovalId::new();
    later.request_revision = Revision::new(9)?;
    sqlx::query("INSERT INTO resource.resource_approvals(approval_id,request_id,request_revision,approver_id,provider_binding,approved_cpu_millicores,approved_memory_bytes,approved_storage_bytes,approved_duration_seconds,reason,valid_until,created_at,contract) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(later.id.as_uuid()).bind(later.request_id.as_uuid()).bind(i64::try_from(later.request_revision.get())?).bind(later.approver_id.as_uuid()).bind(&later.provider_binding)
        .bind(i32::try_from(later.approved_resources.cpu_millicores)?).bind(i64::try_from(later.approved_resources.memory_bytes)?).bind(i64::try_from(later.approved_resources.storage_bytes)?)
        .bind(i64::try_from(later.approved_duration_seconds)?).bind(&later.reason).bind(later.valid_until.get()).bind(later.created_at.get()).bind(serde_json::to_value(&later)?).execute(&f.pool).await?;
    let before = mutation_counts(&f.pool).await?;
    let retry = f.post(&path, "legacy-approval", &body).send().await?;
    assert_eq!(
        retry.status(),
        StatusCode::ACCEPTED,
        "old ResourceRequest JSON must replay without 500"
    );
    assert_eq!(
        retry
            .json::<contracts::http::ResourceOperationAccepted>()
            .await?,
        original
    );
    assert_eq!(
        f.store
            .load_lease(original.lease_id.ok_or("original lease")?)
            .await?
            .request_id,
        legacy.id
    );
    assert_eq!(mutation_counts(&f.pool).await?, before);
    assert_eq!(sqlx::query_scalar::<_,Value>("SELECT result FROM resource.idempotency_ledger WHERE operation='approve_resource_request' AND idempotency_key='legacy-approval'").fetch_one(&f.pool).await?,legacy_json);
    // If the exact historical approval link is unavailable, do not substitute a current lease.
    sqlx::query("UPDATE resource.resource_approvals SET request_revision=10,contract=jsonb_set(contract,'{requestRevision}','10') WHERE approval_id=(SELECT approval_id FROM resource.capacity_claims WHERE claim_id=(SELECT claim_id FROM resource.resource_leases WHERE lease_id=$1))")
        .bind(original.lease_id.ok_or("original lease")?.as_uuid()).execute(&f.pool).await?;
    let denied = f.post(&path, "legacy-approval", &body).send().await?;
    assert_eq!(denied.status(), StatusCode::CONFLICT);
    let problem: contracts::ProblemDetails = denied.json().await?;
    assert_eq!(
        problem.diagnostic_code.as_str(),
        "LW_RESOURCE_ALLOCATION_MISMATCH"
    );
    assert_eq!(mutation_counts(&f.pool).await?, before);
    assert_eq!(sqlx::query_scalar::<_,Value>("SELECT result FROM resource.idempotency_ledger WHERE operation='approve_resource_request' AND idempotency_key='legacy-approval'").fetch_one(&f.pool).await?,legacy_json);
    eprintln!(
        "synthetic legacy approval original receipt: {} legacyRevision={} rowCounts={before:?}",
        serde_json::to_string(&original)?,
        legacy.revision.get()
    );
    Ok(())
}

#[tokio::test]
async fn retained_storage_migration_replays_on_real_postgres()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let catalog = persistence::MigrationCatalog::load(&root.join("catalog.yaml"))?;
    let resource = catalog
        .domains
        .iter()
        .find(|domain| domain.name == persistence::Domain::Resource)
        .ok_or("resource catalog")?;
    let migration = resource
        .migrations
        .iter()
        .find(|migration| migration.id == 26)
        .ok_or("retained storage migration")?;
    let sql = persistence::MigrationCatalog::read_verified_sql(&root, migration)?;
    for _ in 0..2 {
        sqlx::raw_sql(sqlx::AssertSqlSafe(&*sql))
            .execute(&pool)
            .await?;
    }
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM information_schema.columns WHERE table_schema='resource' AND table_name='capacity_claims' AND column_name IN ('compute_released','storage_released')").fetch_one(&pool).await?, 2);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM information_schema.tables WHERE table_schema='resource' AND table_name IN ('retained_storage_intervals','environment_cleanup_fences','retained_storage_platform_costs')").fetch_one(&pool).await?, 3);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM information_schema.columns WHERE table_schema='resource' AND table_name='retained_storage_intervals' AND column_name IN ('settlement_attempts','settlement_next_attempt_at')").fetch_one(&pool).await?, 2);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_indexes WHERE schemaname='resource' AND indexname='retained_storage_settlement_due'").fetch_one(&pool).await?, 1);
    Ok(())
}

async fn assert_retained_disk_consumer(
    reactivated: bool,
    arrears: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use contracts::environment::{
        EnvironmentDiskRetention, EnvironmentDiskState, EnvironmentRetainedStorageUsage,
        ObservedEnvironmentState, ResourceWorkCleanupStatus,
    };
    let (_container, pool) = migrated_pool().await?;
    let (store, request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    let claim = store
        .mark_capacity_handed_off(claim.id, claim.revision, lease.id, lease.revision)
        .await?;
    let mut item = store
        .next_active_environment_cleanup(None)
        .await?
        .ok_or("active cleanup")?;
    assert_eq!(item.claim.id, claim.id);
    if arrears {
        store
            .revoke_lease(
                "arrears-cleanup",
                lease.id,
                lease.revision,
                "isolated arrears retention".into(),
                actor,
                "arrears-cleanup",
            )
            .await?;
        item = store
            .next_lease_cleanup(actor)
            .await?
            .ok_or("arrears cleanup")?;
        item.claim = store
            .mark_capacity_releasing(item.claim.id, item.claim.revision)
            .await?;
    }
    let ResourceTarget::Environment { environment_id, .. } = request.target else {
        return Err("environment target".into());
    };
    let started = store.current_time().await?;
    store
        .create_rate(
            "retained-storage-rate",
            &CreateResourceRateRequest {
                unit: ResourceBillingUnit::StorageByteSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit_price: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("0.000001")?,
                },
                effective_from: UtcTimestamp::from_utc(started.get() - time::Duration::seconds(1))?,
                effective_until: None,
            },
        )
        .await?;
    let measured = UtcTimestamp::from_utc(started.get() + time::Duration::milliseconds(250))?;
    let expires = UtcTimestamp::from_utc(started.get() + time::Duration::days(7))?;
    let mut status = ResourceWorkCleanupStatus {
        version: 1,
        environment_id,
        project_id: request.project_id,
        course_id: request.course_id,
        owner_actor_id: request.requester_id,
        lease_id: lease.id,
        lease_revision: lease.revision,
        capacity_binding: claim.id.to_string(),
        revision: Revision::new(3)?,
        observed_state: ObservedEnvironmentState::Deleted,
        cleanup_complete: false,
        generation: request.generation,
        compute_retired: true,
        storage_purged: false,
        disk_retention: Some(EnvironmentDiskRetention {
            state: EnvironmentDiskState::Retained,
            started_at: started,
            expires_at: expires,
            retired_generation: request.generation,
            compute_retired_at: Some(started),
            restored_generation: None,
            reactivated_at: None,
            purged_at: None,
        }),
        retained_storage_usage: Some(EnvironmentRetainedStorageUsage {
            started_at: started,
            measured_until: measured,
            storage_bytes: 1,
            closed: false,
        }),
        diagnostic_code: None,
    };
    let credits = resource_service::credits::PgCreditStore::new(pool.clone());
    let before = credits.account(request.project_id).await?;
    let budget = store
        .upsert_budget(
            "retained-budget",
            &UpsertResourceBudgetRequest {
                project_id: request.project_id,
                course_id: request.course_id,
                limit: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("1.000000")?,
                },
                warning_at: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::zero(),
                },
            },
            started,
        )
        .await?;
    let ledger_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource.credit_ledger_entries")
            .fetch_one(&pool)
            .await?;
    let known_usage = status.retained_storage_usage.take();
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.retained_storage_intervals")
            .fetch_one(&pool)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        0
    );
    assert!(
        sqlx::query_scalar::<_, Value>(
            "SELECT receipt FROM resource.environment_cleanup_fences WHERE lease_id=$1"
        )
        .bind(lease.id.as_uuid())
        .fetch_one(&pool)
        .await?["retainedStorageUsage"]
            .is_null()
    );
    status.retained_storage_usage = known_usage;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(sqlx::query_as::<_, (bool,bool)>("SELECT compute_released,storage_released FROM resource.capacity_claims WHERE claim_id=$1").bind(claim.id.as_uuid()).fetch_one(&pool).await?, (true,false));
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state FROM resource.gpu_capacity_reservations WHERE claim_id=$1"
        )
        .bind(claim.id.as_uuid())
        .fetch_one(&pool)
        .await?,
        "released"
    );
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.retained_storage_intervals")
            .fetch_one(&pool)
            .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        1
    );
    let stale = ResourceWorkCleanupStatus {
        revision: Revision::new(2)?,
        ..status.clone()
    };
    assert!(matches!(
        store
            .consume_environment_cleanup_status(&item, &stale)
            .await,
        Err(ResourceStoreError::CapacityReadbackInvalid)
    ));
    // Same aggregate revision can advance only the cumulative measurement watermark.
    status
        .retained_storage_usage
        .as_mut()
        .ok_or("usage")?
        .measured_until =
        UtcTimestamp::from_utc(started.get() + time::Duration::milliseconds(750))?;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sum(amount)::text FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        "1"
    );
    let mut delayed = status.clone();
    delayed
        .retained_storage_usage
        .as_mut()
        .ok_or("usage")?
        .measured_until = measured;
    assert!(matches!(
        store
            .consume_environment_cleanup_status(&item, &delayed)
            .await,
        Err(ResourceStoreError::CapacityReadbackInvalid)
    ));
    let mut successor = CreateResourceRateRequest {
        unit: ResourceBillingUnit::StorageByteSecond,
        unit_quantity: 1,
        gpu_class: None,
        gpu_mode: None,
        builder_binding: None,
        model_binding: None,
        max_preauthorization: None,
        unit_price: Money {
            currency: "CREDITS".into(),
            amount: FixedDecimal::parse("0.000002")?,
        },
        effective_from: UtcTimestamp::from_utc(started.get() + time::Duration::milliseconds(500))?,
        effective_until: None,
    };
    assert!(matches!(
        store
            .create_rate("retained-history-rewrite", &successor)
            .await,
        Err(ResourceStoreError::RateSettledConflict)
    ));
    successor.effective_from = UtcTimestamp::from_utc(started.get() + time::Duration::seconds(1))?;
    store
        .create_rate("retained-rate-successor", &successor)
        .await?;
    status.revision = Revision::new(4)?;
    let closed_at = if reactivated {
        let at = UtcTimestamp::from_utc(started.get() + time::Duration::seconds(5))?;
        let disk = status.disk_retention.as_mut().ok_or("retention")?;
        disk.state = EnvironmentDiskState::Restored;
        disk.restored_generation = Some(2);
        disk.reactivated_at = Some(at);
        status.generation = 2;
        status.compute_retired = false;
        status.observed_state = ObservedEnvironmentState::Ready;
        at
    } else {
        status.storage_purged = true;
        status.cleanup_complete = true;
        status.disk_retention.as_mut().ok_or("retention")?.state = EnvironmentDiskState::Purged;
        status.disk_retention.as_mut().ok_or("retention")?.purged_at = Some(expires);
        expires
    };
    let usage = status.retained_storage_usage.as_mut().ok_or("storage")?;
    usage.closed = true;
    usage.measured_until = closed_at;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(sqlx::query_as::<_, (bool,bool)>("SELECT compute_released,storage_released FROM resource.capacity_claims WHERE claim_id=$1").bind(claim.id.as_uuid()).fetch_one(&pool).await?, (true,!reactivated));
    assert_eq!(
        sqlx::query_as::<_, (bool, time::OffsetDateTime)>(
            "SELECT closed,closed_at FROM resource.retained_storage_intervals"
        )
        .fetch_one(&pool)
        .await?,
        (true, closed_at.get())
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        3
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sum(amount)::text FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        if reactivated { "9" } else { "1209599" }
    );
    assert_eq!(credits.account(request.project_id).await?, before);
    assert_eq!(store.get_budget(request.project_id).await?, budget);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.credit_ledger_entries")
            .fetch_one(&pool)
            .await?,
        ledger_before
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.resource_charges")
            .fetch_one(&pool)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn retained_disk_delete_purge_closes_once() -> Result<(), Box<dyn std::error::Error>> {
    assert_retained_disk_consumer(false, false).await
}

#[tokio::test]
async fn retained_disk_arrears_expiry_closes_once() -> Result<(), Box<dyn std::error::Error>> {
    assert_retained_disk_consumer(false, true).await
}

#[tokio::test]
async fn retained_disk_reactivated_boundary_closes_without_old_compute_grant()
-> Result<(), Box<dyn std::error::Error>> {
    assert_retained_disk_consumer(true, false).await
}

fn retained_status(
    item: &resource_service::store::ProvisioningCapacityClaim,
    started_at: UtcTimestamp,
) -> Result<contracts::environment::ResourceWorkCleanupStatus, Box<dyn std::error::Error>> {
    use contracts::environment::{
        EnvironmentDiskRetention, EnvironmentDiskState, EnvironmentRetainedStorageUsage,
        ObservedEnvironmentState, ResourceWorkCleanupStatus,
    };
    let ResourceTarget::Environment { environment_id, .. } = item.request.target else {
        return Err("environment target".into());
    };
    Ok(ResourceWorkCleanupStatus {
        version: 1,
        environment_id,
        project_id: item.request.project_id,
        course_id: item.request.course_id,
        owner_actor_id: item.request.requester_id,
        lease_id: item.lease.id,
        lease_revision: item.lease_synced_revision.ok_or("lease fence")?,
        capacity_binding: item.claim.id.to_string(),
        revision: Revision::new(3)?,
        observed_state: ObservedEnvironmentState::Deleted,
        cleanup_complete: false,
        generation: 1,
        compute_retired: true,
        storage_purged: false,
        disk_retention: Some(EnvironmentDiskRetention {
            state: EnvironmentDiskState::Retained,
            started_at,
            expires_at: UtcTimestamp::from_utc(started_at.get() + time::Duration::days(7))?,
            retired_generation: 1,
            compute_retired_at: Some(started_at),
            restored_generation: None,
            reactivated_at: None,
            purged_at: None,
        }),
        retained_storage_usage: Some(EnvironmentRetainedStorageUsage {
            started_at,
            measured_until: started_at,
            storage_bytes: item.claim.workload_resources.storage_bytes,
            closed: false,
        }),
        diagnostic_code: None,
    })
}

#[tokio::test]
async fn retained_disk_32_gib_full_week_and_late_purge_use_exact_wide_cost()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let bytes = 32_u64 << 30;
    let (store, request, claim, lease, _actor) =
        work_handoff_fixture_with_storage(&pool, bytes).await?;
    store
        .mark_capacity_handed_off(claim.id, claim.revision, lease.id, lease.revision)
        .await?;
    let item = store
        .next_active_environment_cleanup(None)
        .await?
        .ok_or("cleanup")?;
    let started = store.current_time().await?;
    store
        .create_rate(
            "large-disk-rate",
            &CreateResourceRateRequest {
                unit: ResourceBillingUnit::StorageByteSecond,
                unit_quantity: 1_u64 << 30,
                gpu_class: None,
                gpu_mode: None,
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit_price: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("1.000000")?,
                },
                effective_from: started,
                effective_until: None,
            },
        )
        .await?;
    let mut status = retained_status(&item, started)?;
    let expires = status
        .disk_retention
        .as_ref()
        .ok_or("retention")?
        .expires_at;
    status
        .retained_storage_usage
        .as_mut()
        .ok_or("usage")?
        .measured_until = expires;
    let credits = resource_service::credits::PgCreditStore::new(pool.clone());
    let before = credits.account(request.project_id).await?;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sum(amount)::text FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        "19353600000000"
    );
    let snapshot: Value =
        sqlx::query_scalar("SELECT rate_snapshots FROM resource.retained_storage_platform_costs")
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        snapshot[0]["quantity"].as_str(),
        Some("20780769764966400000")
    );
    assert_eq!(sqlx::query_as::<_, (bool,bool)>("SELECT compute_released,storage_released FROM resource.capacity_claims WHERE claim_id=$1").bind(claim.id.as_uuid()).fetch_one(&pool).await?, (true,false));
    let purged = UtcTimestamp::from_utc(expires.get() + time::Duration::days(2))?;
    status.revision = Revision::new(4)?;
    status.storage_purged = true;
    status.cleanup_complete = true;
    let disk = status.disk_retention.as_mut().ok_or("retention")?;
    disk.state = contracts::environment::EnvironmentDiskState::Purged;
    disk.purged_at = Some(purged);
    let usage = status.retained_storage_usage.as_mut().ok_or("usage")?;
    usage.closed = true;
    usage.measured_until = purged;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    store
        .consume_environment_cleanup_status(&item, &status)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sum(amount)::text FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        "24883200000000"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        2
    );
    assert_eq!(
        sqlx::query_as::<_, (bool, time::OffsetDateTime)>(
            "SELECT closed,closed_at FROM resource.retained_storage_intervals"
        )
        .fetch_one(&pool)
        .await?,
        (true, purged.get())
    );
    assert_eq!(sqlx::query_as::<_, (bool,bool)>("SELECT compute_released,storage_released FROM resource.capacity_claims WHERE claim_id=$1").bind(claim.id.as_uuid()).fetch_one(&pool).await?, (true,true));
    let releasing = store
        .begin_deleted_environment_release(&item, &status, request.requester_id)
        .await?;
    store
        .complete_capacity_release(
            releasing.claim.id,
            releasing.claim.revision,
            releasing.lease.id,
            releasing.lease.revision,
            request.requester_id,
            "large-disk-final-release",
        )
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT state FROM resource.capacity_claims WHERE claim_id=$1"
        )
        .bind(claim.id.as_uuid())
        .fetch_one(&pool)
        .await?,
        "released"
    );
    let account = credits.account(request.project_id).await?;
    assert_eq!(account.balance, before.balance);
    assert_eq!(account.spent, before.spent);
    assert_eq!(account.reserved, before.reserved);
    Ok(())
}

#[tokio::test]
async fn retained_cleanup_commit_refreshes_waiting_metering_snapshot()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, request, claim, lease, _actor) = work_handoff_fixture(&pool).await?;
    store
        .mark_capacity_handed_off(claim.id, claim.revision, lease.id, lease.revision)
        .await?;
    let item = store
        .next_active_environment_cleanup(None)
        .await?
        .ok_or("cleanup")?;
    let started = store.current_time().await?;
    let mut status = retained_status(&item, started)?;
    status.retained_storage_usage = None;
    let budget = store
        .upsert_budget(
            "snapshot-budget",
            &UpsertResourceBudgetRequest {
                project_id: request.project_id,
                course_id: request.course_id,
                limit: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("10.000000")?,
                },
                warning_at: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::zero(),
                },
            },
            started,
        )
        .await?;
    let credits = resource_service::credits::PgCreditStore::new(pool.clone());
    let account = credits.account(request.project_id).await?;
    let ledger_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource.credit_ledger_entries")
            .fetch_one(&pool)
            .await?;

    // Hold Request so the real cleanup consumer owns Lease while waiting here. The meter
    // then waits on that Lease with a statement snapshot older than cleanup's commit.
    let mut guard = pool.begin().await?;
    let guard_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await?;
    sqlx::query("SELECT request_id FROM resource.resource_requests WHERE request_id=$1 FOR UPDATE")
        .bind(request.id.as_uuid())
        .fetch_one(&mut *guard)
        .await?;
    let cleanup_store = store.clone();
    let cleanup = tokio::spawn(async move {
        cleanup_store
            .consume_environment_cleanup_status(&item, &status)
            .await
    });
    wait_for_database_waiter(&pool, guard_pid).await?;
    let cleanup_pid: i32 =
        sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))")
            .bind(guard_pid)
            .fetch_one(&pool)
            .await?;
    let meter_store = store.clone();
    let measured_until = UtcTimestamp::from_utc(started.get() + time::Duration::seconds(1))?;
    let metering = tokio::spawn(async move {
        meter_store
            .record_usage(
                &RecordResourceUsageRequest {
                    kind: ResourceUsageKind::Compute,
                    target: contracts::resource::ResourceUsageTarget::ResourceRequest {
                        request_id: request.id,
                        lease_id: Some(lease.id),
                    },
                    source_event_id: EventId::new(),
                    measured_from: started,
                    measured_until,
                    measurement: UsageMeasurement::Known {
                        quantities: ResourceUsageQuantities {
                            quantity_divisor: 1000,
                            cpu_millicore_seconds: 1000,
                            memory_byte_seconds: 0,
                            storage_byte_seconds: 0,
                            gpu_unit_seconds: 0,
                        },
                    },
                },
                measured_until,
            )
            .await
    });
    wait_for_database_waiter(&pool, cleanup_pid).await?;
    guard.commit().await?;
    tokio::time::timeout(Duration::from_secs(5), cleanup).await???;
    let rejected = tokio::time::timeout(Duration::from_secs(5), metering).await??;
    assert!(matches!(rejected, Err(ResourceStoreError::UsageConflict)));
    assert_eq!(credits.account(request.project_id).await?, account);
    assert_eq!(store.get_budget(request.project_id).await?, budget);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.resource_usage_records")
            .fetch_one(&pool)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.resource_charges")
            .fetch_one(&pool)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resource.credit_ledger_entries")
            .fetch_one(&pool)
            .await?,
        ledger_count
    );
    Ok(())
}

#[tokio::test]
async fn retained_storage_rate_gap_does_not_block_later_closed_interval()
-> Result<(), Box<dyn std::error::Error>> {
    let (_container, pool) = migrated_pool().await?;
    let (store, _request, claim, lease, actor) = work_handoff_fixture(&pool).await?;
    store
        .mark_capacity_handed_off(claim.id, claim.revision, lease.id, lease.revision)
        .await?;
    let item_a = store
        .next_active_environment_cleanup(None)
        .await?
        .ok_or("first cleanup")?;
    // A separate real approved CPU environment shares the same settlement queue.
    let now = store.current_time().await?;
    let (mut request_b, mut approval_b, mut allocation_b) =
        gpu_bundle(now, ProjectId::new(), "retained-retry-b", "handoff-gpu", 1);
    request_b.requested_resources.gpu = None;
    approval_b.approved_resources.gpu = None;
    allocation_b.claim.workload_resources.gpu = None;
    allocation_b.claim.quota_resources.gpu = None;
    store
        .create("retry-b-create", &request_b, "retry-b-create")
        .await?;
    store
        .approve(
            "retry-b-approve",
            request_b.id,
            &approval_b,
            &allocation_b,
            ApprovalPolicy {
                min_duration_seconds: 1,
                max_duration_seconds: 3600,
            },
            "retry-b-approve",
        )
        .await?;
    let shell = store
        .claim_next_capacity_shell()
        .await?
        .ok_or("second shell")?;
    let ready = store
        .mark_capacity_shell_ready(
            shell.claim.id,
            shell.claim.revision,
            "retry-b",
            "retry-b-namespace",
            "retry-b-quota",
        )
        .await?;
    let lease_b = activate_synthetic_environment(
        &pool,
        &store,
        allocation_b.lease_id,
        actor,
        request_b.project_id,
        now,
        60,
        false,
    )
    .await?;
    let handed_off = store
        .mark_capacity_handed_off(ready.id, ready.revision, lease_b.id, lease_b.revision)
        .await?;
    let item_b = resource_service::store::ProvisioningCapacityClaim {
        claim: handed_off,
        request: store.load(request_b.id).await?,
        lease_synced_revision: Some(lease_b.revision),
        lease: lease_b,
    };
    let boundary =
        UtcTimestamp::from_utc(store.current_time().await?.get() + time::Duration::minutes(2))?;
    let storage_rate = store
        .list_rates(&contracts::http::ResourceListQuery::default())
        .await?
        .items
        .into_iter()
        .find(|rate| {
            rate.unit == ResourceBillingUnit::StorageByteSecond && rate.effective_until.is_none()
        })
        .ok_or("storage rate")?;
    store
        .end_rate(
            storage_rate.id,
            "gap-start",
            &EndResourceRateRequest {
                effective_until: boundary,
            },
        )
        .await?;
    let mut status_a = retained_status(
        &item_a,
        UtcTimestamp::from_utc(boundary.get() + time::Duration::minutes(1))?,
    )?;
    let mut status_b = retained_status(
        &item_b,
        UtcTimestamp::from_utc(boundary.get() + time::Duration::minutes(2))?,
    )?;
    for (item, status) in [(&item_a, &mut status_a), (&item_b, &mut status_b)] {
        status.storage_purged = true;
        status.cleanup_complete = true;
        let disk = status.disk_retention.as_mut().ok_or("disk")?;
        disk.state = contracts::environment::EnvironmentDiskState::Purged;
        disk.purged_at = Some(disk.expires_at);
        let usage = status.retained_storage_usage.as_mut().ok_or("usage")?;
        usage.closed = true;
        usage.measured_until = disk.expires_at;
        store
            .consume_environment_cleanup_status(item, status)
            .await?;
        let releasing = store
            .begin_deleted_environment_release(item, status, actor)
            .await?;
        store
            .complete_capacity_release(
                releasing.claim.id,
                releasing.claim.revision,
                releasing.lease.id,
                releasing.lease.revision,
                actor,
                "retry-closed-disk",
            )
            .await?;
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs"
        )
        .fetch_one(&pool)
        .await?,
        0
    );
    let disk_b = status_b.disk_retention.as_ref().ok_or("second disk")?;
    store
        .create_rate(
            "gap-fixed-for-b",
            &CreateResourceRateRequest {
                unit: ResourceBillingUnit::StorageByteSecond,
                unit_quantity: 1,
                gpu_class: None,
                gpu_mode: None,
                builder_binding: None,
                model_binding: None,
                max_preauthorization: None,
                unit_price: Money {
                    currency: "CREDITS".into(),
                    amount: FixedDecimal::parse("0.000001")?,
                },
                effective_from: disk_b.started_at,
                effective_until: None,
            },
        )
        .await?;
    let attempt_started = store.current_time().await?;
    assert!(store.settle_pending_usage_once().await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs WHERE environment_id=$1"
        )
        .bind(status_b.environment_id.as_uuid())
        .fetch_one(&pool)
        .await?,
        1
    );
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT sum(amount)::text FROM resource.retained_storage_platform_costs WHERE environment_id=$1")
        .bind(status_b.environment_id.as_uuid()).fetch_one(&pool).await?, "604800");
    assert_eq!(sqlx::query_as::<_, (bool,i32,bool)>("SELECT priced_until=started_at,settlement_attempts,settlement_next_attempt_at>$2 FROM resource.retained_storage_intervals WHERE environment_id=$1")
        .bind(status_a.environment_id.as_uuid()).bind(attempt_started.get()).fetch_one(&pool).await?, (true,1,true));
    store.settle_pending_usage_once().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs WHERE environment_id=$1"
        )
        .bind(status_b.environment_id.as_uuid())
        .fetch_one(&pool)
        .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM resource.retained_storage_platform_costs WHERE environment_id=$1"
        )
        .bind(status_a.environment_id.as_uuid())
        .fetch_one(&pool)
        .await?,
        0
    );
    Ok(())
}
