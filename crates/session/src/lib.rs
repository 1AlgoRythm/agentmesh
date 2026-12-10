use std::{collections::HashMap, sync::Arc};

use agentmesh_core::{CoreError, SessionManifest};
use agentmesh_model_gateway::{ChatMessage, ChatRequest, ChatRole, GatewayError, ModelGateway};
use async_trait::async_trait;
use evalexpr::{Value as EvalValue, eval};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use time::OffsetDateTime;
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    Manifest(#[from] CoreError),
    #[error("session not found")]
    NotFound,
    #[error("session runtime is not registered: {0}")]
    UnsupportedRuntime(String),
    #[error("session runtime is already registered: {0}")]
    DuplicateRuntime(String),
    #[error("chat session requires a model")]
    MissingModel,
    #[error("provider API key is required for chat sessions")]
    MissingProviderKey,
    #[error("invalid session input: {0}")]
    InvalidInput(String),
    #[error("calculator error: {0}")]
    Calculator(String),
    #[error(transparent)]
    Model(#[from] GatewayError),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub manifest: SessionManifest,
    pub turns: Vec<SessionTurn>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTurn {
    pub id: Uuid,
    pub input: String,
    pub output: SessionOutput,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionOutput {
    Text { text: String },
    Value { value: Value },
}

pub struct TurnContext {
    pub provider: String,
    pub api_key: Option<SecretString>,
}

#[async_trait]
pub trait SessionAdapter: Send + Sync {
    fn id(&self) -> &str;

    fn validate_manifest(&self, _manifest: &SessionManifest) -> Result<(), SessionError> {
        Ok(())
    }

    async fn respond(
        &self,
        session: &Session,
        input: &str,
        context: TurnContext,
    ) -> Result<SessionOutput, SessionError>;
}

pub struct CalculatorAdapter;

#[async_trait]
impl SessionAdapter for CalculatorAdapter {
    fn id(&self) -> &str {
        "calculator"
    }

    async fn respond(
        &self,
        _session: &Session,
        input: &str,
        _context: TurnContext,
    ) -> Result<SessionOutput, SessionError> {
        evaluate_calculator(input)
    }
}

pub struct ChatAdapter {
    gateway: Arc<ModelGateway>,
}

impl ChatAdapter {
    pub fn new(gateway: Arc<ModelGateway>) -> Self {
        Self { gateway }
    }
}

#[async_trait]
impl SessionAdapter for ChatAdapter {
    fn id(&self) -> &str {
        "chat"
    }

    fn validate_manifest(&self, manifest: &SessionManifest) -> Result<(), SessionError> {
        if manifest.model.is_none() {
            return Err(SessionError::MissingModel);
        }

        Ok(())
    }

    async fn respond(
        &self,
        session: &Session,
        input: &str,
        context: TurnContext,
    ) -> Result<SessionOutput, SessionError> {
        let model = session
            .manifest
            .model
            .clone()
            .ok_or(SessionError::MissingModel)?;
        let api_key = context.api_key.ok_or(SessionError::MissingProviderKey)?;
        let mut messages = Vec::with_capacity(session.turns.len() * 2 + 1);
        for turn in &session.turns {
            messages.push(ChatMessage {
                role: ChatRole::User,
                content: turn.input.clone(),
            });
            if let SessionOutput::Text { text } = &turn.output {
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: text.clone(),
                });
            }
        }
        messages.push(ChatMessage {
            role: ChatRole::User,
            content: input.to_owned(),
        });
        let response = self
            .gateway
            .complete(
                &context.provider,
                ChatRequest {
                    model,
                    messages,
                    temperature: None,
                    max_tokens: None,
                },
                api_key,
            )
            .await?;

        Ok(SessionOutput::Text {
            text: response.output,
        })
    }
}

#[derive(Clone)]
pub struct SessionService {
    adapters: HashMap<String, Arc<dyn SessionAdapter>>,
    sessions: Arc<RwLock<HashMap<Uuid, Session>>>,
}

impl SessionService {
    pub fn new(gateway: Arc<ModelGateway>) -> Self {
        let mut service = Self {
            adapters: HashMap::new(),
            sessions: Arc::new(RwLock::new(HashMap::new())),
        };
        service
            .register_adapter(Arc::new(CalculatorAdapter))
            .expect("calculator adapter id is unique");
        service
            .register_adapter(Arc::new(ChatAdapter::new(gateway)))
            .expect("chat adapter id is unique");
        service
    }

    pub fn register_adapter(
        &mut self,
        adapter: Arc<dyn SessionAdapter>,
    ) -> Result<(), SessionError> {
        let id = adapter.id().to_owned();
        if self.adapters.contains_key(&id) {
            return Err(SessionError::DuplicateRuntime(id));
        }
        self.adapters.insert(id, adapter);

        Ok(())
    }

    pub async fn create(
        &self,
        tenant_id: Uuid,
        manifest: SessionManifest,
    ) -> Result<Session, SessionError> {
        manifest.validate()?;
        self.adapters
            .get(&manifest.runtime)
            .ok_or_else(|| SessionError::UnsupportedRuntime(manifest.runtime.clone()))?
            .validate_manifest(&manifest)?;

        let now = OffsetDateTime::now_utc();
        let session = Session {
            id: Uuid::new_v4(),
            tenant_id,
            manifest,
            turns: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        self.sessions
            .write()
            .await
            .insert(session.id, session.clone());

        Ok(session)
    }

    pub async fn get(&self, tenant_id: Uuid, session_id: Uuid) -> Result<Session, SessionError> {
        self.sessions
            .read()
            .await
            .get(&session_id)
            .filter(|session| session.tenant_id == tenant_id)
            .cloned()
            .ok_or(SessionError::NotFound)
    }

    pub async fn turn(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        input: String,
        context: TurnContext,
    ) -> Result<SessionTurn, SessionError> {
        let input = input.trim().to_owned();
        if input.is_empty() {
            return Err(SessionError::InvalidInput("input must not be empty".into()));
        }
        let session = self.get(tenant_id, session_id).await?;
        let adapter = self
            .adapters
            .get(&session.manifest.runtime)
            .ok_or_else(|| SessionError::UnsupportedRuntime(session.manifest.runtime.clone()))?
            .clone();
        let output = adapter.respond(&session, &input, context).await?;
        let turn = SessionTurn {
            id: Uuid::new_v4(),
            input,
            output,
            occurred_at: OffsetDateTime::now_utc(),
        };
        let mut sessions = self.sessions.write().await;
        let stored = sessions
            .get_mut(&session_id)
            .filter(|session| session.tenant_id == tenant_id)
            .ok_or(SessionError::NotFound)?;
        stored.turns.push(turn.clone());
        stored.updated_at = turn.occurred_at;

        Ok(turn)
    }
}

fn evaluate_calculator(input: &str) -> Result<SessionOutput, SessionError> {
    let value = eval(input).map_err(|error| SessionError::Calculator(error.to_string()))?;

    Ok(SessionOutput::Value {
        value: eval_value_to_json(value),
    })
}

fn eval_value_to_json(value: EvalValue) -> Value {
    match value {
        EvalValue::String(value) => json!(value),
        EvalValue::Float(value) => json!(value),
        EvalValue::Int(value) => json!(value),
        EvalValue::Boolean(value) => json!(value),
        EvalValue::Tuple(values) => {
            Value::Array(values.into_iter().map(eval_value_to_json).collect())
        }
        EvalValue::Empty => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use agentmesh_model_gateway::{ModelProvider, ProviderResponse, TokenUsage};
    use async_trait::async_trait;

    use super::*;

    struct MockProvider;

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
            let last = request.messages.last().unwrap();
            Ok(ProviderResponse {
                id: "response-1".into(),
                model: request.model,
                output: format!("reply:{}", last.content),
                usage: TokenUsage::default(),
            })
        }
    }

    fn manifest(runtime: &str, model: Option<&str>) -> SessionManifest {
        SessionManifest {
            schema_version: 1,
            name: "test-session".into(),
            description: String::new(),
            runtime: runtime.into(),
            capabilities: Vec::new(),
            ui: json!({}),
            model: model.map(str::to_owned),
            tools: Vec::new(),
        }
    }

    struct EchoAdapter;

    #[async_trait]
    impl SessionAdapter for EchoAdapter {
        fn id(&self) -> &str {
            "echo"
        }

        async fn respond(
            &self,
            _session: &Session,
            input: &str,
            _context: TurnContext,
        ) -> Result<SessionOutput, SessionError> {
            Ok(SessionOutput::Text {
                text: input.to_owned(),
            })
        }
    }

    #[tokio::test]
    async fn calculator_runtime_returns_a_structured_value() {
        let service = SessionService::new(Arc::new(ModelGateway::new()));
        let session = service
            .create(Uuid::new_v4(), manifest("calculator", None))
            .await
            .unwrap();

        let turn = service
            .turn(
                session.tenant_id,
                session.id,
                "2 + 3 * 4".into(),
                TurnContext {
                    provider: "mock".into(),
                    api_key: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(turn.output, SessionOutput::Value { value: json!(14) });
    }

    #[tokio::test]
    async fn chat_runtime_uses_the_model_gateway() {
        let mut gateway = ModelGateway::new();
        gateway.add_provider(Arc::new(MockProvider)).unwrap();
        let service = SessionService::new(Arc::new(gateway));
        let session = service
            .create(Uuid::new_v4(), manifest("chat", Some("test-model")))
            .await
            .unwrap();

        let turn = service
            .turn(
                session.tenant_id,
                session.id,
                "hello".into(),
                TurnContext {
                    provider: "mock".into(),
                    api_key: Some(SecretString::from("test-key")),
                },
            )
            .await
            .unwrap();

        assert_eq!(
            turn.output,
            SessionOutput::Text {
                text: "reply:hello".into()
            }
        );
    }

    #[tokio::test]
    async fn sessions_are_isolated_by_tenant() {
        let service = SessionService::new(Arc::new(ModelGateway::new()));
        let owner = Uuid::new_v4();
        let session = service
            .create(owner, manifest("calculator", None))
            .await
            .unwrap();

        let result = service.get(Uuid::new_v4(), session.id).await;

        assert!(matches!(result, Err(SessionError::NotFound)));
    }

    #[tokio::test]
    async fn new_runtime_adapters_can_be_registered() {
        let mut service = SessionService::new(Arc::new(ModelGateway::new()));
        service.register_adapter(Arc::new(EchoAdapter)).unwrap();
        let session = service
            .create(Uuid::new_v4(), manifest("echo", None))
            .await
            .unwrap();

        let turn = service
            .turn(
                session.tenant_id,
                session.id,
                "custom experience".into(),
                TurnContext {
                    provider: "unused".into(),
                    api_key: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(
            turn.output,
            SessionOutput::Text {
                text: "custom experience".into()
            }
        );
    }
}
