//! Sandbox scenario contracts shared by REST, MCP and the reference client.
use crate::UtcTimestamp;
use crate::resource::{ContainerProfile, DockerMode, GpuRequest, GpuShareMode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Admin-managed runtime profile. Resource validates the image, capabilities,
/// egress policy and GPU placement (`POST /internal/v1/container-profiles/validate`)
/// before every new revision; Sandbox checks only shape and lifetime limits.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxProfile {
    pub name: String,
    pub revision: u64,
    /// Ready catalog container image.
    pub image_id: Uuid,
    pub cpu: String,
    pub memory: String,
    #[serde(rename = "diskGiB")]
    pub disk_gib: u32,
    #[serde(default)]
    pub sudo: bool,
    #[serde(default)]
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
    pub enabled: bool,
}
fn dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
/// Profile names may contain dots (`ubuntu-24.04`); same alphabet bounds as a DNS label.
fn profile_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && value.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}
/// Same rule as Resource's node-group label value: `[a-z0-9-]`, 1..=32, no edge `-`.
fn node_group(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
/// Upper bound of `lifetimeMaxSeconds` (one day).
const PROFILE_LIFETIME_MAX_SECONDS: u32 = 86_400;
/// Upper bound of `maxActivePerSubject`.
const PROFILE_MAX_ACTIVE_PER_SUBJECT: u32 = 100;
/// Upper bound of `diskGiB`, matching Resource's container profile rule.
const PROFILE_DISK_GIB_MAX: u32 = 1024;
impl SandboxProfile {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !profile_name(&self.name) || self.revision == 0 {
            return Err(
                "profile requires a lowercase name ([a-z0-9.-], at most 63) and nonzero revision",
            );
        }
        if self.cpu.is_empty()
            || self.memory.is_empty()
            || !(1..=PROFILE_DISK_GIB_MAX).contains(&self.disk_gib)
            || !dns_label(&self.egress_policy)
            || self.node_group.as_deref().is_some_and(|g| !node_group(g))
        {
            return Err(
                "profile requires cpu, memory, diskGiB 1..=1024, egressPolicy and a nodeGroup of 1-32 [a-z0-9-] not starting or ending with '-'",
            );
        }
        if self.gpu.is_some_and(|gpu| {
            gpu.count == 0 || (gpu.mode == GpuShareMode::TimeSlice && gpu.count != 1)
        }) {
            return Err("gpu count must be positive and exactly 1 for time_slice");
        }
        if self.max_timeout_seconds == 0
            || self.max_timeout_seconds > 3600
            || self.idle_default_seconds == 0
            || self.idle_default_seconds > self.idle_max_seconds
            || self.idle_max_seconds > self.lifetime_max_seconds
            || self.lifetime_default_seconds == 0
            || self.lifetime_default_seconds > self.lifetime_max_seconds
            || self.lifetime_max_seconds > PROFILE_LIFETIME_MAX_SECONDS
            || !(1..=PROFILE_MAX_ACTIVE_PER_SUBJECT).contains(&self.max_active_per_subject)
        {
            return Err(
                "profile time limits or concurrency are invalid: lifetimeMaxSeconds at most 86400, idleMaxSeconds at most lifetimeMaxSeconds, maxActivePerSubject 1..=100",
            );
        }
        Ok(())
    }
    /// The Resource container profile this Sandbox profile creates.
    #[must_use]
    pub fn container_profile(&self) -> ContainerProfile {
        ContainerProfile {
            name: self.name.clone(),
            image_id: self.image_id,
            cpu: self.cpu.clone(),
            memory: self.memory.clone(),
            disk_gib: self.disk_gib,
            sudo: self.sudo,
            docker_mode: self.docker_mode,
            gpu: self.gpu,
            node_group: self.node_group.clone(),
            egress_policy: self.egress_policy.clone(),
            max_timeout_seconds: u64::from(self.max_timeout_seconds),
        }
    }
}
#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSandbox {
    pub external_session_id: String,
    pub project_id: Option<Uuid>,
    pub cluster_id: Option<Uuid>,
    pub profile: String,
    pub idle_timeout_seconds: Option<u32>,
    pub max_lifetime_seconds: Option<u32>,
    /// Plain environment, returned by reads.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Write-only: values are never returned, logged or stored in clear; reads expose `secretEnvNames`.
    #[serde(default, skip_serializing)]
    pub secret_env: BTreeMap<String, String>,
}
impl std::fmt::Debug for CreateSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateSandbox")
            .field("external_session_id", &self.external_session_id)
            .field("project_id", &self.project_id)
            .field("profile", &self.profile)
            .field("env", &self.env)
            .field(
                "secret_env_names",
                &self.secret_env.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}
/// Combined `env` + `secretEnv` value budget (M3.4).
pub const ENV_VALUE_BUDGET: usize = 64 * 1024;
/// M3.4 name rule; runtime-owned names are reserved.
#[must_use]
pub fn valid_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && !name.starts_with("LW_")
        && !name.starts_with("LABWEAVER_")
        && !name.starts_with("LD_")
        && !["PATH", "HOME", "USER"].contains(&name)
}
/// Why `env`/`secretEnv` were rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnvError {
    /// A reserved or malformed name, or values over 64 KiB (HTTP 400).
    Invalid(&'static str),
    /// A name present in both maps (HTTP 422).
    Duplicate,
}
impl CreateSandbox {
    pub fn validate_env(&self) -> Result<(), EnvError> {
        if !self
            .env
            .keys()
            .chain(self.secret_env.keys())
            .all(|name| valid_env_name(name))
        {
            return Err(EnvError::Invalid("reserved or invalid env/secretEnv name"));
        }
        if self
            .secret_env
            .keys()
            .any(|name| self.env.contains_key(name))
        {
            return Err(EnvError::Duplicate);
        }
        if self
            .env
            .values()
            .chain(self.secret_env.values())
            .map(String::len)
            .sum::<usize>()
            > ENV_VALUE_BUDGET
        {
            return Err(EnvError::Invalid("environment values exceed 64 KiB"));
        }
        Ok(())
    }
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
    pub env: BTreeMap<String, String>,
    /// Names of the write-only secret variables; values are never returned.
    pub secret_env_names: Vec<String>,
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

/// Usage grouping. Consumer-scoped `GET /api/v1/sandbox-usage` accepts only `subject` and `project`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxUsageGroup {
    Consumer,
    Project,
    Subject,
    Profile,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageFormat {
    #[default]
    Json,
    Csv,
}
/// `[from, to)` window, at most 366 days. Only admin usage accepts `format=csv`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxUsageQuery {
    pub from: UtcTimestamp,
    pub to: UtcTimestamp,
    pub group_by: SandboxUsageGroup,
    #[serde(default)]
    pub format: UsageFormat,
}
/// `sessionSeconds` counts only the overlap of each session's lifetime with the window.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxUsageRow {
    pub key: String,
    pub sessions: u64,
    pub executions: u64,
    pub session_seconds: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SandboxUsageReport {
    pub from: UtcTimestamp,
    pub to: UtcTimestamp,
    pub group_by: SandboxUsageGroup,
    pub items: Vec<SandboxUsageRow>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> SandboxProfile {
        SandboxProfile {
            name: "ubuntu-24.04".into(),
            revision: 1,
            image_id: Uuid::nil(),
            cpu: "1".into(),
            memory: "2Gi".into(),
            disk_gib: 5,
            sudo: false,
            docker_mode: DockerMode::None,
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
    fn valid(change: impl FnOnce(&mut SandboxProfile)) -> bool {
        let mut profile = profile();
        change(&mut profile);
        profile.validate().is_ok()
    }

    #[test]
    fn lifetime_max_is_at_most_one_day() {
        assert!(valid(|p| p.lifetime_max_seconds = 86_400));
        assert!(!valid(|p| p.lifetime_max_seconds = 86_401));
    }

    #[test]
    fn idle_max_is_at_most_lifetime_max() {
        assert!(valid(|p| {
            p.idle_max_seconds = 14_400;
            p.lifetime_max_seconds = 14_400;
            p.lifetime_default_seconds = 14_400;
        }));
        assert!(!valid(|p| {
            p.idle_max_seconds = 14_401;
            p.lifetime_max_seconds = 14_400;
            p.lifetime_default_seconds = 14_400;
        }));
    }

    #[test]
    fn concurrency_is_one_to_one_hundred() {
        assert!(valid(|p| p.max_active_per_subject = 1));
        assert!(valid(|p| p.max_active_per_subject = 100));
        assert!(!valid(|p| p.max_active_per_subject = 0));
        assert!(!valid(|p| p.max_active_per_subject = 101));
    }

    #[test]
    fn disk_is_one_to_1024_gib() {
        assert!(valid(|p| p.disk_gib = 1));
        assert!(valid(|p| p.disk_gib = 1024));
        assert!(!valid(|p| p.disk_gib = 0));
        assert!(!valid(|p| p.disk_gib = 1025));
    }

    #[test]
    fn node_group_matches_resource_label_rule() {
        assert!(valid(|p| p.node_group = Some("general".into())));
        assert!(valid(|p| p.node_group = Some("a".into())));
        assert!(valid(|p| p.node_group = Some("gpu-v100-2".into())));
        assert!(valid(|p| p.node_group = Some("a".repeat(32))));
        assert!(!valid(|p| p.node_group = Some("a".repeat(33))));
        assert!(!valid(|p| p.node_group = Some(String::new())));
        assert!(!valid(|p| p.node_group = Some("-general".into())));
        assert!(!valid(|p| p.node_group = Some("general-".into())));
        assert!(!valid(|p| p.node_group = Some("General".into())));
        assert!(!valid(|p| p.node_group = Some("gpu.v100".into())));
        assert!(!valid(|p| p.node_group = Some("gpu_v100".into())));
    }
}
