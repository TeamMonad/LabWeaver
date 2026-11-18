//! Durable binding generations, concurrency and activity transactions.
use crate::{Error, secrets::SecretKeys, upstream::Actor};
use contracts::{
    platform::{ListQuery, Page, PagePosition},
    resource::{ContainerResourceSpec, CreateResource, OwnerService, ResourceKind, ResourceOwner},
    sandbox::{CreateSandbox, EnvError, Sandbox, SandboxProfile, SandboxStatus},
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
    pub secrets: SecretKeys,
}
pub fn timestamp(value: time::OffsetDateTime) -> Result<contracts::UtcTimestamp, Error> {
    contracts::UtcTimestamp::from_utc(value).map_err(|_| Error::invalid("Invalid stored timestamp"))
}
pub fn session(row: &PgRow) -> Result<Sandbox, Error> {
    let id: Uuid = row.try_get("id")?;
    let status: String = row.try_get("status")?;
    let generation: i64 = row.try_get("generation")?;
    let idle: i32 = row.try_get("idle_timeout_seconds")?;
    Ok(Sandbox {
        sandbox_id: id,
        project_id: row.try_get("project_id")?,
        subject_id: row.try_get("subject_id")?,
        issuer: row.try_get("issuer")?,
        consumer_id: row.try_get("consumer_id")?,
        tenant_id: row
            .try_get::<Option<String>, _>("tenant_id")?
            .filter(|s| !s.is_empty()),
        cluster_id: row.try_get("cluster_id")?,
        external_session_id: row.try_get("external_session_id")?,
        status: serde_json::from_value(json!(status))?,
        status_url: format!("/api/v1/sandboxes/{id}"),
        operation_id: row.try_get("operation_id")?,
        effective_profile: serde_json::from_value(row.try_get("profile_snapshot")?)?,
        generation: u64::try_from(generation).map_err(|_| Error::invalid("Invalid generation"))?,
        previous_sandbox_id: row.try_get("previous_sandbox_id")?,
        workspace_reset: generation > 1,
        resource_id: row.try_get("resource_id")?,
        resource_status: "unknown".into(),
        observed_at: None,
        idle_timeout_seconds: u32::try_from(idle)
            .map_err(|_| Error::invalid("Invalid idle duration"))?,
        last_activity_at: timestamp(row.try_get("last_activity_at")?)?,
        idle_expires_at: timestamp(row.try_get("idle_expires_at")?)?,
        max_expires_at: timestamp(row.try_get("max_expires_at")?)?,
        created_at: timestamp(row.try_get("created_at")?)?,
        failure: row.try_get("failure")?,
        env: serde_json::from_value(row.try_get("env")?)?,
        secret_env_names: serde_json::from_value::<BTreeMap<String, String>>(
            row.try_get("secret_env_hmac")?,
        )?
        .into_keys()
        .collect(),
    })
}
/// The typed Resource create persisted in the operation intent. `spec.secretEnv` holds only
/// `HMAC-SHA256(key, value)` placeholders; the worker substitutes the sealed clear values.
pub fn resource_create(
    sandbox: Uuid,
    project: Uuid,
    cluster: Uuid,
    profile: &SandboxProfile,
    env: &BTreeMap<String, String>,
    secret_macs: &BTreeMap<String, String>,
    max_expires_at: contracts::UtcTimestamp,
) -> Result<Value, Error> {
    let mut spec = serde_json::to_value(ContainerResourceSpec {
        env: env.clone(),
        secret_env: BTreeMap::new(),
        secret_env_names: Vec::new(),
        ports: Vec::new(),
        volumes: Vec::new(),
        interfaces: Vec::new(),
        profile: profile.container_profile(),
        max_expires_at: Some(max_expires_at),
    })?;
    // ContainerResourceSpec never serializes secretEnv (write-only), so add the placeholders.
    if !secret_macs.is_empty() {
        spec["secretEnv"] = serde_json::to_value(secret_macs)?;
    }
    Ok(serde_json::to_value(CreateResource {
        project_id: project,
        cluster_id: cluster,
        owner: ResourceOwner {
            project_id: project,
            owner_service: OwnerService::Sandbox,
            owner_id: sandbox,
        },
        kind: ResourceKind::Container,
        spec,
    })?)
}
fn env_error(error: EnvError) -> Error {
    match error {
        EnvError::Invalid(detail) => Error::invalid(detail),
        EnvError::Duplicate => Error::new(
            http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_argument",
            "A name appears in both env and secretEnv",
        ),
    }
}
impl Store {
    pub async fn get(&self, id: Uuid) -> Result<Sandbox, Error> {
        session(
            &sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or_else(Error::not_found)?,
        )
    }
    pub async fn list(
        &self,
        actor: &Actor,
        projects: &[Uuid],
        query: &contracts::sandbox::SandboxListQuery,
    ) -> Result<Page<Sandbox>, Error> {
        if !actor.admin
            && query
                .subject_id
                .as_deref()
                .is_some_and(|subject| subject != actor.subject)
        {
            return Err(Error::forbidden());
        }
        let limit = ListQuery {
            cursor: None,
            limit: query.limit,
        }
        .limit()
        .map_err(Error::invalid)?;
        let cursor = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let status = query.status.map(serde_json::to_value).transpose()?;
        let rows=sqlx::query("SELECT * FROM sandbox.sessions WHERE project_id=ANY($1) AND ($2 OR (binding_consumer=$3 AND binding_tenant=$4 AND subject_id=$5)) AND ($6::timestamptz IS NULL OR (created_at,id)<($6,$7)) AND ($9::uuid IS NULL OR project_id=$9) AND ($10::text IS NULL OR status=$10) AND ($11::text IS NULL OR subject_id=$11) ORDER BY created_at DESC,id DESC LIMIT $8")
            .bind(projects).bind(actor.consumer.is_none()).bind(&actor.consumer_key).bind(&actor.tenant).bind(&actor.subject).bind(cursor.as_ref().map(|c| c.created_at.get())).bind(cursor.as_ref().map(|c| c.id)).bind(i64::from(limit)+1).bind(query.project_id).bind(status.as_ref().and_then(Value::as_str)).bind(&query.subject_id).fetch_all(&self.pool).await?;
        let items = rows
            .iter()
            .take(usize::from(limit))
            .map(session)
            .collect::<Result<Vec<_>, _>>()?;
        let next_cursor = if rows.len() > usize::from(limit) {
            let last = &items[usize::from(limit) - 1];
            Some(mutation::encode_position(&PagePosition {
                created_at: last.created_at,
                id: last.sandbox_id,
            })?)
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn create(
        &self,
        actor: &Actor,
        key: &str,
        body: &Value,
        request: &CreateSandbox,
        project: Uuid,
        billing: Uuid,
        cluster: Uuid,
        profile: &SandboxProfile,
    ) -> Result<MutationResponse, Error> {
        if request.external_session_id.is_empty()
            || request.external_session_id.len() > 256
            || request.external_session_id.chars().any(char::is_control)
        {
            return Err(Error::invalid(
                "externalSessionId must be a nonempty string of at most 256 characters",
            ));
        }
        request.validate_env().map_err(env_error)?;
        let secret_macs = self.secrets.macs(&request.secret_env);
        let idle = request
            .idle_timeout_seconds
            .unwrap_or(profile.idle_default_seconds);
        let lifetime = request
            .max_lifetime_seconds
            .unwrap_or(profile.lifetime_default_seconds);
        // Receipts keep only this digest; secretEnv values enter it as HMACs.
        let redacted = self.secrets.redact(body);
        let digest = MutationRequest {
            method: "POST",
            route_template: "/api/v1/sandboxes",
            path_parameters: &json!({}),
            body: &redacted,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            "createSandbox",
            key,
            digest,
        )
        .await?
        {
            MutationDecision::Replay(response) => return Ok(response),
            MutationDecision::Conflict => {
                return Err(Error::new(
                    http::StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "Key has a different request",
                ));
            }
            MutationDecision::Reserved => {}
        }
        // Fixed order: consumer then subject then binding. All are short SQL locks.
        lock(&mut tx, &format!("0:{}", actor.consumer_key)).await?;
        let subject_lock = if actor.consumer.is_some() {
            persistence::Sha256Digest::of_canonical(&(
                &actor.consumer_key,
                &actor.tenant,
                &actor.subject,
            ))
        } else {
            persistence::Sha256Digest::of_canonical(&(&actor.issuer, &actor.subject))
        }
        .map_err(|_| Error::invalid("Invalid subject scope"))?;
        lock(&mut tx, &format!("1:{subject_lock}")).await?;
        sqlx::query("INSERT INTO sandbox.external_bindings(consumer_key,tenant_id,subject_id,external_session_id,generation) VALUES($1,$2,$3,$4,0) ON CONFLICT DO NOTHING").bind(&actor.consumer_key).bind(&actor.tenant).bind(&actor.subject).bind(&request.external_session_id).execute(&mut *tx).await?;
        let binding=sqlx::query("SELECT current_sandbox_id,generation FROM sandbox.external_bindings WHERE consumer_key=$1 AND tenant_id=$2 AND subject_id=$3 AND external_session_id=$4 FOR UPDATE").bind(&actor.consumer_key).bind(&actor.tenant).bind(&actor.subject).bind(&request.external_session_id).fetch_one(&mut *tx).await?;
        let previous: Option<Uuid> = binding.try_get("current_sandbox_id")?;
        if let Some(id) = previous {
            let row = sqlx::query("SELECT * FROM sandbox.sessions WHERE id=$1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
            let existing = session(&row)?;
            let existing_macs: BTreeMap<String, String> =
                serde_json::from_value(row.try_get("secret_env_hmac")?)?;
            match existing.status {
                SandboxStatus::Creating | SandboxStatus::Ready => {
                    let actual_lifetime =
                        (existing.max_expires_at.get() - existing.created_at.get()).whole_seconds();
                    if existing.project_id != project
                        || existing.cluster_id != cluster
                        || existing.effective_profile.name != profile.name
                        || existing.env != request.env
                        || existing_macs != secret_macs
                        || request
                            .max_lifetime_seconds
                            .is_some_and(|seconds| actual_lifetime != i64::from(seconds))
                        || request
                            .idle_timeout_seconds
                            .is_some_and(|seconds| existing.idle_timeout_seconds != seconds)
                    {
                        return Err(Error::conflict(format!(
                            "Active binding configuration differs: {}",
                            serde_json::to_string(&existing)?
                        )));
                    }
                    let response = MutationResponse {
                        status: if existing.status == SandboxStatus::Ready {
                            200
                        } else {
                            202
                        },
                        body: serde_json::to_value(&existing)?,
                    };
                    mutation::complete_mutation(
                        &mut tx,
                        Domain::Sandbox,
                        &actor.scope,
                        "createSandbox",
                        key,
                        id,
                        existing.operation_id,
                        &response,
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(response);
                }
                SandboxStatus::Deleting => {
                    return Err(Error::conflict(format!(
                        "Sandbox deleting; statusUrl={}",
                        existing.status_url
                    )));
                }
                SandboxStatus::Failed => {
                    return Err(Error::conflict(
                        "Failed sandbox must be explicitly deleted before creating another generation",
                    ));
                }
                SandboxStatus::Deleted => {}
            }
        }
        if idle == 0
            || idle > profile.idle_max_seconds
            || lifetime == 0
            || lifetime > profile.lifetime_max_seconds
        {
            return Err(Error::invalid("Requested TTL exceeds profile limits"));
        }
        if !profile.enabled {
            return Err(Error::forbidden());
        }
        // Shares the row lock profile deletion takes: a profile deleted after the caller read
        // it is not found here, and a delete waits until this session is visible to its check.
        let deleted: Option<Option<time::OffsetDateTime>> =
            sqlx::query_scalar("SELECT deleted_at FROM sandbox.profiles WHERE name=$1 FOR SHARE")
                .bind(&profile.name)
                .fetch_optional(&mut *tx)
                .await?;
        if matches!(deleted, Some(Some(_))) {
            return Err(Error::not_found());
        }
        if let Some(consumer) = &actor.consumer {
            if !consumer.settings.allowed_profiles.contains(&profile.name) {
                return Err(Error::forbidden());
            }
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM sandbox.sessions WHERE binding_consumer=$1 AND status<>'deleted'").bind(&actor.consumer_key).fetch_one(&mut *tx).await?;
            if count >= i64::from(consumer.settings.max_active_sandboxes) {
                return Err(quota());
            }
        }
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM sandbox.sessions WHERE status<>'deleted' AND subject_id=$3 AND (($4::uuid IS NULL AND consumer_id IS NULL AND issuer=$5) OR ($4 IS NOT NULL AND binding_consumer=$1 AND binding_tenant=$2))").bind(&actor.consumer_key).bind(&actor.tenant).bind(&actor.subject).bind(actor.consumer.as_ref().map(|c|c.consumer_id)).bind(&actor.issuer).fetch_one(&mut *tx).await?;
        if count >= i64::from(profile.max_active_per_subject) {
            return Err(quota());
        }
        let id = Uuid::now_v7();
        let operation = Uuid::now_v7();
        let resource: Option<Uuid> = None;
        let generation = binding.try_get::<i64, _>("generation")? + 1;
        let now = sqlx::query_scalar::<_, time::OffsetDateTime>(
            "SELECT date_trunc('milliseconds',clock_timestamp())",
        )
        .fetch_one(&mut *tx)
        .await?;
        let max = now + time::Duration::seconds(i64::from(lifetime));
        let create = resource_create(
            id,
            project,
            cluster,
            profile,
            &request.env,
            &secret_macs,
            timestamp(max)?,
        )?;
        let intent = json!({"create":create,"resourceRequests":[{"method":"POST","routeTemplate":"/api/v1/resources","pathParameters":{},"body":create}]});
        insert_operation(
            &mut tx,
            actor,
            operation,
            project,
            id,
            "createSandbox",
            &intent,
        )
        .await?;
        let row=sqlx::query("INSERT INTO sandbox.sessions(id,project_id,billing_project_id,cluster_id,consumer_id,tenant_id,subject_id,external_session_id,generation,previous_sandbox_id,profile_snapshot,status,last_activity_at,max_expires_at,created_at,issuer,client_id,binding_consumer,binding_tenant,resource_id,idle_timeout_seconds,idle_expires_at,operation_id,actor,env,secret_env_hmac) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'creating',$12,$13,$12,$14,$15,$16,$6,$17,$18,$19,$20,$21,$22,$23) RETURNING *")
            .bind(id).bind(project).bind(billing).bind(cluster).bind(actor.consumer.as_ref().map(|c|c.consumer_id)).bind(&actor.tenant).bind(&actor.subject).bind(&request.external_session_id).bind(generation).bind(previous).bind(serde_json::to_value(profile)?).bind(now).bind(max).bind(&actor.issuer).bind(&actor.client_id).bind(&actor.consumer_key).bind(resource).bind(i64::from(idle)).bind(now+time::Duration::seconds(i64::from(idle))).bind(operation).bind(serde_json::to_value(actor)?).bind(serde_json::to_value(&request.env)?).bind(serde_json::to_value(&secret_macs)?).fetch_one(&mut *tx).await?;
        if !request.secret_env.is_empty() {
            let sealed = self.secrets.seal(id, &request.secret_env)?;
            sqlx::query(
                "INSERT INTO sandbox.secret_env(sandbox_id,key_id,payload) VALUES($1,$2,$3)",
            )
            .bind(id)
            .bind(&sealed.key_id)
            .bind(&sealed.payload)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE sandbox.external_bindings SET current_sandbox_id=$5,generation=$6 WHERE consumer_key=$1 AND tenant_id=$2 AND subject_id=$3 AND external_session_id=$4").bind(&actor.consumer_key).bind(&actor.tenant).bind(&actor.subject).bind(&request.external_session_id).bind(id).bind(generation).execute(&mut *tx).await?;
        let response = MutationResponse {
            status: 202,
            body: serde_json::to_value(session(&row)?)?,
        };
        mutation::complete_mutation(
            &mut tx,
            Domain::Sandbox,
            &actor.scope,
            "createSandbox",
            key,
            id,
            operation,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
    /// Records a user interaction with the session's Resource; this row is the only idle
    /// record the reclaim decision reads.
    pub async fn activity(&self, id: Uuid) -> Result<(), Error> {
        touch(&self.pool, id).await
    }
}
/// Restarts the idle window of a `creating`/`ready` session.
pub(crate) async fn touch<'e>(executor: impl sqlx::PgExecutor<'e>, id: Uuid) -> Result<(), Error> {
    sqlx::query("UPDATE sandbox.sessions SET last_activity_at=date_trunc('milliseconds',clock_timestamp()),idle_expires_at=LEAST(max_expires_at,date_trunc('milliseconds',clock_timestamp())+idle_timeout_seconds*interval '1 second') WHERE id=$1 AND status IN ('creating','ready')").bind(id).execute(executor).await?;
    Ok(())
}
impl Store {
    pub async fn operation(&self, id: Uuid) -> Result<Value, Error> {
        let row = sqlx::query("SELECT o.*,s.billing_project_id FROM sandbox.operations o LEFT JOIN sandbox.sessions s ON s.id=o.object_id WHERE o.operation_id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(Error::not_found)?;
        Ok(
            json!({"operationId":id,"projectId":row.try_get::<Option<Uuid>,_>("project_id")?,"billingProjectId":row.try_get::<Option<Uuid>,_>("billing_project_id")?,"scope":row.try_get::<Option<Value>,_>("scope")?,"objectId":row.try_get::<Uuid,_>("object_id")?,"actor":row.try_get::<String,_>("actor")?,"actorIssuer":row.try_get::<String,_>("actor_issuer")?,"clientId":row.try_get::<String,_>("client_id")?,"action":row.try_get::<String,_>("action")?,"status":row.try_get::<String,_>("status")?,"result":row.try_get::<Option<Value>,_>("result")?,"intent":row.try_get::<Value,_>("intent")?,"createdAt":timestamp(row.try_get("created_at")?)?}),
        )
    }
}
async fn lock(tx: &mut Transaction<'_, Postgres>, key: &str) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO sandbox.concurrency_locks(lock_key) VALUES($1) ON CONFLICT DO NOTHING",
    )
    .bind(key)
    .execute(&mut **tx)
    .await?;
    sqlx::query("SELECT lock_key FROM sandbox.concurrency_locks WHERE lock_key=$1 FOR UPDATE")
        .bind(key)
        .fetch_one(&mut **tx)
        .await?;
    Ok(())
}
pub async fn insert_operation(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    id: Uuid,
    project: Uuid,
    object: Uuid,
    action: &str,
    intent: &Value,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO sandbox.operations(operation_id,project_id,actor,actor_issuer,client_id,object_id,action,status,intent,scope) VALUES($1,$2,$3,$4,$5,$6,$7,'accepted',$8,$9)").bind(id).bind(project).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id).bind(object).bind(action).bind(intent).bind(serde_json::to_value(&actor.scope)?).execute(&mut **tx).await?;
    Ok(())
}
fn quota() -> Error {
    Error::new(
        http::StatusCode::CONFLICT,
        "quota_exceeded",
        "Active sandbox concurrency limit reached (including unreleased resources)",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{restore, tests::keys};

    fn profile() -> SandboxProfile {
        serde_json::from_value(json!({
            "name":"ubuntu-24.04","revision":1,"imageId":Uuid::now_v7(),"cpu":"1","memory":"2Gi",
            "diskGiB":5,"sudo":true,"dockerMode":"none","egressPolicy":"public-web",
            "maxTimeoutSeconds":3600,"idleDefaultSeconds":1800,"idleMaxSeconds":7200,
            "lifetimeDefaultSeconds":14400,"lifetimeMaxSeconds":86400,"maxActivePerSubject":2,"enabled":true
        }))
        .unwrap_or_else(|e| unreachable!("valid profile: {e}"))
    }

    #[test]
    fn typed_create_uses_disk_gib_and_never_carries_clear_secrets() -> Result<(), Error> {
        let keys = keys();
        let request: CreateSandbox = serde_json::from_value(json!({
            "externalSessionId":"x","profile":"ubuntu-24.04","env":{"A":"1"},"secretEnv":{"TOKEN":"s3cr3t"}
        }))?;
        let macs = keys.macs(&request.secret_env);
        let expiry = timestamp(
            time::OffsetDateTime::now_utc()
                .replace_millisecond(0)
                .unwrap_or_else(|_| unreachable!()),
        )?;
        let (sandbox, project) = (Uuid::now_v7(), Uuid::now_v7());
        let create = resource_create(
            sandbox,
            project,
            Uuid::now_v7(),
            &profile(),
            &request.env,
            &macs,
            expiry,
        )?;
        let text = create.to_string();
        assert!(!text.contains("s3cr3t"), "{text}");
        assert_eq!(create["spec"]["profile"]["diskGiB"], 5);
        assert!(create["spec"]["profile"].get("diskGib").is_none());
        assert_eq!(
            create["owner"],
            json!({"projectId":project,"ownerService":"sandbox","ownerId":sandbox})
        );
        assert_eq!(
            create["spec"]["secretEnv"]["TOKEN"],
            json!(keys.mac("s3cr3t"))
        );
        // The typed contract round-trips, so Resource sees the same shape.
        let typed: CreateResource = serde_json::from_value(create.clone())?;
        assert_eq!(typed.kind, ResourceKind::Container);
        // The worker's continuation body differs only in the clear values; Resource blanks
        // secretEnv values before matching, so the key set must equal the intent's.
        let sent = restore(&create, &request.secret_env, &keys)?;
        assert_eq!(sent["spec"]["secretEnv"]["TOKEN"], "s3cr3t");
        let blank = |mut value: Value| {
            if let Some(map) = value
                .pointer_mut("/spec/secretEnv")
                .and_then(Value::as_object_mut)
            {
                map.values_mut().for_each(|v| *v = json!(""));
            }
            value
        };
        assert_eq!(blank(sent), blank(create.clone()));
        // Plain sessions omit secretEnv entirely.
        let plain = resource_create(
            sandbox,
            project,
            Uuid::now_v7(),
            &profile(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            expiry,
        )?;
        assert!(plain["spec"].get("secretEnv").is_none());
        // Digest input sees HMACs only and differs per value.
        let body = json!({"externalSessionId":"x","secretEnv":{"TOKEN":"s3cr3t"}});
        assert!(!keys.redact(&body).to_string().contains("s3cr3t"));
        assert_ne!(
            keys.redact(&body),
            keys.redact(&json!({"externalSessionId":"x","secretEnv":{"TOKEN":"t"}}))
        );
        // Debug output never shows values.
        assert!(!format!("{request:?}").contains("s3cr3t"));
        Ok(())
    }

    #[test]
    fn env_rules_match_resource() {
        let request = |body: Value| -> CreateSandbox {
            serde_json::from_value(body).unwrap_or_else(|e| unreachable!("{e}"))
        };
        for name in [
            "LW_X",
            "LABWEAVER_X",
            "LD_PRELOAD",
            "PATH",
            "HOME",
            "USER",
            "1A",
            "A-B",
            "",
        ] {
            let error =
                request(json!({"externalSessionId":"x","profile":"p","secretEnv":{name:"v"}}))
                    .validate_env();
            assert!(matches!(error, Err(EnvError::Invalid(_))), "{name}");
            assert_eq!(
                env_error(error.err().unwrap_or(EnvError::Duplicate)).status,
                http::StatusCode::BAD_REQUEST
            );
        }
        let duplicate = request(
            json!({"externalSessionId":"x","profile":"p","env":{"A":"1"},"secretEnv":{"A":"2"}}),
        )
        .validate_env();
        assert_eq!(duplicate, Err(EnvError::Duplicate));
        assert_eq!(
            env_error(EnvError::Duplicate).status,
            http::StatusCode::UNPROCESSABLE_ENTITY
        );
        let big = "x".repeat(contracts::sandbox::ENV_VALUE_BUDGET);
        assert!(
            request(
                json!({"externalSessionId":"x","profile":"p","env":{"A":big},"secretEnv":{"B":"1"}})
            )
            .validate_env()
            .is_err()
        );
        assert_eq!(request(json!({"externalSessionId":"x","profile":"p","env":{"A":"1"},"secretEnv":{"_B":"2"}})).validate_env(), Ok(()));
    }
}
