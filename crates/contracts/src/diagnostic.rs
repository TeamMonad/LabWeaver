use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

/// Stable machine-readable diagnostic code.
///
/// Consumers must treat an unknown `LW_*` code as blocking. The newtype is intentionally open so
/// additive diagnostics do not force a wire-version change.
#[derive(Clone, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct DiagnosticCode(String);

impl DiagnosticCode {
    /// Creates a registered or forward-compatible LabWeaver diagnostic code.
    ///
    /// # Errors
    ///
    /// Returns an error unless the value starts with `LW_` and contains only ASCII uppercase
    /// letters, digits, and underscores.
    pub fn parse(value: impl Into<String>) -> Result<Self, DiagnosticCodeError> {
        let value = value.into();
        let legacy = value.starts_with("LW_")
            && value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        let platform = PLATFORM_DIAGNOSTICS.contains(&value.as_str());
        if value.len() > 96 || !(legacy || platform) {
            return Err(DiagnosticCodeError(value));
        }
        Ok(Self(value))
    }

    /// Returns the wire value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Creates a compile-time registered code.
    #[must_use]
    pub fn registered(value: &'static str) -> Self {
        debug_assert!(Self::parse(value).is_ok());
        Self(value.to_owned())
    }
}

impl<'de> Deserialize<'de> for DiagnosticCode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::parse(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Failure returned for malformed diagnostic codes.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid LabWeaver diagnostic code: {0}")]
pub struct DiagnosticCodeError(String);

/// One safe field-level contract violation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Violation {
    /// JSON Pointer or stable logical field path.
    pub field: String,
    /// Stable diagnostic for this field.
    pub code: DiagnosticCode,
    /// Bounded, client-safe explanation.
    pub message: String,
}

/// RFC 9457 Problem Details with LabWeaver correlation and retry semantics.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProblemDetails {
    /// Stable problem type URI.
    #[serde(rename = "type")]
    pub problem_type: String,
    /// Short safe title.
    pub title: String,
    /// HTTP status represented by the response.
    pub status: u16,
    /// Safe detail; never includes secrets, submissions, or raw provider payloads.
    pub detail: String,
    /// Request-local problem instance URI.
    pub instance: String,
    /// Stable LabWeaver diagnostic.
    pub diagnostic_code: DiagnosticCode,
    /// Request correlation identity.
    pub request_id: String,
    /// Distributed trace identity, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// Whether the same operation may be retried without changing its input.
    pub retryable: bool,
    /// Bounded field violations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<Violation>,
}

/// Stable diagnostics for the general resource platform.
pub const PLATFORM_DIAGNOSTICS: &[&str] = &[
    "unauthenticated",
    "forbidden",
    "not_found",
    "conflict",
    "idempotency_conflict",
    "invalid_argument",
    "quota_exceeded",
    "insufficient_credits",
    "rate_missing",
    "capability_unavailable",
    "cluster_unavailable",
    "path_outside_workspace",
    "output_limit_exceeded",
    "resource_creation_failed",
    "runtime_error",
    "execution_start_failed",
    "execution_interrupted",
    "delivery_interrupted",
    "protocol_failed",
    "image_capability_missing",
    "gpu_in_use",
    "gpu_mode_fixed",
    "node_admin_elsewhere",
    "policy_in_use",
    "cidr_excluded",
    "volume_requires_vm",
    "placement_conflict",
    "egress_unavailable",
    "sudo_unavailable",
    "image_in_use",
    "execution_unsupported",
    "network_in_use",
    "last_owner_required",
    "profile_in_use",
    "cluster_not_found",
    "consent_required",
    "organization_pool_exhausted",
    "account_disabled",
    "csv_invalid",
    "ssh_key_invalid",
    "token_expired",
    "method_not_allowed",
    "username_taken",
    "ssh_key_duplicate",
    "org_rule_duplicate",
    "organization_not_empty",
    "account_disabling",
];

macro_rules! diagnostic_codes {
    ($($name:ident => $value:literal),+ $(,)?) => {
        $(pub const $name: &str = $value;)+

        /// Coarse-grained registry for the private single-university deployment.
        /// Each code is a stable coarse class; `detail` carries the per-domain
        /// context. The newtype remains open so unknown `LW_*` codes stay blocking.
        pub const REGISTERED_DIAGNOSTICS: &[&str] = &[$($value),+];
    };
}

diagnostic_codes! {
    CONTRACT_DOCUMENT_INVALID => "LW_CONTRACT_DOCUMENT_INVALID",
    IDEMPOTENCY_CONFLICT => "LW_IDEMPOTENCY_CONFLICT",
    REVISION_CONFLICT => "LW_REVISION_CONFLICT",
    INVALID_REQUEST => "LW_INVALID_REQUEST",
    NOT_FOUND => "LW_NOT_FOUND",
    CONFLICT => "LW_CONFLICT",
    UNAUTHORIZED => "LW_UNAUTHORIZED",
    ACCESS_DENIED => "LW_ACCESS_DENIED",
    RATE_LIMITED => "LW_RATE_LIMITED",
    PROJECT_GOVERNANCE_DENIED => "LW_PROJECT_GOVERNANCE_DENIED",
    PROJECT_ARCHIVED => "LW_PROJECT_ARCHIVED",
    PROJECT_COURSE_MEMBERSHIP_REQUIRED => "LW_PROJECT_COURSE_MEMBERSHIP_REQUIRED",
    PROJECT_MEMBERSHIP_CONFLICT => "LW_PROJECT_MEMBERSHIP_CONFLICT",
    PROJECT_MEMBERSHIP_NOT_FOUND => "LW_PROJECT_MEMBERSHIP_NOT_FOUND",
    PROJECT_OWNER_MEMBERSHIP_PROTECTED => "LW_PROJECT_OWNER_MEMBERSHIP_PROTECTED",
    MEMBERSHIP_INVITATION_DENIED => "LW_MEMBERSHIP_INVITATION_DENIED",
    MEMBERSHIP_INVITATION_NOT_FOUND => "LW_MEMBERSHIP_INVITATION_NOT_FOUND",
    MEMBERSHIP_INVITATION_EXPIRED => "LW_MEMBERSHIP_INVITATION_EXPIRED",
    MEMBERSHIP_INVITATION_STATE_CONFLICT => "LW_MEMBERSHIP_INVITATION_STATE_CONFLICT",
    MEMBERSHIP_INVITATION_PRECONDITION_FAILED => "LW_MEMBERSHIP_INVITATION_PRECONDITION_FAILED",
    COURSE_GOVERNANCE_DENIED => "LW_COURSE_GOVERNANCE_DENIED",
    COURSE_LAST_INSTRUCTOR_PROTECTED => "LW_COURSE_LAST_INSTRUCTOR_PROTECTED",
    RUNTIME_POLICY_NOT_VERIFIED => "LW_RUNTIME_POLICY_NOT_VERIFIED",
    RUNTIME_POLICY_CHANGED => "LW_RUNTIME_POLICY_CHANGED",
    RUNTIME_CONFIGURATION_BINDING_MISMATCH => "LW_RUNTIME_CONFIGURATION_BINDING_MISMATCH",
    RUNTIME_USER_UNSUPPORTED => "LW_RUNTIME_USER_UNSUPPORTED",
    RUNTIME_SECURITY_UNSUPPORTED => "LW_RUNTIME_SECURITY_UNSUPPORTED",
    RUNTIME_TEACHER_APPROVAL_REQUIRED => "LW_RUNTIME_TEACHER_APPROVAL_REQUIRED",
    RUNTIME_PERMISSION_OUTSIDE_PLATFORM_RANGE => "LW_RUNTIME_PERMISSION_OUTSIDE_PLATFORM_RANGE",
    RUNTIME_PERMISSION_APPROVAL_REQUIRED => "LW_RUNTIME_PERMISSION_APPROVAL_REQUIRED",
    RUNTIME_TARGET_NOT_ENVIRONMENT => "LW_RUNTIME_TARGET_NOT_ENVIRONMENT",
    RUNTIME_LEASE_NOT_ACTIVE => "LW_RUNTIME_LEASE_NOT_ACTIVE",
    RUNTIME_AUTHORIZATION_INPUT_UNAVAILABLE => "LW_RUNTIME_AUTHORIZATION_INPUT_UNAVAILABLE",
    RUNTIME_SCOPE_DENIED => "LW_RUNTIME_SCOPE_DENIED",
    PROVIDER_UNAVAILABLE => "LW_PROVIDER_UNAVAILABLE",
    PROVIDER_TIMEOUT => "LW_PROVIDER_TIMEOUT",
    PROVIDER_REJECTED => "LW_PROVIDER_REJECTED",
    ENVIRONMENT_RESTART_OUTCOME_UNKNOWN => "LW_ENVIRONMENT_RESTART_OUTCOME_UNKNOWN",
    OUTBOX_PUBLISH_FAILED => "LW_OUTBOX_PUBLISH_FAILED",
    OUTBOX_PUBLISH_TIMEOUT => "LW_OUTBOX_PUBLISH_TIMEOUT",
    OUTBOX_FENCE_LOST => "LW_OUTBOX_FENCE_LOST",
    NOTIFICATION_INVALID => "LW_NOTIFICATION_INVALID",
    NOTIFICATION_EVENT_CONFLICT => "LW_NOTIFICATION_EVENT_CONFLICT",
    NOTIFICATION_NOT_FOUND => "LW_NOTIFICATION_NOT_FOUND",
    NOTIFICATION_PERSISTENCE_FAILED => "LW_NOTIFICATION_PERSISTENCE_FAILED",
    NOTIFICATION_SMTP_FAILED => "LW_NOTIFICATION_SMTP_FAILED",
    NOTIFICATION_SMTP_DELIVERY_UNKNOWN => "LW_NOTIFICATION_SMTP_DELIVERY_UNKNOWN",
    DATABASE_FAILED => "LW_DATABASE_FAILED",
    HASH_MISMATCH => "LW_HASH_MISMATCH",
    EVIDENCE_INVALID => "LW_EVIDENCE_INVALID",
    EVIDENCE_STALE => "LW_EVIDENCE_STALE",
    INTERNAL_ERROR => "LW_INTERNAL_ERROR",
    RESOURCE_EXHAUSTED => "LW_RESOURCE_EXHAUSTED",
    SSE_CURSOR_INVALID => "LW_SSE_CURSOR_INVALID",
    SSE_CURSOR_EXPIRED => "LW_SSE_CURSOR_EXPIRED",
    SSE_CURSOR_CONFLICT => "LW_SSE_CURSOR_CONFLICT",
    IMAGE_VERIFICATION_FAILED => "LW_IMAGE_VERIFICATION_FAILED",
    PLATFORM_IMAGE_DISK_INVALID => "LW_PLATFORM_IMAGE_DISK_INVALID",
    PLATFORM_IMAGE_CAPACITY_INVALID => "LW_PLATFORM_IMAGE_CAPACITY_INVALID",
    PLATFORM_IMAGE_SEED_FAILED => "LW_PLATFORM_IMAGE_SEED_FAILED",
    CONSOLE_UNAVAILABLE => "LW_CONSOLE_UNAVAILABLE",
    SUBMISSION_INVALID => "LW_SUBMISSION_INVALID",
    EVALUATION_INVALID => "LW_EVALUATION_INVALID",
    ENVIRONMENT_UNAVAILABLE => "LW_ENVIRONMENT_UNAVAILABLE",
    PLATFORM_CONFIGURATION_POLICY_UNSUPPORTED => "LW_PLATFORM_CONFIGURATION_POLICY_UNSUPPORTED",
    ENVIRONMENT_VM_BASE_IMPORT_FAILED => "LW_ENVIRONMENT_VM_BASE_IMPORT_FAILED",
    ENVIRONMENT_VM_BASE_IDENTITY_MISMATCH => "LW_ENVIRONMENT_VM_BASE_IDENTITY_MISMATCH",
    ENVIRONMENT_VM_BASE_CAPACITY_EXCEEDED => "LW_ENVIRONMENT_VM_BASE_CAPACITY_EXCEEDED",
    OBJECT_UNAVAILABLE => "LW_OBJECT_UNAVAILABLE",
    ACCESS_DIRECTORY_QUERY_INVALID => "LW_ACCESS_DIRECTORY_QUERY_INVALID",
    ACCESS_DIRECTORY_PAGE_INVALID => "LW_ACCESS_DIRECTORY_PAGE_INVALID",
    ACCESS_DIRECTORY_USERNAME_INVALID => "LW_ACCESS_DIRECTORY_USERNAME_INVALID",
    ACCESS_DIRECTORY_UNAVAILABLE => "LW_ACCESS_DIRECTORY_UNAVAILABLE",
    ACCESS_DIRECTORY_USER_NOT_FOUND => "LW_ACCESS_DIRECTORY_USER_NOT_FOUND",
    ACCESS_DIRECTORY_USER_DISABLED => "LW_ACCESS_DIRECTORY_USER_DISABLED",
    AGENT_RUN_HISTORY_PAGE_INVALID => "LW_AGENT_RUN_HISTORY_PAGE_INVALID",
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{DiagnosticCode, REGISTERED_DIAGNOSTICS};

    #[test]
    fn diagnostic_registry_is_unique_and_valid() {
        let unique = REGISTERED_DIAGNOSTICS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();
        assert_eq!(unique.len(), REGISTERED_DIAGNOSTICS.len());
        for code in REGISTERED_DIAGNOSTICS {
            assert!(DiagnosticCode::parse(*code).is_ok());
        }
    }
}
