//! HTTP error envelope: maps `BradianError` to typed JSON responses and status codes.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use bradian_core::BradianError;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct ApiError {
    pub code: &'static str,
    pub message: String,
    /// ADR 0445 — BLAKE3-16-hex digest of the
    /// rejected URI on SPIFFE 403 responses. Lets
    /// operators cross-reference the error body
    /// with audit entries by hashing the audited
    /// URI, without the response having to carry
    /// the raw (potentially attacker-controlled)
    /// value. Absent on every other error path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri_hash: Option<String>,
}

impl ApiError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            uri_hash: None,
        }
    }

    /// ADR 0445 — chain a BLAKE3-hex short digest
    /// of the rejected URI. Call with the raw
    /// (un-truncated) URI so operators hashing the
    /// audited value get the same digest.
    pub fn with_uri_hash(mut self, uri: &str) -> Self {
        let h = blake3::hash(uri.as_bytes());
        let hex = h.to_hex();
        // 16 hex chars = 64 bits of digest.
        // Collision-resistant enough for operator-
        // scale correlation without bloating the
        // response body.
        self.uri_hash = Some(format!("blake3:{}", &hex[..16]));
        self
    }
}

pub struct ApiErrorResponse {
    pub status: StatusCode,
    pub body: ApiError,
}

impl IntoResponse for ApiErrorResponse {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

impl From<BradianError> for ApiErrorResponse {
    fn from(e: BradianError) -> Self {
        let (status, code) = match &e {
            BradianError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            BradianError::PermissionDenied(_) => (StatusCode::FORBIDDEN, "permission_denied"),
            BradianError::InvalidValue(_)
            | BradianError::InvalidUid(_)
            | BradianError::InvalidPeriod { .. }
            | BradianError::SchemaMismatch(_)
            | BradianError::TypeError { .. } => (StatusCode::BAD_REQUEST, "invalid_request"),
            BradianError::BudgetExceeded(_) => (StatusCode::PAYLOAD_TOO_LARGE, "budget_exceeded"),
            BradianError::Cancelled => (StatusCode::GONE, "cancelled"),
            BradianError::UnsupportedFeature(_) => (StatusCode::NOT_IMPLEMENTED, "unsupported"),
            BradianError::SegmentCorruption(_)
            | BradianError::Io(_)
            | BradianError::Serialization(_)
            | BradianError::Invariant(_)
            | BradianError::AlreadyExists(_)
            | BradianError::Other(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        Self {
            status,
            body: ApiError::new(code, e.to_string()),
        }
    }
}
