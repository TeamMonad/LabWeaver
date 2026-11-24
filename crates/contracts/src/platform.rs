//! General platform contracts. These are the Supervisor-owned v3 facts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{OperationId, ProjectId, Revision, UtcTimestamp};

/// Project roles, independent of course roles.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}

/// Caller-specific role; platform administration is not a stored membership.
/// `org_admin` is derived from organization administration of the project's
/// organization (or its parent): view, stop resources and open terminal/VNC/files,
/// but never change members or delete.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveProjectRole {
    Owner,
    Editor,
    Viewer,
    OrgAdmin,
    PlatformAdmin,
}

/// The caller's effective access to one project.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAccess {
    pub role: EffectiveProjectRole,
    pub via_organization_admin: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "PlatformProject")]
pub struct Project {
    pub id: ProjectId,
    pub effective_role: EffectiveProjectRole,
    pub access: ProjectAccess,
    pub name: String,
    pub description: Option<String>,
    pub billing_project_id: ProjectId,
    /// `None` means the project belongs directly to the platform.
    pub organization_id: Option<uuid::Uuid>,
    /// Course student projects are hidden from ordinary project pickers.
    pub hidden: bool,
    /// Stable lowercase DNS label generated from the name at creation.
    pub dns_label: String,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
    pub updated_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "CreatePlatformProject")]
pub struct CreateProject {
    pub name: String,
    pub description: Option<String>,
    /// One of the caller's organizations, or absent for a platform project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<uuid::Uuid>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "UpdatePlatformProject")]
pub struct UpdateProject {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectMember {
    pub id: uuid::Uuid,
    pub project_id: ProjectId,
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetProjectMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
}

/// An object that still refers to a project or organization; reported to clients as
/// a `ProblemDetails.violations` entry with `field: "projectReference"` and
/// `message: "<service> <kind> <objectId>"`.
#[derive(Clone, Debug)]
pub struct ProjectReference {
    pub service: String,
    pub object_id: uuid::Uuid,
    pub kind: String,
}
impl ProjectReference {
    pub const FIELD: &'static str = "projectReference";
    #[must_use]
    pub fn violation(&self, code: &crate::DiagnosticCode) -> crate::Violation {
        crate::Violation {
            field: Self::FIELD.to_owned(),
            code: code.clone(),
            message: format!("{} {} {}", self.service, self.kind, self.object_id),
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetBillingProject {
    pub billing_project_id: ProjectId,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumerSettings {
    pub allowed_tenants: Vec<String>,
    pub allowed_profiles: Vec<String>,
    #[serde(default = "default_consumer_limit")]
    pub max_active_sandboxes: u32,
    pub default_cluster_id: uuid::Uuid,
    pub billing_project_id: ProjectId,
    pub can_delegate_subject: bool,
    pub enabled: bool,
}
const fn default_consumer_limit() -> u32 {
    20
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateConsumer {
    pub client_id: String,
    #[serde(flatten)]
    pub settings: ConsumerSettings,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Consumer {
    pub consumer_id: uuid::Uuid,
    pub client_id: String,
    #[serde(flatten)]
    pub settings: ConsumerSettings,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Accepted,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptedOperation {
    pub operation_id: OperationId,
    pub status: AcceptedStatus,
    pub status_url: String,
}
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptedStatus {
    Accepted,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlatformOperation {
    pub operation_id: OperationId,
    pub project_id: Option<ProjectId>,
    pub actor: String,
    pub client_id: String,
    pub object_id: uuid::Uuid,
    pub action: String,
    pub status: OperationStatus,
    pub result: Option<serde_json::Value>,
    pub created_at: UtcTimestamp,
}

/// Durable source event, retried by its owning service until acknowledged.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserOperationEvent {
    pub source_service: String,
    pub source_operation_id: OperationId,
    pub project_id: Option<ProjectId>,
    pub actor: String,
    pub actor_issuer: String,
    pub client_id: String,
    pub object_id: uuid::Uuid,
    pub action: String,
    pub status: OperationStatus,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}
impl ListQuery {
    pub fn limit(&self) -> Result<u16, &'static str> {
        match self.limit.unwrap_or(50) {
            limit @ 1..=200 => Ok(limit),
            _ => Err("limit must be between 1 and 200"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// The cursor contains only a keyset position, never authorization or filters.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PagePosition {
    pub created_at: UtcTimestamp,
    pub id: uuid::Uuid,
}

/// Object invisibility takes precedence over an action denial.
#[must_use]
pub const fn scope_status(visible: bool, action_allowed: bool) -> u16 {
    if !visible {
        404
    } else if !action_allowed {
        403
    } else {
        200
    }
}

/// Authoritative payer binding, served only to the Resource service identity.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingBinding {
    pub source_kind: BillingBindingKind,
    pub source_id: uuid::Uuid,
    pub billing_project_id: uuid::Uuid,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingBindingKind {
    Consumer,
    Project,
    Course,
}

/// Complete snapshot, not a boolean supplied by an administrator request.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BillingBindings {
    pub bindings: Vec<BillingBinding>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryUser {
    pub issuer: String,
    pub subject_id: String,
    pub username: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryQuery {
    pub query: String,
}

// ---------------------------------------------------------------------------
// M8 platform foundation: accounts, organizations, consent, notifications,
// announcements, audit, SSH keys, site settings, feedback and access snapshot.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    /// Created by an administrator; the realm user is being provisioned.
    Provisioning,
    Active,
    Disabled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    Student,
    Teacher,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    pub id: uuid::Uuid,
    pub issuer: String,
    /// Realm user ID; absent while provisioning.
    pub subject: Option<String>,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub status: AccountStatus,
    pub teacher: bool,
    pub disabled_at: Option<UtcTimestamp>,
    pub retain_until: Option<UtcTimestamp>,
    pub last_login_at: Option<UtcTimestamp>,
    pub created_by: String,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAccount {
    /// Student or staff number; becomes the realm username.
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub role: AccountRole,
}

/// Administrator change of an account's realm role `teacher` (`If-Match` revision).
/// The account view answers at once; the durable account command grants or
/// revokes the realm role in Keycloak afterwards.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAccount {
    pub teacher: bool,
}

/// CSV text. Account import columns: `username,displayName,email,role`
/// (role `student|teacher`). Batch disable: `username`. Organization member
/// import: `username[,organization]`. At most 2000 data rows; an optional
/// header row whose first cell is `username` is skipped.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsvImport {
    pub csv: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CsvRowStatus {
    Accepted,
    Rejected,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsvRowResult {
    /// 1-based data row number (the header row is not counted).
    pub row: u32,
    pub username: String,
    pub status: CsvRowStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Synchronous per-row validation. Accepted rows continue in the background
/// operation (if any); its final result lists per-row outcomes and, without
/// SMTP, one-time temporary passwords delivered once to the initiating admin.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsvBatchResult {
    pub operation_id: Option<OperationId>,
    pub status_url: Option<String>,
    pub rows: Vec<CsvRowResult>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountQuery {
    /// Only active accounts without a login in this many days (or never).
    pub inactive_days: Option<u32>,
    /// Case-insensitive username, display name or email substring.
    pub q: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationKind {
    College,
    Group,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Organization {
    pub id: uuid::Uuid,
    pub parent_id: Option<uuid::Uuid>,
    pub name: String,
    pub kind: OrganizationKind,
    pub revision: Revision,
    pub created_at: UtcTimestamp,
    pub updated_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateOrganization {
    /// Parent college; organizations are at most two levels deep.
    pub parent_id: Option<uuid::Uuid>,
    pub name: String,
    pub kind: OrganizationKind,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateOrganization {
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationSubject {
    pub organization_id: uuid::Uuid,
    pub issuer: String,
    pub subject_id: String,
    /// Account username when the subject has an account.
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddOrganizationSubject {
    pub issuer: String,
    pub subject_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentAttribute {
    Department,
}

/// First-login rule: a user whose realm attribute equals `value` joins the organization.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssignmentRule {
    pub id: uuid::Uuid,
    pub organization_id: uuid::Uuid,
    pub attribute: AssignmentAttribute,
    pub value: String,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAssignmentRule {
    pub attribute: AssignmentAttribute,
    pub value: String,
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PolicyKind {
    Terms,
    Privacy,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyDocument {
    pub kind: PolicyKind,
    pub version: u32,
    pub body: String,
    pub published_at: UtcTimestamp,
    pub published_by: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishPolicy {
    pub kind: PolicyKind,
    pub body: String,
}

/// Current versions and whether the caller accepted every published one.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CurrentPolicies {
    pub terms: Option<PolicyDocument>,
    pub privacy: Option<PolicyDocument>,
    pub consent: ConsentState,
}

/// Versions being accepted; each must equal the current published version.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptPolicies {
    pub terms: Option<u32>,
    pub privacy: Option<u32>,
}

/// Account standing reported to the Gateway with the consent answer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentAccountStatus {
    Active,
    Disabled,
}

/// `accepted` is true when every published kind's current version was accepted
/// (true when nothing is published). `terms`/`privacy` are current versions.
/// `accountStatus` is `disabled` once an administrator disabled the account; a
/// subject without an account row (a service client) is `active`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentState {
    pub accepted: bool,
    pub terms: Option<u32>,
    pub privacy: Option<u32>,
    pub account_status: ConsentAccountStatus,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsentQuery {
    pub issuer: String,
    pub subject: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Notification {
    pub id: uuid::Uuid,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub link: Option<String>,
    pub created_at: UtcTimestamp,
    pub read_at: Option<UtcTimestamp>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationPage {
    pub items: Vec<Notification>,
    pub next_cursor: Option<String>,
    pub unread_count: u64,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationQuery {
    pub unread: Option<bool>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

/// Marks the listed notifications (or all with `all: true`) of the caller as read.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MarkNotificationsRead {
    #[serde(default)]
    pub ids: Vec<uuid::Uuid>,
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MarkedRead {
    pub updated: u64,
}

/// Internal: idempotent by `dedupeKey` (a repeated key returns the first notification).
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateNotification {
    pub issuer: String,
    pub subject: String,
    /// Lowercase `[a-z][a-z0-9_.]*`, for example `resource.retention`.
    pub kind: String,
    pub title: String,
    pub body: String,
    /// Portal-relative link starting with `/`.
    pub link: Option<String>,
    pub dedupe_key: String,
    /// Also send by email when SMTP is configured and the account has an address.
    #[serde(default)]
    pub email: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationReceipt {
    pub id: uuid::Uuid,
    pub created: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Announcement {
    pub id: uuid::Uuid,
    pub title: String,
    pub body: String,
    pub starts_at: UtcTimestamp,
    pub ends_at: UtcTimestamp,
    /// Maintenance that stops or restarts user environments.
    pub disruptive: bool,
    pub emergency_reason: Option<String>,
    pub created_by: String,
    pub created_at: UtcTimestamp,
    /// Set when an administrator withdrew the announcement.
    pub withdrawn_at: Option<UtcTimestamp>,
}

/// A disruptive announcement must start at least 24 hours after publication
/// unless `emergencyReason` is given.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateAnnouncement {
    pub title: String,
    pub body: String,
    pub starts_at: UtcTimestamp,
    pub ends_at: UtcTimestamp,
    #[serde(default)]
    pub disruptive: bool,
    pub emergency_reason: Option<String>,
}

/// Authority behind an audited act: `user` (own project membership or personal
/// data), `org_admin` (administrator of the project's organization without a
/// membership), `platform_admin` (platform administration) or `service` (a
/// service client or internal service identity).
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditActorKind {
    User,
    OrgAdmin,
    PlatformAdmin,
    Service,
}

/// Login events, connection events and projected user operations (`kind`
/// `operation`, detail carries the source service, action and status).
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditEvent {
    pub id: uuid::Uuid,
    pub at: UtcTimestamp,
    pub actor_issuer: String,
    pub actor_subject: String,
    /// Account username of the actor; `None` without an account row (service identities).
    pub actor_username: Option<String>,
    pub actor_display_name: Option<String>,
    pub actor_kind: AuditActorKind,
    pub client_id: Option<String>,
    pub client_ip: Option<String>,
    pub kind: String,
    pub project_id: Option<uuid::Uuid>,
    pub object: Option<String>,
    pub detail: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditPage {
    pub items: Vec<AuditEvent>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditQuery {
    /// Exact event kind, for example `auth.login` or `terminal_connect`.
    pub kind: Option<String>,
    /// Actor subject.
    pub subject: Option<String>,
    /// Authority the actor used: own membership, organization administration,
    /// platform administration or a service identity.
    pub actor_kind: Option<AuditActorKind>,
    pub from: Option<UtcTimestamp>,
    pub to: Option<UtcTimestamp>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionEventKind {
    TerminalConnect,
    ConsoleConnect,
    TunnelConnect,
    FileRead,
    FileWrite,
    StaffAccess,
}

/// Internal gateway connection event; `eventId` (UUIDv7) is the idempotency key.
/// `actorKind` comes from the owning service's authorization answer (relays);
/// when absent (proxied file reads and writes) Supervisor derives it from the
/// project of `resourceId`, or of the sandbox named by `object`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionAuditEvent {
    pub event_id: uuid::Uuid,
    pub at: UtcTimestamp,
    pub kind: ConnectionEventKind,
    pub actor_issuer: String,
    pub actor_subject: String,
    pub actor_client_id: String,
    pub actor_kind: Option<AuditActorKind>,
    pub client_ip: Option<String>,
    pub project_id: Option<uuid::Uuid>,
    pub resource_id: Option<uuid::Uuid>,
    pub object: String,
    pub detail: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SshKey {
    pub id: uuid::Uuid,
    pub algorithm: String,
    pub public_key: String,
    /// `SHA256:<base64>` fingerprint.
    pub fingerprint: String,
    pub comment: String,
    pub created_at: UtcTimestamp,
}

/// OpenSSH public key line: ed25519, ecdsa P-256/P-384 or RSA with at least 3072 bits.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddSshKey {
    pub public_key: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeOrganization {
    pub id: uuid::Uuid,
    pub name: String,
    pub kind: OrganizationKind,
    pub parent_id: Option<uuid::Uuid>,
    pub member: bool,
    pub admin: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Me {
    pub issuer: String,
    pub subject: String,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    /// Signed realm roles relevant to the portal (`platform_admin`, `teacher`).
    pub roles: Vec<String>,
    pub account_status: Option<AccountStatus>,
    pub organizations: Vec<MeOrganization>,
    pub consent: ConsentState,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Site {
    pub name: String,
    /// `/api/v1/site/logo?v=<revision>` when a logo is configured.
    pub logo_url: Option<String>,
    pub footer_contact: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteSettings {
    pub site_name: String,
    pub footer_contact: String,
    /// `staffType` values that grant the realm role `teacher` on first login.
    pub teacher_claim_values: Vec<String>,
    pub logo_url: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub enum LogoContentType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/svg+xml")]
    Svg,
}

/// At most 256 KiB decoded. SVG is re-serialized without scripts, event
/// handlers, foreign objects or external references.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogoUpload {
    pub content_type: LogoContentType,
    pub data_base64: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateSiteSettings {
    pub site_name: String,
    pub footer_contact: String,
    pub teacher_claim_values: Vec<String>,
    /// New logo; omitted keeps the current logo.
    #[serde(default)]
    pub logo: Option<LogoUpload>,
    #[serde(default)]
    pub remove_logo: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackCategory {
    Feedback,
    Report,
    PersonalInfo,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackStatus {
    Open,
    Resolved,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Feedback {
    pub id: uuid::Uuid,
    pub reporter_issuer: String,
    pub reporter_subject: String,
    /// Account username of the reporter; `None` without an account row.
    pub reporter_username: Option<String>,
    pub reporter_display_name: Option<String>,
    pub category: FeedbackCategory,
    pub page: Option<String>,
    pub resource_ref: Option<String>,
    pub body: String,
    pub status: FeedbackStatus,
    pub resolution: Option<String>,
    pub resolved_by: Option<String>,
    pub resolved_at: Option<UtcTimestamp>,
    pub created_at: UtcTimestamp,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateFeedback {
    pub category: FeedbackCategory,
    pub page: Option<String>,
    pub resource_ref: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveFeedback {
    pub resolution: String,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeedbackQuery {
    pub status: Option<FeedbackStatus>,
    pub cursor: Option<String>,
    pub limit: Option<u16>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSnapshotQuery {
    /// Last applied revision, or `0` when nothing was applied yet. Revisions
    /// start at 1, so `0` is never a held revision and always answers a full
    /// snapshot.
    pub since: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
}

/// Complete current state of one changed project; `deleted` projects have no members.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAccessState {
    pub project_id: ProjectId,
    pub organization_id: Option<uuid::Uuid>,
    pub deleted: bool,
    pub members: Vec<AccessMember>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSubjectRef {
    pub issuer: String,
    pub subject_id: String,
}

/// Complete current state of one changed organization.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationAccessState {
    pub organization_id: uuid::Uuid,
    pub parent_id: Option<uuid::Uuid>,
    pub deleted: bool,
    pub admins: Vec<AccessSubjectRef>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSshKey {
    pub id: uuid::Uuid,
    pub public_key: String,
    pub fingerprint: String,
}

/// Complete current state of one changed subject; `accountStatus` is absent
/// when the subject has no account row.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubjectAccessState {
    pub issuer: String,
    pub subject_id: String,
    pub account_status: Option<AccountStatus>,
    pub ssh_keys: Vec<AccessSshKey>,
}

/// Changes after `since` up to `revision` (always ≥ 1), as complete per-object
/// states. `full` is true exactly when `since` is `0` or ahead of `revision`
/// (for example after a Supervisor restore); the consumer then replaces its
/// whole cache. Otherwise only objects changed after `since` are listed.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSnapshot {
    pub revision: u64,
    pub full: bool,
    pub projects: Vec<ProjectAccessState>,
    pub organizations: Vec<OrganizationAccessState>,
    pub subjects: Vec<SubjectAccessState>,
}
