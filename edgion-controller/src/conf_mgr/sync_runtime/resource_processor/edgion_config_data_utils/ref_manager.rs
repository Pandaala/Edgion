//! EdgionConfigData Reference Manager
//!
//! Tracks which Gateways, plugin resources and WAF policies reference a
//! given EdgionConfigData. Used by EdgionConfigDataHandler to requeue every
//! dependent through its normal workqueue when the target changes.

use super::super::ResourceRef;
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};

/// Tracks resources that reference a given EdgionConfigData.
///
/// Targets use semantic keys. Owners retain their original namespace for dispatch.
pub struct EdgionConfigDataRefManager {
    refs: RwLock<HashMap<String, HashSet<ResourceRef>>>,
}

impl EdgionConfigDataRefManager {
    pub fn new() -> Self {
        Self {
            refs: RwLock::new(HashMap::new()),
        }
    }

    pub fn add_ref(&self, ed_key: String, owner: ResourceRef) {
        self.refs.write().entry(ed_key).or_default().insert(owner);
    }

    /// Remove all references owned by a dependent on update or delete.
    pub fn clear_refs_from(&self, owner: &ResourceRef) {
        let mut map = self.refs.write();
        map.retain(|_, refs| {
            refs.remove(owner);
            !refs.is_empty()
        });
    }

    /// Get all dependents that reference a given `ed_key`.
    pub fn get_refs(&self, ed_key: &str) -> Vec<ResourceRef> {
        self.refs
            .read()
            .get(ed_key)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Remove the entire forward-direction entry for an EdgionConfigData key.
    ///
    /// This explicitly drops all incoming dependencies. Ordinary target deletion
    /// must retain them so recreation can wake unchanged consumers.
    pub fn remove_edgion_config_data(&self, ed_key: &str) {
        self.refs.write().remove(ed_key);
    }

    /// Clear all refs (for reset).
    pub fn clear_all(&self) {
        self.refs.write().clear();
    }
}

impl Default for EdgionConfigDataRefManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/edgion_config_data_utils/ref_manager_test.rs"]
mod tests;
