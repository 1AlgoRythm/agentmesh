use async_trait::async_trait;
use reqwest::{Client, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

pub use url::Url;

pub const MCP_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum McpError {
    #[error("invalid MCP manifest: {0}")]
    InvalidManifest(String),
    #[error("invalid MCP endpoint")]
    InvalidEndpoint,
    #[error("invalid MCP arguments: {0}")]
    InvalidArguments(String),
    #[error("MCP server returned status {0}")]
    UpstreamStatus(u16),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP server returned an invalid response")]
    InvalidResponse,
    #[error("MCP server is unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerManifest {
    pub schema_version: u32,
    pub mcp: McpConnectionSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConnectionSpec {
    pub transport: McpTransport,
    pub endpoint: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    Http,
}

impl McpServerManifest {
    pub fn http(endpoint: Url) -> Self {
        Self {
            schema_version: MCP_MANIFEST_SCHEMA_VERSION,
            mcp: McpConnectionSpec {
                transport: McpTransport::Http,
                endpoint,
            },
        }
    }

    pub fn from_value(value: &Value) -> Result<Self, McpError> {
        let manifest: Self = serde_json::from_value(value.clone())
            .map_err(|error| McpError::InvalidManifest(error.to_string()))?;
        manifest.validate()?;

        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), McpError> {
        if self.schema_version != MCP_MANIFEST_SCHEMA_VERSION {
            return Err(McpError::InvalidManifest(format!(
                "unsupported schema version {}",
                self.schema_version
            )));
        }
        if !matches!(self.mcp.endpoint.scheme(), "http" | "https") {
            return Err(McpError::InvalidEndpoint);
        }

        Ok(())
    }
}

#[async_trait]
pub trait McpProxy: Send + Sync {
    async fn call_tool(
        &self,
        endpoint: Url,
        bearer_token: Option<SecretString>,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, McpError>;
}

#[derive(Clone)]
pub struct HttpMcpProxy {
    client: Client,
}

impl HttpMcpProxy {
    pub fn new() -> Result<Self, McpError> {
        let client = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|_| McpError::Unavailable)?;

        Ok(Self { client })
    }
}

struct RpcResponse {
    body: Value,
    session_id: Option<String>,
}

impl HttpMcpProxy {
    async fn request(
        &self,
        endpoint: &Url,
        bearer_token: Option<&SecretString>,
        session_id: Option<&str>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<RpcResponse, McpError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let response = self
            .send(endpoint, bearer_token, session_id, &payload)
            .await?;
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let status = response.status();
        if !status.is_success() {
            return Err(McpError::UpstreamStatus(status.as_u16()));
        }
        let body = response
            .json::<Value>()
            .await
            .map_err(|_| McpError::InvalidResponse)?;
        rpc_result(&body, id)?;

        Ok(RpcResponse { body, session_id })
    }

    async fn notify(
        &self,
        endpoint: &Url,
        bearer_token: Option<&SecretString>,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<(), McpError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let response = self
            .send(endpoint, bearer_token, session_id, &payload)
            .await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(McpError::UpstreamStatus(response.status().as_u16()))
        }
    }

    async fn send(
        &self,
        endpoint: &Url,
        bearer_token: Option<&SecretString>,
        session_id: Option<&str>,
        payload: &Value,
    ) -> Result<reqwest::Response, McpError> {
        let mut request = self
            .client
            .post(endpoint.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(session_id) = session_id {
            request = request.header("mcp-session-id", session_id);
        }
        if let Some(token) = bearer_token {
            let mut authorization =
                HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
                    .map_err(|_| McpError::InvalidEndpoint)?;
            authorization.set_sensitive(true);
            request = request.header(reqwest::header::AUTHORIZATION, authorization);
        }

        request
            .json(payload)
            .send()
            .await
            .map_err(|_| McpError::Unavailable)
    }
}

#[async_trait]
impl McpProxy for HttpMcpProxy {
    async fn call_tool(
        &self,
        endpoint: Url,
        bearer_token: Option<SecretString>,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, McpError> {
        if tool.trim().is_empty() {
            return Err(McpError::InvalidArguments(
                "tool name must not be empty".into(),
            ));
        }
        if !arguments.is_object() {
            return Err(McpError::InvalidArguments(
                "arguments must be a JSON object".into(),
            ));
        }

        let initialized = self
            .request(
                &endpoint,
                bearer_token.as_ref(),
                None,
                1,
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "agentmesh",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
            .await?;
        self.notify(
            &endpoint,
            bearer_token.as_ref(),
            initialized.session_id.as_deref(),
            "notifications/initialized",
            json!({}),
        )
        .await?;
        let response = self
            .request(
                &endpoint,
                bearer_token.as_ref(),
                initialized.session_id.as_deref(),
                2,
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await?;

        response
            .body
            .get("result")
            .cloned()
            .ok_or(McpError::InvalidResponse)
    }
}

fn rpc_result(body: &Value, id: u64) -> Result<(), McpError> {
    if body.get("id").and_then(Value::as_u64) != Some(id) {
        return Err(McpError::InvalidResponse);
    }
    if let Some(error) = body.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown JSON-RPC error");
        return Err(McpError::Protocol(message.to_owned()));
    }
    if !body.get("result").is_some_and(Value::is_object) {
        return Err(McpError::InvalidResponse);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, HeaderValue, StatusCode},
        response::{IntoResponse, Response},
        routing::post,
    };
    use serde_json::json;

    use super::*;

    #[derive(Clone, Default)]
    struct SeenCalls {
        calls: Arc<Mutex<Vec<SeenCall>>>,
    }

    #[derive(Debug)]
    struct SeenCall {
        method: String,
        session_id: Option<String>,
        authorization: Option<String>,
        tool: Option<String>,
    }

    async fn mock_mcp(
        State(seen): State<SeenCalls>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        let method = body
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let tool = body
            .get("params")
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        seen.calls.lock().unwrap().push(SeenCall {
            method: method.clone(),
            session_id: headers
                .get("mcp-session-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            authorization: headers
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            tool,
        });

        match method.as_str() {
            "initialize" => {
                let mut response = Json(json!({
                    "jsonrpc": "2.0",
                    "id": body.get("id").cloned().unwrap_or(Value::Null),
                    "result": {
                        "protocolVersion": MCP_PROTOCOL_VERSION,
                        "capabilities": {},
                        "serverInfo": { "name": "test-mcp", "version": "0.1.0" }
                    }
                }))
                .into_response();
                response
                    .headers_mut()
                    .insert("mcp-session-id", HeaderValue::from_static("test-session"));
                response
            }
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/call" => Json(json!({
                "jsonrpc": "2.0",
                "id": body.get("id").cloned().unwrap_or(Value::Null),
                "result": {
                    "content": [{ "type": "text", "text": "2" }],
                    "isError": false
                }
            }))
            .into_response(),
            _ => StatusCode::BAD_REQUEST.into_response(),
        }
    }

    #[test]
    fn parses_a_versioned_http_manifest() {
        let manifest = McpServerManifest::http(Url::parse("https://mcp.example.com/rpc").unwrap());
        let parsed =
            McpServerManifest::from_value(&serde_json::to_value(manifest).unwrap()).unwrap();

        assert_eq!(parsed.mcp.transport, McpTransport::Http);
    }

    #[tokio::test]
    async fn initializes_a_session_and_calls_a_tool() {
        let seen = SeenCalls::default();
        let app = Router::new()
            .route("/mcp", post(mock_mcp))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let proxy = HttpMcpProxy::new().unwrap();

        let result = proxy
            .call_tool(
                Url::parse(&format!("http://{address}/mcp")).unwrap(),
                Some(SecretString::from("test-token")),
                "add",
                json!({ "a": 1, "b": 1 }),
            )
            .await
            .unwrap();
        server.abort();
        let _ = server.await;

        assert_eq!(result["content"][0]["text"], "2");
        let calls = seen.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].method, "initialize");
        assert_eq!(calls[1].method, "notifications/initialized");
        assert_eq!(calls[2].method, "tools/call");
        assert_eq!(calls[2].tool.as_deref(), Some("add"));
        assert_eq!(calls[2].session_id.as_deref(), Some("test-session"));
        assert_eq!(calls[2].authorization.as_deref(), Some("Bearer test-token"));
    }

    #[tokio::test]
    async fn rejects_non_object_tool_arguments_before_network_io() {
        let proxy = HttpMcpProxy::new().unwrap();
        let result = proxy
            .call_tool(
                Url::parse("http://127.0.0.1:1/mcp").unwrap(),
                None,
                "add",
                json!([1, 2]),
            )
            .await;

        assert!(matches!(result, Err(McpError::InvalidArguments(_))));
    }
}
