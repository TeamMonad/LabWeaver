//! Immutable profile revisions and atomic mutation replay.
use crate::Error;
use contracts::{
    platform::{ListQuery, Page},
    sandbox::SandboxProfile,
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse, MutationScope},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct Profiles {
    pub pool: PgPool,
}
impl Profiles {
    /// Seed once; deployment changes never overwrite administrator settings.
    pub async fn seed(&self, digest: String) -> Result<(), Error> {
        let profile = SandboxProfile::python_data(digest);
        profile.validate().map_err(Error::invalid)?;
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query("INSERT INTO sandbox.profiles(name,current_revision,enabled,id) VALUES($1,1,true,$2) ON CONFLICT DO NOTHING").bind(&profile.name).bind(Uuid::now_v7()).execute(&mut *tx).await?.rows_affected();
        if inserted == 1 {
            sqlx::query(
                "INSERT INTO sandbox.profile_versions(name,revision,snapshot) VALUES($1,1,$2)",
            )
            .bind(&profile.name)
            .bind(serde_json::to_value(&profile)?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    pub async fn get(&self, name: &str) -> Result<SandboxProfile, Error> {
        let row = sqlx::query("SELECT v.snapshot FROM sandbox.profiles p JOIN sandbox.profile_versions v ON v.name=p.name AND v.revision=p.current_revision WHERE p.name=$1").bind(name).fetch_optional(&self.pool).await?.ok_or_else(Error::not_found)?;
        Ok(serde_json::from_value(row.try_get("snapshot")?)?)
    }
    pub async fn list(&self, query: &ListQuery) -> Result<Page<SandboxProfile>, Error> {
        let limit = query.limit().map_err(Error::invalid)?;
        let position = query
            .cursor
            .as_deref()
            .map(mutation::decode_position)
            .transpose()?;
        // Profiles use immutable creation time and a stable UUID cursor, independent
        // of revision updates. The UUID is stored, not reconstructed from a name.
        let rows = sqlx::query("SELECT p.id,p.created_at,v.snapshot FROM sandbox.profiles p JOIN sandbox.profile_versions v ON v.name=p.name AND v.revision=p.current_revision WHERE ($1::timestamptz IS NULL OR (p.created_at,p.id)<($1,$2)) ORDER BY p.created_at DESC,p.id DESC LIMIT $3")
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
    #[allow(clippy::too_many_arguments)]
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
}

async fn write_revision(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    profile: &mut SandboxProfile,
    update: bool,
    expected: Option<u64>,
) -> Result<(), Error> {
    if update {
        let row =
            sqlx::query("SELECT current_revision FROM sandbox.profiles WHERE name=$1 FOR UPDATE")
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
