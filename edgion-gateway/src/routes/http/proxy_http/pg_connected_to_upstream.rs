use super::EdgionHttpProxy;
use crate::observe::AccessLogEntry;
use crate::tls::validation::backend_san::BackendSanValidationResult;
use crate::EdgionHttpContext;
use pingora_core::prelude::HttpPeer;
use pingora_core::protocols::Digest;
use pingora_proxy::Session;
use std::time::Instant;

#[inline]
fn require_backend_san(
    result: Option<&BackendSanValidationResult>,
    ctx: &mut EdgionHttpContext,
) -> pingora_core::Result<()> {
    if result.is_some_and(|san| san.passed) {
        return Ok(());
    }
    ctx.record_error(edgion_resources::EdgionErrorCode::BackendTlsSanValidationFailed);
    Err(pingora_core::Error::explain(
        pingora_core::ErrorType::InvalidCert,
        result.map_or("missing backend SAN validation result", |san| san.reason),
    ))
}

#[inline]
pub async fn connected_to_upstream(
    edgion_http: &EdgionHttpProxy,
    _session: &mut Session,
    _reused: bool,
    peer: &HttpPeer,
    #[cfg(unix)] _fd: std::os::unix::io::RawFd,
    #[cfg(windows)] _sock: std::os::windows::io::RawSocket,
    digest: Option<&Digest>,
    ctx: &mut EdgionHttpContext,
) -> pingora_core::Result<()> {
    // The peer group key isolates policy generations. Require a positive result
    // even on reused connections before sending any request to the backend.
    if peer.options.upstream_tls_handshake_complete_hook.is_some() {
        let result = digest
            .and_then(|digest| digest.ssl_digest.as_ref())
            .and_then(|ssl| ssl.extension.get::<BackendSanValidationResult>());
        require_backend_san(result, ctx)?;
    }

    // Record connection time and commit LB per-attempt state.
    // Both read and write are on the same upstream entry — no borrow escape needed.
    if let Some(upstream) = ctx.get_current_upstream_mut() {
        let ct = Instant::now()
            .saturating_duration_since(upstream.start_time)
            .as_millis() as u64;
        upstream.ct = Some(ct);
        crate::lb::commit_attempt(upstream);
    }

    // For gRPC-Web or WebSocket, log connection establishment immediately
    if let Some(protocol) = ctx.request_info.discover_protocol {
        if (protocol == "grpc-web" || protocol == "websocket") && edgion_http.access_logger.sender_count() != 0 {
            let mut entry = AccessLogEntry::from_context(ctx);
            entry.set_conn_est();

            edgion_http.access_logger.send(entry.to_json()).await;
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/unit/routes/http/proxy_http/pg_connected_to_upstream_test.rs"]
mod tests;
