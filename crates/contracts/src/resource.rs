mod platform;
pub use platform::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::str::FromStr;
#[derive(Clone, Debug, Eq, JsonSchema, Ord, PartialEq, PartialOrd)]
#[schemars(with = "String", extend("pattern" = r"^-?(0|[1-9][0-9]*)[.][0-9]{6}$", "format" = "fixed-decimal-6"))]
pub struct FixedDecimal {
    canonical: String,
    scaled_value: i128,
}
impl FixedDecimal {
    pub const SCALE: i128 = 1_000_000;
    pub fn parse(value: &str) -> Result<Self, ResourceError> {
        let (negative, unsigned) = value
            .strip_prefix('-')
            .map_or((false, value), |value| (true, value));
        let Some((whole, fractional)) = unsigned.split_once('.') else {
            return Err(ResourceError::InvalidDecimal);
        };
        if whole.is_empty()
            || fractional.len() != 6
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fractional.bytes().all(|byte| byte.is_ascii_digit())
            || (whole.len() > 1 && whole.starts_with('0'))
            || (negative && whole == "0" && fractional == "000000")
        {
            return Err(ResourceError::InvalidDecimal);
        }
        let scaled_whole = whole
            .parse::<i128>()
            .map_err(|_| ResourceError::InvalidDecimal)?
            .checked_mul(Self::SCALE)
            .ok_or(ResourceError::InvalidDecimal)?;
        let scaled_fraction = fractional
            .parse::<i128>()
            .map_err(|_| ResourceError::InvalidDecimal)?;
        let scaled = scaled_whole
            .checked_add(scaled_fraction)
            .ok_or(ResourceError::InvalidDecimal)?;
        Self::from_scaled(if negative { -scaled } else { scaled })
    }
    pub fn from_scaled(value: i128) -> Result<Self, ResourceError> {
        let scaled_value = value;
        let negative = value < 0;
        let magnitude = value.unsigned_abs();
        let whole = magnitude / Self::SCALE as u128;
        let fractional = magnitude % Self::SCALE as u128;
        if whole > i128::MAX as u128 / Self::SCALE as u128
            || (whole == i128::MAX as u128 / Self::SCALE as u128
                && fractional > i128::MAX as u128 % Self::SCALE as u128)
        {
            return Err(ResourceError::InvalidDecimal);
        }
        let canonical = if negative {
            format!("-{whole}.{fractional:06}")
        } else {
            format!("{whole}.{fractional:06}")
        };
        Ok(Self {
            canonical,
            scaled_value,
        })
    }
    #[must_use]
    pub fn zero() -> Self {
        Self {
            canonical: "0.000000".to_owned(),
            scaled_value: 0,
        }
    }
    #[must_use]
    pub fn scaled(&self) -> i128 {
        self.scaled_value
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }
}
impl Display for FixedDecimal {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical)
    }
}
impl FromStr for FixedDecimal {
    type Err = ResourceError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}
impl Serialize for FixedDecimal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical)
    }
}
impl<'de> Deserialize<'de> for FixedDecimal {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Money {
    pub currency: String,
    pub amount: FixedDecimal,
}
impl Money {
    pub fn validate(&self) -> Result<(), ResourceError> {
        if self.currency.is_empty()
            || self.currency.len() > 32
            || !self
                .currency
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ResourceError::InvalidMoney);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ResourceError {
    #[error("invalid fixed-precision decimal")]
    InvalidDecimal,
    #[error("invalid money amount")]
    InvalidMoney,
}

// M9 resource governance: pools, quota/Credits/reservation requests, classroom
// reservations and the Credits surfaces the already-implemented billing store exposes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolKind {
    Platform,
    Organization,
    Course,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pool {
    pub id: uuid::Uuid,
    pub kind: PoolKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_pool_id: Option<uuid::Uuid>,
    pub cpu: String,
    pub memory: String,
    pub storage_gib: i64,
    pub gpu: String,
    pub vm_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits_account_project_id: Option<uuid::Uuid>,
    pub overcommitted: bool,
    pub revision: i64,
    pub created_at: crate::UtcTimestamp,
    pub updated_at: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdatePool {
    pub cpu: String,
    pub memory: String,
    pub storage_gib: i64,
    pub gpu: String,
    pub vm_count: i32,
    /// Omit to preserve the Credits account, send null to unbind, or a UUID
    /// to bind a project in the pool's organization (no organization for the
    /// platform pool). Omit for course pools. Active or scheduled billing
    /// requires at least one pool to retain a funded account.
    #[serde(default, deserialize_with = "pool_account_patch", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<uuid::Uuid>")]
    pub credits_account_project_id: Option<Option<uuid::Uuid>>,
}

// Serde's default Option visitor collapses a present null and an absent
// field. Invoke this visitor only for present fields; default handles absence.
fn pool_account_patch<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<uuid::Uuid>>, D::Error> {
    Option::<uuid::Uuid>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod pool_patch_tests {
    use super::UpdatePool;
    use serde_json::{Value, json};
    use uuid::Uuid;

    #[test]
    fn pool_updates_preserve_assignment_intent_across_a_json_round_trip() {
        let mut body = json!({"cpu":"4","memory":"8Gi","storageGib":12,"gpu":"0","vmCount":1});
        let unchanged: UpdatePool = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(unchanged.credits_account_project_id, None);
        assert_eq!(serde_json::to_value(unchanged).unwrap(), body);

        body["creditsAccountProjectId"] = Value::Null;
        let clear: UpdatePool = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(clear.credits_account_project_id, Some(None));
        assert_eq!(serde_json::to_value(clear).unwrap(), body);

        let project = Uuid::from_u128(42);
        body["creditsAccountProjectId"] = json!(project);
        let bind: UpdatePool = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(bind.credits_account_project_id, Some(Some(project)));
        assert_eq!(serde_json::to_value(bind).unwrap(), body);

        body["creditsAccountProjectId"] = json!("");
        assert!(serde_json::from_value::<UpdatePool>(body).is_err());
    }
}
/// Supervisor asks Resource to reserve a new project's default ceiling inside its
/// organization pool and the platform root pool. `organizationId` is only a
/// cross-check: Resource reads the authoritative value from its access feed and
/// refuses a mismatch.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReserveProject {
    pub project_id: uuid::Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<uuid::Uuid>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Quota,
    Credits,
    Reservation,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestTarget {
    Project,
    Course,
    Organization,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Pending,
    Approved,
    Rejected,
    Cancelled,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceRequest {
    pub id: uuid::Uuid,
    pub kind: RequestKind,
    pub target: RequestTarget,
    pub target_id: uuid::Uuid,
    pub requested: RequestedResources,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
    pub reason: String,
    pub status: RequestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routed_to_pool: Option<uuid::Uuid>,
    pub requested_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<crate::UtcTimestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    pub created_at: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateResourceRequest {
    pub kind: RequestKind,
    pub target: RequestTarget,
    pub target_id: uuid::Uuid,
    pub requested: RequestedResources,
    #[serde(default)]
    pub duration_seconds: Option<i64>,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecideResourceRequest {
    #[serde(default)]
    pub note: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemporaryGrant {
    pub id: uuid::Uuid,
    pub request_id: uuid::Uuid,
    pub target: RequestTarget,
    pub target_id: uuid::Uuid,
    pub delta: RequestedResources,
    pub expires_at: crate::UtcTimestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reverted_at: Option<crate::UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reservation {
    pub id: uuid::Uuid,
    pub course_id: uuid::Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<uuid::Uuid>,
    /// Weekday bit mask: bit 0 is Monday through bit 6 is Sunday
    /// (`1 << 0` = Monday … `1 << 6` = Sunday); a valid mask is in `1..=127`.
    pub weekday_mask: i32,
    pub start_time: String,
    pub end_time: String,
    pub timezone: String,
    pub template_version_id: uuid::Uuid,
    pub count: i32,
    pub node_group: String,
    pub status: String,
    pub revision: i64,
    pub created_at: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateReservation {
    pub course_id: uuid::Uuid,
    /// Weekday bit mask: bit 0 is Monday through bit 6 is Sunday
    /// (`1 << 0` = Monday … `1 << 6` = Sunday); a valid mask is in `1..=127`.
    pub weekday_mask: i32,
    pub start_time: String,
    pub end_time: String,
    #[serde(default = "default_reservation_timezone")]
    pub timezone: String,
    pub template_version_id: uuid::Uuid,
    pub count: i32,
    pub node_group: String,
}
fn default_reservation_timezone() -> String {
    "Asia/Shanghai".to_owned()
}
// Credits surfaces backed by the existing billing store.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditAccount {
    pub project_id: uuid::Uuid,
    pub balance: String,
    pub spent: String,
    pub revision: i64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditOperationRequest {
    pub kind: CreditOperationKind,
    #[serde(default)]
    pub project_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub destination_project_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub entry_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub amount: Option<String>,
    pub reason: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CreditOperationKind {
    Grant,
    Transfer,
    Adjust,
    Reverse,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsBatchRequest {
    pub batch_id: uuid::Uuid,
    pub rows: Vec<CreditsBatchRow>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsBatchRow {
    pub project_id: uuid::Uuid,
    pub amount: String,
    pub reason: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsBatchResult {
    pub batch_id: uuid::Uuid,
    pub rows: Vec<CreditsBatchRowResult>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreditsBatchRowResult {
    pub row: usize,
    pub project_id: uuid::Uuid,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RateVersion {
    pub id: uuid::Uuid,
    pub meter: String,
    pub resource_class: String,
    pub credits_per_unit: String,
    pub unit: String,
    pub effective_from: crate::UtcTimestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_until: Option<crate::UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishRateVersion {
    pub meter: String,
    pub resource_class: String,
    pub credits_per_unit: String,
    pub unit: String,
    pub effective_from: crate::UtcTimestamp,
    #[serde(default)]
    pub effective_until: Option<crate::UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingSettings {
    pub version: i64,
    pub billing_enabled: bool,
    pub effective_from: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateBillingSettings {
    pub version: i64,
    pub billing_enabled: bool,
    pub effective_from: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateBalanceAlertThreshold {
    pub threshold: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BalanceAlert {
    pub project_id: uuid::Uuid,
    pub threshold: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub below_notified_at: Option<crate::UtcTimestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zero_notified_at: Option<crate::UtcTimestamp>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageExportRow {
    pub group: String,
    pub group_id: String,
    pub vcpu_hours: String,
    pub gib_memory_hours: String,
    pub gib_storage_hours: String,
    pub gpu_hours: String,
    pub credits: String,
}

// Internal pool management for Supervisor (organization pools) and Experiment (course
// pools); the ceiling starts at zero until an administrator or an approved request
// raises it.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePool {
    pub kind: PoolKind,
    #[serde(default)]
    pub owner_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub parent_pool_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub credits_account_project_id: Option<uuid::Uuid>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PoolAllocation {
    pub pool_id: uuid::Uuid,
    /// Sum of child pool ceilings plus project ceilings inside this pool.
    pub allocated: RequestedResources,
    /// Course pools only: requests of the running containers and VMs in the course's
    /// student projects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<RequestedResources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency_cap: Option<i32>,
    /// Distinct active Workspace environments, not the number of machines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_environments: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CourseStudentLimits {
    pub project_id: uuid::Uuid,
    pub limits: ProjectLimits,
    pub reserved: bool,
}

/// A point-in-time capacity check, not a reservation. Only a committed machine
/// creation reserves one full execution limit per student or group project.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CourseLimits {
    pub course_id: uuid::Uuid,
    pub course_pool_id: uuid::Uuid,
    pub payer_project_id: uuid::Uuid,
    pub approved: bool,
    /// Live comparison against the course and every ancestor, not the stored pool flag.
    pub overcommitted: bool,
    pub limits: ProjectLimits,
    pub available: RequestedResources,
    pub concurrency_cap: i32,
    pub missing_individual_projects: i64,
    /// Active individual projects. Group reservations already reduce available.
    pub students: Vec<CourseStudentLimits>,
}

/// A billing row whose exact fields are owned by the billing store (entries, usage
/// intervals, charges and operation receipts). `additionalProperties` stays an object
/// so the generated OpenAPI round-trips through utoipa's `RefOr`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(transparent)]
#[schemars(extend("additionalProperties" = true))]
pub struct BillingRow(pub serde_json::Map<String, serde_json::Value>);

/// The resource quantities a request asks for, a grant applies and a pool accounts
/// with. Every field is optional so a Credits request carries only `credits`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestedResources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_count: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<String>,
}

/// Immutable object identity for the stage's backup service. No download grant.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupArtifact {
    pub artifact_id: uuid::Uuid,
    pub project_id: uuid::Uuid,
    pub key: String,
    #[schemars(extend("minLength" = 1))]
    pub version: String,
    #[schemars(extend("pattern" = "^[0-9a-f]{64}$"))]
    pub sha256: String,
    pub size: u64,
    pub expires_at: crate::UtcTimestamp,
}

/// A device registered on the stage tailnet. `id` is Headscale's node id.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetDevice {
    pub id: String,
    pub hostname: String,
    pub ip: String,
    pub issuer: String,
    pub subject: String,
    pub first_seen: crate::UtcTimestamp,
    pub last_seen: crate::UtcTimestamp,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetDeviceList {
    pub items: Vec<TailnetDevice>,
}
/// A connection observed by the stage access router. Identity and destination
/// references are null if they could not be resolved when the flow was recorded.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetFlowRecord {
    pub at: crate::UtcTimestamp,
    pub src_ip: String,
    pub node_id: Option<String>,
    pub subject: Option<String>,
    pub dst_ip: String,
    pub dst_port: u16,
    pub proto: String,
    pub resource_id: Option<uuid::Uuid>,
    pub project_id: Option<uuid::Uuid>,
}
/// One name the `--mode tailnet-dns` sidecar turns into a Headscale A record.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetDnsRecord {
    pub name: String,
    pub ip: String,
}
/// One NEW conntrack entry observed by the `--mode access-audit` sidecar.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetFlow {
    pub at: crate::UtcTimestamp,
    pub src_ip: String,
    pub dst_ip: String,
    pub dst_port: u16,
    pub proto: String,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TailnetFlowBatch {
    pub flows: Vec<TailnetFlow>,
}
