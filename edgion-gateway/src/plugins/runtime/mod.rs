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

#[cfg(test)]
#[path = "../../../tests/unit/plugins/runtime/mod_test/rate_limit_local_overflow_tests.rs"]
mod rate_limit_local_overflow_tests;
