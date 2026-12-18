//! Filter system for request/response processing

pub mod common;
pub mod http;
pub(crate) mod publication;
pub mod resource_budget;
pub mod runtime;
pub mod stream;

pub use runtime::conditions::{Condition, EvaluationResult, PluginConditions};
pub use runtime::gateway_api_filters::RequestHeaderModifierFilter;
pub use runtime::{
    EdgionPluginsLog, PluginLog, PluginRuntime, PluginSession, PluginSessionError, PluginSessionResult, RequestFilter,
    StageLogs, UpstreamResponse, UpstreamResponseFilter, UpstreamResponseTrailer, UpstreamTrailerResult,
};
pub use stream::{
    StreamContext, StreamLayer, StreamPlugin, StreamPluginResult, StreamPluginRuntime, TlsRouteContext, TlsRoutePlugin,
    TlsRoutePluginRuntime,
};
