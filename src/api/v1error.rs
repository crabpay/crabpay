//! Error body for routes added by the v1 contract.
//!
//! Existing merchant routes keep `{ "error": { "code", "message" } }`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Failure for a v1 JSON route.
#[derive(Debug)]
pub struct V1Error {
    status: StatusCode,
    type_name: &'static str,
    code: &'static str,
    message: String,
    param: Option<String>,
    retry_after: Option<u64>,
}

impl V1Error {
    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            code,
            message,
        )
    }

    pub fn invalid_param(
        code: &'static str,
        param: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            param: Some(param.into()),
            ..Self::invalid(code, message)
        }
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "unauthorized",
            "invalid credentials",
        )
    }

    pub fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "authentication_error",
            "forbidden",
            "credentials are missing the required scope",
        )
    }

    pub fn forbidden_message(message: &'static str) -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "authentication_error",
            "forbidden",
            message,
        )
    }

    pub fn rate_limited() -> Self {
        Self {
            retry_after: Some(60),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "rate_limited",
                "try again shortly",
            )
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "not_found",
            message,
        )
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "invalid_request_error", code, message)
    }

    pub fn conflict_param(
        code: &'static str,
        param: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            param: Some(param.into()),
            ..Self::conflict(code, message)
        }
    }

    pub fn unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            retry_after: Some(30),
            ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "api_error", code, message)
        }
    }

    fn new(
        status: StatusCode,
        type_name: &'static str,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            type_name,
            code,
            message: message.into(),
            param: None,
            retry_after: None,
        }
    }
}

impl From<axum::extract::rejection::JsonRejection> for V1Error {
    fn from(rejection: axum::extract::rejection::JsonRejection) -> Self {
        let status = match rejection.status() {
            StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
            status => status,
        };
        Self::new(
            status,
            "invalid_request_error",
            "invalid_json",
            rejection.body_text(),
        )
    }
}

impl From<axum::extract::rejection::QueryRejection> for V1Error {
    fn from(rejection: axum::extract::rejection::QueryRejection) -> Self {
        Self::invalid("invalid_query", rejection.body_text())
    }
}

impl IntoResponse for V1Error {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(V1Body {
                error: V1Detail {
                    type_name: self.type_name,
                    code: self.code,
                    message: self.message,
                    param: self.param,
                },
            }),
        )
            .into_response();
        if let Some(seconds) = self.retry_after
            && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}

#[derive(Serialize)]
struct V1Body {
    error: V1Detail,
}

#[derive(Serialize)]
struct V1Detail {
    #[serde(rename = "type")]
    type_name: &'static str,
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    param: Option<String>,
}
