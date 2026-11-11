//! Real registry uniqueness/unknown persistence cases; run only in cluster suite.
#[path = "../../../crates/persistence/tests/support/mod.rs"]
mod support;

use resource_service::clusters::{ClusterError, ClusterRegistration, ClusterStatus, ClusterStore};
use std::collections::BTreeMap;
use support::TestResult;
use uuid::Uuid;

fn registration(name: &str) -> ClusterRegistration {
    ClusterRegistration {
        name: name.into(),
        api_server: "https://registered.example.test:6443".into(),
        credential_secret_ref: "cluster-worker/token".into(),
        ca_secret_ref: "cluster-worker/ca.crt".into(),
        access_base_url: "https://runtime.example.test".into(),
        labels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn duplicate_physical_cluster_and_missing_id() -> TestResult {
    support::run(|pool| async move {
        let store = ClusterStore::new(pool.clone());
        let id = Uuid::now_v7();
        let mut tx = pool.begin().await?;
        ClusterStore::register(
            &mut tx,
            id,
            &registration("configured-primary"),
            "real-cluster-uid",
        )
        .await?;
        tx.commit().await?;
        let mut tx = pool.begin().await?;
        let result = ClusterStore::register(
            &mut tx,
            Uuid::now_v7(),
            &registration("alias-is-not-a-second-cluster"),
            "real-cluster-uid",
        )
        .await;
        assert!(matches!(result, Err(ClusterError::Duplicate)));
        tx.rollback().await?;
        assert!(matches!(
            store.get(Uuid::now_v7()).await,
            Err(ClusterError::NotFound)
        ));
        let before = store.get(id).await?;
        assert_eq!(before.status, ClusterStatus::Ready);
        store
            .mark_observation(id, Err(ClusterError::Unavailable))
            .await?;
        let after = store.get(id).await?;
        assert_eq!(after.status, ClusterStatus::Unknown);
        assert_eq!(after.last_observed_at, before.last_observed_at);
        assert!(after.reason.is_some());
        // Existing cluster identity is immutable even if an API URL is repointed.
        let mut tx = pool.begin().await?;
        assert!(matches!(
            ClusterStore::update(
                &mut tx,
                id,
                &registration("configured-primary"),
                "different-physical-uid"
            )
            .await,
            Err(ClusterError::Duplicate)
        ));
        tx.rollback().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_registration_has_one_physical_identity() -> TestResult {
    support::run(|pool| async move {
        let mut jobs = Vec::new();
        for index in 0..10 {
            let pool = pool.clone();
            jobs.push(async move {
                let mut tx = pool.begin().await?;
                let result = ClusterStore::register(
                    &mut tx,
                    Uuid::now_v7(),
                    &registration(&format!("alias-{index}")),
                    "concurrent-cluster-uid",
                )
                .await;
                match result {
                    Ok(()) => {
                        tx.commit().await?;
                        Ok(true)
                    }
                    Err(ClusterError::Duplicate) => {
                        tx.rollback().await?;
                        Ok(false)
                    }
                    Err(error) => Err(error),
                }
            });
        }
        let mut accepted = 0;
        for result in futures_util::future::join_all(jobs).await {
            accepted += u32::from(result?);
        }
        assert_eq!(accepted, 1);
        Ok(())
    })
    .await
}
