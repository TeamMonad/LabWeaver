//! Central catalog of the new Supervisor routes and their Rust DTOs.
use crate::platform::{
    AcceptedOperation, Consumer, ConsumerSettings, CreateConsumer, CreateProject, Page,
    PlatformOperation, Project, ProjectMember, SetBillingProject, SetProjectMember, UpdateProject,
    UserOperationEvent,
};
use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};

pub struct PlatformRoute {
    pub id: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub body: Option<&'static str>,
    pub response: &'static str,
    pub status: u16,
    pub if_match: bool,
    pub list: bool,
    pub internal: bool,
}
macro_rules! route {
    ($id:literal,$method:literal,$path:literal,$body:expr,$response:literal,$status:literal,$revision:literal,$list:literal,$internal:literal) => {
        PlatformRoute {
            id: $id,
            method: $method,
            path: $path,
            body: $body,
            response: $response,
            status: $status,
            if_match: $revision,
            list: $list,
            internal: $internal,
        }
    };
}
pub const PLATFORM_ROUTES: &[PlatformRoute] = &[
    route!(
        "billingBindingsReadiness",
        "get",
        "/internal/v1/billing-bindings/readiness",
        None,
        "BillingBindings",
        200,
        false,
        false,
        true
    ),
    route!(
        "searchDirectoryUsers",
        "get",
        "/api/v1/directory/users",
        None,
        "DirectoryUserList",
        200,
        false,
        false,
        false
    ),
    route!(
        "listPlatformProjects",
        "get",
        "/api/v1/projects",
        None,
        "PlatformProjectPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createPlatformProject",
        "post",
        "/api/v1/projects",
        Some("CreatePlatformProject"),
        "PlatformProject",
        201,
        false,
        false,
        false
    ),
    route!(
        "getPlatformProject",
        "get",
        "/api/v1/projects/{id}",
        None,
        "PlatformProject",
        200,
        false,
        false,
        false
    ),
    route!(
        "updatePlatformProject",
        "patch",
        "/api/v1/projects/{id}",
        Some("UpdatePlatformProject"),
        "PlatformProject",
        200,
        true,
        false,
        false
    ),
    route!(
        "deletePlatformProject",
        "delete",
        "/api/v1/projects/{id}",
        None,
        "DeletedObject",
        200,
        true,
        false,
        false
    ),
    route!(
        "listPlatformMembers",
        "get",
        "/api/v1/projects/{id}/members",
        None,
        "PlatformMemberPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "setPlatformMember",
        "post",
        "/api/v1/projects/{id}/members",
        Some("SetProjectMember"),
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "getPlatformMember",
        "get",
        "/api/v1/projects/{id}/members/{subjectId}",
        None,
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "updatePlatformMember",
        "patch",
        "/api/v1/projects/{id}/members/{subjectId}",
        Some("SetProjectMember"),
        "ProjectMember",
        200,
        false,
        false,
        false
    ),
    route!(
        "deletePlatformMember",
        "delete",
        "/api/v1/projects/{id}/members/{subjectId}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    route!(
        "setPlatformBilling",
        "put",
        "/api/v1/projects/{id}/billing",
        Some("SetBillingProject"),
        "PlatformProject",
        200,
        true,
        false,
        false
    ),
    route!(
        "getPlatformOperation",
        "get",
        "/api/v1/projects/operations/{id}",
        None,
        "PlatformOperation",
        200,
        false,
        false,
        false
    ),
    route!(
        "listUserOperations",
        "get",
        "/api/v1/user-operations",
        None,
        "UserOperationPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "listConsumers",
        "get",
        "/api/v1/admin/clients",
        None,
        "ConsumerPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createConsumer",
        "post",
        "/api/v1/admin/clients",
        Some("CreateConsumer"),
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "getConsumer",
        "get",
        "/api/v1/admin/clients/{id}",
        None,
        "Consumer",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateConsumer",
        "patch",
        "/api/v1/admin/clients/{id}",
        Some("ConsumerSettings"),
        "AcceptedOperation",
        202,
        true,
        false,
        false
    ),
    route!(
        "disableConsumer",
        "delete",
        "/api/v1/admin/clients/{id}",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "rotateConsumer",
        "post",
        "/api/v1/admin/clients/{id}/rotate",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "resolveExternalSubject",
        "post",
        "/internal/v1/external-subjects/resolve",
        None,
        "PlatformProject",
        200,
        false,
        false,
        true
    ),
    route!(
        "getCurrentConsumer",
        "get",
        "/internal/v1/consumer",
        None,
        "Consumer",
        200,
        false,
        false,
        true
    ),
    route!(
        "projectUserOperation",
        "post",
        "/internal/v1/user-operations",
        Some("UserOperationEvent"),
        "NoContent",
        204,
        false,
        false,
        true
    ),
    // M8 accounts (platform_admin).
    route!(
        "listAccounts",
        "get",
        "/api/v1/admin/accounts",
        None,
        "AccountPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createAccount",
        "post",
        "/api/v1/admin/accounts",
        Some("CreateAccount"),
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "importAccounts",
        "post",
        "/api/v1/admin/accounts/import",
        Some("CsvImport"),
        "CsvBatchResult",
        200,
        false,
        false,
        false
    ),
    route!(
        "disableAccounts",
        "post",
        "/api/v1/admin/accounts/disable",
        Some("CsvImport"),
        "CsvBatchResult",
        200,
        false,
        false,
        false
    ),
    route!(
        "getAccount",
        "get",
        "/api/v1/admin/accounts/{id}",
        None,
        "Account",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateAccount",
        "patch",
        "/api/v1/admin/accounts/{id}",
        Some("UpdateAccount"),
        "Account",
        200,
        true,
        false,
        false
    ),
    route!(
        "resetAccountPassword",
        "post",
        "/api/v1/admin/accounts/{id}/reset-password",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "disableAccount",
        "post",
        "/api/v1/admin/accounts/{id}/disable",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    route!(
        "enableAccount",
        "post",
        "/api/v1/admin/accounts/{id}/enable",
        None,
        "AcceptedOperation",
        202,
        false,
        false,
        false
    ),
    // M8 organizations (platform_admin).
    route!(
        "listOrganizations",
        "get",
        "/api/v1/admin/organizations",
        None,
        "OrganizationPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createOrganization",
        "post",
        "/api/v1/admin/organizations",
        Some("CreateOrganization"),
        "Organization",
        201,
        false,
        false,
        false
    ),
    route!(
        "getOrganization",
        "get",
        "/api/v1/admin/organizations/{id}",
        None,
        "Organization",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateOrganization",
        "patch",
        "/api/v1/admin/organizations/{id}",
        Some("UpdateOrganization"),
        "Organization",
        200,
        true,
        false,
        false
    ),
    route!(
        "deleteOrganization",
        "delete",
        "/api/v1/admin/organizations/{id}",
        None,
        "DeletedObject",
        200,
        true,
        false,
        false
    ),
    route!(
        "listOrganizationMembers",
        "get",
        "/api/v1/admin/organizations/{id}/members",
        None,
        "OrganizationSubjectPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "addOrganizationMember",
        "post",
        "/api/v1/admin/organizations/{id}/members",
        Some("AddOrganizationSubject"),
        "OrganizationSubject",
        200,
        false,
        false,
        false
    ),
    route!(
        "deleteOrganizationMember",
        "delete",
        "/api/v1/admin/organizations/{id}/members/{subjectId}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    route!(
        "listOrganizationAdmins",
        "get",
        "/api/v1/admin/organizations/{id}/admins",
        None,
        "OrganizationSubjectPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "addOrganizationAdmin",
        "post",
        "/api/v1/admin/organizations/{id}/admins",
        Some("AddOrganizationSubject"),
        "OrganizationSubject",
        200,
        false,
        false,
        false
    ),
    route!(
        "deleteOrganizationAdmin",
        "delete",
        "/api/v1/admin/organizations/{id}/admins/{subjectId}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    route!(
        "listAssignmentRules",
        "get",
        "/api/v1/admin/organizations/{id}/rules",
        None,
        "AssignmentRuleList",
        200,
        false,
        false,
        false
    ),
    route!(
        "createAssignmentRule",
        "post",
        "/api/v1/admin/organizations/{id}/rules",
        Some("CreateAssignmentRule"),
        "AssignmentRule",
        201,
        false,
        false,
        false
    ),
    route!(
        "deleteAssignmentRule",
        "delete",
        "/api/v1/admin/organizations/{id}/rules/{ruleId}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    route!(
        "importOrganizationMembers",
        "post",
        "/api/v1/admin/organizations/{id}/import",
        Some("CsvImport"),
        "CsvBatchResult",
        200,
        false,
        false,
        false
    ),
    // M8 policies.
    route!(
        "getCurrentPolicies",
        "get",
        "/api/v1/policies/current",
        None,
        "CurrentPolicies",
        200,
        false,
        false,
        false
    ),
    route!(
        "acceptPolicies",
        "post",
        "/api/v1/policies/accept",
        Some("AcceptPolicies"),
        "ConsentState",
        200,
        false,
        false,
        false
    ),
    route!(
        "listPolicies",
        "get",
        "/api/v1/admin/policies",
        None,
        "PolicyDocumentList",
        200,
        false,
        false,
        false
    ),
    route!(
        "publishPolicy",
        "post",
        "/api/v1/admin/policies",
        Some("PublishPolicy"),
        "PolicyDocument",
        201,
        false,
        false,
        false
    ),
    // M8 notifications and announcements.
    route!(
        "listNotifications",
        "get",
        "/api/v1/notifications",
        None,
        "NotificationPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "markNotificationsRead",
        "post",
        "/api/v1/notifications/read",
        Some("MarkNotificationsRead"),
        "MarkedRead",
        200,
        false,
        false,
        false
    ),
    route!(
        "listCurrentAnnouncements",
        "get",
        "/api/v1/announcements",
        None,
        "AnnouncementList",
        200,
        false,
        false,
        false
    ),
    route!(
        "listAnnouncements",
        "get",
        "/api/v1/admin/announcements",
        None,
        "AnnouncementPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "createAnnouncement",
        "post",
        "/api/v1/admin/announcements",
        Some("CreateAnnouncement"),
        "Announcement",
        201,
        false,
        false,
        false
    ),
    route!(
        "withdrawAnnouncement",
        "delete",
        "/api/v1/admin/announcements/{id}",
        None,
        "Announcement",
        200,
        false,
        false,
        false
    ),
    // M8 audit.
    route!(
        "listAuditEvents",
        "get",
        "/api/v1/admin/audit",
        None,
        "AuditPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "listProjectAuditEvents",
        "get",
        "/api/v1/projects/{id}/audit",
        None,
        "AuditPage",
        200,
        false,
        true,
        false
    ),
    // M8 personal data.
    route!(
        "getMe",
        "get",
        "/api/v1/me",
        None,
        "Me",
        200,
        false,
        false,
        false
    ),
    route!(
        "listSshKeys",
        "get",
        "/api/v1/me/ssh-keys",
        None,
        "SshKeyList",
        200,
        false,
        false,
        false
    ),
    route!(
        "addSshKey",
        "post",
        "/api/v1/me/ssh-keys",
        Some("AddSshKey"),
        "SshKey",
        201,
        false,
        false,
        false
    ),
    route!(
        "deleteSshKey",
        "delete",
        "/api/v1/me/ssh-keys/{id}",
        None,
        "DeletedObject",
        200,
        false,
        false,
        false
    ),
    // M8 site settings and feedback.
    route!(
        "getSite",
        "get",
        "/api/v1/site",
        None,
        "Site",
        200,
        false,
        false,
        false
    ),
    route!(
        "getSiteLogo",
        "get",
        "/api/v1/site/logo",
        None,
        "SiteLogo",
        200,
        false,
        false,
        false
    ),
    route!(
        "getSiteSettings",
        "get",
        "/api/v1/admin/site-settings",
        None,
        "SiteSettings",
        200,
        false,
        false,
        false
    ),
    route!(
        "updateSiteSettings",
        "put",
        "/api/v1/admin/site-settings",
        Some("UpdateSiteSettings"),
        "SiteSettings",
        200,
        false,
        false,
        false
    ),
    route!(
        "createFeedback",
        "post",
        "/api/v1/feedback",
        Some("CreateFeedback"),
        "Feedback",
        201,
        false,
        false,
        false
    ),
    route!(
        "listFeedback",
        "get",
        "/api/v1/admin/feedback",
        None,
        "FeedbackPage",
        200,
        false,
        true,
        false
    ),
    route!(
        "resolveFeedback",
        "post",
        "/api/v1/admin/feedback/{id}/resolve",
        Some("ResolveFeedback"),
        "Feedback",
        200,
        false,
        false,
        false
    ),
    // M8 internal, service JWT only (no caller token).
    route!(
        "getAccessSnapshot",
        "get",
        "/internal/v1/access-snapshot",
        None,
        "AccessSnapshot",
        200,
        false,
        false,
        true
    ),
    route!(
        "createNotification",
        "post",
        "/internal/v1/notifications",
        Some("CreateNotification"),
        "NotificationReceipt",
        200,
        false,
        false,
        true
    ),
    route!(
        "getConsent",
        "get",
        "/internal/v1/consent",
        None,
        "ConsentState",
        200,
        false,
        false,
        true
    ),
    route!(
        "recordConnectionAudit",
        "post",
        "/internal/v1/audit-events",
        Some("ConnectionAuditEvent"),
        "NoContent",
        204,
        false,
        false,
        true
    ),
];

/// Registers Supervisor DTOs and routes on the requested security surface.
pub fn apply(document: &mut Value, internal: bool) -> Result<(), serde_json::Error> {
    macro_rules! register {
        ($name:literal,$type:ty) => {
            register::<$type>(document, $name)?;
        };
    }
    register!("PlatformProject", Project);
    register!("CreatePlatformProject", CreateProject);
    register!("UpdatePlatformProject", UpdateProject);
    register!("PlatformProjectPage", Page<Project>);
    register!("ProjectMember", ProjectMember);
    register!("SetProjectMember", SetProjectMember);
    register!("PlatformMemberPage", Page<ProjectMember>);
    register!("SetBillingProject", SetBillingProject);
    register!("Consumer", Consumer);
    register!("ConsumerSettings", ConsumerSettings);
    register!("CreateConsumer", CreateConsumer);
    register!("ConsumerPage", Page<Consumer>);
    register!("AcceptedOperation", AcceptedOperation);
    register!("PlatformOperation", PlatformOperation);
    register!("UserOperationEvent", UserOperationEvent);
    register!("UserOperationPage", Page<UserOperationEvent>);
    register!("BillingBindings", crate::platform::BillingBindings);
    register!("DirectoryUser", crate::platform::DirectoryUser);
    register!("DirectoryUserList", Vec<crate::platform::DirectoryUser>);
    register_foundation(document)?;
    document["components"]["schemas"]["DeletedObject"] = json!({"type":"object","required":["deleted"],"properties":{"id":{"type":"string","format":"uuid"},"deleted":{"type":"boolean","const":true}}});
    document["components"]["schemas"]["ProblemDetails"]["properties"]["diagnosticCode"] = json!({"type":"string","description":"Stable platform diagnostic. Unknown values remain errors."});
    document["components"]["schemas"]["ProblemDetails"]["properties"]["violations"]["items"]["properties"]
        ["code"] = json!({"type":"string","description":"Stable platform field diagnostic"});
    for route in PLATFORM_ROUTES.iter().filter(|r| r.internal == internal) {
        let mut parameters = Vec::new();
        for segment in route.path.split('/') {
            if let Some(name) = segment.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                parameters.push(json!({"name":name,"in":"path","required":true,"schema":if name=="subjectId"{json!({"type":"string"})}else{json!({"type":"string","format":"uuid"})}}));
            }
        }
        if route.path.ends_with("/{subjectId}") && route.method != "patch" {
            parameters.push(json!({"name":"issuer","in":"query","required":true,"schema":{"type":"string","format":"uri"}}));
        }
        if route.list {
            parameters.push(
                json!({"name":"cursor","in":"query","required":false,"schema":{"type":"string"}}),
            );
            parameters.push(json!({"name":"limit","in":"query","required":false,"schema":{"type":"integer","minimum":1,"maximum":200,"default":50}}));
        }
        if route.id == "searchDirectoryUsers" {
            parameters.push(json!({"name":"query","in":"query","required":true,"schema":{"type":"string","minLength":1,"maxLength":200},"description":"Realm user search; platform administrators or owners of a current project only. At most 50 results."}));
        }
        parameters.extend(query_parameters(route.id));
        if route.method != "get" && !service_only(route.id) {
            parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","minLength":1,"maxLength":128}}));
        }
        if route.if_match {
            parameters.push(json!({"name":"If-Match","in":"header","required":true,"schema":{"type":"string"},"description":"Current business revision"}));
        }
        if route.internal && !service_only(route.id) {
            parameters.push(json!({"name":"X-Labweaver-Caller-Token","in":"header","required":true,"schema":{"type":"string"}}));
        }
        let response = if route.status == 204 {
            json!({"description":"Projection acknowledged"})
        } else if route.id == "getSiteLogo" {
            json!({"description":"Sanitized site logo","content":{"image/png":{"schema":{"type":"string","format":"binary"}},"image/svg+xml":{"schema":{"type":"string","format":"binary"}}}})
        } else {
            json!({"description":"Authoritative result","content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{}",route.response)}}}})
        };
        let security = if internal {
            json!([{"serviceJwt":[]}])
        } else if matches!(route.id, "getSite" | "getSiteLogo") {
            json!([])
        } else {
            json!([{"bffSession":[]},{"bearerJwt":[]}])
        };
        let mut operation = json!({"operationId":route.id,"tags":["Supervisor"],"description":"Current project membership is checked on every request. Invisible objects return 404; visible objects with an unauthorized action return 403. Mutations atomically store attribution and replay receipts.","security":security,"parameters":parameters,"responses":{route.status.to_string():response,"400":{"$ref":"#/components/responses/Problem"},"401":{"$ref":"#/components/responses/Problem"},"403":{"$ref":"#/components/responses/Problem"},"404":{"$ref":"#/components/responses/Problem"},"409":{"$ref":"#/components/responses/Problem"},"422":{"$ref":"#/components/responses/Problem"},"503":{"$ref":"#/components/responses/Problem"}}});
        if let Some(body) = route.body {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"$ref":format!("#/components/schemas/{body}")}}}});
        }
        if document["paths"][route.path].is_null() {
            document["paths"][route.path] = json!({});
        }
        document["paths"][route.path][route.method] = operation;
    }
    Ok(())
}
/// Internal routes authenticated by the service JWT alone (no caller token, no
/// Idempotency-Key: they are idempotent by their own keys).
fn service_only(id: &str) -> bool {
    matches!(
        id,
        "projectUserOperation"
            | "billingBindingsReadiness"
            | "getAccessSnapshot"
            | "createNotification"
            | "getConsent"
            | "recordConnectionAudit"
    )
}
fn query_parameters(id: &str) -> Vec<Value> {
    let optional = |name: &str, schema: Value, description: &str| json!({"name":name,"in":"query","required":false,"schema":schema,"description":description});
    let required = |name: &str, schema: Value, description: &str| json!({"name":name,"in":"query","required":true,"schema":schema,"description":description});
    match id {
        "listAccounts" => vec![
            optional(
                "inactiveDays",
                json!({"type":"integer","minimum":1,"maximum":3650}),
                "Only active accounts without a login for this many days",
            ),
            optional(
                "q",
                json!({"type":"string","maxLength":200}),
                "Username, display name or email substring",
            ),
        ],
        "listNotifications" => vec![optional(
            "unread",
            json!({"type":"boolean"}),
            "Only unread notifications",
        )],
        "listAuditEvents" | "listProjectAuditEvents" => vec![
            optional(
                "kind",
                json!({"type":"string","maxLength":64}),
                "Exact event kind",
            ),
            optional(
                "subject",
                json!({"type":"string","maxLength":2048}),
                "Actor subject",
            ),
            optional(
                "actorKind",
                json!({"type":"string","enum":["user","org_admin","platform_admin","service"]}),
                "Authority the actor used",
            ),
            optional(
                "from",
                json!({"type":"string","format":"date-time"}),
                "Inclusive lower bound",
            ),
            optional(
                "to",
                json!({"type":"string","format":"date-time"}),
                "Exclusive upper bound",
            ),
        ],
        "listFeedback" => vec![optional(
            "status",
            json!({"type":"string","enum":["open","resolved"]}),
            "Feedback status",
        )],
        "getAccessSnapshot" => vec![required(
            "since",
            json!({"type":"integer","minimum":0}),
            "Last applied access revision; 0 requests a full snapshot",
        )],
        "getConsent" => vec![
            required(
                "issuer",
                json!({"type":"string","format":"uri"}),
                "Caller issuer",
            ),
            required("subject", json!({"type":"string"}), "Caller subject"),
        ],
        "getSiteLogo" => vec![optional(
            "v",
            json!({"type":"integer"}),
            "Cache-busting revision",
        )],
        _ => Vec::new(),
    }
}
fn register_foundation(document: &mut Value) -> Result<(), serde_json::Error> {
    use crate::platform as p;
    macro_rules! register {
        ($name:literal,$type:ty) => {
            register::<$type>(document, $name)?;
        };
    }
    register!("Account", p::Account);
    register!("AccountPage", Page<p::Account>);
    register!("CreateAccount", p::CreateAccount);
    register!("UpdateAccount", p::UpdateAccount);
    register!("CsvImport", p::CsvImport);
    register!("CsvBatchResult", p::CsvBatchResult);
    register!("Organization", p::Organization);
    register!("OrganizationPage", Page<p::Organization>);
    register!("CreateOrganization", p::CreateOrganization);
    register!("UpdateOrganization", p::UpdateOrganization);
    register!("OrganizationSubject", p::OrganizationSubject);
    register!("OrganizationSubjectPage", Page<p::OrganizationSubject>);
    register!("AddOrganizationSubject", p::AddOrganizationSubject);
    register!("AssignmentRule", p::AssignmentRule);
    register!("AssignmentRuleList", Vec<p::AssignmentRule>);
    register!("CreateAssignmentRule", p::CreateAssignmentRule);
    register!("CurrentPolicies", p::CurrentPolicies);
    register!("AcceptPolicies", p::AcceptPolicies);
    register!("ConsentState", p::ConsentState);
    register!("PolicyDocument", p::PolicyDocument);
    register!("PolicyDocumentList", Vec<p::PolicyDocument>);
    register!("PublishPolicy", p::PublishPolicy);
    register!("NotificationPage", p::NotificationPage);
    register!("MarkNotificationsRead", p::MarkNotificationsRead);
    register!("MarkedRead", p::MarkedRead);
    register!("CreateNotification", p::CreateNotification);
    register!("NotificationReceipt", p::NotificationReceipt);
    register!("Announcement", p::Announcement);
    register!("AnnouncementList", Vec<p::Announcement>);
    register!("AnnouncementPage", Page<p::Announcement>);
    register!("CreateAnnouncement", p::CreateAnnouncement);
    register!("AuditPage", p::AuditPage);
    register!("ConnectionAuditEvent", p::ConnectionAuditEvent);
    register!("Me", p::Me);
    register!("SshKey", p::SshKey);
    register!("SshKeyList", Vec<p::SshKey>);
    register!("AddSshKey", p::AddSshKey);
    register!("Site", p::Site);
    register!("SiteSettings", p::SiteSettings);
    register!("UpdateSiteSettings", p::UpdateSiteSettings);
    register!("Feedback", p::Feedback);
    register!("FeedbackPage", Page<p::Feedback>);
    register!("CreateFeedback", p::CreateFeedback);
    register!("ResolveFeedback", p::ResolveFeedback);
    register!("AccessSnapshot", p::AccessSnapshot);
    Ok(())
}
pub(crate) fn register<T: JsonSchema>(
    document: &mut Value,
    name: &str,
) -> Result<(), serde_json::Error> {
    let encoded =
        serde_json::to_string(&schema_for!(T))?.replace("#/$defs/", "#/components/schemas/");
    let mut schema: Value = serde_json::from_str(&encoded)?;
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        if let Some(Value::Object(defs)) = object.remove("$defs") {
            for (name, mut value) in defs {
                normalize_boolean_schemas(&mut value);
                document["components"]["schemas"][name] = value;
            }
        }
    }
    normalize_boolean_schemas(&mut schema);
    document["components"]["schemas"][name] = schema;
    Ok(())
}

// JSON Schema permits literal true/false schemas, while utoipa's RefOr parser
// requires object schemas. Preserve their full JSON value sets rather than
// changing unconstrained operation results into object-only responses.
fn normalize_boolean_schemas(schema: &mut Value) {
    match schema {
        Value::Bool(true) => {
            *schema =
                json!({"type":["array","boolean","integer","null","number","object","string"]});
        }
        Value::Bool(false) => *schema = json!({"allOf":[{"type":"string"},{"type":"number"}]}),
        Value::Object(object) => {
            // utoipa's schema model preserves enum but not JSON Schema const.
            // Lower singleton constraints before its typed deserialize/serialize pass.
            if let Some(constant) = object.remove("const") {
                object.insert("enum".into(), json!([constant]));
            }
            for (keyword, value) in object {
                match keyword.as_str() {
                    "properties" | "patternProperties" | "$defs" | "dependentSchemas" => {
                        if let Value::Object(properties) = value {
                            for property in properties.values_mut() {
                                normalize_boolean_schemas(property);
                            }
                        }
                    }
                    "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                        if let Value::Array(items) = value {
                            for item in items {
                                normalize_boolean_schemas(item);
                            }
                        }
                    }
                    "items" | "not" | "if" | "then" | "else" | "contains" | "propertyNames" => {
                        normalize_boolean_schemas(value);
                    }
                    "additionalProperties" | "unevaluatedProperties" if value.is_object() => {
                        normalize_boolean_schemas(value);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_boolean_schemas;
    use serde_json::{Value, json};

    #[test]
    fn arbitrary_json_results_survive_openapi_roundtrip() -> Result<(), Box<dyn std::error::Error>>
    {
        for allowed in [true, false] {
            let mut schema = Value::Bool(allowed);
            normalize_boolean_schemas(&mut schema);
            let parsed: utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> =
                serde_json::from_value(schema)?;
            let roundtrip = serde_json::to_value(parsed)?;
            let validator = jsonschema::validator_for(&roundtrip)?;
            for value in [
                Value::Null,
                json!(true),
                json!(1),
                json!(1.5),
                json!("text"),
                json!([]),
                json!({}),
            ] {
                assert_eq!(validator.is_valid(&value), allowed, "{roundtrip}: {value}");
            }
        }
        Ok(())
    }
}
