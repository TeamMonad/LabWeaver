//! Errors preserve field paths and downstream Problem Details.
use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::StatusCode;
use serde_json::{Value, json};
#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
pub struct Error {
    pub status: StatusCode,
    pub code: String,
    pub detail: String,
    pub violations: Value,
}
impl Error {
    pub fn new(status: StatusCode, code: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            detail: detail.into(),
            violations: json!([]),
        }
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", detail)
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", detail)
    }
    /// Members that cannot share one node, with one violation per logical name.
    pub fn placement_conflict(detail: impl Into<String>, members: &[String]) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "placement_conflict".into(),
            detail: detail.into(),
            violations: json!(
                members
                    .iter()
                    .map(|member| json!({
                        "field": format!("/members/{member}"),
                        "code": "placement_conflict",
                        "message": format!("Member {member} cannot share the local directory node"),
                    }))
                    .collect::<Vec<_>>()
            ),
        }
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Object was not found")
    }
    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "This action requires project editor or owner",
        )
    }
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "capability_unavailable",
            detail,
        )
    }
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        match &error {
            sqlx::Error::RowNotFound => Self::not_found(),
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                Self::conflict("Object already exists")
            }
            _ => {
                tracing::error!("Workspace persistence failure: {error}");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "cluster_unavailable",
                    "Workspace database is unavailable",
                )
            }
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::invalid(error.to_string())
    }
}
impl From<persistence::PersistenceError> for Error {
    fn from(error: persistence::PersistenceError) -> Self {
        Self::conflict(error.to_string())
    }
}
impl From<Vec<crate::template::TemplateViolation>> for Error {
    fn from(errors: Vec<crate::template::TemplateViolation>) -> Self {
        Self {status:StatusCode::UNPROCESSABLE_ENTITY,code:"invalid_argument".into(),detail:"Template validation failed".into(),violations:json!(errors.into_iter().map(|error|json!({"field":error.path,"code":"invalid_argument","message":error.message})).collect::<Vec<_>>())}
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let request = uuid::Uuid::now_v7();
        (self.status,[(http::header::CONTENT_TYPE,"application/problem+json")],Json(json!({"type":format!("urn:labweaver:problem:workspace:{}",self.code),"title":"Workspace request failed","status":self.status.as_u16(),"diagnosticCode":self.code,"detail":self.detail,"instance":format!("urn:labweaver:request:{request}"),"requestId":request,"traceId":null,"retryable":self.status==StatusCode::SERVICE_UNAVAILABLE,"violations":self.violations}))).into_response()
    }
}
