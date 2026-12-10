use std::{sync::Arc, time::Instant};

use agentmesh_analytics::{AnalyticsEvent, AnalyticsStore, AnalyticsSummary, CallOutcome};
use agentmesh_core::{Artifact, ArtifactKind, NewArtifact, NewArtifactVersion};
use agentmesh_model_gateway::{ChatRequest, GatewayError, ModelGateway};
use agentmesh_registry::RegistryStore;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{get, post},
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    auth::{AuthState, require_api_key},
    error::ApiError,
};

#[derive(Clone)]
pub struct AppState {
    pub registry: Arc<dyn RegistryStore>,
    pub gateway: Arc<ModelGateway>,
    pub analytics: Arc<dyn AnalyticsStore>,
}

pub fn build_router(state: AppState, auth: AuthState) -> Router {
    let protected = Router::new()
        .route("/v1/artifacts", get(list_artifacts).post(create_artifact))
        .route(
            "/v1/artifacts/{artifact_id}/versions",
            post(publish_version),
        )
        .route("/v1/gateway/chat", post(chat))
        .route("/v1/analytics/summary", get(analytics_summary))
        .route_layer(middleware::from_fn_with_state(auth, require_api_key));

    Router::new()
        .route("/healthz", get(health))
        .merge(protected)
        .with_state(state)
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<ArtifactKind>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_artifacts(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<Artifact>>, ApiError> {
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);
    let artifacts = state
        .registry
        .list_artifacts(tenant_id, query.kind, limit, offset)
        .await?;

    Ok(Json(artifacts))
}

#[derive(Deserialize)]
struct CreateArtifactRequest {
    kind: ArtifactKind,
    name: String,
    #[serde(default)]
    description: String,
}

async fn create_artifact(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Json(request): Json<CreateArtifactRequest>,
) -> Result<(StatusCode, Json<Artifact>), ApiError> {
    let artifact = NewArtifact::new(tenant_id, request.kind, request.name, request.description)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let artifact = state.registry.create_artifact(artifact).await?;

    Ok((StatusCode::CREATED, Json(artifact)))
}

#[derive(Deserialize)]
struct PublishVersionRequest {
    version: String,
    manifest: Value,
}

async fn publish_version(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path(artifact_id): Path<Uuid>,
    Json(request): Json<PublishVersionRequest>,
) -> Result<(StatusCode, Json<agentmesh_core::ArtifactVersion>), ApiError> {
    let version = NewArtifactVersion::new(request.version, request.manifest)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let version = state
        .registry
        .publish_version(tenant_id, artifact_id, version)
        .await?;

    Ok((StatusCode::CREATED, Json(version)))
}

#[derive(Deserialize)]
struct ChatCompletionRequest {
    provider: Option<String>,
    #[serde(flatten)]
    request: ChatRequest,
}

async fn chat(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    headers: HeaderMap,
    Json(request): Json<ChatCompletionRequest>,
) -> Result<Json<agentmesh_model_gateway::ChatResponse>, ApiError> {
    let api_key = headers
        .get("x-provider-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::BadRequest("x-provider-api-key header is required".into()))?;
    let provider = request
        .provider
        .unwrap_or_else(|| "openai-compatible".into());
    let model = request.request.model.clone();
    let started = Instant::now();
    let result = state
        .gateway
        .complete(&provider, request.request, SecretString::from(api_key))
        .await;
    let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let (outcome, error_code, prompt_tokens, completion_tokens) = match &result {
        Ok(response) => (
            CallOutcome::Success,
            None,
            response.usage.prompt_tokens,
            response.usage.completion_tokens,
        ),
        Err(error) => (
            CallOutcome::Failure,
            Some(gateway_error_code(error).to_owned()),
            0,
            0,
        ),
    };
    let event = AnalyticsEvent::model_call(
        tenant_id,
        provider.clone(),
        model,
        outcome,
        error_code,
        latency_ms,
        prompt_tokens,
        completion_tokens,
    );
    if let Err(error) = state.analytics.record(event).await {
        tracing::warn!(%error, "failed to record analytics event");
    }

    result.map(Json).map_err(ApiError::from)
}

async fn analytics_summary(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
) -> Result<Json<AnalyticsSummary>, ApiError> {
    let summary = state.analytics.summary(tenant_id).await?;

    Ok(Json(summary))
}

fn gateway_error_code(error: &GatewayError) -> &'static str {
    match error {
        GatewayError::UnknownProvider(_) => "unknown_provider",
        GatewayError::DuplicateProvider(_) => "duplicate_provider",
        GatewayError::InvalidRequest(_) => "invalid_request",
        GatewayError::UpstreamStatus(429) => "provider_rate_limited",
        GatewayError::UpstreamStatus(_) => "provider_error",
        GatewayError::UpstreamUnavailable => "provider_unavailable",
        GatewayError::InvalidResponse => "provider_invalid_response",
        GatewayError::InvalidApiKey => "invalid_provider_key",
    }
}

#[cfg(test)]
mod tests {
    use agentmesh_analytics::MemoryAnalytics;
    use agentmesh_registry::MemoryRegistry;
    use axum::{
        body::Body,
        http::{Request, header::AUTHORIZATION},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::config::ApiKeyConfig;

    fn test_app() -> Router {
        let tenant_id = Uuid::new_v4();
        let auth = AuthState::from_api_keys(vec![ApiKeyConfig {
            key: "test-key".into(),
            tenant_id,
        }]);
        build_router(
            AppState {
                registry: Arc::new(MemoryRegistry::new()),
                gateway: Arc::new(ModelGateway::new()),
                analytics: Arc::new(MemoryAnalytics::default()),
            },
            auth,
        )
    }

    #[tokio::test]
    async fn health_is_public() {
        let response = test_app()
            .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn registry_requires_a_bearer_key() {
        let response = test_app()
            .oneshot(Request::get("/v1/artifacts").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn creates_and_lists_an_artifact() {
        let app = test_app();
        let create = Request::post("/v1/artifacts")
            .header(AUTHORIZATION, "Bearer test-key")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"kind":"agent","name":"support-agent","description":"support"}"#,
            ))
            .unwrap();
        let response = app.clone().oneshot(create).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        let list = Request::get("/v1/artifacts?kind=agent")
            .header(AUTHORIZATION, "Bearer test-key")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(list).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let artifacts: Vec<Artifact> = serde_json::from_slice(&body).unwrap();

        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name, "support-agent");
    }

    #[tokio::test]
    async fn records_a_failed_gateway_call_in_the_summary() {
        let app = test_app();
        let chat = Request::post("/v1/gateway/chat")
            .header(AUTHORIZATION, "Bearer test-key")
            .header("x-provider-api-key", "provider-key")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"provider":"missing","model":"test-model","messages":[{"role":"user","content":"hello"}]}"#,
            ))
            .unwrap();
        let response = app.clone().oneshot(chat).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let summary = Request::get("/v1/analytics/summary")
            .header(AUTHORIZATION, "Bearer test-key")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(summary).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let summary: AnalyticsSummary = serde_json::from_slice(&body).unwrap();

        assert_eq!(summary.total_calls, 1);
        assert_eq!(summary.failed_calls, 1);
    }
}
