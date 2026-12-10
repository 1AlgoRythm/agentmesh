use std::{sync::Arc, time::Instant};

use agentmesh_analytics::{AnalyticsEvent, AnalyticsStore, AnalyticsSummary, CallOutcome};
use agentmesh_core::{
    Artifact, ArtifactKind, ArtifactVersion, NewArtifact, NewArtifactVersion, SessionManifest,
};
use agentmesh_mcp::{McpError, McpProxy, McpServerManifest};
use agentmesh_model_gateway::{ChatRequest, GatewayError, ModelGateway};
use agentmesh_registry::{ManifestPatch, RegistryStore, diff_manifests};
use agentmesh_session::{Session, SessionService, SessionTurn, TurnContext};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{get, post},
};
use secrecy::SecretString;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    pub mcp: Arc<dyn McpProxy>,
    pub sessions: Arc<SessionService>,
}

pub fn build_router(state: AppState, auth: AuthState) -> Router {
    let protected = Router::new()
        .route("/v1/artifacts", get(list_artifacts).post(create_artifact))
        .route("/v1/artifacts/{artifact_id}", get(get_artifact))
        .route(
            "/v1/artifacts/{artifact_id}/versions",
            get(list_versions).post(publish_version),
        )
        .route(
            "/v1/artifacts/{artifact_id}/versions/{version}",
            get(get_artifact_version),
        )
        .route(
            "/v1/artifacts/{artifact_id}/versions/{version}/diff",
            get(diff_artifact_version),
        )
        .route(
            "/v1/artifacts/{artifact_id}/versions/{version}/rollback",
            post(rollback_artifact_version),
        )
        .route("/v1/gateway/chat", post(chat))
        .route("/v1/mcp/tools/call", post(call_mcp_tool))
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/{session_id}", get(get_session))
        .route("/v1/sessions/{session_id}/turns", post(session_turn))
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

async fn get_artifact(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path(artifact_id): Path<Uuid>,
) -> Result<Json<Artifact>, ApiError> {
    let artifact = state.registry.get_artifact(tenant_id, artifact_id).await?;

    Ok(Json(artifact))
}

async fn list_versions(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path(artifact_id): Path<Uuid>,
) -> Result<Json<Vec<ArtifactVersion>>, ApiError> {
    let versions = state.registry.list_versions(tenant_id, artifact_id).await?;

    Ok(Json(versions))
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

async fn get_artifact_version(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path((artifact_id, version)): Path<(Uuid, String)>,
) -> Result<Json<ArtifactVersion>, ApiError> {
    let version = parse_version(&version)?;
    let version = state
        .registry
        .get_version(tenant_id, artifact_id, &version)
        .await?;

    Ok(Json(version))
}

#[derive(Deserialize)]
struct DiffQuery {
    against: String,
}

#[derive(Serialize)]
struct ManifestDiff {
    artifact_id: Uuid,
    version: Version,
    against: Version,
    patch: ManifestPatch,
}

async fn diff_artifact_version(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path((artifact_id, version)): Path<(Uuid, String)>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<ManifestDiff>, ApiError> {
    let version = parse_version(&version)?;
    let against = parse_version(&query.against)?;
    let target = state
        .registry
        .get_version(tenant_id, artifact_id, &version)
        .await?;
    let baseline = state
        .registry
        .get_version(tenant_id, artifact_id, &against)
        .await?;

    Ok(Json(ManifestDiff {
        artifact_id,
        version,
        against,
        patch: diff_manifests(&baseline.manifest, &target.manifest),
    }))
}

#[derive(Deserialize)]
struct RollbackRequest {
    as_version: String,
}

async fn rollback_artifact_version(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path((artifact_id, version)): Path<(Uuid, String)>,
    Json(request): Json<RollbackRequest>,
) -> Result<(StatusCode, Json<ArtifactVersion>), ApiError> {
    let source_version = parse_version(&version)?;
    let source = state
        .registry
        .get_version(tenant_id, artifact_id, &source_version)
        .await?;
    let restored = NewArtifactVersion::new(request.as_version, source.manifest)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let version = state
        .registry
        .publish_version(tenant_id, artifact_id, restored)
        .await?;

    Ok((StatusCode::CREATED, Json(version)))
}

fn parse_version(value: &str) -> Result<Version, ApiError> {
    Version::parse(value).map_err(|error| ApiError::BadRequest(format!("invalid version: {error}")))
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

#[derive(Deserialize)]
struct McpToolCallRequest {
    artifact_id: Uuid,
    version: String,
    tool: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Serialize)]
struct McpToolCallResponse {
    artifact_id: Uuid,
    version: Version,
    tool: String,
    result: Value,
}

async fn call_mcp_tool(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    headers: HeaderMap,
    Json(request): Json<McpToolCallRequest>,
) -> Result<Json<McpToolCallResponse>, ApiError> {
    let version = Version::parse(&request.version)
        .map_err(|error| ApiError::BadRequest(format!("invalid version: {error}")))?;
    let stored = state
        .registry
        .get_version(tenant_id, request.artifact_id, &version)
        .await?;
    let manifest = McpServerManifest::from_value(&stored.manifest)?;
    let bearer_token = headers
        .get("x-mcp-bearer-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| SecretString::from(value.to_owned()));
    let arguments = if request.arguments.is_null() {
        json!({})
    } else {
        request.arguments
    };
    let started = Instant::now();
    let result = state
        .mcp
        .call_tool(
            manifest.mcp.endpoint,
            bearer_token,
            &request.tool,
            arguments,
        )
        .await;
    let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let (outcome, error_code) = match &result {
        Ok(_) => (CallOutcome::Success, None),
        Err(error) => (CallOutcome::Failure, Some(mcp_error_code(error).to_owned())),
    };
    let event = AnalyticsEvent::mcp_tool_call(
        tenant_id,
        request.tool.clone(),
        outcome,
        error_code,
        latency_ms,
    );
    if let Err(error) = state.analytics.record(event).await {
        tracing::warn!(%error, "failed to record analytics event");
    }

    Ok(Json(McpToolCallResponse {
        artifact_id: request.artifact_id,
        version,
        tool: request.tool,
        result: result?,
    }))
}

#[derive(Deserialize)]
struct CreateSessionRequest {
    manifest: SessionManifest,
}

async fn create_session(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Json(request): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<Session>), ApiError> {
    let session = state.sessions.create(tenant_id, request.manifest).await?;

    Ok((StatusCode::CREATED, Json(session)))
}

async fn get_session(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path(session_id): Path<Uuid>,
) -> Result<Json<Session>, ApiError> {
    let session = state.sessions.get(tenant_id, session_id).await?;

    Ok(Json(session))
}

#[derive(Deserialize)]
struct SessionTurnRequest {
    input: String,
    provider: Option<String>,
}

async fn session_turn(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
    Path(session_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<SessionTurnRequest>,
) -> Result<Json<SessionTurn>, ApiError> {
    let api_key = headers
        .get("x-provider-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| SecretString::from(value.to_owned()));
    let turn = state
        .sessions
        .turn(
            tenant_id,
            session_id,
            request.input,
            TurnContext {
                provider: request
                    .provider
                    .unwrap_or_else(|| "openai-compatible".into()),
                api_key,
            },
        )
        .await?;

    Ok(Json(turn))
}

async fn analytics_summary(
    State(state): State<AppState>,
    Extension(tenant_id): Extension<Uuid>,
) -> Result<Json<AnalyticsSummary>, ApiError> {
    let summary = state.analytics.summary(tenant_id).await?;

    Ok(Json(summary))
}

fn mcp_error_code(error: &McpError) -> &'static str {
    match error {
        McpError::InvalidManifest(_) => "invalid_mcp_manifest",
        McpError::InvalidEndpoint => "invalid_mcp_endpoint",
        McpError::InvalidArguments(_) => "invalid_mcp_arguments",
        McpError::UpstreamStatus(401 | 403) => "mcp_unauthorized",
        McpError::UpstreamStatus(429) => "mcp_rate_limited",
        McpError::UpstreamStatus(_) => "mcp_server_error",
        McpError::Protocol(_) => "mcp_protocol_error",
        McpError::InvalidResponse => "mcp_invalid_response",
        McpError::Unavailable => "mcp_unavailable",
    }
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
    use agentmesh_mcp::{McpProxy, Url};
    use agentmesh_registry::MemoryRegistry;
    use async_trait::async_trait;
    use axum::{
        body::Body,
        http::{Request, header::AUTHORIZATION},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::config::ApiKeyConfig;

    struct MockMcp;

    #[async_trait]
    impl McpProxy for MockMcp {
        async fn call_tool(
            &self,
            _endpoint: Url,
            _bearer_token: Option<SecretString>,
            tool: &str,
            arguments: Value,
        ) -> Result<Value, McpError> {
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("{tool}:{}", arguments["a"])
                }],
                "isError": false
            }))
        }
    }

    fn test_app() -> Router {
        test_app_for(
            Uuid::new_v4(),
            Arc::new(MemoryRegistry::new()),
            Arc::new(MockMcp),
        )
    }

    fn test_app_for(
        tenant_id: Uuid,
        registry: Arc<dyn RegistryStore>,
        mcp: Arc<dyn McpProxy>,
    ) -> Router {
        let auth = AuthState::from_api_keys(vec![ApiKeyConfig {
            key: "test-key".into(),
            tenant_id,
        }]);
        build_router(
            AppState {
                registry,
                gateway: Arc::new(ModelGateway::new()),
                analytics: Arc::new(MemoryAnalytics::default()),
                mcp,
                sessions: Arc::new(SessionService::new(Arc::new(ModelGateway::new()))),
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

    #[tokio::test]
    async fn calls_a_versioned_mcp_tool_and_records_analytics() {
        let tenant_id = Uuid::new_v4();
        let registry = MemoryRegistry::new();
        let artifact = registry
            .create_artifact(
                NewArtifact::new(
                    tenant_id,
                    ArtifactKind::McpServer,
                    "calculator-mcp",
                    "calculator tools",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        registry
            .publish_version(
                tenant_id,
                artifact.id,
                NewArtifactVersion::new(
                    "1.0.0",
                    json!({
                        "schema_version": 1,
                        "mcp": {
                            "transport": "http",
                            "endpoint": "http://127.0.0.1:9999/mcp"
                        }
                    }),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let app = test_app_for(tenant_id, Arc::new(registry), Arc::new(MockMcp));
        let call = Request::post("/v1/mcp/tools/call")
            .header(AUTHORIZATION, "Bearer test-key")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"artifact_id":"{}","version":"1.0.0","tool":"add","arguments":{{"a":2}}}}"#,
                artifact.id
            )))
            .unwrap();

        let response = app.clone().oneshot(call).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["result"]["content"][0]["text"], "add:2");

        let summary = Request::get("/v1/analytics/summary")
            .header(AUTHORIZATION, "Bearer test-key")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(summary).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let summary: AnalyticsSummary = serde_json::from_slice(&body).unwrap();
        assert_eq!(summary.total_calls, 1);
        assert_eq!(summary.successful_calls, 1);
    }

    #[tokio::test]
    async fn calculator_session_runs_through_the_turn_contract() {
        let app = test_app();
        let create = Request::post("/v1/sessions")
            .header(AUTHORIZATION, "Bearer test-key")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"manifest":{"schema_version":1,"name":"quick-calc","runtime":"calculator","capabilities":["math.evaluate"],"ui":{},"tools":[]}}"#,
            ))
            .unwrap();
        let response = app.clone().oneshot(create).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let session: Session = serde_json::from_slice(&body).unwrap();

        let turn = Request::post(format!("/v1/sessions/{}/turns", session.id))
            .header(AUTHORIZATION, "Bearer test-key")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"input":"2 + 3 * 4"}"#))
            .unwrap();
        let response = app.oneshot(turn).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let turn: SessionTurn = serde_json::from_slice(&body).unwrap();

        assert_eq!(
            turn.output,
            agentmesh_session::SessionOutput::Value { value: json!(14) }
        );
    }

    #[tokio::test]
    async fn lists_diffs_and_rolls_back_versions() {
        let tenant_id = Uuid::new_v4();
        let registry = MemoryRegistry::new();
        let artifact = registry
            .create_artifact(
                NewArtifact::new(
                    tenant_id,
                    ArtifactKind::Agent,
                    "versioned-agent",
                    "version test",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        registry
            .publish_version(
                tenant_id,
                artifact.id,
                NewArtifactVersion::new("1.0.0", json!({ "model": "small" })).unwrap(),
            )
            .await
            .unwrap();
        registry
            .publish_version(
                tenant_id,
                artifact.id,
                NewArtifactVersion::new("2.0.0", json!({ "model": "large", "tools": ["search"] }))
                    .unwrap(),
            )
            .await
            .unwrap();
        let app = test_app_for(tenant_id, Arc::new(registry), Arc::new(MockMcp));

        let versions = Request::get(format!("/v1/artifacts/{}/versions", artifact.id))
            .header(AUTHORIZATION, "Bearer test-key")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(versions).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let versions: Vec<ArtifactVersion> = serde_json::from_slice(&body).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].version.to_string(), "2.0.0");

        let diff = Request::get(format!(
            "/v1/artifacts/{}/versions/2.0.0/diff?against=1.0.0",
            artifact.id
        ))
        .header(AUTHORIZATION, "Bearer test-key")
        .body(Body::empty())
        .unwrap();
        let response = app.clone().oneshot(diff).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let diff: Value = serde_json::from_slice(&body).unwrap();
        assert!(!diff["patch"].as_array().unwrap().is_empty());

        let rollback = Request::post(format!(
            "/v1/artifacts/{}/versions/1.0.0/rollback",
            artifact.id
        ))
        .header(AUTHORIZATION, "Bearer test-key")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"as_version":"3.0.0"}"#))
        .unwrap();
        let response = app.clone().oneshot(rollback).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        let restored = Request::get(format!("/v1/artifacts/{}/versions/3.0.0", artifact.id))
            .header(AUTHORIZATION, "Bearer test-key")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(restored).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let restored: ArtifactVersion = serde_json::from_slice(&body).unwrap();
        assert_eq!(restored.manifest, json!({ "model": "small" }));
    }
}
