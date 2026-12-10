use std::sync::Arc;

use agentmesh_analytics::MemoryAnalytics;
use agentmesh_api::config::RegistryConfig;
use agentmesh_api::{AppState, AuthState, Config, build_router};
use agentmesh_mcp::HttpMcpProxy;
use agentmesh_model_gateway::{ModelGateway, OpenAiCompatibleProvider};
use agentmesh_registry::{MemoryRegistry, PostgresRegistry, RegistryStore};
use agentmesh_session::SessionService;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("agentmesh_api=info")),
        )
        .init();

    let config = Config::from_env()?;
    let registry: Arc<dyn RegistryStore> = match &config.registry {
        RegistryConfig::Memory => Arc::new(MemoryRegistry::new()),
        RegistryConfig::Postgres(database_url) => {
            Arc::new(PostgresRegistry::connect(database_url).await?)
        }
    };
    let mut gateway = ModelGateway::new();
    gateway.add_provider(Arc::new(OpenAiCompatibleProvider::new(
        "openai-compatible",
        &config.provider_base_url,
    )?))?;
    let gateway = Arc::new(gateway);
    let sessions = Arc::new(SessionService::new(gateway.clone()));
    let auth = AuthState::from_api_keys(config.api_keys);
    let app = build_router(
        AppState {
            registry,
            gateway,
            analytics: Arc::new(MemoryAnalytics::default()),
            mcp: Arc::new(HttpMcpProxy::new()?),
            sessions,
        },
        auth,
    );
    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!(address = %config.bind_addr, "agentmesh listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
