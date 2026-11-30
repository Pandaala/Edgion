//! Centralized constants module
//!
//! This module provides a single source of truth for all string constants
//! used throughout the codebase, including:
//! - Kubernetes labels and annotations
//! - Secret data keys
//! - Application identity and component names
//!
//! # Usage
//!
//! ```rust,ignore
//! use crate::constants::labels::k8s::SERVICE_NAME;
//! use crate::constants::secret_keys::tls::{CERT, KEY};
//! use crate::constants::app::{CONTROLLER_NAME, GATEWAY_NAME};
//! ```

pub mod annotations;
pub mod app;
pub mod labels;
pub mod secret_keys;

// Re-export commonly used constants at module level
pub use app::*;

/// Set to "true" on a Controller source GET only for confirmed named-object absence.
pub const SOURCE_NOT_FOUND_HEADER: &str = "x-edgion-source-not-found";

/// Set to "true" when a named ConfigServer cache lookup confirms absence.
pub const CACHE_NOT_FOUND_HEADER: &str = "x-edgion-cache-not-found";
