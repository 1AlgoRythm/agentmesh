use std::{collections::VecDeque, sync::Arc};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::OffsetDateTime;
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AnalyticsError {
    #[error("analytics storage failure: {0}")]
    Storage(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    Model,
    McpTool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    Success,
    Failure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyticsEvent {
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
    pub kind: CallKind,
    pub provider: String,
    pub model: Option<String>,
    pub tool: Option<String>,
    pub outcome: CallOutcome,
    pub error_code: Option<String>,
    pub latency_ms: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl AnalyticsEvent {
    #[allow(clippy::too_many_arguments)]
    pub fn model_call(
        tenant_id: Uuid,
        provider: impl Into<String>,
        model: impl Into<String>,
        outcome: CallOutcome,
        error_code: Option<String>,
        latency_ms: u64,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            tenant_id,
            occurred_at: OffsetDateTime::now_utc(),
            kind: CallKind::Model,
            provider: provider.into(),
            model: Some(model.into()),
            tool: None,
            outcome,
            error_code,
            latency_ms,
            prompt_tokens,
            completion_tokens,
        }
    }

    pub fn mcp_tool_call(
        tenant_id: Uuid,
        tool: impl Into<String>,
        outcome: CallOutcome,
        error_code: Option<String>,
        latency_ms: u64,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            tenant_id,
            occurred_at: OffsetDateTime::now_utc(),
            kind: CallKind::McpTool,
            provider: "mcp".into(),
            model: None,
            tool: Some(tool.into()),
            outcome,
            error_code,
            latency_ms,
            prompt_tokens: 0,
            completion_tokens: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyticsSummary {
    pub total_calls: u64,
    pub successful_calls: u64,
    pub failed_calls: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub average_latency_ms: u64,
    pub p95_latency_ms: u64,
}

#[async_trait]
pub trait AnalyticsStore: Send + Sync {
    async fn record(&self, event: AnalyticsEvent) -> Result<(), AnalyticsError>;

    async fn summary(&self, tenant_id: Uuid) -> Result<AnalyticsSummary, AnalyticsError>;
}

#[derive(Clone)]
pub struct MemoryAnalytics {
    inner: Arc<RwLock<VecDeque<AnalyticsEvent>>>,
    capacity: usize,
}

impl MemoryAnalytics {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(VecDeque::with_capacity(capacity))),
            capacity: capacity.max(1),
        }
    }
}

impl Default for MemoryAnalytics {
    fn default() -> Self {
        Self::new(10_000)
    }
}

#[async_trait]
impl AnalyticsStore for MemoryAnalytics {
    async fn record(&self, event: AnalyticsEvent) -> Result<(), AnalyticsError> {
        let mut events = self.inner.write().await;
        if events.len() == self.capacity {
            events.pop_front();
        }
        events.push_back(event);

        Ok(())
    }

    async fn summary(&self, tenant_id: Uuid) -> Result<AnalyticsSummary, AnalyticsError> {
        let events = self.inner.read().await;
        let tenant_events: Vec<_> = events
            .iter()
            .filter(|event| event.tenant_id == tenant_id)
            .collect();
        if tenant_events.is_empty() {
            return Ok(AnalyticsSummary::default());
        }

        let total_calls = tenant_events.len() as u64;
        let successful_calls = tenant_events
            .iter()
            .filter(|event| event.outcome == CallOutcome::Success)
            .count() as u64;
        let prompt_tokens = tenant_events.iter().map(|event| event.prompt_tokens).sum();
        let completion_tokens = tenant_events
            .iter()
            .map(|event| event.completion_tokens)
            .sum();
        let latency_sum: u64 = tenant_events.iter().map(|event| event.latency_ms).sum();
        let mut latencies: Vec<_> = tenant_events.iter().map(|event| event.latency_ms).collect();
        latencies.sort_unstable();
        let p95_index = ((latencies.len() * 95).div_ceil(100))
            .saturating_sub(1)
            .min(latencies.len() - 1);

        Ok(AnalyticsSummary {
            total_calls,
            successful_calls,
            failed_calls: total_calls - successful_calls,
            prompt_tokens,
            completion_tokens,
            average_latency_ms: latency_sum / total_calls,
            p95_latency_ms: latencies[p95_index],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(tenant_id: Uuid, latency_ms: u64, outcome: CallOutcome) -> AnalyticsEvent {
        AnalyticsEvent::model_call(
            tenant_id,
            "test-provider",
            "test-model",
            outcome,
            None,
            10,
            20,
            0,
        )
        .with_latency(latency_ms)
    }

    trait WithLatency {
        fn with_latency(self, latency_ms: u64) -> Self;
    }

    impl WithLatency for AnalyticsEvent {
        fn with_latency(mut self, latency_ms: u64) -> Self {
            self.latency_ms = latency_ms;
            self
        }
    }

    #[tokio::test]
    async fn summaries_are_isolated_by_tenant() {
        let analytics = MemoryAnalytics::default();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        analytics
            .record(event(first, 100, CallOutcome::Success))
            .await
            .unwrap();
        analytics
            .record(event(second, 900, CallOutcome::Failure))
            .await
            .unwrap();

        let summary = analytics.summary(first).await.unwrap();

        assert_eq!(summary.total_calls, 1);
        assert_eq!(summary.successful_calls, 1);
        assert_eq!(summary.failed_calls, 0);
        assert_eq!(summary.average_latency_ms, 100);
    }

    #[tokio::test]
    async fn memory_is_bounded() {
        let analytics = MemoryAnalytics::new(2);
        let tenant = Uuid::new_v4();
        for latency in [10, 20, 30] {
            analytics
                .record(event(tenant, latency, CallOutcome::Success))
                .await
                .unwrap();
        }

        let summary = analytics.summary(tenant).await.unwrap();

        assert_eq!(summary.total_calls, 2);
        assert_eq!(summary.average_latency_ms, 25);
    }
}
