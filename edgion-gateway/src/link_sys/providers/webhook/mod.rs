//! Webhook service management for LinkSys Webhook resources.
//!
//! Provides health-aware webhook invocation for the WebhookKeyGet plugin.
//! Each WebhookLinkClient owns its prepared connection and probe lifecycle.
//! The unified LinkSys runtime table is the sole lookup authority.

pub(crate) mod apply;
pub mod client;
pub mod manager;
pub mod resolver;
pub mod runtime;

// Re-export key types for external consumers
pub(crate) use client::WebhookCandidate;
pub use client::WebhookLinkClient;
pub use manager::{get_webhook_call_handle, WebhookCallHandle};
pub use resolver::resolve_webhook_key;
