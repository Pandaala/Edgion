//! Service-scoped LB runtime state — SP affinity + backend lifecycle ledger.
//!
//! Two responsibilities:
//!   1. Session-persistence affinity map (token → endpoint SocketAddr).
//!   2. Backend lifecycle ledger: draining registry.
//!
//! Metric atomics (the packed Peak-EWMA `score`, `conn_count`) live on `LbBackend` itself.
//! `DRAINING_BACKENDS` holds the live `Arc<LbBackend>` so `BackendCleaner`
//! can poll `backend.owned_conn()` without a side counter.

use crate::backends::discovery::{AvailableServiceProjection, ServiceSectionKey};
use dashmap::DashMap;
use pingora_core::protocols::l4::socket::SocketAddr;
use std::sync::{Arc, LazyLock};

use super::backend::LbBackend;

// ── SP affinity map ───────────────────────────────────────────────────────────

/// Max entries per service in the session affinity map.
const SP_AFFINITY_MAX_PER_SERVICE: usize = 1024;

fn build_sp_affinity_map<'a>(
    backends: impl ExactSizeIterator<Item = &'a LbBackend>,
    scope: Option<&str>,
) -> Arc<std::collections::HashMap<String, std::net::SocketAddr>> {
    let mut map = std::collections::HashMap::with_capacity(backends.len().min(SP_AFFINITY_MAX_PER_SERVICE));
    for b in backends.take(SP_AFFINITY_MAX_PER_SERVICE) {
        if let SocketAddr::Inet(addr) = b.addr {
            let addr_str = addr.to_string();
            // Threat model: this unkeyed hash of `IP:port` (no secret, no MAC)
            // is a stickiness hint, NOT a security boundary. A client that
            // knows a backend's `IP:port` can forge the matching token to pin
            // its own requests to that backend, but the map only ever holds the
            // service's real backends, so a forged token can only pick an
            // existing backend (never an arbitrary address) and only affects
            // the forging client's own traffic. See
            // `session_persistence::generate_session_token` (the single token
            // derivation — map keys and response-injected tokens must never
            // drift) for the full rationale. Use an HMAC over a secret if
            // affinity is ever promoted to a routing restriction.
            let token = crate::routes::http::session_persistence::generate_scoped_session_token(scope, &addr_str);
            map.insert(token, addr);
        }
    }
    Arc::new(map)
}

/// Each membership owns its affinity map. A late builder writes only to its
/// captured projection, even if the Service has already been replaced.
fn projection_affinity(
    available: &AvailableServiceProjection,
    section: &ServiceSectionKey,
) -> Arc<std::collections::HashMap<String, std::net::SocketAddr>> {
    let cell = &available.runtime_cell;
    if let Some(entries) = cell.sp.load().get(section) {
        return Arc::clone(entries);
    }

    let _guard = cell.sp_build_lock.lock();
    if let Some(entries) = cell.sp.load().get(section) {
        return Arc::clone(entries);
    }
    let Ok(resolved) = available.resolve_section(section) else {
        return Arc::new(std::collections::HashMap::new());
    };
    let entries = build_sp_affinity_map(resolved.all_slots().iter().map(|slot| slot.backend.as_ref()), None);
    let mut next = cell.sp.load().as_ref().clone();
    next.insert(section.clone(), Arc::clone(&entries));
    cell.sp.store(Arc::new(next));
    entries
}

pub(crate) fn sp_affinity_get_or_build_key(
    service_key: &str,
    section: &ServiceSectionKey,
) -> Arc<std::collections::HashMap<String, std::net::SocketAddr>> {
    let generation = crate::backends::discovery::get_service_discovery_coordinator().load_generation();
    generation
        .available(service_key)
        .map_or_else(Default::default, |available| projection_affinity(available, section))
}

pub(crate) fn sp_affinity_get_or_build_scoped(
    service_key: &str,
    section: &ServiceSectionKey,
    scope: Option<&str>,
    backends_fn: impl FnOnce() -> Arc<[Arc<LbBackend>]>,
) -> Arc<std::collections::HashMap<String, std::net::SocketAddr>> {
    // Typed scopes may include a direct backend UID. Keeping those generations in
    // this process-global Service cache would let an in-flight request recreate
    // a retired scope after hot-reload cleanup. Build the bounded view from the
    // request-captured endpoint Arc instead; only ordinary Service affinity is
    // cached globally.
    match scope {
        Some(scope) => {
            let backends = backends_fn();
            build_sp_affinity_map(backends.iter().map(Arc::as_ref), Some(scope))
        }
        None => sp_affinity_get_or_build_key(service_key, section),
    }
}

// ── Backend lifecycle ledger ──────────────────────────────────────────────────

/// Retired wrapper generations that own scored attempts or await a zero-count
/// cleaner sweep. Several generations may share the same still-ready socket.
static DRAINING_BACKENDS: LazyLock<DashMap<Arc<crate::lb::EndpointRuntimeIdentity>, Arc<LbBackend>>> =
    LazyLock::new(DashMap::new);

pub struct DrainingStats {
    pub backend_count: usize,
    pub service_keys: Vec<String>,
    pub service_keys_truncated: bool,
}

pub fn draining_stats(key_limit: usize) -> DrainingStats {
    let mut backend_count = 0;
    let mut service_keys = std::collections::BTreeSet::new();
    for entry in DRAINING_BACKENDS.iter() {
        backend_count += 1;
        service_keys.insert(Arc::clone(&entry.key().service_key));
    }
    let service_keys_truncated = service_keys.len() > key_limit;
    DrainingStats {
        backend_count,
        service_keys: service_keys
            .into_iter()
            .take(key_limit)
            .map(|key| key.to_string())
            .collect(),
        service_keys_truncated,
    }
}

pub(super) fn register_draining(backend: &Arc<LbBackend>) {
    if let Some(identity) = backend.runtime_identity() {
        DRAINING_BACKENDS.insert(Arc::clone(identity), Arc::clone(backend));
    }
}

/// Check the exact owner and its count while holding the same entry lock used
/// by late zero-to-one connects. If the cleaner wins, that connect reinserts.
pub(super) fn finish_draining_if_idle(identity: &crate::lb::EndpointRuntimeIdentity, backend: &Arc<LbBackend>) -> bool {
    DRAINING_BACKENDS
        .remove_if(identity, |_, current| {
            Arc::ptr_eq(current, backend) && current.owned_conn() == 0
        })
        .is_some()
}

pub(crate) fn all_draining_backends() -> Vec<(Arc<crate::lb::EndpointRuntimeIdentity>, Arc<LbBackend>)> {
    DRAINING_BACKENDS
        .iter()
        .map(|e| (e.key().clone(), e.value().clone()))
        .collect()
}

#[cfg(test)]
#[path = "../../../tests/unit/lb/runtime_state/mod_test.rs"]
mod tests;
