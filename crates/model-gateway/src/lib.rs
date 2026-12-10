pub mod openai_compatible;

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use openai_compatible::OpenAiCompatibleProvider;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

impl ChatRequest {
    pub fn validate(&self) -> Result<(), GatewayError> {
        if self.model.trim().is_empty() {
            return Err(GatewayError::InvalidRequest(
                "model must not be empty".into(),
            ));
        }
        if self.messages.is_empty() {
            return Err(GatewayError::InvalidRequest(
                "at least one message is required".into(),
            ));
        }
        if self.max_tokens == Some(0) {
            return Err(GatewayError::InvalidRequest(
                "max_tokens must be greater than zero".into(),
            ));
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub output: String,
    pub usage: TokenUsage,
}

#[derive(Debug)]
pub struct ProviderResponse {
    pub id: String,
    pub model: String,
    pub output: String,
    pub usage: TokenUsage,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GatewayError {
    #[error("unknown model provider: {0}")]
    UnknownProvider(String),
    #[error("model provider is already registered: {0}")]
    DuplicateProvider(String),
    #[error("invalid model request: {0}")]
    InvalidRequest(String),
    #[error("model provider rejected the request with status {0}")]
    UpstreamStatus(u16),
    #[error("model provider is unavailable")]
    UpstreamUnavailable,
    #[error("model provider returned an invalid response")]
    InvalidResponse,
    #[error("provider API key is invalid")]
    InvalidApiKey,
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn id(&self) -> &str;

    async fn complete(
        &self,
        request: ChatRequest,
        api_key: &SecretString,
    ) -> Result<ProviderResponse, GatewayError>;
}

#[derive(Default)]
pub struct ModelGateway {
    providers: HashMap<String, Arc<dyn ModelProvider>>,
}

impl ModelGateway {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_provider(&mut self, provider: Arc<dyn ModelProvider>) -> Result<(), GatewayError> {
        let id = provider.id().to_owned();
        if self.providers.contains_key(&id) {
            return Err(GatewayError::DuplicateProvider(id));
        }
        self.providers.insert(id, provider);
        Ok(())
    }

    pub fn provider_ids(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    pub async fn complete(
        &self,
        provider_id: &str,
        request: ChatRequest,
        api_key: SecretString,
    ) -> Result<ChatResponse, GatewayError> {
        request.validate()?;
        let provider = self
            .providers
            .get(provider_id)
            .ok_or_else(|| GatewayError::UnknownProvider(provider_id.to_owned()))?;
        let response = provider.complete(request, &api_key).await?;

        Ok(ChatResponse {
            id: response.id,
            provider: provider_id.to_owned(),
            model: response.model,
            output: response.output,
            usage: response.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct MockProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl ModelProvider for MockProvider {
        fn id(&self) -> &str {
            "mock"
        }

        async fn complete(
            &self,
            request: ChatRequest,
            _api_key: &SecretString,
        ) -> Result<ProviderResponse, GatewayError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ProviderResponse {
                id: "response-1".into(),
                model: request.model,
                output: "hello".into(),
                usage: TokenUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn routes_to_the_named_provider() {
        let provider = Arc::new(MockProvider {
            calls: AtomicUsize::new(0),
        });
        let mut gateway = ModelGateway::new();
        gateway.add_provider(provider.clone()).unwrap();

        let response = gateway
            .complete(
                "mock",
                ChatRequest {
                    model: "test-model".into(),
                    messages: vec![ChatMessage {
                        role: ChatRole::User,
                        content: "hello".into(),
                    }],
                    temperature: None,
                    max_tokens: None,
                },
                SecretString::from("test-key"),
            )
            .await
            .unwrap();

        assert_eq!(response.provider, "mock");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rejects_an_unknown_provider() {
        let gateway = ModelGateway::new();
        let result = gateway
            .complete(
                "missing",
                ChatRequest {
                    model: "test-model".into(),
                    messages: vec![ChatMessage {
                        role: ChatRole::User,
                        content: "hello".into(),
                    }],
                    temperature: None,
                    max_tokens: None,
                },
                SecretString::from("test-key"),
            )
            .await;

        assert_eq!(result, Err(GatewayError::UnknownProvider("missing".into())));
    }

    #[test]
    fn rejects_an_empty_message_list() {
        let request = ChatRequest {
            model: "test-model".into(),
            messages: Vec::new(),
            temperature: None,
            max_tokens: None,
        };

        assert!(matches!(
            request.validate(),
            Err(GatewayError::InvalidRequest(_))
        ));
    }
}
