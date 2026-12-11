//! Durable Workspace facts and short transactional operation acceptance.
use crate::{Error, template};
use contracts::{
    platform::{AcceptedStatus, ListQuery, Page, PagePosition},
    workspace::*,
};
use persistence::{
    Domain,
    mutation::{self, MutationDecision, MutationRequest, MutationResponse, MutationScope},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;
#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
}
#[derive(Clone)]
pub struct Actor {
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub scope: MutationScope,
}
#[derive(Clone)]
pub struct Step {
    pub name: String,
    pub action: String,
    pub resource_id: Option<Uuid>,
    pub request: Value,
    pub before: Option<ResourceFingerprint>,
}
impl Store {
    pub async fn workspace(&self, id: Uuid) -> Result<Workspace, Error> {
        let row = sqlx::query("SELECT * FROM workspace.workspaces WHERE id=$1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        let bindings = sqlx::query(
            "SELECT * FROM workspace.resource_bindings WHERE workspace_id=$1 ORDER BY logical_name",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let resources = bindings
            .iter()
            .map(|row| {
                Ok(ResourceBinding {
                    logical_name: row.try_get("logical_name")?,
                    resource_id: row.try_get("resource_id")?,
                    depends_on: row.try_get("depends_on")?,
                    shared: row.try_get("shared")?,
                    delete_policy: if row.try_get::<String, _>("delete_policy")? == "retain" {
                        DeletePolicy::Retain
                    } else {
                        DeletePolicy::Delete
                    },
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(Workspace {
            id,
            project_id: row.try_get("project_id")?,
            cluster_id: row.try_get("cluster_id")?,
            name: row.try_get("name")?,
            template_version_id: row.try_get("template_version_id")?,
            pi_enabled: row.try_get("pi_enabled")?,
            shared_directory_backing: row
                .try_get::<Option<String>, _>("shared_directory_backing")?
                .map(|value| serde_json::from_value(json!(value)))
                .transpose()?,
            parameters: serde_json::from_value(row.try_get("parameters")?)?,
            status: row.try_get("status")?,
            revision: u64::try_from(row.try_get::<i64, _>("revision")?)
                .map_err(|_| Error::invalid("Stored revision is invalid"))?,
            created_at: timestamp(row.try_get("created_at")?)?,
            ssh_endpoints: serde_json::from_value(row.try_get("ssh_endpoints")?)?,
            resources,
        })
    }
    pub async fn list(
        &self,
        projects: &[Uuid],
        workspace_id: Option<Uuid>,
        query: &ListQuery,
    ) -> Result<Page<Workspace>, Error> {
        let (limit, position) = position(query)?;
        let rows=sqlx::query("SELECT id,created_at FROM workspace.workspaces WHERE project_id=ANY($1) AND ($2::timestamptz IS NULL OR (created_at,id)<($2,$3)) AND ($5::uuid IS NULL OR id=$5) ORDER BY created_at DESC,id DESC LIMIT $4").bind(projects).bind(position.as_ref().map(|p|p.created_at.get())).bind(position.as_ref().map(|p|p.id)).bind(i64::from(limit)+1).bind(workspace_id).fetch_all(&self.pool).await?;
        let next = next_cursor(&rows, limit)?;
        let mut items = Vec::new();
        for row in rows.iter().take(usize::from(limit)) {
            items.push(self.workspace(row.try_get("id")?).await?);
        }
        Ok(Page {
            items,
            next_cursor: next,
        })
    }
    /// The project is either the authorized destination or the release's approved
    /// source project. Course templates require an Experiment release as well.
    pub(crate) async fn template(
        &self,
        id: Uuid,
        project: Option<Uuid>,
        course: Option<Uuid>,
    ) -> Result<TemplateVersion, Error> {
        let row = sqlx::query(
            "SELECT * FROM workspace.template_versions WHERE id=$1 AND
             (visibility='platform' OR (visibility='project' AND owner_id=$2)
              OR (visibility='course' AND owner_id=$3))",
        )
        .bind(id)
        .bind(project)
        .bind(course)
        .fetch_one(&self.pool)
        .await?;
        decode_template(&row)
    }
    pub(crate) async fn template_version(
        &self,
        id: Uuid,
        version: &str,
    ) -> Result<TemplateVersion, Error> {
        let row=sqlx::query("SELECT * FROM workspace.template_versions WHERE template_id=(SELECT template_id FROM workspace.template_versions WHERE id=$1) AND version=$2").bind(id).bind(version).fetch_one(&self.pool).await?;
        decode_template(&row)
    }
    pub(crate) async fn templates(
        &self,
        query: &ListQuery,
        projects: &[Uuid],
        courses: &[Uuid],
    ) -> Result<Page<TemplateVersion>, Error> {
        let (limit, position) = position(query)?;
        let rows = sqlx::query(
            "SELECT * FROM workspace.template_versions
             WHERE (visibility='platform' OR (visibility='project' AND owner_id=ANY($1))
                    OR (visibility='course' AND owner_id=ANY($2)))
             AND ($3::timestamptz IS NULL OR (created_at,id)<($3,$4))
             ORDER BY created_at DESC,id DESC LIMIT $5",
        )
        .bind(projects)
        .bind(courses)
        .bind(position.as_ref().map(|p| p.created_at.get()))
        .bind(position.as_ref().map(|p| p.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(&self.pool)
        .await?;
        Ok(Page {
            next_cursor: next_cursor(&rows, limit)?,
            items: rows
                .iter()
                .take(usize::from(limit))
                .map(decode_template)
                .collect::<Result<_, _>>()?,
        })
    }
    pub async fn begin<'a>(
        &'a self,
        actor: &Actor,
        key: &str,
        method: &str,
        route: &str,
        parameters: &Value,
        body: &Value,
    ) -> Result<(Transaction<'a, Postgres>, Option<MutationResponse>), Error> {
        let mut tx = self.pool.begin().await?;
        let digest = MutationRequest {
            method,
            route_template: route,
            path_parameters: parameters,
            body,
            byte_sha256: None,
        }
        .digest()?;
        let decision = mutation::reserve_mutation(
            &mut tx,
            Domain::Workspace,
            &actor.scope,
            &format!("{method} {route}"),
            key,
            digest,
        )
        .await?;
        match decision {
            MutationDecision::Conflict => Err(Error::new(
                http::StatusCode::CONFLICT,
                "idempotency_conflict",
                "Same key has different request content",
            )),
            MutationDecision::Replay(response) => Ok((tx, Some(response))),
            MutationDecision::Reserved => Ok((tx, None)),
        }
    }
    pub async fn accept(
        tx: &mut Transaction<'_, Postgres>,
        actor: &Actor,
        id: Uuid,
        project: Option<Uuid>,
        billing: Option<Uuid>,
        action: &str,
        steps: &[Step],
    ) -> Result<Uuid, Error> {
        let operation = Uuid::now_v7();
        sqlx::query("INSERT INTO workspace.operations(operation_id,project_id,billing_project_id,scope,actor,actor_issuer,client_id,object_id,action,status) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'accepted')").bind(operation).bind(project).bind(billing).bind(json!(actor.scope)).bind(&actor.subject).bind(&actor.issuer).bind(&actor.client_id).bind(id).bind(action).execute(&mut **tx).await?;
        for (index, step) in steps.iter().enumerate() {
            if matches!(step.action.as_str(), "create" | "sharedVolume") {
                if sqlx::query("SELECT resource_id FROM workspace.resource_bindings WHERE workspace_id=$1 AND logical_name=$2").bind(id).bind(&step.name).fetch_optional(&mut **tx).await?.is_some(){return Err(Error::conflict("Logical resource name is already bound"));}
                let reserved=sqlx::query("INSERT INTO workspace.creation_progress(workspace_id,logical_name,status,operation_id) VALUES($1,$2,'accepted',$3) ON CONFLICT(workspace_id,logical_name) DO UPDATE SET status='accepted',operation_id=excluded.operation_id,diagnostic=NULL WHERE workspace.creation_progress.status='succeeded'").bind(id).bind(&step.name).bind(operation).execute(&mut **tx).await?.rows_affected();
                if reserved != 1 {
                    return Err(Error::conflict(
                        "A prior creation attempt owns this logical resource; retry or clean it first",
                    ));
                }
            }
            sqlx::query("INSERT INTO workspace.operation_steps(operation_id,ordinal,logical_name,action,resource_id,request,status,before_fingerprint) VALUES($1,$2,$3,$4,$5,$6,'pending',$7)").bind(operation).bind(i32::try_from(index).map_err(|_|Error::invalid("Too many resources"))?).bind(&step.name).bind(&step.action).bind(step.resource_id).bind(&step.request).bind(step.before.as_ref().map(serde_json::to_value).transpose()?).execute(&mut **tx).await?;
        }
        Ok(operation)
    }
    pub async fn receipt(
        tx: &mut Transaction<'_, Postgres>,
        actor: &Actor,
        key: &str,
        method: &str,
        route: &str,
        id: Uuid,
        operation: Uuid,
        response: &MutationResponse,
    ) -> Result<(), Error> {
        mutation::complete_mutation(
            tx,
            Domain::Workspace,
            &actor.scope,
            &format!("{method} {route}"),
            key,
            id,
            operation,
            response,
        )
        .await?;
        Ok(())
    }
    pub async fn operation(
        &self,
        id: Uuid,
    ) -> Result<(OperationAuthorization, WorkspaceOperation), Error> {
        let row = sqlx::query("SELECT * FROM workspace.operations WHERE operation_id=$1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        let status: String = row.try_get("status")?;
        let authorization = OperationAuthorization {
            operation_id: id,
            workspace_id: row.try_get("object_id")?,
            project_id: row.try_get("project_id")?,
            billing_project_id: row.try_get("billing_project_id")?,
            scope: row.try_get("scope")?,
            actor: row.try_get("actor")?,
            actor_issuer: row.try_get("actor_issuer")?,
            client_id: row.try_get("client_id")?,
            action: row.try_get("action")?,
            status: serde_json::from_value(json!(status))?,
        };
        let steps = sqlx::query(
            "SELECT * FROM workspace.operation_steps WHERE operation_id=$1 ORDER BY ordinal",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let mut results = Vec::new();
        for step in steps {
            results.push(ResourceResult {
                logical_name: step.try_get("logical_name")?,
                resource_id: step.try_get("resource_id")?,
                status: step.try_get("status")?,
                operation_id: step.try_get("resource_operation_id")?,
                diagnostic: step.try_get("diagnostic")?,
            });
        }
        let operation = WorkspaceOperation {
            operation_id: id,
            workspace_id: authorization.workspace_id,
            status,
            action: authorization.action.clone(),
            results,
            created_at: timestamp(row.try_get("created_at")?)?,
        };
        Ok((authorization, operation))
    }
}
pub fn accepted(id: Uuid, operation: Uuid) -> Result<MutationResponse, Error> {
    Ok(MutationResponse {
        status: 202,
        body: serde_json::to_value(AcceptedWorkspaceOperation {
            workspace_id: id,
            operation_id: operation,
            status: AcceptedStatus::Accepted,
            status_url: format!("/api/v1/workspaces/operations/{operation}"),
            pi_session_id: None,
        })?,
    })
}
pub fn timestamp(value: time::OffsetDateTime) -> Result<String, Error> {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::invalid("Stored timestamp is invalid"))
}
fn decode_template(row: &sqlx::postgres::PgRow) -> Result<TemplateVersion, Error> {
    Ok(TemplateVersion {
        id: row.try_get("id")?,
        template: TemplateInput {
            name: row.try_get("name")?,
            version: row.try_get("version")?,
            visibility: serde_json::from_value(Value::String(row.try_get("visibility")?))?,
            owner_id: row.try_get("owner_id")?,
            parameters: serde_json::from_value(row.try_get("parameters")?)?,
            shared_directory: serde_json::from_value(
                row.try_get::<Option<Value>, _>("shared_directory")?
                    .unwrap_or(Value::Null),
            )?,
            resources: serde_json::from_value(row.try_get("resources")?)?,
        },
        created_at: timestamp(row.try_get("created_at")?)?,
    })
}
fn position(query: &ListQuery) -> Result<(u16, Option<PagePosition>), Error> {
    let limit = query.limit().map_err(Error::invalid)?;
    let position = query
        .cursor
        .as_deref()
        .map(mutation::decode_position)
        .transpose()
        .map_err(|_| Error::invalid("Invalid cursor"))?;
    Ok((limit, position))
}
fn next_cursor(rows: &[sqlx::postgres::PgRow], limit: u16) -> Result<Option<String>, Error> {
    if rows.len() <= usize::from(limit) {
        return Ok(None);
    }
    let row = &rows[usize::from(limit) - 1];
    Ok(Some(mutation::encode_position(&PagePosition {
        created_at: contracts::UtcTimestamp::from_utc(row.try_get("created_at")?)
            .map_err(|_| Error::invalid("Invalid stored timestamp"))?,
        id: row.try_get("id")?,
    })?))
}
/// Validate before side effects; errors carry exact DTO paths.
pub fn planned_resources(
    template: &TemplateInput,
    parameters: &std::collections::BTreeMap<String, Value>,
) -> Result<Vec<TemplateResource>, Error> {
    Ok(template::instantiate(template, parameters)?)
}
