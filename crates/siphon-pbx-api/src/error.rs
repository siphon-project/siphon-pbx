//! Errors as the API reports them: a status code and `{"error": {"code", "message"}}`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::Error;

/// An error on its way to the client.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

#[derive(Serialize)]
struct Body<'a> {
    error: Detail<'a>,
}

#[derive(Serialize)]
struct Detail<'a> {
    code: &'a str,
    message: &'a str,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    /// No session, or it expired.
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "sign in first")
    }

    /// The current password sent with a password change is not right. 403 rather than 401: the
    /// session is fine, and the UI signs out on a 401.
    pub fn wrong_current_password() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "current_password",
            "the current password is not right",
        )
    }

    /// The request is not acceptable as sent.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message)
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound(what) => Self::new(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("{what} not found"),
            ),
            Error::Conflict(message) => Self::new(StatusCode::CONFLICT, "conflict", message),
            Error::Invalid(message) => Self::invalid(message),
            Error::Database(error) => {
                tracing::error!(%error, "database error");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database",
                    "the database could not complete the request",
                )
            }
            Error::Corrupt { what, reason } => {
                tracing::error!(what, reason, "stored data could not be read");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "corrupt",
                    format!("stored {what} could not be read"),
                )
            }
            Error::Random => {
                tracing::error!("the system random number generator failed");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "the server could not complete the request",
                )
            }
            // How this siphon-pbx is set up, not the request: said as it is, since only whoever runs it
            // can fix it.
            error @ Error::MasterKeyMissing => {
                tracing::error!(%error, "a request needed the master key");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "master_key",
                    error.to_string(),
                )
            }
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self::new(rejection.status(), "bad_request", rejection.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Body {
            error: Detail {
                code: self.code,
                message: &self.message,
            },
        };
        (self.status, Json(body)).into_response()
    }
}

/// A handler result.
pub type ApiResult<T> = Result<T, ApiError>;
