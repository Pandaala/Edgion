//! Preflight operations shared by native Gateway API and EdgionPlugins CORS.

use std::borrow::Cow;

use bytes::Bytes;
use pingora_http::ResponseHeader;

use crate::plugins::runtime::{PluginSession, PluginSessionHeaderExt, PluginSessionResult};

mod plugin;

pub use plugin::Cors;

/// Both callers already borrowed a textual Origin from the current request.
pub(crate) fn is_preflight_with_origin(session: &dyn PluginSession) -> bool {
    session.get_method() == "OPTIONS" && session.header_str("access-control-request-method").is_some()
}

/// Only finish the stream after the session has accepted the response header.
pub(crate) async fn write_preflight(
    session: &mut dyn PluginSession,
    resp: Box<ResponseHeader>,
) -> PluginSessionResult<()> {
    session.write_response_header(resp, true).await?;
    session.write_response_body(Some(Bytes::new()), true).await
}

/// The caller terminates even if the downstream write fails.
pub(crate) async fn deny_preflight(session: &mut dyn PluginSession) {
    if let Ok(resp) = ResponseHeader::build(204, None) {
        let _ = write_preflight(session, Box::new(resp)).await;
    }
}

/// Move reflected values into Pingora and leave insertion errors to each policy.
pub(crate) fn insert_preflight_header(
    response: &mut ResponseHeader,
    name: &'static str,
    value: Cow<'_, str>,
) -> pingora_core::Result<()> {
    match value {
        Cow::Borrowed(value) => response.insert_header(name, value),
        Cow::Owned(value) => response.insert_header(name, value),
    }
}
