pub mod auth_dto;
pub mod common;
pub mod constants;
pub mod crd_contract;
pub mod credentials;
pub mod diagnostic;
pub mod duration;
pub mod err;
pub mod filters;
pub mod gateway_api_support;
pub mod geoip_codes;
pub mod graphql_cost;
pub mod graphql_request;
pub mod grpc_transcoding;
pub mod gwapi_types;
pub mod hostname;
pub mod http_status;
pub mod listener_key;
pub mod matcher;
pub mod observe;
pub mod output;
pub mod path_normalization;
pub mod rate_limit_local_config;
pub mod redact;
pub mod redis_rate_limit;
pub mod resources;
pub mod response_header_policy;
pub mod route_status;
pub mod schema_check;
pub mod sensitive;
pub mod timestamp;
pub mod uri_utils;
pub mod utc_format;
pub mod work_dir;
pub mod yaml;

// Re-export common types
pub use self::common::{KeyGet, KeySet};
pub use self::hostname::{validate_route_hostnames, HostnameError};
pub use self::listener_key::ListenerKey;

// Backward compatibility: global_def re-exports from constants::app
pub mod global_def {
    pub use super::constants::app::*;
}

// Resource system core module
#[macro_use]
pub mod resource;

pub use self::output::{
    LinkSysRef, LocalFileWriterCfg, LocalFileWriterConfig, RotationConfig, RotationStrategy, StringOutput,
};

// Re-export from resource module
pub use self::resource::ResourceKind;
pub use self::resource::ResourceMeta;
pub use self::resource::{all_resource_type_names, default_capacity_for_kind, DEFAULT_NO_SYNC_KINDS};

// Re-export from other modules
pub use self::constants::app::*;
pub use self::diagnostic::{EdgionErrorCode, EdgionInfoCode};
pub use self::err::{
    EdError, WATCH_ERR_EVENTS_LOST, WATCH_ERR_NOT_READY, WATCH_ERR_SERVER_ID_MISMATCH, WATCH_ERR_SERVER_RELOAD,
    WATCH_ERR_TOO_OLD_VERSION, WATCH_ERR_VERSION_UNEXPECTED,
};
pub use self::observe::LogConfig;
pub use self::resources::*;
pub use self::work_dir::{init_work_dir, work_dir, WorkDir};

// Backward compatibility re-exports (old paths)
pub mod resource_kind {
    pub use super::resource::kind::*;
}
pub mod resource_defs {
    pub use super::resource::defs::*;
}
// resource_macros is #[macro_use], no re-export needed
pub mod resource_registry {
    pub use super::resource::registry::*;
}
pub mod resource_meta_traits {
    pub use super::resource::meta::*;
}

pub mod prelude_resources {
    pub use super::resource::kind::ResourceKind;
    pub use super::resource::meta::ResourceMeta;
    pub use super::resources::*;
}
