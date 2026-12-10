use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, Url, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::{ChatMessage, ChatRequest, GatewayError, ModelProvider, ProviderResponse, TokenUsage};

pub struct OpenAiCompatibleProvider {
    id: String,
    endpoint: Url,
    client: Client,
}

impl OpenAiCompatibleProvider {
    pub fn new(id: impl Into<String>, base_url: &str) -> Result<Self, GatewayError> {
        let endpoint = Url::parse(&format!(
            "{}/chat/completions",
            base_url.trim_end_matches('/')
        ))
        .map_err(|_| GatewayError::InvalidRequest("provider base URL is invalid".into()))?;
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| GatewayError::UpstreamUnavailable)?;

        Ok(Self {
            id: id.into(),
            endpoint,
            client,
        })
    }
}

#[derive(Serialize)]
struct UpstreamRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    stream: bool,
}

#[derive(Deserialize)]
struct UpstreamResponse {
    id: String,
    model: String,
    choices: Vec<UpstreamChoice>,
    #[serde(default)]
    usage: Option<UpstreamUsage>,
}

#[derive(Deserialize)]
struct UpstreamChoice {
    message: UpstreamMessage,
}

#[derive(Deserialize)]
struct UpstreamMessage {
    content: Option<String>,
}

#[derive(Deserialize)]
struct UpstreamUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
}

#[async_trait]
impl ModelProvider for OpenAiCompatibleProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn complete(
        &self,
        request: ChatRequest,
        api_key: &SecretString,
    ) -> Result<ProviderResponse, GatewayError> {
        let authorization = format!("Bearer {}", api_key.expose_secret());
        let mut authorization =
            HeaderValue::from_str(&authorization).map_err(|_| GatewayError::InvalidApiKey)?;
        authorization.set_sensitive(true);
        let response = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(&UpstreamRequest {
                model: &request.model,
                messages: &request.messages,
                temperature: request.temperature,
                max_tokens: request.max_tokens,
                stream: false,
            })
            .send()
            .await
            .map_err(|_| GatewayError::UpstreamUnavailable)?;

        if !response.status().is_success() {
            return Err(GatewayError::UpstreamStatus(response.status().as_u16()));
        }

        let response: UpstreamResponse = response
            .json()
            .await
            .map_err(|_| GatewayError::InvalidResponse)?;
        let output = response
            .choices
            .into_iter()
            .next()
            .and_then(|choice| choice.message.content)
            .ok_or(GatewayError::InvalidResponse)?;
        let usage = response
            .usage
            .map(|usage| TokenUsage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                total_tokens: usage.total_tokens,
            })
            .unwrap_or_default();

        Ok(ProviderResponse {
            id: response.id,
            model: response.model,
            output,
            usage,
        })
    }
}
