//! Lease-bound resource metering. Watches catch boundaries (including a Job
//! entirely between polls); periodic native reads establish fresh evidence
//! when nothing changes. A projection's cached readiness is never a sample.
use super::{BillingStore, ProjectionObservation, SAMPLE_SECONDS, Sample, metering::MAX_WINDOW};
use crate::{
    Error, container::ResourceRef, controllers::{ObservedStatus, ProjectionUpdate}, network,
    requests::billing_error, worker::Worker,
};
use futures_util::{StreamExt, stream};
use kube::{Api, api::ListParams, core::DynamicObject};
use sqlx::types::Json;
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::{MissedTickBehavior, interval, timeout};
use uuid::Uuid;

pub(crate) async fn run(worker: &Worker) -> Result<(), Error> {
    let store = BillingStore::new(worker.store.pool.clone());
    let measurements = async {
        let mut timer = interval(Duration::from_secs(SAMPLE_SECONDS));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            if let Err(error) = sample(worker, &store, None).await {
                tracing::error!(event = "resource.billing.sample.failed", diagnostic_code = error.code);
            }
        }
    };
    let settlements = async {
        let mut timer = interval(Duration::from_secs(2));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut after = None;
        loop {
            timer.tick().await;
            match store.settle_batch(256, Some(worker.cluster_id), worker.project_scope, after).await {
                Ok(next) => after = next,
                Err(_) => tracing::error!(event = "resource.billing.batch.failed"),
            }
        }
    };
    // No detached tasks: dropping Worker::lead on Lease loss cancels both.
    tokio::select! { result = measurements => result, result = settlements => result }
}

/// Deletion can race both the watch and the next tick. Observe while the
/// object is still addressable, without making release depend on accounting.
pub(crate) async fn before_release(worker: &Worker, id: Uuid) {
    let store = BillingStore::new(worker.store.pool.clone());
    if !matches!(timeout(Duration::from_secs(2), sample(worker, &store, Some(id))).await, Ok(Ok(()))) {
        tracing::warn!(event = "resource.billing.release_sample.failed", resource_id = %id);
    }
}

pub(crate) async fn project(worker: &Worker, update: &ProjectionUpdate) {
    let native = &update.resource;
    if native.cluster_id != worker.cluster_id
        || !matches!(native.kind.as_str(), "Pod" | "PersistentVolumeClaim" | "VirtualMachineInstance")
    {
        return;
    }
    if let Err(error) = project_inner(worker, update).await {
        tracing::error!(event = "resource.billing.projection.failed", resource_id = %native.resource_id, diagnostic_code = error.code);
    }
}

async fn project_inner(worker: &Worker, update: &ProjectionUpdate) -> Result<(), Error> {
    let native = &update.resource;
    let store = BillingStore::new(worker.store.pool.clone());
    let id = native.resource_id;
    let at = if update.status == ObservedStatus::Unknown {
        OffsetDateTime::now_utc()
    } else {
        update.last_observed_at
    };
    let evidence = update.meter.as_deref().filter(|s| s.uid == native.uid);
    for target in targets(worker, Some(id)).await? {
        if target.namespace != native.namespace || native_kind(&target) != native.kind {
            continue;
        }
        if let Some(sample) = evidence {
            if !owned(&target, sample) { continue; }
            if update.status != ObservedStatus::Unknown {
                return record_samples(worker, &store, &target, at, Some(&native.uid), std::slice::from_ref(sample)).await;
            }
        } else if update.status != ObservedStatus::Deleted {
            continue;
        }
        // Disconnects and synthetic deletions carry no current native data.
        return record_samples(worker, &store, &target, at, Some(&native.uid), &[]).await;
    }
    Ok(())
}

fn native_kind(target: &ResourceRef) -> &'static str {
    match target.kind.as_str() {
        "StatefulSet" | "Job" => "Pod",
        "VirtualMachine" => "VirtualMachineInstance",
        _ => "PersistentVolumeClaim",
    }
}

fn owned(target: &ResourceRef, sample: &Sample) -> bool {
    target.kind == sample.owner_kind && target.uid == sample.owner_uid
}

/// Only the recorded owner ref (not a user-controlled label) can authorize
/// charging. During creation refs become durable before lifecycle/uid do.
async fn targets(worker: &Worker, id: Option<Uuid>) -> Result<Vec<ResourceRef>, Error> {
    let rows: Vec<(Uuid, Uuid, Json<ResourceRef>)> = sqlx::query_as(
        "SELECT l.resource_id,l.project_id,r FROM resource.resource_locations l \
         CROSS JOIN LATERAL jsonb_array_elements(l.refs) r \
         WHERE l.cluster_id=$1 AND ($2::uuid IS NULL OR l.project_id=$2) \
         AND ($3::uuid IS NULL OR l.resource_id=$3) \
         AND ($3 IS NOT NULL OR l.lifecycle<>'deleted' OR EXISTS(SELECT 1 FROM resource.billing_observations o \
              WHERE o.resource_id=l.resource_id AND o.allocation<>'[]'::jsonb)) \
         AND ((l.kind='container' AND r->>'kind' IN ('StatefulSet','PersistentVolumeClaim')) \
           OR (l.kind='volume' AND r->>'kind'='PersistentVolumeClaim') \
           OR (l.kind='vm' AND r->>'kind' IN ('VirtualMachine','DataVolume')) \
           OR (l.kind='task' AND r->>'kind'='Job' AND ($3 IS NOT NULL OR l.plan->>'settled' IS DISTINCT FROM 'true' \
              OR NOT EXISTS(SELECT 1 FROM resource.billing_observations o \
                           WHERE o.resource_id=l.resource_id AND o.component LIKE 'compute:%:task:%') \
              OR EXISTS(SELECT 1 FROM resource.billing_observations o WHERE o.resource_id=l.resource_id AND o.allocation<>'[]'::jsonb))))",
    )
    .bind(worker.cluster_id)
    .bind(worker.project_scope)
    .bind(id)
    .fetch_all(&worker.store.pool)
    .await?;
    Ok(rows.into_iter().filter_map(|(resource, project, Json(target))| {
        (target.resource_id == resource && target.cluster_id == worker.cluster_id
            && target.namespace == network::namespace_name(worker.stage, project))
            .then_some(target)
    }).collect())
}

async fn sample(worker: &Worker, store: &BillingStore, id: Option<Uuid>) -> Result<(), Error> {
    stream::iter(targets(worker, id).await?).for_each_concurrent(16, |target| async move {
        let at = OffsetDateTime::now_utc();
        let samples = match timeout(Duration::from_secs(5), read_native(worker, &target)).await {
            Ok(Ok(samples)) => samples,
            _ => {
                tracing::warn!(event = "resource.billing.native.unavailable", resource_id = %target.resource_id);
                Vec::new()
            }
        };
        if let Err(error) = record_samples(worker, store, &target, at, None, &samples).await {
            tracing::error!(event = "resource.billing.record.failed", resource_id = %target.resource_id, diagnostic_code = error.code);
        }
    }).await;
    Ok(())
}

async fn read_native(worker: &Worker, target: &ResourceRef) -> Result<Vec<Sample>, kube::Error> {
    let kind = native_kind(target);
    let version = if kind == "VirtualMachineInstance" { "kubevirt.io/v1" } else { "v1" };
    let api: Api<DynamicObject> = Api::namespaced_with(
        worker.kube.clone(), &target.namespace, &network::api_resource(version, kind),
    );
    let extract = |object: &DynamicObject| Sample::capture(kind, object, false).filter(|s| owned(target, s));
    if kind == "Pod" {
        let selector = format!("labweaver.io/resource-id={}", target.resource_id);
        let pods = api.list(&ListParams::default().labels(&selector)).await?;
        Ok(pods.items.iter().filter_map(extract).collect())
    } else {
        Ok(api.get_opt(&target.name).await?.as_ref().and_then(extract).into_iter().collect())
    }
}

/// Close only components covered by this snapshot. A stopped container/VM
/// and its still-Bound claim have independent, non-overlapping identities.
async fn record_samples(
    worker: &Worker,
    store: &BillingStore,
    target: &ResourceRef,
    at: OffsetDateTime,
    only_uid: Option<&str>,
    samples: &[Sample],
) -> Result<(), Error> {
    let prefix = if native_kind(target) == "PersistentVolumeClaim" { "volume:%" } else { "compute:%" };
    let open: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT component,resource_uid,incarnation FROM resource.billing_observations \
         WHERE resource_id=$1 AND component LIKE $2 AND allocation<>'[]'::jsonb \
         AND ($3::text IS NULL OR resource_uid=$3) AND observed_at<=$4",
    )
    .bind(target.resource_id)
    .bind(prefix)
    .bind(only_uid)
    .bind(at)
    .fetch_all(&store.pool)
    .await?;
    let mut seen = Vec::new();
    for sample in samples {
        let product = match &sample.gpu {
            Some(device) if !device.node.is_empty() => {
                timeout(Duration::from_secs(2), super::gpu::observed(worker, &device.node, &device.resource))
                    .await.ok().flatten()
            }
            _ => None,
        };
        for run in &sample.runs {
            if let Some((mut observation, finished)) = run.observation(target.resource_id, &sample.uid, at) {
                // Initial relists also contain old completed Jobs. Don't
                // back-bill historical runs from before metering started.
                let start = run.started.filter(|_| at - observation.observed_at <= MAX_WINDOW);
                store.record(&observation, start, finished).await.map_err(billing_error)?;
                if let Some(device) = &sample.gpu {
                    // Never let a missing product label charge a guessed
                    // rate or discard a valid CPU/memory measurement.
                    seen.push(observation.component.clone());
                    observation.component.push_str(":gpu");
                    observation.incarnation.push_str(":gpu");
                    observation.known &= product.is_some();
                    observation.allocation.clear();
                    observation.allocation.push(super::gpu_meter(
                        device.mode, product.as_deref().unwrap_or("unknown"), device.count,
                    ));
                    store.record(&observation, start, finished).await.map_err(billing_error)?;
                }
                seen.push(observation.component);
            }
        }
    }
    for (component, resource_uid, incarnation) in open {
        if !seen.contains(&component) {
            store.observe(&ProjectionObservation {
                resource_id: target.resource_id,
                resource_uid,
                incarnation,
                observed_at: at,
                known: false,
                component,
                allocation: Vec::new(),
            }).await.map_err(billing_error)?;
        }
    }
    Ok(())
}
