//! Common types shared across the codebase
//!
//! This module contains unified type definitions that are used by multiple
//! plugins and components.
//!
//! ## Key Accessor Types
//!
//! - `KeyGet`: Read values from request context (headers, cookies, query, etc.)
//! - `KeySet`: Write values to request/response context
//!
//! These types are used with `PluginSession::key_get()` and `PluginSession::key_set()`.

mod host_authority;
mod key_accessor;

pub use crate::resources::edgion_plugins::plugin_configs::WebhookExtract;
pub use host_authority::{is_valid_host_authority, strict_header_authority};
pub use key_accessor::{KeyGet, KeySet};
