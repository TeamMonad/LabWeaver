use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::{OperationId, ProjectId, Revision, UtcTimestamp};
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    Owner,
    Editor,
    Viewer,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveProjectRole {
    Owner,
    Editor,
    Viewer,
    OrgAdmin,
    PlatformAdmin,
}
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
    pub organization_id: Option<uuid::Uuid>,
    pub hidden: bool,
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PagePosition {
    pub created_at: UtcTimestamp,
    pub id: uuid::Uuid,
}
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
/// Restricted machine identity, not an external consumer or subject mapping.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceClientRequest {
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub operation_id: uuid::Uuid,
    pub action: WorkspaceClientAction,
}
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceClientAction {
    Create,
    Rotate,
    Disable,
}
/// Returned once over service TLS, never recorded in operation results/receipts.
#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceClientCredential {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub revision: u64,
    pub enabled: bool,
}
/// Current local policy, in addition to the independently verified caller JWT.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallerAuthorization {
    pub platform_admin: bool,
    pub project_id: Option<uuid::Uuid>,
    pub workspace_id: Option<uuid::Uuid>,
}
/// The caller's local role on one project, plus the Workspace identity and payer
/// bound to it. workspace-service reads this on every workspace, billing and
/// create call; `role` uses the same vocabulary as a Workspace action check
/// (`owner` may administer, `editor` may start and stop, `viewer` may only read).
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAuthorization {
    pub project_id: ProjectId,
    pub role: String,
    pub workspace_id: Option<uuid::Uuid>,
    pub billing_project_id: ProjectId,
}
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
/// The membership a course student project is created with. `owner` may
/// administer the project; `editor` may start and stop its resources.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CourseProjectMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: CourseProjectRole,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CourseProjectRole {
    Owner,
    Editor,
}
/// `POST /internal/v1/courses/payer-project` — the hidden project that pays for
/// one course, placed in the teacher's organization. The caller's idempotency
/// key decides whether a retry replays the project already created.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "CoursePayerProjectRequest")]
pub struct CreateCoursePayerProject {
    pub organization_id: uuid::Uuid,
    pub name: String,
}
/// `POST /internal/v1/courses/student-project` — the hidden project one student
/// or group runs a course's experiments in. `dnsLabel` is derived from the
/// course and the student/group, so a retry resolves to the same project.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "CourseStudentProjectRequest")]
pub struct CreateCourseStudentProject {
    pub course_id: uuid::Uuid,
    pub organization_id: Option<uuid::Uuid>,
    pub billing_project_id: ProjectId,
    pub name: String,
    pub dns_label: String,
    pub members: Vec<CourseProjectMember>,
}
/// The hidden project a course operation created or replayed.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InternalProject {
    pub project_id: ProjectId,
}
/// `GET /internal/v1/organizations/{id}/members` — whether one identity belongs
/// to an organization. `role` is `admin` for an administrator of the
/// organization or its parent, `member` for direct membership, and null
/// otherwise.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationMembership {
    pub member: bool,
    pub role: Option<String>,
}
/// `POST /internal/v1/directory/resolve` — resolve roster usernames in one call
/// instead of one directory search per student.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolveDirectoryUsers {
    pub usernames: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedDirectoryUsers {
    pub users: Vec<DirectoryUser>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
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
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub role: AccountRole,
    /// `None`/`true` hands the account a temporary password that Keycloak forces
    /// the first login to change. `false` sets the revealed password permanently,
    /// for accounts driven by automation that cannot complete an interactive login.
    #[serde(default)]
    pub temporary_password: Option<bool>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAccount {
    pub teacher: bool,
}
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
    pub inactive_days: Option<u32>,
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
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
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
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CurrentPolicies {
    pub terms: Option<PolicyDocument>,
    pub privacy: Option<PolicyDocument>,
    pub consent: ConsentState,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptPolicies {
    pub terms: Option<u32>,
    pub privacy: Option<u32>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentAccountStatus {
    Active,
    Disabled,
}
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
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateNotification {
    pub issuer: String,
    pub subject: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub link: Option<String>,
    pub dedupe_key: String,
    #[serde(default)]
    pub email: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotificationReceipt {
    pub id: uuid::Uuid,
    pub created: bool,
}
/// One Alertmanager webhook v4 delivery (M12 4.2). Alertmanager sends more
/// fields than the platform consumes; unknown fields are ignored on purpose,
/// so a newer Alertmanager never breaks notification delivery.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertmanagerWebhook {
    /// Group status: "firing" or "resolved".
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub alerts: Vec<AlertmanagerAlert>,
}
/// One alert inside a webhook delivery. `fingerprint` is Alertmanager's stable
/// hash of the label set; `startsAt` marks the episode, so a redelivery of the
/// same episode dedupes while a later refire of the same alert notifies again.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertmanagerAlert {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub annotations: std::collections::BTreeMap<String, String>,
    /// RFC3339 episode start as Alertmanager sends it; kept as a raw string so
    /// an unexpected format cannot fail the whole webhook.
    #[serde(default)]
    pub starts_at: String,
    pub fingerprint: String,
}
/// How many notifications `POST /internal/v1/alerts` actually created.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformAlertsAccepted {
    pub accepted: u32,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Announcement {
    pub id: uuid::Uuid,
    pub title: String,
    pub body: String,
    pub starts_at: UtcTimestamp,
    pub ends_at: UtcTimestamp,
    pub disruptive: bool,
    pub emergency_reason: Option<String>,
    pub created_by: String,
    pub created_at: UtcTimestamp,
    pub withdrawn_at: Option<UtcTimestamp>,
}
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
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditActorKind {
    User,
    OrgAdmin,
    PlatformAdmin,
    Service,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditEvent {
    pub id: uuid::Uuid,
    pub at: UtcTimestamp,
    pub actor_issuer: String,
    pub actor_subject: String,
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
    pub kind: Option<String>,
    pub subject: Option<String>,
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
    /// An administrator promoted a project image into the platform catalog.
    ImagePromote,
}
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
    pub fingerprint: String,
    pub comment: String,
    pub created_at: UtcTimestamp,
}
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
    pub roles: Vec<String>,
    pub account_status: Option<AccountStatus>,
    pub organizations: Vec<MeOrganization>,
    pub consent: ConsentState,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Site {
    pub name: String,
    pub logo_url: Option<String>,
    pub footer_contact: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SiteSettings {
    pub site_name: String,
    /// Zero disables classroom idle shutdown. Otherwise 600 through 604800 seconds.
    pub course_idle_seconds: u32,
    pub footer_contact: String,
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
    /// Omit to keep the current value; zero disables classroom idle shutdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub course_idle_seconds: Option<u32>,
    pub footer_contact: String,
    pub teacher_claim_values: Vec<String>,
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
    pub since: u64,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessMember {
    pub issuer: String,
    pub subject_id: String,
    pub role: ProjectRole,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAccessState {
    pub project_id: ProjectId,
    pub organization_id: Option<uuid::Uuid>,
    pub deleted: bool,
    pub members: Vec<AccessMember>,
    /// The project's DNS label for tailnet machine names; absent in snapshots
    /// produced before M10.
    #[serde(default)]
    pub dns_label: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSubjectRef {
    pub issuer: String,
    pub subject_id: String,
}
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
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubjectAccessState {
    pub issuer: String,
    pub subject_id: String,
    pub account_status: Option<AccountStatus>,
    pub ssh_keys: Vec<AccessSshKey>,
    /// Keycloak's username, which Headscale uses as its OIDC user name.
    #[serde(default)]
    pub username: Option<String>,
    /// Keycloak's email; Headscale's OIDC policy groups use this address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessSnapshot {
    pub revision: u64,
    pub full: bool,
    pub projects: Vec<ProjectAccessState>,
    pub organizations: Vec<OrganizationAccessState>,
    pub subjects: Vec<SubjectAccessState>,
    /// Every active platform administrator, present in full and incremental
    /// snapshots alike.
    #[serde(default)]
    pub platform_admins: Vec<AccessSubjectRef>,
}

/// Bounded, redacted diagnostics. Event messages and container output never
/// cross project boundaries through the node administration surface.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeDiagnostics {
    pub event_counts: std::collections::BTreeMap<String, u64>,
    pub operations: Vec<NodeLogEntry>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeLogEntry {
    pub preview_id: uuid::Uuid,
    pub version: i32,
    pub operation: NodeOperation,
    pub status: NodeStepStatus,
    pub at: String,
}
/// A node availability operation in the M12 operations allowlist. Cordon and
/// drain need a 24-hour announcement when they affect running workloads;
/// uncordon never does.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeOperation {
    Cordon,
    Drain,
    Uncordon,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpNodeRequest {
    pub operation: NodeOperation,
    /// Confirm one step of the referenced preview, never a background loop.
    pub confirm: bool,
    #[serde(default)]
    pub cancel: bool,
    pub preview_id: Option<uuid::Uuid>,
    pub version: Option<i32>,
    /// A published disruptive notice containing [node:<name>:<operation>] on its own line.
    pub announcement_id: Option<uuid::Uuid>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImpactVm {
    pub id: uuid::Uuid,
    pub project_id: uuid::Uuid,
    pub name: String,
    pub namespace: String,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImpactSandbox {
    pub id: uuid::Uuid,
    pub project_id: uuid::Uuid,
    pub name: String,
    /// Whether a human has attached to the sandbox through the Gateway; an
    /// API-only session is not interactive.
    pub interactive: bool,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImpactGpu {
    pub resource_id: uuid::Uuid,
    pub project_id: uuid::Uuid,
    pub gpu_class: String,
}
/// Running workloads on one node before a cordon, drain or uncordon.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeImpact {
    pub node: String,
    pub node_uid: String,
    pub cordoned: bool,
    pub blockers: Vec<String>,
    pub remaining_pods: Vec<String>,
    /// Sorted same-stage Pod UID/resourceVersion pairs bound to this preview.
    pub pod_versions: Vec<String>,
    pub vms: Vec<ImpactVm>,
    pub sandboxes: Vec<ImpactSandbox>,
    pub gpu_holders: Vec<ImpactGpu>,
    #[serde(default)]
    pub requires_announce: bool,
    #[serde(default)]
    pub announce_reason: Option<String>,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStepStatus {
    Preview,
    InProgress,
    Blocked,
    Succeeded,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpNodeResult {
    pub preview_id: uuid::Uuid,
    pub version: i32,
    pub operation: NodeOperation,
    pub announcement_id: Option<uuid::Uuid>,
    pub status: NodeStepStatus,
    pub detail: Option<String>,
    pub accepted: bool,
    pub impact: NodeImpact,
}
