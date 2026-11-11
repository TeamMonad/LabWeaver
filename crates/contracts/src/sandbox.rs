//! Sandbox scenario contracts shared by REST, MCP and the reference client.
use crate::UtcTimestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxProfile {
    pub name: String,
    pub revision: u64,
    pub image_digest: String,
    pub cpu: String,
    pub memory: String,
    pub disk_gi_b: u32,
    pub runtime_class: String,
    pub egress_extra: Vec<crate::resource::EgressEndpoint>,
    pub max_timeout_seconds: u32,
    pub idle_default_seconds: u32,
    pub idle_max_seconds: u32,
    pub lifetime_default_seconds: u32,
    pub lifetime_max_seconds: u32,
    pub max_active_per_subject: u32,
    pub enabled: bool,
}
impl SandboxProfile {
    #[must_use]
    pub fn python_data(image_digest: String) -> Self {
        Self {
            name: "python-data".into(),
            revision: 1,
            image_digest,
            cpu: "1".into(),
            memory: "2Gi".into(),
            disk_gi_b: 5,
            runtime_class: "labweaver-sandbox".into(),
            egress_extra: Vec::new(),
            max_timeout_seconds: 3600,
            idle_default_seconds: 1800,
            idle_max_seconds: 7200,
            lifetime_default_seconds: 14400,
            lifetime_max_seconds: 86400,
            max_active_per_subject: 2,
            enabled: true,
        }
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        let digest = self.image_digest.rsplit_once("@sha256:").map(|(_, d)| d);
        if self.name.is_empty()
            || self.name.len() > 63
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || self.revision == 0
            || !digest.is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(
                "profile requires a DNS label name, nonzero revision and pinned image digest",
            );
        }
        if self.cpu.is_empty()
            || self.memory.is_empty()
            || self.disk_gi_b == 0
            || self.runtime_class != "labweaver-sandbox"
            || self.max_timeout_seconds == 0
            || self.max_timeout_seconds > 3600
            || self.idle_default_seconds == 0
            || self.idle_default_seconds > self.idle_max_seconds
            || self.lifetime_default_seconds == 0
            || self.lifetime_default_seconds > self.lifetime_max_seconds
            || self.max_active_per_subject == 0
        {
            return Err("profile limits or sandbox runtime are invalid");
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSandbox {
    pub external_session_id: String,
    pub project_id: Option<Uuid>,
    pub cluster_id: Option<Uuid>,
    pub profile: String,
    pub idle_timeout_seconds: Option<u32>,
    pub max_lifetime_seconds: Option<u32>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxStatus {
    Creating,
    Ready,
    Deleting,
    Deleted,
    Failed,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sandbox {
    pub sandbox_id: Uuid,
    pub project_id: Uuid,
    pub subject_id: String,
    pub issuer: String,
    pub consumer_id: Option<Uuid>,
    pub tenant_id: Option<String>,
    pub cluster_id: Uuid,
    pub external_session_id: String,
    pub status: SandboxStatus,
    pub status_url: String,
    pub operation_id: Uuid,
    pub effective_profile: SandboxProfile,
    pub generation: u64,
    pub previous_sandbox_id: Option<Uuid>,
    pub workspace_reset: bool,
    pub resource_id: Option<Uuid>,
    pub resource_status: String,
    pub observed_at: Option<UtcTimestamp>,
    pub idle_timeout_seconds: u32,
    pub last_activity_at: UtcTimestamp,
    pub idle_expires_at: UtcTimestamp,
    pub max_expires_at: UtcTimestamp,
    pub created_at: UtcTimestamp,
    pub failure: Option<serde_json::Value>,
}
/// Filters are intersected with current permissions on every keyset page.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u16>,
    pub project_id: Option<Uuid>,
    pub status: Option<SandboxStatus>,
    pub subject_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenewSandbox {
    pub idle_timeout_seconds: Option<u32>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitQuery {
    pub wait_seconds: Option<u8>,
}
impl WaitQuery {
    pub fn seconds(self, default: u8) -> Result<u8, &'static str> {
        let value = self.wait_seconds.unwrap_or(default);
        if value > 60 {
            Err("waitSeconds must be between 0 and 60")
        } else {
            Ok(value)
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxOperation {
    pub operation_id: Uuid,
    pub project_id: Option<Uuid>,
    pub billing_project_id: Option<Uuid>,
    pub scope: Option<serde_json::Value>,
    pub object_id: Uuid,
    pub actor: String,
    pub actor_issuer: String,
    pub client_id: String,
    pub action: String,
    pub status: crate::platform::OperationStatus,
    pub intent: serde_json::Value,
    pub result: Option<serde_json::Value>,
    pub created_at: crate::UtcTimestamp,
}

/// Sandbox may durably queue an execution before Resource has allocated its ID.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxExecution {
    pub execution_id: Uuid,
    pub resource_id: Option<Uuid>,
    pub operation_id: Option<Uuid>,
    pub state: crate::resource::ExecutionState,
    pub argv: Option<Vec<String>>,
    pub shell: Option<String>,
    pub cwd: String,
    pub timeout_seconds: u64,
    pub created_at: UtcTimestamp,
    pub started_at: Option<UtcTimestamp>,
    pub finished_at: Option<UtcTimestamp>,
    pub exit_code: Option<i32>,
    pub cancel_requested: bool,
    pub cancel_reason: Option<crate::resource::CancelReason>,
    pub diagnostic_code: Option<String>,
    pub stdout: crate::resource::OutputPreview,
    pub stderr: crate::resource::OutputPreview,
    pub output_available: bool,
}
