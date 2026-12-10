# AgentMesh

AgentMesh is a working name for an open-source control plane for AI agents and
Model Context Protocol (MCP) servers. It is a registry, proxy, analytics layer,
and flexible session runtime in one system.

The first iteration is intentionally headless. It proves the smallest useful
vertical slice before adding a UI or an analytics pipeline.

## Product shape

```text
Builder (code / low-code / no-code)
              |
              v
   Versioned agent, MCP, and session manifests
              |
       +------+-------+
       |              |
       v              v
   Registry      Session runtime
                     |
             +-------+--------+
             |                |
             v                v
      Model gateway     MCP/tool proxy
             |                |
             +-------+--------+
                     v
              Analytics events
```

The proxy position makes it possible to measure usage, latency, cost, errors,
and tool behavior. Analytics can recommend changes, but a runtime behavior
change must always go through a reviewed, versioned deployment.

## Current vertical slice

- Rust workspace with `core`, `registry`, `model-gateway`, `analytics`, `mcp`,
  `session`, and `api` crates.
- Tenant-scoped artifact registry for agents and MCP servers.
- Immutable semantic versions with SHA-256 manifest checksums.
- Idempotent republishing of identical content; conflicting content is rejected.
- Artifact lookup, semantic-version listing, RFC 6902 manifest diffs, and
  rollback by publishing an older manifest under a new version.
- In-memory registry for fast development and tests.
- PostgreSQL registry with SQLx migrations for durable deployment.
- BYOK model gateway with one OpenAI-compatible provider adapter.
- Headless Axum API with hashed tenant API keys and tenant isolation.
- Privacy-preserving model-call analytics with latency, outcome, and token
  usage. Prompt and completion content are not stored.
- Tenant-scoped analytics summary API backed by a bounded in-memory store.
- HTTP MCP proxy with initialize/session handling and `tools/call` support.
- MCP server connection details live in versioned, tenant-owned artifact
  manifests. MCP bearer tokens are request-scoped and are not persisted.
- MCP tool-call analytics record tool name, latency, and outcome without storing
  arguments or results.
- Headless session runtime with an open adapter registry. Chat and calculator
  are the first adapters and share one turn contract.
- Session manifests declare a runtime identifier and capabilities instead of a
  closed surface enum. Session state is currently held in memory.

## Current exclusions

- Web UI, visual builder, and no-code editor.
- Durable analytics storage, dashboards, recommendations, and billing.
- MCP stdio transport, streamable HTTP SSE responses, and durable credential
  storage.
- Browser or desktop runtime adapters.
- Durable session storage and centralized analytics for session-internal model
  calls.
- Agent orchestration, vector databases, and model evaluation pipelines.
- Public GitHub repository setup or deployment infrastructure.

These are excluded so the first slice stays reviewable and every module has a
current use.

## Quick start

The API needs a tenant key and a provider key. The provider key is sent per
request and is never stored by AgentMesh.

```bash
export HUB_API_KEYS="dev-key:11111111-1111-4111-8111-111111111111"
export MODEL_PROVIDER_BASE_URL="https://api.openai.com/v1"
cargo run -p agentmesh-api
```

The server listens on `127.0.0.1:8080` by default.

```bash
curl http://127.0.0.1:8080/healthz

curl -X POST http://127.0.0.1:8080/v1/artifacts \
  -H 'Authorization: Bearer dev-key' \
  -H 'Content-Type: application/json' \
  -d '{"kind":"agent","name":"support-agent","description":"Support assistant"}'

curl 'http://127.0.0.1:8080/v1/artifacts?kind=agent' \
  -H 'Authorization: Bearer dev-key'

curl http://127.0.0.1:8080/v1/artifacts/<artifact-id>/versions \
  -H 'Authorization: Bearer dev-key'

curl 'http://127.0.0.1:8080/v1/artifacts/<artifact-id>/versions/2.0.0/diff?against=1.0.0' \
  -H 'Authorization: Bearer dev-key'

curl -X POST http://127.0.0.1:8080/v1/artifacts/<artifact-id>/versions/1.0.0/rollback \
  -H 'Authorization: Bearer dev-key' \
  -H 'Content-Type: application/json' \
  -d '{"as_version":"3.0.0"}'

curl http://127.0.0.1:8080/v1/analytics/summary \
  -H 'Authorization: Bearer dev-key'
```

For a model call, replace the model and provider key with real values:

```bash
curl -X POST http://127.0.0.1:8080/v1/gateway/chat \
  -H 'Authorization: Bearer dev-key' \
  -H 'x-provider-api-key: YOUR_PROVIDER_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"provider":"openai-compatible","model":"gpt-4.1-mini","messages":[{"role":"user","content":"Hello"}]}'
```

Publish an MCP server version and call one of its tools:

```bash
curl -X POST http://127.0.0.1:8080/v1/artifacts/<artifact-id>/versions \
  -H 'Authorization: Bearer dev-key' \
  -H 'Content-Type: application/json' \
  -d '{"version":"1.0.0","manifest":{"schema_version":1,"mcp":{"transport":"http","endpoint":"http://127.0.0.1:3000/mcp"}}}'

curl -X POST http://127.0.0.1:8080/v1/mcp/tools/call \
  -H 'Authorization: Bearer dev-key' \
  -H 'x-mcp-bearer-token: OPTIONAL_MCP_TOKEN' \
  -H 'Content-Type: application/json' \
  -d '{"artifact_id":"<artifact-id>","version":"1.0.0","tool":"add","arguments":{"a":2,"b":3}}'
```

Create a calculator session and run a turn:

```bash
curl -X POST http://127.0.0.1:8080/v1/sessions \
  -H 'Authorization: Bearer dev-key' \
  -H 'Content-Type: application/json' \
  -d '{"manifest":{"schema_version":1,"name":"quick-calc","runtime":"calculator","capabilities":["math.evaluate"],"ui":{},"tools":[]}}'

curl -X POST http://127.0.0.1:8080/v1/sessions/<session-id>/turns \
  -H 'Authorization: Bearer dev-key' \
  -H 'Content-Type: application/json' \
  -d '{"input":"2 + 3 * 4"}'
```

## PostgreSQL

```bash
docker compose up -d postgres
export REGISTRY_BACKEND=postgres
export DATABASE_URL="postgres://agentmesh:agentmesh@127.0.0.1:5432/agentmesh"
cargo run -p agentmesh-api
```

SQLx migrations run at startup.

## Verification

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Roadmap

Each phase must have a working vertical slice, tests at its public seams, and an
exit criterion before the next phase starts.

| Phase | Smallest useful outcome | Exit criterion |
| --- | --- | --- |
| 0. Contracts | Artifact, version, session, tenant, and gateway types | Invalid manifests and cross-tenant access are rejected |
| 1. Registry and gateway | Publish agents/MCP servers, list versions, route BYOK model calls | A tenant can publish, read, and call through the API |
| 2. Analytics spine (in progress) | Append-only model and MCP events with cost, latency, errors | A request produces traceable usage without storing prompt content by default |
| 3. MCP proxy (HTTP slice) | Register a connection, authorize a tool call, record its result | One real HTTP MCP tool runs through the proxy with tenant policy |
| 4. Session runtime (adapter slice) | Manifest-driven adapters for chat and calculator | Two different runtimes use the same turn contract and a new adapter can be registered |
| 5. Maintenance loop (version slice) | Version diffs and rollback now; health scores, deprecation, and recommendations next | Analytics can propose a change that is reviewed and versioned |
| 6. Production hardening | Rate limits, encrypted credentials, retention controls, audit logs | Tenant isolation and recovery are exercised by integration tests |
| 7. Intuitive workspace | Guided builder with code, low-code, and no-code views | All builders edit the same versioned manifest |

## Design invariants

1. A tenant cannot read or change another tenant's artifacts or versions.
2. A published version is immutable. The same content is idempotent; different
   content under the same version is a conflict.
3. BYOK provider keys are request-scoped and are never persisted or logged.
4. Dynamic behavior comes from versioned manifests interpreted by a small,
   permission-checking runtime.
5. New infrastructure is added only when the current slice has a measurable
   need for it.
6. Analytics stores metadata by default. Prompt, completion, and tool payload
   retention must be an explicit tenant policy, not an accidental default.
7. MCP credentials are transient request inputs. Persisting or logging them
   requires an encrypted credential design first.

## License

Apache-2.0. See [LICENSE](LICENSE).

