use agentmesh_analytics::AnalyticsError;
use agentmesh_model_gateway::GatewayError;
use agentmesh_registry::RegistryError;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    BadRequest(String),
    NotFound,
    Conflict(String),
    Gateway(GatewayError),
    Internal(String),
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

impl From<RegistryError> for ApiError {
    fn from(error: RegistryError) -> Self {
        match error {
            RegistryError::NotFound => Self::NotFound,
            RegistryError::Conflict(message) => Self::Conflict(message),
            RegistryError::Validation(message) => Self::BadRequest(message),
            RegistryError::Storage(message) => Self::Internal(message),
        }
    }
}

impl From<GatewayError> for ApiError {
    fn from(error: GatewayError) -> Self {
        Self::Gateway(error)
    }
}

impl From<AnalyticsError> for ApiError {
    fn from(error: AnalyticsError) -> Self {
        match error {
            AnalyticsError::Storage(message) => Self::Internal(message),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "a valid bearer API key is required".into(),
            ),
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, "bad_request", message),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "the requested resource was not found".into(),
            ),
            Self::Conflict(message) => (StatusCode::CONFLICT, "conflict", message),
            Self::Gateway(error) => gateway_error(error),
            Self::Internal(message) => {
                tracing::error!(error = %message, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "the request could not be completed".into(),
                )
            }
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

fn gateway_error(error: GatewayError) -> (StatusCode, &'static str, String) {
    match error {
        GatewayError::InvalidRequest(message) => {
            (StatusCode::BAD_REQUEST, "invalid_request", message)
        }
        GatewayError::UnknownProvider(provider) => (
            StatusCode::BAD_REQUEST,
            "unknown_provider",
            format!("unknown model provider: {provider}"),
        ),
        GatewayError::InvalidApiKey => (
            StatusCode::UNAUTHORIZED,
            "invalid_provider_key",
            "the provider API key is invalid".into(),
        ),
        GatewayError::UpstreamStatus(429) => (
            StatusCode::TOO_MANY_REQUESTS,
            "provider_rate_limited",
            "the model provider rate limited the request".into(),
        ),
        GatewayError::UpstreamStatus(status) => (
            StatusCode::BAD_GATEWAY,
            "provider_error",
            format!("the model provider returned status {status}"),
        ),
        GatewayError::UpstreamUnavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_unavailable",
            "the model provider is unavailable".into(),
        ),
        GatewayError::InvalidResponse => (
            StatusCode::BAD_GATEWAY,
            "provider_invalid_response",
            "the model provider returned an invalid response".into(),
        ),
        GatewayError::DuplicateProvider(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "the request could not be completed".into(),
        ),
    }
}
