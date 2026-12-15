//! Plugin runtime - manages filter execution

pub mod body_gate;
pub mod conditional_filter;
pub mod conditions;
pub mod dye_plan;
pub mod edgion_config_data;
pub(crate) mod entry_bundle;
pub mod gateway_api_filters;
pub mod log;
mod plugin_runtime;
pub mod policy_filter;
mod prepared_header;
mod reject_filter;
pub(crate) mod response_stream_session;
pub mod session_adapter;
// Only the Wasm runtime owns plugin-scoped background tasks today.
#[cfg(feature = "wasm")]
pub(crate) mod task_scope;
pub mod traits;

pub use body_gate::{BodyGatedRequestFilter, BodyGatedUpstreamResponse};
pub use conditional_filter::{
    ConditionalRequestFilter, ConditionalUpstreamResponse, ConditionalUpstreamResponseBodyFilter,
    ConditionalUpstreamResponseFilter,
};
pub use conditions::{Condition, EvaluationResult, PluginConditions};
pub use dye_plan::{CompiledDyePlan, CompiledDyeRule};
pub use gateway_api_filters::RequestHeaderModifierFilter;
pub use log::{EdgionPluginsLog, PluginLog, StageLogs};
pub use plugin_runtime::PluginRuntime;
pub(crate) use plugin_runtime::{EarlyRequestIdOutcome, InvalidUpdatePolicy, WafCandidate};
pub(crate) use prepared_header::PreparedHeader;
pub use session_adapter::PingoraSessionAdapter;
pub use traits::{
    ChunkVerdict, DyeOutcome, PluginSession, PluginSessionError, PluginSessionHeaderExt, PluginSessionResult,
    RequestBodyStreamHandler, RequestFilter, ResponseStreamSession, ResponseTrailerSession, StreamingResponseEvent,
    UpstreamResponse, UpstreamResponseBodyFilter, UpstreamResponseFilter, UpstreamResponseTrailer,
    UpstreamTrailerResult,
};

/// Entry policy, conditions and dye anti-spoof stripping have already run.
/// RegionRoute calls this only for an actual remote destination.
pub(crate) fn skip_upstream_selection(session: &dyn PluginSession, log: &mut PluginLog, priority: u16) -> bool {
    let Some(current) = session.ctx().blocking_jump_priority(priority) else {
        return false;
    };
    log.push_fmt("Skip upstream priority={} current={}", crate::la![priority, current]);
    true
}

pub(crate) fn publish_upstream_jump(
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
    target: crate::UpstreamJumpTarget,
    priority: u16,
    override_host: Option<String>,
) -> crate::SetJumpOutcome {
    let previous = session.ctx().jump.as_ref().map(|choice| choice.priority);
    let outcome = session.set_upstream_jump(target, priority, override_host);
    if let (crate::SetJumpOutcome::Set, Some(old)) = (outcome, previous) {
        log.push_fmt("upstream override priority={} previous={}", crate::la![priority, old]);
    }
    outcome
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/runtime/mod_test/rate_limit_local_overflow_tests.rs"]
mod rate_limit_local_overflow_tests;
