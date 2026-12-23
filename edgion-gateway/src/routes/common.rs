use crate::backends::{L4BackendRejection, SelectedL4Backend};
use crate::runtime::matching::route::ResolvedParentRef;
use crate::runtime::store::listener_gateway_info::{format_gateway_key, GatewayInfoIndex};
use crate::runtime::GatewayInfo;
use edgion_resources::constants::annotations::edgion::{
    TCP_KEEPALIVE_INTERVAL, TCP_KEEPALIVE_PROBES, TCP_KEEPALIVE_TIME,
};
use edgion_resources::resources::common::{ParentReference, TcpKeepaliveConfig};
use edgion_resources::resources::gateway::RouteListenerGrant;
use edgion_resources::resources::http_route::RouteParentStatus;
use edgion_resources::resources::refs::plugin_attachment_fields::StreamPluginAttachment;
#[cfg(test)]
use kube::api::ObjectMeta;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// TCP and UDP have no request match criteria. Choose the oldest eligible
/// route at publication time, using namespace/name for equal creation times.
/// As in the other route families, a missing timestamp sorts first.
pub(super) fn compare_l4_routes<T: kube::Resource + edgion_resources::ResourceMeta>(
    a: &T,
    b: &T,
) -> std::cmp::Ordering {
    a.meta()
        .creation_timestamp
        .cmp(&b.meta().creation_timestamp)
        .then_with(|| a.key_name().cmp(&b.key_name()))
}

/// Canonical access-log string for an upstream address rejected by the
/// SSRF guard (`validate_endpoint_backend_addr`). Centralized so the
/// per-protocol fail-close paths (TCP, TLS terminate, TLS passthrough, UDP,
/// HTTP) emit the same literal and operator log-scraping rules match across
/// all protocols. Update here only; do not re-declare in protocol modules.
pub(crate) const UNSAFE_UPSTREAM_ADDRESS_LOG: &str = "unsafe upstream address";

/// TCP `status` / UDP failure-status token when a selected L4 backendRef
/// carries Controller-stamped `ref_denied`. Fixed and non-identifying: do
/// not interpolate grant, namespace, or target identity into this token.
pub(crate) const L4_BACKEND_REF_DENIED_STATUS: &str = "RefDenied";

/// TLS `err_log` / TCP `deny_reason` literal for the same authorization
/// miss. Same sensitivity rule as `L4_BACKEND_REF_DENIED_STATUS`.
pub(crate) const L4_BACKEND_REF_DENIED_LOG: &str = "backend ref denied";

/// TLS `err_log` / TCP `deny_reason` literal when an `ExternalName` backend's
/// DNS step failed (system-mode lookup error or invalid mode annotation).
pub(crate) const L4_DNS_RESOLUTION_FAILED_LOG: &str = "dns resolution failed";

/// TCP `status` / UDP failure-status / TLS `status` token when a selected
/// L4 backendRef is not a valid standard Service reference. Fixed and non-identifying.
pub(crate) const L4_BACKEND_UNSUPPORTED_KIND_STATUS: &str = "UnsupportedBackend";

/// TLS `err_log` / TCP `deny_reason` literal for an unsupported L4
/// backend kind. Do not interpolate group, kind, or name.
pub(crate) const L4_BACKEND_UNSUPPORTED_KIND_LOG: &str = "unsupported backend kind";

/// Outcome of the shared L4 post-select gate.
///
/// `Denied` and `UnsupportedKind` are terminal: the connection or new
/// session must end without Service lookup, EndpointSlice resolution, or
/// dialing, and TLS must not retry onto another backendRef.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum L4SelectedBackend {
    Denied,
    UnsupportedKind,
    Proceed,
}

/// Final pre-dial authorization and kind gate for a selected L4 backendRef.
///
/// Controller-stamped denial wins over target validity. Preload filtering of
/// denied or unsupported refs is a startup optimization only and is not
/// this boundary. Denied and unsupported slots keep their declared WRR
/// weight and fail after selection.
#[inline]
pub(crate) fn classify_l4_selected_backend(selected: SelectedL4Backend<'_>) -> L4SelectedBackend {
    match selected.service() {
        Err(L4BackendRejection::Denied) => L4SelectedBackend::Denied,
        Err(L4BackendRejection::Invalid) => L4SelectedBackend::UnsupportedKind,
        Ok(_) => L4SelectedBackend::Proceed,
    }
}

/// Shared post-select action for every L4 dial path, including TLS retry
/// loops. There is no retry variant: authorization and descriptor misses must
/// `return`, never `continue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum L4PostSelect {
    FailClosed { status: &'static str, log: &'static str },
    Proceed,
}

/// Map a selected L4 backendRef to the shared dial-path action.
#[inline]
pub(crate) fn l4_post_select(selected: SelectedL4Backend<'_>) -> L4PostSelect {
    match classify_l4_selected_backend(selected) {
        L4SelectedBackend::Denied => L4PostSelect::FailClosed {
            status: L4_BACKEND_REF_DENIED_STATUS,
            log: L4_BACKEND_REF_DENIED_LOG,
        },
        L4SelectedBackend::UnsupportedKind => L4PostSelect::FailClosed {
            status: L4_BACKEND_UNSUPPORTED_KIND_STATUS,
            log: L4_BACKEND_UNSUPPORTED_KIND_LOG,
        },
        L4SelectedBackend::Proceed => L4PostSelect::Proceed,
    }
}

/// Convert the shared, runtime-agnostic keepalive configuration at the
/// data-plane boundary. `user_timeout = 0` keeps the Linux system default.
pub(crate) fn to_pingora_tcp_keepalive(config: &TcpKeepaliveConfig) -> pingora_core::protocols::l4::ext::TcpKeepalive {
    pingora_core::protocols::l4::ext::TcpKeepalive {
        idle: config.idle,
        interval: config.interval,
        count: config.count,
        #[cfg(target_os = "linux")]
        user_timeout: std::time::Duration::ZERO,
    }
}

/// Check the stamped controller's acceptance for one canonical parent identity.
///
/// The current projection must contain exactly one accepted owned entry.
fn is_parent_ref_accepted(
    pr: &ParentReference,
    status_parents: &[RouteParentStatus],
    route_ns: Option<&str>,
    expected_controller: &str,
) -> bool {
    let identity = pr.canonical_identity(route_ns);
    let mut owned = status_parents.iter().filter(|status| {
        let status_identity = status.canonical_identity(route_ns);
        status_identity.parent == identity && status_identity.controller_name == expected_controller
    });
    let Some(status) = owned.next() else {
        return false;
    };
    // A processed Controller generation deduplicates owned entries. Reject
    // ambiguous snapshots independently of list order if that contract is broken.
    owned.next().is_none()
        && status
            .conditions
            .iter()
            .any(|c| c.type_ == "Accepted" && c.status == "True")
}

#[inline]
fn is_gateway_parent_ref(pr: &ParentReference) -> bool {
    pr.canonical_identity(None).is_gateway()
}

/// Filter Gateway parentRefs using the processed generation's status owner.
///
/// An existing owned status must be uniquely identified and Accepted=True.
///
/// Returns None if no parentRefs survive (route should be skipped entirely).
/// A nonempty Controller-owned transport stamp and current status are required.
/// Missing owned status cannot authorize an attachment; foreign status is ignored.
pub(crate) fn filter_accepted_parent_refs(
    parent_refs: Option<&[ParentReference]>,
    status_parents: Option<&[RouteParentStatus]>,
    route_ns: Option<&str>,
    expected_controller: Option<&str>,
) -> Option<Vec<ParentReference>> {
    let expected_controller = expected_controller.filter(|owner| !owner.is_empty())?;
    let parent_refs = parent_refs?;
    let status_parents = status_parents?;
    if parent_refs.is_empty() {
        return None;
    }

    let accepted: Vec<ParentReference> = parent_refs
        .iter()
        .filter(|pr| {
            is_gateway_parent_ref(pr) && is_parent_ref_accepted(pr, status_parents, route_ns, expected_controller)
        })
        .cloned()
        .collect();

    if accepted.is_empty() {
        None
    } else {
        Some(accepted)
    }
}

/// `(namespace, name)` of route-kind (delegation) parentRefs whose owned
/// Controller status is uniquely `Accepted=True` — the same acceptance rule
/// ordinary Gateway attachments use, applied to a delegation child's edges.
pub(crate) fn accepted_route_kind_parents(
    parent_refs: Option<&[ParentReference]>,
    status_parents: Option<&[RouteParentStatus]>,
    route_ns: &str,
    expected_controller: Option<&str>,
) -> Vec<(String, String)> {
    let (Some(parent_refs), Some(status_parents), Some(expected_controller)) = (
        parent_refs,
        status_parents,
        expected_controller.filter(|owner| !owner.is_empty()),
    ) else {
        return Vec::new();
    };
    parent_refs
        .iter()
        .filter(|pr| {
            !is_gateway_parent_ref(pr)
                && is_parent_ref_accepted(pr, status_parents, Some(route_ns), expected_controller)
        })
        .map(|pr| {
            (
                pr.namespace.clone().unwrap_or_else(|| route_ns.to_string()),
                pr.name.clone(),
            )
        })
        .collect()
}

/// Extract `(gateway_ns, gateway_name)` pairs from accepted parent_refs.
/// Filters by both `kind == "Gateway"` and `group == "gateway.networking.k8s.io"`
/// using Gateway API defaults: an absent group defaults to
/// `gateway.networking.k8s.io` and an absent kind defaults to `Gateway`. Falls
/// back to `route_ns` when a parent ref omits its namespace.
pub(crate) fn gateways_from_parent_refs(parent_refs: &[ParentReference], route_ns: &str) -> Vec<(String, String)> {
    parent_refs
        .iter()
        .filter(|pr| is_gateway_parent_ref(pr))
        .map(|pr| {
            let ns = pr.namespace.clone().unwrap_or_else(|| route_ns.to_string());
            (ns, pr.name.clone())
        })
        .collect()
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledListenerGrant {
    pub gateway_key: String,
    pub grant_index: usize,
}

/// Validate logical grants against the accepted authored Gateway parents at publication.
pub(crate) fn compile_listener_grants(
    accepted_refs: &[ParentReference],
    route_namespace: &str,
    projected: &[RouteListenerGrant],
) -> Vec<CompiledListenerGrant> {
    projected
        .iter()
        .enumerate()
        .filter(|(_, grant)| {
            let port = grant
                .attachment
                .listener_key
                .as_ref()
                .rsplit_once('/')
                .and_then(|(addr, _)| addr.parse::<std::net::SocketAddr>().ok())
                .map(|addr| i32::from(addr.port()));
            accepted_refs.iter().any(|parent| {
                parent.name == grant.attachment.gateway_name
                    && parent.namespace.as_deref().unwrap_or(route_namespace) == grant.attachment.gateway_namespace
                    && parent.port.is_none_or(|required| Some(required) == port)
                    && parent
                        .section_name
                        .as_ref()
                        .is_none_or(|section| section == &grant.attachment.listener_name)
            })
        })
        .filter(|(_, grant)| grant.policy_digest.is_some())
        .map(|(grant_index, grant)| CompiledListenerGrant {
            gateway_key: format_gateway_key(&grant.attachment.gateway_namespace, &grant.attachment.gateway_name),
            grant_index,
        })
        .collect()
}

/// Match the route's accepted grants against this request's captured physical listener.
pub(crate) fn match_listener_grants<'a>(
    compiled_grants: &[CompiledListenerGrant],
    projected: &[RouteListenerGrant],
    index: &'a GatewayInfoIndex,
    hostname: &str,
) -> Option<&'a Arc<GatewayInfo>> {
    let key = index.listener_key.as_ref()?;
    compiled_grants.iter().find_map(|compiled| {
        let grant = projected.get(compiled.grant_index)?;
        if &grant.attachment.listener_key != key {
            return None;
        }
        let entry = index.granted_listener(
            &compiled.gateway_key,
            &grant.attachment.listener_name,
            grant.policy_digest.as_ref()?,
        )?;
        if !index.listener_owns_hostname(entry, hostname) {
            return None;
        }
        Some(&entry.info)
    })
}

/// One accepted parent narrowed to the exact Controller attachment.
pub(crate) struct AcceptedL4Attachment {
    pub(crate) listener_key: edgion_resources::ListenerKey,
    pub(crate) parent: ResolvedParentRef,
}

pub(crate) fn accepted_l4_attachments(
    accepted: &[ParentReference],
    namespace: &str,
    protocol: &str,
    attachments: &[edgion_resources::resources::common::RouteListenerAttachment],
) -> Vec<AcceptedL4Attachment> {
    // The physical key union cannot authorize another listener of a broad parent.
    // Preserve authored parent order when multiple references cover one attachment.
    let mut accepted_attachments = Vec::new();
    let mut seen = vec![false; attachments.len()];
    for parent in accepted {
        for (i, attachment) in attachments.iter().enumerate() {
            if seen[i]
                || attachment.listener_key.protocol() != protocol
                || parent.namespace.as_deref().unwrap_or(namespace) != attachment.gateway_namespace
                || parent.name != attachment.gateway_name
                || parent
                    .section_name
                    .as_ref()
                    .is_some_and(|name| name != &attachment.listener_name)
            {
                continue;
            }
            let Some(port) = attachment
                .listener_key
                .as_ref()
                .split_once('/')
                .and_then(|(addr, _)| addr.parse::<std::net::SocketAddr>().ok())
                .map(|addr| i32::from(addr.port()))
            else {
                continue;
            };
            if parent.port.is_some_and(|required| required != port) {
                continue;
            }
            seen[i] = true;
            accepted_attachments.push(AcceptedL4Attachment {
                listener_key: attachment.listener_key.clone(),
                parent: ResolvedParentRef {
                    gateway_key: format_gateway_key(&attachment.gateway_namespace, &attachment.gateway_name),
                    parent_ns: attachment.gateway_namespace.clone(),
                    section_name: Some(attachment.listener_name.clone()),
                    port: Some(port),
                },
            });
        }
    }

    accepted_attachments
}

/// Resolve accepted parentRefs into the form the request path consumes.
///
/// Runs on the config-publish path so `check_gateway_listener_match` never has
/// to build its `GatewayInfoIndex` lookup key per request per route candidate.
///
/// Production route-table and policy-publication callers pass parentRefs already
/// accepted as Gateway references. This function remains a generic mapper and
/// deliberately does not inspect `kind` or `group` itself.
///
/// Order is preserved: `check_gateway_listener_match` returns the first match,
/// so reordering would change which Gateway a route attaches to.
pub(crate) fn resolve_parent_refs(parent_refs: &[ParentReference], route_ns: &str) -> Vec<ResolvedParentRef> {
    parent_refs
        .iter()
        .map(|pr| {
            let parent_ns = pr.namespace.as_deref().unwrap_or(route_ns);
            ResolvedParentRef {
                gateway_key: format_gateway_key(parent_ns, &pr.name),
                parent_ns: parent_ns.to_string(),
                section_name: pr.section_name.clone(),
                port: pr.port,
            }
        })
        .collect()
}

/// Cold stream projection shared by publication inputs and route units.
/// An invalid configured field retains the existing empty-key fail-close signal;
/// publication must exclude that sentinel before source lookup or executable demand.
pub(crate) fn resolve_stream_plugin_store_key(field: StreamPluginAttachment<'_>) -> Option<String> {
    field.key().unwrap_or_else(|_| Some(String::new()))
}

/// Inclusive bounds for the keepalive annotation values. Out-of-range inputs
/// are clamped (not rejected) with a WARN, mirroring `cap_tls_connect_retries`.
///
/// Note: the `_MIN` lower bounds (all 1) are unreachable in practice — the
/// `> 0` filter on the parsed `i64` already guarantees every value reaching
/// `clamp_warn_*` is >= 1. The constants are kept for documentation and
/// symmetry only.
const KEEPALIVE_TIME_MIN_SECS: u64 = 1;
const KEEPALIVE_TIME_MAX_SECS: u64 = 7200;
const KEEPALIVE_INTERVAL_MIN_SECS: u64 = 1;
const KEEPALIVE_INTERVAL_MAX_SECS: u64 = 75;
const KEEPALIVE_PROBES_MIN: usize = 1;
const KEEPALIVE_PROBES_MAX: usize = 20;

/// OS-default fallbacks (Linux `TCP_KEEPINTVL` / `TCP_KEEPCNT`) used when only
/// the enabling `time` annotation is present. Pingora pushes all of
/// idle/interval/count to setsockopt unconditionally once keepalive is enabled,
/// so we must supply concrete values here rather than relying on the kernel.
// Intentionally equals KEEPALIVE_INTERVAL_MAX_SECS (75s) — the OS default
// matches the ceiling, so this is not a copy-paste mistake.
const KEEPALIVE_INTERVAL_DEFAULT_SECS: u64 = 75;
const KEEPALIVE_PROBES_DEFAULT: usize = 9;

fn clamp_warn_secs(v: u64, min: u64, max: u64, route_key: &str, field: &str) -> u64 {
    let clamped = v.clamp(min, max);
    if clamped != v {
        tracing::warn!(route = %route_key, field, requested = v, clamped, "tcp keepalive value clamped");
    }
    clamped
}

fn clamp_warn_count(v: usize, min: usize, max: usize, route_key: &str, field: &str) -> usize {
    let clamped = v.clamp(min, max);
    if clamped != v {
        tracing::warn!(route = %route_key, field, requested = v, clamped, "tcp keepalive value clamped");
    }
    clamped
}

/// Resolve the `edgion.io/tcp-keepalive-*` annotations into a keepalive config.
///
/// Returns `None` (keepalive disabled — current default behavior) unless
/// `tcp-keepalive-time` is present and parses to a positive integer. When
/// enabled, `interval` and `probes` fall back to the OS defaults (75s / 9) if
/// absent/invalid, and every field is clamped to a sane range with a WARN.
///
/// Single source of truth shared by the TCP and TLS conf-handlers.
pub fn resolve_tcp_keepalive(
    annotations: Option<&BTreeMap<String, String>>,
    route_key: &str,
) -> Option<TcpKeepaliveConfig> {
    let annotations = annotations?;

    // Enablement trigger: time present and > 0.
    let raw_time = annotations.get(TCP_KEEPALIVE_TIME)?.trim().parse::<i64>().ok()?;
    if raw_time <= 0 {
        return None;
    }
    let time = clamp_warn_secs(
        raw_time as u64,
        KEEPALIVE_TIME_MIN_SECS,
        KEEPALIVE_TIME_MAX_SECS,
        route_key,
        "time",
    );

    let interval = annotations
        .get(TCP_KEEPALIVE_INTERVAL)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .map(|v| {
            clamp_warn_secs(
                v as u64,
                KEEPALIVE_INTERVAL_MIN_SECS,
                KEEPALIVE_INTERVAL_MAX_SECS,
                route_key,
                "interval",
            )
        })
        .unwrap_or(KEEPALIVE_INTERVAL_DEFAULT_SECS);

    let count = annotations
        .get(TCP_KEEPALIVE_PROBES)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .map(|v| {
            clamp_warn_count(
                v as usize,
                KEEPALIVE_PROBES_MIN,
                KEEPALIVE_PROBES_MAX,
                route_key,
                "probes",
            )
        })
        .unwrap_or(KEEPALIVE_PROBES_DEFAULT);

    Some(TcpKeepaliveConfig {
        idle: Duration::from_secs(time),
        interval: Duration::from_secs(interval),
        count,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/routes/common_test.rs"]
mod tests;
