//! ExtensionRef filter implementation
//!
//! This filter handles references to EdgionPlugins resources.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::plugins::runtime::log::EdgionPluginsLogToken;
use crate::plugins::runtime::log::{PluginLog, PluginLogMode};
use crate::plugins::runtime::plugin_runtime::Dispatch;
use crate::plugins::runtime::traits::{
    PluginSession, RequestFilter, UpstreamResponse, UpstreamResponseBodyFilter, UpstreamResponseFilter,
};
use crate::plugins::runtime::PluginRuntime;
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::refs::route_fields::RouteExtensionField;

/// Project only an actual validated local field into a cold store key.
pub(crate) fn extension_ref_key(field: RouteExtensionField<'_>) -> Option<String> {
    let target = field.validated().ok().flatten()?.target();
    Some(format!("{}/{}", target.scope().namespace()?, target.name()))
}

/// Fixed HTTP rejection for an unsupported or unresolved reference.
const EXTENSION_REF_ERROR_BODY: &[u8] = br#"{"message":"Internal gateway error"}"#;

/// Precomputed ExtensionRef target shared by all stage-specific filter clones.
struct ExtensionRefTarget {
    name: String,
    lookup_key: Option<String>,
}

/// Filter that handles ExtensionRef to EdgionPlugins
#[derive(Clone)]
pub struct ExtensionRefFilter {
    /// Immutable target data shared by the four stage-specific clones.
    target: Arc<ExtensionRefTarget>,
    /// Position in the rule's ExtensionRef list, assigned at route build time.
    /// `Some(idx)` -> look up resolved target via `session.resolved_route_ext_ref(idx)`.
    /// `None` -> backend-level filter, resolved through the request-scoped
    /// pinned cache. Set to `None` initially; rule-scope builder patches to
    /// `Some`.
    index: Option<usize>,
}

impl ExtensionRefFilter {
    pub fn new(field: RouteExtensionField<'_>, diagnostic_name: &str) -> Self {
        let lookup_key = extension_ref_key(field);
        let name = diagnostic_name.to_owned();
        Self {
            target: Arc::new(ExtensionRefTarget { name, lookup_key }),
            index: None,
        }
    }

    /// Assign the rule-scope index. Called once by the rule-scope builder
    /// (`PluginRuntime::add_from_httproute_filters_inner` with assign_indices=true)
    /// before the four-stage clone fanout; each clone inherits the set index.
    pub(crate) fn set_index(&mut self, index: usize) {
        self.index = Some(index);
    }

    /// Return the precomputed lookup key: namespace/name.
    pub(crate) fn plugin_key(&self) -> Option<&str> {
        self.target.lookup_key.as_deref()
    }

    /// Resolve the referenced plugin runtime without touching PluginLog or
    /// `pending_edgion_plugins_logs`.
    ///
    /// This is the body-stage path: body filters run per chunk and do not
    /// surface PluginLog entries, so calling `start_edgion_plugins_log` here
    /// would push entries that no stage drains, leaking into
    /// the request's pending EdgionPlugins log queue for the entire request
    /// lifetime (one entry per chunk on long streams). This sibling helper
    /// returns just the runtime, with no log side-effects at all.
    fn resolve_runtime_silent(&self, session: &mut dyn PluginSession) -> Option<Arc<PluginRuntime>> {
        let key = self.plugin_key()?;
        let runtime = match self.index {
            Some(idx) => session.resolved_route_ext_ref(idx),
            None => session.pinned_backend_ext_ref(key),
        }?;
        if self.index.is_none()
            && (runtime.has_waf()
                || runtime.has_request_id()
                || runtime.has_upstream_jump_plugin()
                || runtime.requires_http_route_rule_scope())
        {
            return None;
        }
        Some(runtime)
    }

    /// Helper to prepare plugin execution: validation, lookup, logging setup
    /// Returns the resolved runtime and log token, or an error for an
    /// unsupported target or missing referenced EdgionPlugins resource.
    fn prepare_execution(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> Result<(Arc<PluginRuntime>, EdgionPluginsLogToken), ()> {
        let Some(key) = self.plugin_key() else {
            // An unsupported target retains its rule or backend slot. Fail the
            // selected request without looking up a same-name plugin.
            log.push_err("extension ref target not supported");
            return Err(());
        };

        log.set_refer_to(self.target.name.clone());

        // Resolve target: rule-scope reads the pre-resolved Vec via index;
        // backend-scope resolves through the request-pinned cache.
        let plugin_runtime = match self.index {
            Some(idx) => match session.resolved_route_ext_ref(idx) {
                Some(rt) => rt,
                None => {
                    log.push_err("extension ref not found");
                    return Err(());
                }
            },
            None => match session.pinned_backend_ext_ref(key) {
                Some(rt) => rt,
                None => {
                    log.push_err("extension ref not found");
                    return Err(());
                }
            },
        };

        if self.index.is_none()
            && (plugin_runtime.has_waf()
                || plugin_runtime.has_request_id()
                || plugin_runtime.has_upstream_jump_plugin()
                || plugin_runtime.requires_http_route_rule_scope())
        {
            log.push_err("backend-scoped WAF, RequestId, or upstream jump plugin is not supported");
            return Err(());
        }

        let token = session.start_edgion_plugins_log(self.target.name.clone());
        Ok((plugin_runtime, token))
    }

    pub(crate) fn ip_dependencies_available(&self, session: &mut dyn PluginSession) -> bool {
        self.resolve_runtime_silent(session)
            .is_none_or(|runtime| runtime.ip_dependencies_available(session))
    }
}

#[async_trait]
impl RequestFilter for ExtensionRefFilter {
    fn name(&self) -> &str {
        "ExtensionRef"
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        PluginLogMode::Reference
    }

    async fn run_request(&self, session: &mut dyn PluginSession, log: &mut PluginLog) -> PluginRunningResult {
        let Ok((runtime, token)) = self.prepare_execution(session, log) else {
            // Leave grpc-message to the runtime's standard INTERNAL mapping.
            let body = (!session.is_grpc_request()).then(|| {
                let _ = session.set_response_header("Content-Type", "application/json");
                Bytes::from_static(EXTENSION_REF_ERROR_BODY)
            });
            return PluginRunningResult::ErrResponse { status: 500, body };
        };
        runtime.run_referenced_request(session, token).await
    }
}

impl UpstreamResponseFilter for ExtensionRefFilter {
    fn name(&self) -> &str {
        "ExtensionRef"
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        PluginLogMode::Reference
    }

    fn run_upstream_response_filter(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> PluginRunningResult {
        let Ok((runtime, token)) = self.prepare_execution(session, log) else {
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        };
        runtime.run_sync_chain(Dispatch::Extension { session, token })
    }
}

impl UpstreamResponseBodyFilter for ExtensionRefFilter {
    fn name(&self) -> &str {
        "ExtensionRef"
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        PluginLogMode::Reference
    }

    fn run_upstream_response_body_filter(
        &self,
        body: &Option<bytes::Bytes>,
        end_of_stream: bool,
        session: &mut dyn PluginSession,
    ) -> Option<std::time::Duration> {
        self.resolve_runtime_silent(session)?
            .run_body_chain(session, body, end_of_stream)
    }
}

#[async_trait]
impl UpstreamResponse for ExtensionRefFilter {
    fn name(&self) -> &str {
        "ExtensionRef"
    }

    fn log_mode(&self) -> PluginLogMode<'_> {
        PluginLogMode::Reference
    }

    async fn run_upstream_response(&self, session: &mut dyn PluginSession, log: &mut PluginLog) -> PluginRunningResult {
        // Resolve once and avoid an empty resource log for the common case
        // where this bundle has no async response filters.
        log.set_refer_to(self.target.name.clone());
        let Some(runtime) = self.resolve_runtime_silent(session) else {
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        };
        if runtime.upstream_response_async_plugins_count() == 0 {
            return PluginRunningResult::GoodNext;
        }
        let token = session.start_edgion_plugins_log(self.target.name.clone());
        runtime.run_async_chain(Dispatch::Extension { session, token }).await
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/runtime/gateway_api_filters/extension_ref_test.rs"]
mod tests;
