//! Startup-only accounting for plugin working memory. BodyStorage owns payloads separately.
use crate::capacity::{Counter, Reservation};
use edgion_resources::resources::common::parse_byte_size;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::{Semaphore, SemaphorePermit};

const MIB: u64 = 1024 * 1024;
// Conservative parser and conversion estimates, independent of storage-owned
// payloads and compiled generations. See the rate-limit and h2-grpc ledgers.
pub(crate) const GRAPHQL_EVALUATION: u64 = 96 * MIB;
pub(crate) const GRPC_PEAK: u64 = 32 * MIB;
// 2 MiB window, 1 MiB replay, 1 MiB output, 2 MiB metadata and slack.
pub(crate) const GRPC_RETAINED: u64 = 6 * MIB;
const RESPONSE_WORKSPACE: u64 = GRPC_PEAK - GRPC_RETAINED;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceBudgetConfig {
    pub plugin_memory_limit: String,
    pub limits: PluginLimits,
}

impl Default for ResourceBudgetConfig {
    fn default() -> Self {
        Self {
            plugin_memory_limit: "512MiB".into(),
            limits: PluginLimits::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginLimits {
    pub grpc_json_transcoder: Option<String>,
    pub graphql: Option<String>,
}

impl ResourceBudgetConfig {
    pub(crate) fn resolve(&self) -> Result<PluginBudget, String> {
        let bytes = |field: &str, value: &str, min: u64, max: u64| {
            parse_byte_size(value)
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| format!("gateway.resource_budget.{field} must be between {min} and {max} bytes"))
        };
        let total = bytes(
            "plugin_memory_limit",
            &self.plugin_memory_limit,
            RESPONSE_WORKSPACE + GRAPHQL_EVALUATION.max(GRPC_PEAK),
            isize::MAX as u64,
        )?;
        let grpc = bytes(
            "limits.grpc_json_transcoder",
            self.limits
                .grpc_json_transcoder
                .as_deref()
                .unwrap_or(&self.plugin_memory_limit),
            RESPONSE_WORKSPACE + GRPC_PEAK,
            total,
        )?;
        let graphql = bytes(
            "limits.graphql",
            self.limits.graphql.as_deref().unwrap_or(&self.plugin_memory_limit),
            GRAPHQL_EVALUATION,
            total,
        )?;
        Ok(PluginBudget {
            total: Counter::new(total - RESPONSE_WORKSPACE),
            grpc: Counter::new(grpc - RESPONSE_WORKSPACE),
            graphql: Counter::new(graphql),
            protected: Semaphore::new(1),
        })
    }
}

static BUDGET: OnceLock<PluginBudget> = OnceLock::new();

#[cfg(not(test))]
pub(crate) use shared_process as process;
#[cfg(test)]
pub(crate) use tests::{process, TEST_BUDGET};

pub(crate) fn initialize(config: &ResourceBudgetConfig) -> Result<(), String> {
    BUDGET
        .set(config.resolve()?)
        .map_err(|_| "plugin resource budget already initialized".into())
}

pub(crate) fn shared_process() -> &'static PluginBudget {
    BUDGET.get_or_init(|| {
        ResourceBudgetConfig::default()
            .resolve()
            .expect("valid default plugin budget")
    })
}

pub(crate) struct PluginBudget {
    total: Arc<Counter>,
    grpc: Arc<Counter>,
    graphql: Arc<Counter>,
    // One workspace is excluded from both spendable counters, even at saturation.
    protected: Semaphore,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Grpc,
    Graphql,
}

#[must_use]
pub(crate) struct MemoryLease {
    category: Reservation,
    total: Reservation,
}

impl MemoryLease {
    pub(crate) fn shrink_to(&mut self, bytes: u64) {
        self.category.shrink_to(bytes);
        self.total.shrink_to(bytes);
    }
}

pub(crate) enum Workspace<'a> {
    Shared { _lease: MemoryLease },
    Protected { _permit: SemaphorePermit<'a> },
}

impl PluginBudget {
    fn counter(&self, kind: Kind) -> &Arc<Counter> {
        match kind {
            Kind::Grpc => &self.grpc,
            Kind::Graphql => &self.graphql,
        }
    }

    pub(crate) fn try_reserve(&self, kind: Kind, bytes: u64) -> Option<MemoryLease> {
        // A refused total reservation unwinds the first charge before returning.
        Some(MemoryLease {
            category: self.counter(kind).try_reserve(bytes)?,
            total: self.total.try_reserve(bytes)?,
        })
    }

    /// Only already-admitted RPCs may wait, once per active callback. No holder
    /// may await I/O, other workspace allocations, or a downstream write.
    pub(crate) async fn response_workspace(&self, deadline: Instant) -> Option<Workspace<'_>> {
        if Instant::now() >= deadline {
            return None;
        }
        if let Ok(permit) = self.protected.try_acquire() {
            return Some(Workspace::Protected { _permit: permit });
        }
        if let Some(lease) = self.try_reserve(Kind::Grpc, RESPONSE_WORKSPACE) {
            return Some(Workspace::Shared { _lease: lease });
        }
        let permit = tokio::time::timeout_at(deadline.into(), self.protected.acquire())
            .await
            .ok()?
            .ok()?;
        (Instant::now() < deadline).then_some(Workspace::Protected { _permit: permit })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugins/resource_budget_test.rs"]
mod tests;
