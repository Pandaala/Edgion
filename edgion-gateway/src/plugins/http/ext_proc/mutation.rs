//! Translation between the gateway session and the ext_proc wire types.
//!
//! Two directions:
//! - **collect**: snapshot request/response headers into a proto `HeaderMap`
//!   (including the read-only pseudo-headers Envoy processors expect).
//! - **apply**: fold a processor-returned `HeaderMutation` back onto the
//!   session, honoring `append_action` and refusing to touch protected headers —
//!   HTTP/2 pseudo-headers (task pitfall #7: no rewriting `:method` etc.) and
//!   proxy-managed hop-by-hop/framing headers (smuggling guard).

use edgion_common::ext_proc::proto::{HeaderAppendAction, HeaderMap, HeaderMutation, HeaderValue, HeaderValueOption};

use crate::plugins::runtime::{PluginLog, PluginSession};
use crate::PendingHeaderOp;
use edgion_resources::plugin_configs::ExtProcMutationRules;

/// Fixed protections take precedence over operator rules. Ordinary protected
/// names are diagnosed by the writers, trailers reject them before policy.
#[derive(Clone, Copy)]
pub(super) enum Phase {
    Request,
    Response,
    Trailer,
}

impl Phase {
    pub(super) fn protected(self, name: &str) -> bool {
        match self {
            Self::Request => is_pseudo_header(name) || is_request_proxy_managed_header(name),
            Self::Response => is_protected_header(name),
            Self::Trailer => is_protected_header(name) || name.eq_ignore_ascii_case("host"),
        }
    }

    pub(super) fn retain_operation(self, rules: &ExtProcMutationRules, name: &str) -> Result<bool, &'static str> {
        if self.protected(name) {
            return match self {
                Self::Trailer => Err("protected trailer"),
                _ => Ok(true), // Leave the fixed rejection to the ordinary writer.
            };
        }
        if rules.allows(name) {
            Ok(true)
        } else if rules.is_error() {
            Err("header mutation denied")
        } else {
            Ok(false)
        }
    }
}

/// Filter the owned wire lists in place before mode changes, body replacement
/// or header writes. On error the caller discards the entire phase verdict.
pub(super) fn prepare(
    headers: &mut HeaderMutation,
    phase: Phase,
    rules: &ExtProcMutationRules,
) -> Result<(), &'static str> {
    validate_mutation_size(headers)?;
    for option in &headers.set_headers {
        HeaderAppendAction::try_from(option.append_action).map_err(|_| "invalid header append action")?;
    }
    if rules.is_unrestricted() {
        return Ok(());
    }
    if rules.is_error() {
        for name in headers
            .set_headers
            .iter()
            .filter_map(|option| option.header.as_ref().map(|h| &h.key))
            .chain(&headers.remove_headers)
        {
            phase.retain_operation(rules, name)?;
        }
    } else {
        // Keep protected names for the writers' fixed rejection diagnostics.
        let retain = |name: &str| phase.protected(name) || rules.allows(name);
        headers
            .set_headers
            .retain(|option| option.header.as_ref().is_some_and(|header| retain(&header.key)));
        headers.remove_headers.retain(|name| retain(name));
    }
    Ok(())
}

/// Whether `name` is an HTTP/2 pseudo-header (leading `:`). These are sent to
/// the processor read-only and are never mutated based on its response.
pub fn is_pseudo_header(name: &str) -> bool {
    name.starts_with(':')
}

/// Hop-by-hop and message-framing headers owned by the proxy. An external
/// processor must never set/append/remove these: doing so enables request/
/// response smuggling (`Content-Length` / `Transfer-Encoding` desync) and
/// connection-pool corruption (`Connection` / `Keep-Alive` / `Upgrade`).
/// Mirrors Envoy ext_proc's default `disallow_system_headers` posture.
fn is_request_proxy_managed_header(name: &str) -> bool {
    const MANAGED: [&str; 9] = [
        "host",
        "connection",
        "keep-alive",
        "proxy-connection",
        "transfer-encoding",
        "content-length",
        "te",
        "upgrade",
        "trailer",
    ];
    MANAGED.iter().any(|m| name.eq_ignore_ascii_case(m))
}

pub(super) fn is_protected_header(name: &str) -> bool {
    edgion_resources::response_header_policy::is_protected_response_header(name)
}

/// Maximum `set_headers` entries one processor `HeaderMutation` may carry. It
/// bounds processor-controlled distinct names before they reach Pingora's
/// `insert_header`, which panics once a `HeaderMap` can no longer grow. Like
/// Envoy ext_proc's operation-count pre-check, but `remove_headers` is not
/// capped: removals cannot grow the map, and a client that sends many headers
/// must not be able to push a stripping processor's removal list over a cap.
/// 256 matches Pingora's HTTP/1 `MAX_HEADERS` and the ExtProc
/// `TRAILER_FIELD_CAP`.
pub(super) const HEADER_MUTATION_SET_CAP: usize = 256;

/// Reject a mutation whose `set_headers` list exceeds
/// [`HEADER_MUTATION_SET_CAP`]. Callers run it before applying any part of the
/// verdict, so a violation follows the bad-verdict failure policy.
pub(super) fn validate_mutation_size(mutation: &HeaderMutation) -> Result<(), &'static str> {
    if mutation.set_headers.len() > HEADER_MUTATION_SET_CAP {
        return Err("too many set headers");
    }
    Ok(())
}

/// Decode a processor-supplied header value, preferring the modern `raw_value`
/// (bytes) field and falling back to the legacy `value` (string) field.
///
/// Empty values require `keep_empty_value` and are skipped silently (`Ok(None)`).
/// Invalid HTTP value bytes are logged and skipped (`Err(())`) without exposing
/// or rewriting processor-supplied contents.
fn decoded_value(
    opt: &HeaderValueOption,
    hv: &HeaderValue,
    log: &mut PluginLog,
) -> Result<Option<http::HeaderValue>, ()> {
    let raw = if hv.raw_value.is_empty() {
        hv.value.as_bytes()
    } else {
        &hv.raw_value
    };
    if raw.is_empty() && !opt.keep_empty_value {
        return Ok(None);
    }
    match http::HeaderValue::from_bytes(raw) {
        Ok(value) => Ok(Some(value)),
        Err(_) => {
            log.push_err("invalid header value");
            Err(())
        }
    }
}

/// Build a proto `HeaderMap` from the request headers plus read-only pseudo
/// headers (`:method`, `:path`, `:authority`).
/// `:path` includes the current normalized path and raw current query string.
pub fn collect_request_headers(session: &dyn PluginSession) -> HeaderMap {
    let method = session.get_method().to_string();
    let uri = session.get_uri();
    let request = session.request_header_map();
    let authority = request.get("host");
    let mut headers = Vec::with_capacity(request.len() + 2 + usize::from(authority.is_some()));
    push_pseudo(&mut headers, ":method", method);
    push_pseudo(&mut headers, ":path", uri);
    if let Some(authority) = authority {
        headers.push(raw_header(":authority".to_string(), authority.as_bytes().to_vec()));
    }
    for (name, value) in request {
        headers.push(raw_header(name.as_str().to_string(), value.as_bytes().to_vec()));
    }
    HeaderMap { headers }
}

/// Build a proto `HeaderMap` from the response headers plus the read-only
/// `:status` pseudo header. Iterates the live map so multi-valued headers
/// (e.g. `Set-Cookie`) are preserved rather than collapsed to the first value.
pub fn collect_response_headers(session: &dyn PluginSession) -> HeaderMap {
    let status = session.get_response_status();
    let response = session.response_header_map();
    let mut headers = Vec::with_capacity(response.len() + usize::from(status.is_some()));
    if let Some(status) = status {
        push_pseudo(&mut headers, ":status", status.to_string());
    }
    for (name, value) in response {
        headers.push(raw_header(name.as_str().to_string(), value.as_bytes().to_vec()));
    }
    HeaderMap { headers }
}

fn push_pseudo(headers: &mut Vec<HeaderValue>, key: &str, value: String) {
    headers.push(raw_header(key.to_string(), value.into_bytes()));
}

fn raw_header(key: String, raw_value: Vec<u8>) -> HeaderValue {
    HeaderValue {
        key,
        value: String::new(),
        raw_value,
    }
}

/// Apply a processor `HeaderMutation` to the upstream-bound **request** headers.
/// Returns the number of headers actually changed (for the access log; no-op
/// conditional actions are not counted).
pub fn apply_to_request(session: &mut dyn PluginSession, mutation: &HeaderMutation, log: &mut PluginLog) -> usize {
    let mut applied = 0;
    for opt in &mutation.set_headers {
        let Some(hv) = opt.header.as_ref() else { continue };
        if Phase::Request.reject_protected(&hv.key, log) {
            continue;
        }
        let Ok(Some(value)) = decoded_value(opt, hv, log) else {
            continue;
        };
        let Ok(action) = HeaderAppendAction::try_from(opt.append_action) else {
            continue;
        };
        // `Some(result)` means a mutation was attempted; `None` is a conditional no-op.
        let outcome = match action {
            HeaderAppendAction::AppendIfExistsOrAdd => Some(session.append_request_header_value(&hv.key, value)),
            HeaderAppendAction::OverwriteIfExistsOrAdd => Some(session.set_request_header_value(&hv.key, value)),
            HeaderAppendAction::AddIfAbsent => (!session.request_header_map().contains_key(&hv.key))
                .then(|| session.set_request_header_value(&hv.key, value)),
            HeaderAppendAction::OverwriteIfExists => (session.request_header_map().contains_key(&hv.key))
                .then(|| session.set_request_header_value(&hv.key, value)),
        };
        match outcome {
            Some(Ok(())) => applied += 1,
            Some(Err(_)) => {
                log.push_err("req header set fail");
            }
            None => {}
        }
    }
    for name in &mutation.remove_headers {
        if Phase::Request.reject_protected(name, log) {
            continue;
        }
        if session.remove_request_header(name).is_ok() {
            applied += 1;
        }
    }
    applied
}

/// Apply a processor `HeaderMutation` to the **response** headers.
/// Returns the number of headers actually changed (for the access log; no-op
/// conditional actions are not counted).
pub fn apply_to_response(session: &mut dyn PluginSession, mutation: &HeaderMutation, log: &mut PluginLog) -> usize {
    let mut applied = 0;
    for opt in &mutation.set_headers {
        let Some(hv) = opt.header.as_ref() else { continue };
        if Phase::Response.reject_protected(&hv.key, log) {
            continue;
        }
        let Ok(Some(value)) = decoded_value(opt, hv, log) else {
            continue;
        };
        let Ok(action) = HeaderAppendAction::try_from(opt.append_action) else {
            continue;
        };
        let outcome = match action {
            HeaderAppendAction::AppendIfExistsOrAdd => Some(session.append_response_header_value(&hv.key, value)),
            HeaderAppendAction::OverwriteIfExistsOrAdd => Some(session.set_response_header_value(&hv.key, value)),
            HeaderAppendAction::AddIfAbsent => {
                (!session.has_response_header(&hv.key)).then(|| session.set_response_header_value(&hv.key, value))
            }
            HeaderAppendAction::OverwriteIfExists => {
                (session.has_response_header(&hv.key)).then(|| session.set_response_header_value(&hv.key, value))
            }
        };
        match outcome {
            Some(Ok(())) => applied += 1,
            Some(Err(_)) => {
                log.push_err("resp header set fail");
            }
            None => {}
        }
    }
    for name in &mutation.remove_headers {
        if Phase::Response.reject_protected(name, log) {
            continue;
        }
        if session.remove_response_header(name).is_ok() {
            applied += 1;
        }
    }
    applied
}

/// Translate an ExtProc mutation into generic operations for a fresh local
/// reply. Conditions are deliberately evaluated when the fresh header exists,
/// rather than against an upstream response that the local reply replaces.
pub fn queue_for_local_reply(session: &mut dyn PluginSession, mutation: HeaderMutation, log: &mut PluginLog) -> usize {
    let (ops, _) = local_reply_ops(mutation, log);
    let mut queued = 0;
    for op in ops {
        if session.queue_local_reply_header_op(op).is_ok() {
            queued += 1;
        } else {
            log.push_err("resp header set fail");
        }
    }
    queued
}

/// Convert ExtProc wire mutations into runtime-owned local-reply operations.
/// This is also used by streamed body handlers, which cannot hold a session
/// borrow while awaiting the processor.
///
/// The returned flag is true when any rejection or invalid-value diagnostic was
/// pushed to `log` (even if a full buffer dropped it), so callers that publish
/// their log lazily know to do so.
pub fn local_reply_ops(mutation: HeaderMutation, log: &mut PluginLog) -> (Vec<PendingHeaderOp>, bool) {
    let mut ops = Vec::new();
    let mut diagnosed = false;
    for mut opt in mutation.set_headers {
        let Some(hv) = opt.header.take() else { continue };
        if Phase::Response.reject_protected(&hv.key, log) {
            diagnosed = true;
            continue;
        }
        let value = match decoded_value(&opt, &hv, log) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(()) => {
                diagnosed = true;
                continue;
            }
        };
        let Ok(action) = HeaderAppendAction::try_from(opt.append_action) else {
            continue;
        };
        let op = match action {
            HeaderAppendAction::AppendIfExistsOrAdd => PendingHeaderOp::Append { name: hv.key, value },
            HeaderAppendAction::OverwriteIfExistsOrAdd => PendingHeaderOp::Set { name: hv.key, value },
            HeaderAppendAction::AddIfAbsent => PendingHeaderOp::AddIfAbsent { name: hv.key, value },
            HeaderAppendAction::OverwriteIfExists => PendingHeaderOp::OverwriteIfExists { name: hv.key, value },
        };
        ops.push(op);
    }
    for name in mutation.remove_headers {
        if Phase::Response.reject_protected(&name, log) {
            diagnosed = true;
            continue;
        }
        ops.push(PendingHeaderOp::Remove { name });
    }
    (ops, diagnosed)
}

/// Log-and-skip helper: returns true if the processor must not mutate `name` —
/// either an HTTP/2 pseudo-header or a proxy-managed hop-by-hop/framing header.
impl Phase {
    fn reject_protected(self, name: &str, log: &mut PluginLog) -> bool {
        if !self.protected(name) {
            return false;
        }
        if is_pseudo_header(name) {
            log.push_err("pseudo header mutation rejected");
        } else {
            log.push_err("protected header mutation rejected");
        }
        true
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/ext_proc/mutation_test.rs"]
mod tests;
