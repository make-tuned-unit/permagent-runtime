use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use permagent::config::ConfigError;
use permagent::model::ConfigError as ModelConfigError;
use permagent::providers::errors::ProviderError;
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorResponse {
    pub message: String,
    #[serde(skip)]
    pub status: StatusCode,
    /// What a client may switch on. Absent from the body when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
}

impl ErrorResponse {
    pub(crate) fn coded(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            status,
            code: Some(code),
        }
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::BAD_REQUEST,
        }
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::FORBIDDEN,
        }
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::NOT_FOUND,
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::CONFLICT,
        }
    }

    pub(crate) fn unprocessable(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::UNPROCESSABLE_ENTITY,
        }
    }

    pub(crate) fn service_unavailable(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            status: StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl IntoResponse for ErrorResponse {
    fn into_response(self) -> Response {
        if self.status.is_server_error() {
            tracing::error!(status = %self.status, message = %self.message, "server error response");
        } else if self.status.is_client_error() {
            tracing::warn!(status = %self.status, message = %self.message, "client error response");
        }

        // `status` is skipped, so this is `{message}`, plus `code` when set.
        (self.status, Json(&self)).into_response()
    }
}

impl From<anyhow::Error> for ErrorResponse {
    fn from(err: anyhow::Error) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<ConfigError> for ErrorResponse {
    fn from(err: ConfigError) -> Self {
        match err {
            ConfigError::NotFound(key) => Self::not_found(format!("Config key not found: {}", key)),
            // Not a 500: the daemon is fine, the user's password manager (or
            // their reference to it) is not. Routing it through `internal`
            // would log it as a server error and bury the one sentence that
            // actually tells them what to fix, which is the whole reason this
            // error carries a specific message instead of a generic one.
            ConfigError::SecretSource { .. } => Self::unprocessable(err.to_string()),
            _ => Self::internal(err.to_string()),
        }
    }
}

impl From<ModelConfigError> for ErrorResponse {
    fn from(err: ModelConfigError) -> Self {
        Self::internal(format!("Model configuration error: {}", err))
    }
}

/// Bridges the older `(StatusCode, String)` error shape (still returned by a
/// few shared writers, e.g. `save_project_document`) into `ErrorResponse` so a
/// handler using `?` gets the same JSON `{ message }` body every other route
/// gets, instead of axum's bare-tuple `text/plain` response that made the
/// client's `apiFetch` `response.json()` reject with "Unknown error".
impl From<(StatusCode, String)> for ErrorResponse {
    fn from((status, message): (StatusCode, String)) -> Self {
        Self {
            code: None,
            message,
            status,
        }
    }
}

impl From<StatusCode> for ErrorResponse {
    fn from(status: StatusCode) -> Self {
        let message = status.canonical_reason().unwrap_or("Unknown error");
        Self {
            code: None,
            message: message.to_string(),
            status,
        }
    }
}

impl From<std::io::Error> for ErrorResponse {
    fn from(err: std::io::Error) -> Self {
        Self::internal(format!("IO error: {}", err))
    }
}

impl From<serde_json::Error> for ErrorResponse {
    fn from(err: serde_json::Error) -> Self {
        Self::internal(format!("JSON serialization error: {}", err))
    }
}

impl From<serde_yaml::Error> for ErrorResponse {
    fn from(err: serde_yaml::Error) -> Self {
        Self::unprocessable(format!("YAML parsing error: {}", err))
    }
}

impl From<ProviderError> for ErrorResponse {
    fn from(err: ProviderError) -> Self {
        let (status, message) = match err {
            ProviderError::Authentication(_) => (
                StatusCode::BAD_REQUEST,
                format!("Authentication failed: {}", err),
            ),
            ProviderError::UsageError(_) => {
                (StatusCode::BAD_REQUEST, format!("Usage error: {}", err))
            }
            ProviderError::RateLimitExceeded { .. } => (
                StatusCode::TOO_MANY_REQUESTS,
                format!("Rate limit exceeded: {}", err),
            ),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Provider error: {}", err),
            ),
        };

        Self {
            code: None,
            message,
            status,
        }
    }
}
