use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::payment::CreatePaymentError;

/// Merchant API failure. The body is `{ "error": { "code", "message" } }`.
#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    BadRequest { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    NetworkUnavailable,
    Unavailable,
}

impl ApiError {
    pub(crate) fn bad(code: &'static str, message: impl Into<String>) -> Self {
        Self::BadRequest {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::Conflict {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn from_create(err: CreatePaymentError) -> Self {
        match err {
            CreatePaymentError::InvalidExpiry => Self::bad("invalid_expiry", err.to_string()),
            CreatePaymentError::InvalidSuccessUrl(_) => {
                Self::bad("invalid_success_url", err.to_string())
            }
            CreatePaymentError::EmptyAddressPool => {
                Self::conflict("address_pool_empty", err.to_string())
            }
            CreatePaymentError::IdempotencyConflict => {
                Self::conflict("idempotency_conflict", err.to_string())
            }
            CreatePaymentError::ExternalIdConflict => {
                Self::conflict("external_id_conflict", err.to_string())
            }
            CreatePaymentError::NetworkUnavailable => Self::NetworkUnavailable,
            CreatePaymentError::Inconsistent | CreatePaymentError::Unavailable => Self::Unavailable,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid api key".to_owned(),
            ),
            Self::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "api key is missing the required scope".to_owned(),
            ),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "payment was not found".to_owned(),
            ),
            Self::BadRequest { code, message } => (StatusCode::BAD_REQUEST, code, message),
            Self::Conflict { code, message } => (StatusCode::CONFLICT, code, message),
            Self::NetworkUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "network_unavailable",
                "payment network is not configured or its scanner has not initialized".to_owned(),
            ),
            Self::Unavailable => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "unavailable",
                "payment store is unavailable".to_owned(),
            ),
        };
        (
            status,
            Json(ErrorBody {
                error: ErrorDetail { code, message },
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
}
