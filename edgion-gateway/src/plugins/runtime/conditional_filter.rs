//! Conditional filter wrappers for condition-based plugin execution
//!
//! This module provides wrapper types that add condition evaluation to any filter.
//! Conditions are evaluated before the inner filter runs, allowing plugins to be
//! skipped based on runtime context (headers, path, time, probability, etc.)

use async_trait::async_trait;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use super::dye_plan::CompiledDyePlan;
use super::log::{PluginLog, PluginLogMode};
use super::traits::{
    PluginSession, RequestFilter, UpstreamResponse, UpstreamResponseBodyFilter, UpstreamResponseFilter,
};
use crate::plugins::runtime::conditions::{CompiledPluginConditions, EvaluationResult, PluginConditions};
use edgion_resources::filters::PluginRunningResult;

// Rebind the class-specific condition leaves while retaining the original
// stateful plugin, alias and resolved references.
macro_rules! bind_conditional_paths {
    ($stage:ident) => {
        fn bind_paths(
            &self,
            cfg: &edgion_resources::path_normalization::PathNormalizationConfig,
        ) -> Option<Arc<dyn $stage>> {
            let inner = self.inner.bind_paths(cfg);
            let dye_plan = self.dye_plan.as_ref().and_then(|plan| plan.bind_paths(cfg));
            if inner.is_none()
                && dye_plan.is_none()
                && !self
                    .conditions
                    .as_ref()
                    .is_some_and(CompiledPluginConditions::has_paths)
            {
                return None;
            }
            let mut conditions = self.conditions.clone();
            if let Some(conditions) = &mut conditions {
                conditions.bind_paths(cfg);
            }
            Some(Arc::new(Self {
                inner: inner.unwrap_or_else(|| Arc::clone(&self.inner)),
                conditions,
                alias: self.alias.clone(),
                dye_plan: dye_plan.or_else(|| self.dye_plan.clone()),
            }))
        }
    };
}

/// Wrapper that adds condition evaluation to a RequestFilter
///
/// Before running the inner filter, conditions are evaluated:
/// - If conditions is `None`, or the container has neither `skip` nor `run`,
///   the inner filter runs unconditionally. Explicit empty `allOf`/`anyOf`
///   sets are rejected by canonical validation before runtime publication.
/// - If conditions evaluate to Skip, the filter is skipped and the reason is
///   recorded in [`PluginLog::cond_skip`].
/// - If conditions evaluate to Run, the inner filter executes normally
pub struct ConditionalRequestFilter {
    inner: Arc<dyn RequestFilter>,
    conditions: Option<CompiledPluginConditions>,
    alias: Option<String>,
    dye_plan: Option<Arc<CompiledDyePlan>>,
}

impl ConditionalRequestFilter {
    pub(crate) fn bind_rate_limit_dependencies(&mut self, aliases: &std::collections::HashMap<&str, usize>) {
        if let Some(conditions) = &mut self.conditions {
            conditions.bind_rate_limit_dependencies(aliases);
        }
    }
    /// Create a new conditional request filter
    pub fn new(inner: Box<dyn RequestFilter>, conditions: Option<PluginConditions>) -> Self {
        Self {
            inner: inner.into(),
            conditions: conditions.map(CompiledPluginConditions::new),
            alias: None,
            dye_plan: None,
        }
    }

    /// Create a wrapper that also carries an operator-defined alias and an
    /// optional compiled dye plan.
    pub(crate) fn with_alias_and_dye(
        inner: Box<dyn RequestFilter>,
        conditions: Option<CompiledPluginConditions>,
        alias: Option<String>,
        dye_plan: Option<Arc<CompiledDyePlan>>,
    ) -> Self {
        Self {
            inner: inner.into(),
            conditions,
            alias,
            dye_plan,
        }
    }
}

// `run_request` is written by hand (matching the `#[async_trait]` signature) so
// an unconditioned entry returns the inner filter's boxed future directly instead
// of allocating a second forwarding future on every request.
impl RequestFilter for ConditionalRequestFilter {
    bind_conditional_paths!(RequestFilter);

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    fn dye_plan(&self) -> Option<&Arc<CompiledDyePlan>> {
        self.dye_plan.as_ref()
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        self.inner.log_mode()
    }

    fn run_request<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        session: &'life1 mut dyn PluginSession,
        log: &'life2 mut PluginLog,
    ) -> Pin<Box<dyn Future<Output = PluginRunningResult> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        let Some(conditions) = self.conditions.as_ref().filter(|c| c.should_evaluate()) else {
            return self.inner.run_request(session, log);
        };
        Box::pin(async move {
            let eval = match conditions.evaluate_detail_async(session, log).await {
                Ok(eval) => eval,
                Err(result) => return result,
            };
            if eval.result == EvaluationResult::Skip {
                if let Some(cause) = eval.cause {
                    log.set_cond_skip(eval.action, cause);
                }
                return PluginRunningResult::Nothing;
            }
            self.inner.run_request(session, log).await
        })
    }
}

/// Wrapper that adds condition evaluation to an UpstreamResponseFilter (sync)
pub struct ConditionalUpstreamResponseFilter {
    inner: Arc<dyn UpstreamResponseFilter>,
    conditions: Option<CompiledPluginConditions>,
    alias: Option<String>,
    dye_plan: Option<Arc<CompiledDyePlan>>,
}

impl ConditionalUpstreamResponseFilter {
    /// Create a new conditional upstream response filter
    pub fn new(inner: Box<dyn UpstreamResponseFilter>, conditions: Option<PluginConditions>) -> Self {
        Self {
            inner: inner.into(),
            conditions: conditions.map(CompiledPluginConditions::new),
            alias: None,
            dye_plan: None,
        }
    }

    /// Create a wrapper that also carries an operator-defined alias and an
    /// optional compiled dye plan.
    pub(crate) fn with_alias_and_dye(
        inner: Box<dyn UpstreamResponseFilter>,
        conditions: Option<CompiledPluginConditions>,
        alias: Option<String>,
        dye_plan: Option<Arc<CompiledDyePlan>>,
    ) -> Self {
        Self {
            inner: inner.into(),
            conditions,
            alias,
            dye_plan,
        }
    }
}

impl UpstreamResponseFilter for ConditionalUpstreamResponseFilter {
    bind_conditional_paths!(UpstreamResponseFilter);

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    fn dye_plan(&self) -> Option<&Arc<CompiledDyePlan>> {
        self.dye_plan.as_ref()
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        self.inner.log_mode()
    }

    fn run_upstream_response_filter(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> PluginRunningResult {
        if let Some(conditions) = &self.conditions {
            if conditions.should_evaluate() {
                let eval = conditions.evaluate_detail(session, log);
                if eval.result == EvaluationResult::Skip {
                    if let Some(cause) = eval.cause {
                        log.set_cond_skip(eval.action, cause);
                    }
                    return PluginRunningResult::Nothing;
                }
            }
        }
        self.inner.run_upstream_response_filter(session, log)
    }
}

/// Wrapper that adds condition evaluation to an UpstreamResponseBodyFilter (sync)
///
/// Before running the inner filter, conditions are evaluated:
/// - If conditions is `None`, or the container has neither `skip` nor `run`,
///   the inner filter runs unconditionally. Explicit empty `allOf`/`anyOf`
///   sets are rejected by canonical validation before runtime publication.
/// - If conditions evaluate to Skip, the filter is skipped and returns `None`
///   without recording a per-chunk log.
/// - If conditions evaluate to Run, the inner filter executes normally
pub struct ConditionalUpstreamResponseBodyFilter {
    inner: Arc<dyn UpstreamResponseBodyFilter>,
    conditions: Option<CompiledPluginConditions>,
    alias: Option<String>,
    dye_plan: Option<Arc<CompiledDyePlan>>,
}

impl ConditionalUpstreamResponseBodyFilter {
    /// Create a new conditional upstream response body filter
    pub fn new(inner: Box<dyn UpstreamResponseBodyFilter>, conditions: Option<PluginConditions>) -> Self {
        Self {
            inner: inner.into(),
            conditions: conditions.map(CompiledPluginConditions::new),
            alias: None,
            dye_plan: None,
        }
    }

    /// Create a wrapper that also carries an operator-defined alias and an
    /// optional compiled dye plan.
    pub(crate) fn with_alias_and_dye(
        inner: Box<dyn UpstreamResponseBodyFilter>,
        conditions: Option<CompiledPluginConditions>,
        alias: Option<String>,
        dye_plan: Option<Arc<CompiledDyePlan>>,
    ) -> Self {
        Self {
            inner: inner.into(),
            conditions,
            alias,
            dye_plan,
        }
    }
}

impl UpstreamResponseBodyFilter for ConditionalUpstreamResponseBodyFilter {
    bind_conditional_paths!(UpstreamResponseBodyFilter);

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    fn dye_plan(&self) -> Option<&Arc<CompiledDyePlan>> {
        self.dye_plan.as_ref()
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        self.inner.log_mode()
    }

    fn run_upstream_response_body_filter(
        &self,
        body: &Option<bytes::Bytes>,
        end_of_stream: bool,
        session: &mut dyn PluginSession,
    ) -> Option<Duration> {
        // Body stage runs per chunk and does not surface PluginLog entries, so we
        // use the log-less evaluate variant. Skip-cause is intentionally not
        // recorded; emitting it per chunk would explode log volume.
        if let Some(conditions) = &self.conditions {
            if conditions.should_evaluate() && conditions.evaluate(session) == EvaluationResult::Skip {
                return None;
            }
        }

        self.inner
            .run_upstream_response_body_filter(body, end_of_stream, session)
    }
}

/// Wrapper that adds condition evaluation to an UpstreamResponse (async)
pub struct ConditionalUpstreamResponse {
    inner: Arc<dyn UpstreamResponse>,
    conditions: Option<CompiledPluginConditions>,
    alias: Option<String>,
    dye_plan: Option<Arc<CompiledDyePlan>>,
}

impl ConditionalUpstreamResponse {
    /// Create a new conditional upstream response handler
    pub fn new(inner: Box<dyn UpstreamResponse>, conditions: Option<PluginConditions>) -> Self {
        Self {
            inner: inner.into(),
            conditions: conditions.map(CompiledPluginConditions::new),
            alias: None,
            dye_plan: None,
        }
    }

    /// Create a wrapper that also carries an operator-defined alias and an
    /// optional compiled dye plan.
    pub(crate) fn with_alias_and_dye(
        inner: Box<dyn UpstreamResponse>,
        conditions: Option<CompiledPluginConditions>,
        alias: Option<String>,
        dye_plan: Option<Arc<CompiledDyePlan>>,
    ) -> Self {
        Self {
            inner: inner.into(),
            conditions,
            alias,
            dye_plan,
        }
    }
}

#[async_trait]
impl UpstreamResponse for ConditionalUpstreamResponse {
    bind_conditional_paths!(UpstreamResponse);

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    fn dye_plan(&self) -> Option<&Arc<CompiledDyePlan>> {
        self.dye_plan.as_ref()
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        self.inner.log_mode()
    }

    async fn run_upstream_response(&self, session: &mut dyn PluginSession, log: &mut PluginLog) -> PluginRunningResult {
        if let Some(conditions) = &self.conditions {
            if conditions.should_evaluate() {
                let eval = match conditions.evaluate_detail_async(session, log).await {
                    Ok(eval) => eval,
                    Err(result) => return result,
                };
                if eval.result == EvaluationResult::Skip {
                    if let Some(cause) = eval.cause {
                        log.set_cond_skip(eval.action, cause);
                    }
                    return PluginRunningResult::Nothing;
                }
            }
        }
        self.inner.run_upstream_response(session, log).await
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/runtime/conditional_filter_test.rs"]
mod tests;
