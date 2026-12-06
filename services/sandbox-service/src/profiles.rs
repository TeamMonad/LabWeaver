use crate::{Error, upstream::Upstream};
use contracts::{
    platform::{ListQuery, Page},
    resource::{BuiltinImageRef, DockerMode, GpuRequest},
    sandbox::SandboxProfile,
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse, MutationScope},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::BTreeSet;
use uuid::Uuid;
#[derive(Clone)]
pub struct Profiles {
    pub pool: PgPool,
}
pub async fn validate_with_resource(
    resource: &Upstream,
    profile: &SandboxProfile,
) -> Result<(), Error> {
    profile.validate().map_err(Error::invalid)?;
    let body = serde_json::to_value(profile.container_profile())?;
    resource
        .json(
            http::Method::POST,
            "/internal/v1/container-profiles/validate",
            resource.service_headers().await?,
            Some(&body),
        )
        .await?;
    Ok(())
}
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuiltinProfile {
    pub name: String,
    pub builtin_image: String,
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "diskGiB")]
    pub disk_gib: u32,
    pub sudo: bool,
    pub docker_mode: DockerMode,
    #[serde(default)]
    pub gpu: Option<GpuRequest>,
    #[serde(default)]
    pub node_group: Option<String>,
    pub egress_policy: String,
    pub max_timeout_seconds: u32,
    pub idle_default_seconds: u32,
    pub idle_max_seconds: u32,
    pub lifetime_default_seconds: u32,
    pub lifetime_max_seconds: u32,
    pub max_active_per_subject: u32,
}
impl BuiltinProfile {
    #[must_use]
    pub fn profile(&self, image_id: Uuid) -> SandboxProfile {
        SandboxProfile {
            name: self.name.clone(),
            revision: 1,
            image_id,
            cpu: self.cpu.clone(),
            memory: self.memory.clone(),
            disk_gib: self.disk_gib,
            sudo: self.sudo,
            docker_mode: self.docker_mode,
            gpu: self.gpu,
            node_group: self.node_group.clone(),
            egress_policy: self.egress_policy.clone(),
            max_timeout_seconds: self.max_timeout_seconds,
            idle_default_seconds: self.idle_default_seconds,
            idle_max_seconds: self.idle_max_seconds,
            lifetime_default_seconds: self.lifetime_default_seconds,
            lifetime_max_seconds: self.lifetime_max_seconds,
            max_active_per_subject: self.max_active_per_subject,
            enabled: true,
        }
    }
}
#[must_use]
pub fn pending<'a>(
    builtins: &'a [BuiltinProfile],
    existing: &BTreeSet<String>,
) -> Vec<&'a BuiltinProfile> {
    builtins
        .iter()
        .filter(|builtin| !existing.contains(&builtin.name))
        .collect()
}
impl Profiles {
    pub async fn names(&self) -> Result<BTreeSet<String>, Error> {
        Ok(sqlx::query_scalar("SELECT name FROM sandbox.profiles")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .collect())
    }
    pub async fn seed(&self, profile: &SandboxProfile) -> Result<bool, Error> {
        profile.validate().map_err(Error::invalid)?;
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query("INSERT INTO sandbox.profiles(name,current_revision,enabled,id) VALUES($1,1,$2,$3) ON CONFLICT (name) DO NOTHING")
            .bind(&profile.name)
            .bind(profile.enabled)
            .bind(Uuid::now_v7())
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
        if inserted {
            sqlx::query(
                "INSERT INTO sandbox.profile_versions(name,revision,snapshot) VALUES($1,1,$2)",
            )
            .bind(&profile.name)
            .bind(serde_json::to_value(profile)?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(inserted)
    }
    pub async fn seed_builtins(
        &self,
        resource: &Upstream,
        builtins: &[BuiltinProfile],
    ) -> Result<bool, Error> {
        let existing = self.names().await?;
        for builtin in pending(builtins, &existing) {
            let path = builtin_image_path(&builtin.builtin_image)?;
            let image: BuiltinImageRef = serde_json::from_value(
                resource
                    .json(
                        http::Method::GET,
                        &path,
                        resource.service_headers().await?,
                        None,
                    )
                    .await?,
            )?;
            let profile = builtin.profile(image.image_id);
            validate_with_resource(resource, &profile).await?;
            if self.seed(&profile).await? {
                tracing::info!(event = "sandbox.profile.seeded", profile = %profile.name);
            }
        }
        Ok(pending(builtins, &self.names().await?).is_empty())
    }
    pub async fn get(&self, name: &str) -> Result<SandboxProfile, Error> {
        let row = sqlx::query("SELECT v.snapshot FROM sandbox.profiles p JOIN sandbox.profile_versions v ON v.name=p.name AND v.revision=p.current_revision WHERE p.name=$1 AND p.deleted_at IS NULL").bind(name).fetch_optional(&self.pool).await?.ok_or_else(Error::not_found)?;
        Ok(serde_json::from_value(row.try_get("snapshot")?)?)
    }
    pub async fn list(&self, query: &ListQuery) -> Result<Page<SandboxProfile>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        let rows = sqlx::query("SELECT p.id,p.created_at,v.snapshot FROM sandbox.profiles p JOIN sandbox.profile_versions v ON v.name=p.name AND v.revision=p.current_revision WHERE p.deleted_at IS NULL AND ($1::timestamptz IS NULL OR (p.created_at,p.id)<($1,$2)) ORDER BY p.created_at DESC,p.id DESC LIMIT $3")
            .bind(position.as_ref().map(|p| p.created_at.get())).bind(position.as_ref().map(|p| p.id)).bind(i64::from(limit)+1).fetch_all(&self.pool).await?;
        let mut items = Vec::with_capacity(usize::from(limit));
        for row in rows.iter().take(usize::from(limit)) {
            items.push(serde_json::from_value(row.try_get("snapshot")?)?);
        }
        let next_cursor = if rows.len() > usize::from(limit) {
            let row = &rows[usize::from(limit) - 1];
            Some(mutation::encode_position(
                &contracts::platform::PagePosition {
                    id: row.try_get("id")?,
                    created_at: contracts::UtcTimestamp::from_utc(row.try_get("created_at")?)
                        .map_err(|_| Error::invalid("Invalid stored timestamp"))?,
                },
            )?)
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }
    pub async fn change(
        &self,
        scope: &MutationScope,
        actor: &str,
        issuer: &str,
        client: &str,
        key: &str,
        name: Option<&str>,
        expected: Option<u64>,
        body: &Value,
        validate: impl AsyncFnOnce(&SandboxProfile) -> Result<(), Error>,
    ) -> Result<MutationResponse, Error> {
        let mut profile: SandboxProfile = serde_json::from_value(body.clone())?;
        profile.validate().map_err(Error::invalid)?;
        if name.is_some_and(|n| n != profile.name) {
            return Err(Error::invalid("profile name cannot be changed"));
        }
        let (operation, method, route, path) = if let Some(name) = name {
            (
                "updateSandboxProfile",
                "PATCH",
                "/api/v1/sandbox-profiles/{name}",
                json!({"name":name}),
            )
        } else {
            (
                "createSandboxProfile",
                "POST",
                "/api/v1/sandbox-profiles",
                json!({}),
            )
        };
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: &path,
            body,
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(&mut tx, Domain::Sandbox, scope, operation, key, digest)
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
        let deleted: Option<bool> =
            sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM sandbox.profiles WHERE name=$1")
                .bind(&profile.name)
                .fetch_optional(&mut *tx)
                .await?;
        match (name.is_some(), deleted) {
            (true, None | Some(true)) => return Err(Error::not_found()),
            (false, Some(true)) => {
                return Err(Error::conflict(
                    "Profile name was used by a deleted profile",
                ));
            }
            _ => {}
        }
        validate(&profile).await?;
        write_revision(&mut tx, &mut profile, name.is_some(), expected).await?;
        let object_id: Uuid = sqlx::query_scalar("SELECT id FROM sandbox.profiles WHERE name=$1")
            .bind(&profile.name)
            .fetch_one(&mut *tx)
            .await?;
        let operation_id = Uuid::now_v7();
        let response = MutationResponse {
            status: if name.is_some() { 200 } else { 201 },
            body: serde_json::to_value(profile)?,
        };
        sqlx::query("INSERT INTO sandbox.operations(operation_id,actor,actor_issuer,client_id,object_id,action,status,result) VALUES($1,$2,$3,$4,$5,$6,'succeeded',$7)").bind(operation_id).bind(actor).bind(issuer).bind(client).bind(object_id).bind(operation).bind(&response.body).execute(&mut *tx).await?;
        mutation::complete_mutation(
            &mut tx,
            Domain::Sandbox,
            scope,
            operation,
            key,
            object_id,
            operation_id,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
    pub async fn delete(
        &self,
        scope: &MutationScope,
        actor: &str,
        issuer: &str,
        client: &str,
        key: &str,
        name: &str,
        expected: u64,
    ) -> Result<MutationResponse, Error> {
        const OPERATION: &str = "deleteSandboxProfile";
        let digest = MutationRequest {
            method: "DELETE",
            route_template: "/api/v1/sandbox-profiles/{name}",
            path_parameters: &json!({"name":name}),
            body: &json!({"ifMatch":expected}),
            byte_sha256: None,
        }
        .digest()?;
        let mut tx = self.pool.begin().await?;
        match mutation::reserve_mutation(&mut tx, Domain::Sandbox, scope, OPERATION, key, digest)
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
        let row = sqlx::query("SELECT id,current_revision FROM sandbox.profiles WHERE name=$1 AND deleted_at IS NULL FOR UPDATE")
            .bind(name)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(Error::not_found)?;
        if u64::try_from(row.try_get::<i64, _>("current_revision")?).ok() != Some(expected) {
            return Err(Error::conflict("Profile revision changed"));
        }
        let object_id: Uuid = row.try_get("id")?;
        let sessions: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM sandbox.sessions WHERE profile_snapshot->>'name'=$1 AND status<>'deleted' ORDER BY id LIMIT 50")
            .bind(name)
            .fetch_all(&mut *tx)
            .await?;
        if !sessions.is_empty() {
            return Err(Error::new(
                http::StatusCode::CONFLICT,
                "profile_in_use",
                "Sandbox sessions that are not deleted use this profile",
            )
            .with_references(
                sessions
                    .into_iter()
                    .map(|id| ("sandboxId".to_owned(), id.to_string())),
            ));
        }
        sqlx::query("UPDATE sandbox.profiles SET deleted_at=now(),enabled=false WHERE name=$1")
            .bind(name)
            .execute(&mut *tx)
            .await?;
        let operation_id = Uuid::now_v7();
        let response = MutationResponse {
            status: 204,
            body: Value::Null,
        };
        sqlx::query("INSERT INTO sandbox.operations(operation_id,actor,actor_issuer,client_id,object_id,action,status) VALUES($1,$2,$3,$4,$5,$6,'succeeded')").bind(operation_id).bind(actor).bind(issuer).bind(client).bind(object_id).bind(OPERATION).execute(&mut *tx).await?;
        mutation::complete_mutation(
            &mut tx,
            Domain::Sandbox,
            scope,
            OPERATION,
            key,
            object_id,
            operation_id,
            &response,
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }
}
async fn write_revision(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    profile: &mut SandboxProfile,
    update: bool,
    expected: Option<u64>,
) -> Result<(), Error> {
    if update {
        let row =
            sqlx::query("SELECT current_revision FROM sandbox.profiles WHERE name=$1 AND deleted_at IS NULL FOR UPDATE")
                .bind(&profile.name)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(Error::not_found)?;
        let current: i64 = row.try_get("current_revision")?;
        if expected != u64::try_from(current).ok() {
            return Err(Error::conflict("Profile revision changed"));
        }
        profile.revision = u64::try_from(
            current
                .checked_add(1)
                .ok_or_else(|| Error::conflict("Profile revision exhausted"))?,
        )
        .map_err(|_| Error::conflict("Profile revision exhausted"))?;
        sqlx::query("UPDATE sandbox.profiles SET current_revision=$2,enabled=$3 WHERE name=$1")
            .bind(&profile.name)
            .bind(
                i64::try_from(profile.revision)
                    .map_err(|_| Error::invalid("revision is too large"))?,
            )
            .bind(profile.enabled)
            .execute(&mut **tx)
            .await?;
    } else {
        if profile.revision != 1 {
            return Err(Error::invalid("new profile revision must be 1"));
        }
        sqlx::query(
            "INSERT INTO sandbox.profiles(name,current_revision,enabled,id) VALUES($1,1,$2,$3)",
        )
        .bind(&profile.name)
        .bind(profile.enabled)
        .bind(Uuid::now_v7())
        .execute(&mut **tx)
        .await?;
    }
    let revision =
        i64::try_from(profile.revision).map_err(|_| Error::invalid("revision is too large"))?;
    sqlx::query("INSERT INTO sandbox.profile_versions(name,revision,snapshot) VALUES($1,$2,$3)")
        .bind(&profile.name)
        .bind(revision)
        .bind(serde_json::to_value(profile)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
fn builtin_image_path(name: &str) -> Result<String, Error> {
    let mut url = url::Url::parse("https://resource.invalid/internal/v1/images/builtin")
        .map_err(|_| Error::invalid("Invalid builtin path"))?;
    url.path_segments_mut()
        .map_err(|()| Error::invalid("Invalid builtin path"))?
        .push(name);
    Ok(url.path().to_owned())
}
