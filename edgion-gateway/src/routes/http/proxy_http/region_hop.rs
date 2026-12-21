//! RegionRoute hop accounting. A request-carried count can only limit
//! forwarding. It never selects a region or grants local handling.

use super::pg_upstream_request_filter::local_pre_dispatch_failure;
use crate::{EdgionHttpContext, UpstreamJumpTarget};
use edgion_resources::EdgionErrorCode;
use http::{HeaderName, HeaderValue};
use pingora_http::RequestHeader;

const HEADER: HeaderName = HeaderName::from_static(edgion_resources::gwapi_types::REGION_HOP_HEADER);

/// Consume the reserved header before routing or request plugins can edit it.
/// Ambiguous or malformed input exhausts any enabled limit. Never let a
/// second value, a combined field or integer overflow reset the counter.
pub(super) fn take_incoming(request: &mut RequestHeader) -> u8 {
    let mut values = request.headers.get_all(&HEADER).iter();
    let Some(first) = values.next() else {
        return 0;
    };
    let raw = first.as_bytes();
    let count = if values.next().is_none()
        && (1..=3).contains(&raw.len())
        && raw[0] != b'0'
        && raw.iter().all(u8::is_ascii_digit)
    {
        first.to_str().ok().and_then(|text| text.parse::<u8>().ok())
    } else {
        None
    };
    request.remove_header(&HEADER);
    count.unwrap_or(u8::MAX)
}

/// Compute from the immutable entry count, so retries all carry the same hop.
pub(super) fn next_hop(ctx: &EdgionHttpContext) -> Result<Option<u8>, EdgionErrorCode> {
    let Some(UpstreamJumpTarget::External(target)) = ctx.jump_target() else {
        return Ok(None);
    };
    let Some(limit) = target.region_max_hops else {
        return Ok(None);
    };
    if ctx.is_grpc_route_matched || ctx.has_ai_attempt_plan() {
        return Ok(None);
    }
    let incoming = ctx.region_hops.unwrap_or(u8::MAX);
    if limit != 0 && incoming >= limit {
        return Err(EdgionErrorCode::RegionRouteHopLimitExceeded);
    }
    Ok(Some(incoming.saturating_add(1)))
}

/// Write only the attempt-local upstream copy after header edits. A local
/// backend must not inherit the count for an independent service call.
pub(super) fn publish(request: &mut RequestHeader, ctx: &EdgionHttpContext) -> pingora_core::Result<()> {
    request.remove_header(&HEADER);
    if let Some(count) = next_hop(ctx).map_err(|_| local_pre_dispatch_failure())? {
        request
            .insert_header(HEADER, HeaderValue::from(u16::from(count)))
            .map_err(|_| local_pre_dispatch_failure())?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/unit/routes/http/proxy_http/region_hop_test.rs"]
mod tests;
