use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use edgion_resources::{Gateway, ResourceMeta};

#[derive(Clone)]
pub struct GatewayStore {
    gateways: Arc<HashMap<String, Arc<Gateway>>>,
}

impl Default for GatewayStore {
    fn default() -> Self {
        Self::new()
    }
}

impl GatewayStore {
    pub fn new() -> Self {
        GatewayStore {
            gateways: Arc::default(),
        }
    }

    /// Clear all gateways from the store
    pub fn clear(&mut self) {
        Arc::make_mut(&mut self.gateways).clear();
    }

    /// Add a new gateway to the store
    pub fn add_gateway(&mut self, gateway: Gateway) -> Result<()> {
        let key = gateway.key_name();
        if self.gateways.contains_key(&key) {
            return Err(anyhow!("Gateway with key '{}' already exists in store", key));
        }
        Arc::make_mut(&mut self.gateways).insert(key, Arc::new(gateway));
        Ok(())
    }

    pub(crate) fn from_snapshot(gateways: HashMap<String, Arc<Gateway>>) -> Self {
        Self {
            gateways: Arc::new(gateways),
        }
    }

    pub(crate) fn apply(
        &mut self,
        upserts: &HashMap<String, Arc<Gateway>>,
        removed: &std::collections::HashSet<String>,
    ) {
        let next = Arc::make_mut(&mut self.gateways);
        for key in removed {
            next.remove(key);
        }
        next.extend(upserts.iter().map(|(key, gateway)| (key.clone(), Arc::clone(gateway))));
    }

    pub(crate) fn entries(&self) -> &HashMap<String, Arc<Gateway>> {
        &self.gateways
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &Gateway> {
        self.gateways.values().map(Arc::as_ref)
    }

    /// Startup owns its captured input independently of future publications.
    pub fn list_gateways(&self) -> Vec<Gateway> {
        self.iter().cloned().collect()
    }

    /// Every Gateway's `(namespace, name)`, sorted. Cold path only.
    pub fn gateway_identities(&self) -> Vec<(String, String)> {
        let mut identities: Vec<(String, String)> = self
            .gateways
            .values()
            .map(|gateway| {
                (
                    gateway
                        .metadata
                        .namespace
                        .clone()
                        .unwrap_or_else(|| "default".to_string()),
                    gateway.metadata.name.clone().unwrap_or_default(),
                )
            })
            .collect();
        identities.sort();
        identities
    }

    /// Number of Gateway resources currently held.
    pub fn count(&self) -> usize {
        self.gateways.len()
    }
}

/// Global GatewayStore instance
static GLOBAL_GATEWAY_STORE: std::sync::LazyLock<Arc<RwLock<GatewayStore>>> =
    std::sync::LazyLock::new(|| Arc::new(RwLock::new(GatewayStore::new())));

/// Get the global GatewayStore instance
pub fn get_global_gateway_store() -> Arc<RwLock<GatewayStore>> {
    GLOBAL_GATEWAY_STORE.clone()
}
