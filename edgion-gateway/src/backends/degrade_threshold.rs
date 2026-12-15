//! Load-balancing degrade threshold overrides and survivor floor math.
//!
//! Degrade mode engages when the fraction of backends passing the combined
//! health predicate drops below the effective threshold percent. The gateway
//! then ignores health filtering and load-balances across all backends.
//! Threshold resolves as: the `EdgionBackendTrafficPolicy` policy-store override
//! for the service (`loadBalancer.degradeThreshold`, written by
//! `backends/policy/backend_traffic/store.rs`) → the
//! `EdgionGatewayConfig.loadBalancing.degradeThreshold` listener default → 0.
//! A threshold of 0 disables degrade mode (opt-in). Envoy documents the same
//! fail-open behavior as "panic threshold".

use dashmap::DashMap;
use std::sync::{Arc, LazyLock};

static DEGRADE_THRESHOLD_STORE: LazyLock<Arc<DegradeThresholdStore>> =
    LazyLock::new(|| Arc::new(DegradeThresholdStore::new()));

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/27_static_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/30_struct_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/33_impl_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/44_struct_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/51_struct_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/57_impl_item.rs");

#[cfg(test)]
include!("../../tests/support/backends/degrade_threshold_test/71_impl_item.rs");

pub fn get_degrade_threshold_store() -> Arc<DegradeThresholdStore> {
    DEGRADE_THRESHOLD_STORE.clone()
}

/// Per-service degrade-threshold overrides, written by the
/// `EdgionBackendTrafficPolicy` policy store (`loadBalancer.degradeThreshold`).
pub struct DegradeThresholdStore {
    services: DashMap<String, u8>,
}

impl DegradeThresholdStore {
    pub fn new() -> Self {
        Self {
            services: DashMap::new(),
        }
    }

    /// Set or clear the override for a service. `None` removes any override so
    /// the service falls back to the listener default.
    pub fn set_service_threshold(&self, service_key: &str, threshold: Option<u8>) {
        match threshold {
            Some(v) => {
                self.services.insert(service_key.to_string(), v);
            }
            None => {
                self.services.remove(service_key);
            }
        }
        crate::backends::discovery::get_service_discovery_coordinator().refresh_degrade_threshold(service_key);
    }

    fn get_override(&self, service_key: &str) -> Option<u8> {
        self.services.get(service_key).map(|v| *v)
    }
}

impl Default for DegradeThresholdStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Service policy is independent of the EGC captured by each caller.
pub(crate) fn service_degrade_override(service_key: &str) -> Option<u8> {
    DEGRADE_THRESHOLD_STORE.get_override(service_key)
}

/// Survivor floor: the minimum number of healthy backends required to *avoid*
/// degrade mode. `ceil(threshold * total / 100)`. Degrade engages when
/// survivors < floor. `threshold` is assumed already validated to 0..=100;
/// `total` >= 1.
pub fn degrade_floor(threshold: u8, total: usize) -> usize {
    (threshold as usize * total).div_ceil(100)
}

#[cfg(test)]
#[path = "../../tests/unit/backends/degrade_threshold_test.rs"]
mod tests;
