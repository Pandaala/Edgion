//! HandlerContext - Context for ProcessorHandler methods
//!
//! Provides access to shared resources needed during processing:
//! - SecretRefManager for tracking Secret/ConfigMap material dependencies
//! - Requeue function for cross-resource notifications
//! - Trigger chain for cascade tracking and cycle detection
//! - Process configuration (metadata filter, namespace filter)

use edgion_resources::refs::ReferenceError;
use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::conf_mgr::conf_center::MetadataFilterConfig;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;

/// Context for handler methods
///
/// This struct provides handlers with access to:
/// - Secret management utilities (via runtime.secret_ref_manager)
/// - Cross-resource requeue mechanism (with cycle detection)
/// - Processing configuration
pub struct HandlerContext {
    /// Metadata filter configuration
    metadata_filter: Option<Arc<MetadataFilterConfig>>,

    /// Namespace filter (if set, only process resources in these namespaces)
    namespace_filter: Option<Arc<[String]>>,

    /// Trigger chain up to and including the current resource being processed.
    /// Used for cycle detection when calling `requeue`.
    trigger_chain: TriggerChain,

    /// Maximum times a (kind, key) pair may repeat in a trigger chain
    max_trigger_cycles: usize,

    /// Maximum total depth of a trigger chain (safety net for cross-kind loops)
    max_trigger_depth: usize,

    /// Controller runtime for shared stores (non-pub, access via methods)
    runtime: Arc<ControllerRuntime>,

    /// Whether publishing this class or configuration changes Gateway admission inputs.
    gateway_class_inputs_changed: AtomicBool,

    /// Authored IP binding errors retained between this work item's parse and status hooks.
    ip_binding_errors: Mutex<Vec<ReferenceError>>,

    /// Gateway count changes from synchronous Route status derivation in this work item.
    changed_attachment_gateways: Mutex<BTreeSet<String>>,
}

impl HandlerContext {
    /// Create a new HandlerContext
    pub fn new(
        metadata_filter: Option<Arc<MetadataFilterConfig>>,
        namespace_filter: Option<Arc<[String]>>,
        trigger_chain: TriggerChain,
        max_trigger_cycles: usize,
        max_trigger_depth: usize,
        runtime: Arc<ControllerRuntime>,
    ) -> Self {
        Self {
            metadata_filter,
            namespace_filter,
            trigger_chain,
            max_trigger_cycles,
            max_trigger_depth,
            runtime,
            ip_binding_errors: Mutex::default(),
            gateway_class_inputs_changed: AtomicBool::new(false),
            changed_attachment_gateways: Mutex::default(),
        }
    }

    /// Get SecretRefManager reference
    pub fn secret_ref_manager(&self) -> &super::SecretRefManager {
        &self.runtime.secret_ref_manager
    }

    /// Get metadata filter configuration
    pub fn metadata_filter(&self) -> Option<&MetadataFilterConfig> {
        self.metadata_filter.as_ref().map(|arc| arc.as_ref())
    }

    /// Get namespace filter
    pub fn namespace_filter(&self) -> Option<&[String]> {
        self.namespace_filter.as_ref().map(|arc| arc.as_ref())
    }

    /// Get the current trigger chain (for diagnostics / logging)
    pub fn trigger_chain(&self) -> &TriggerChain {
        &self.trigger_chain
    }

    /// Access the controller runtime for shared stores.
    pub fn runtime(&self) -> &ControllerRuntime {
        &self.runtime
    }

    /// The shared runtime handle, for work that must outlive this call.
    pub fn runtime_arc(&self) -> &Arc<ControllerRuntime> {
        &self.runtime
    }

    pub(super) fn set_gateway_class_inputs_changed(&self, changed: bool) {
        self.gateway_class_inputs_changed.store(changed, Ordering::Relaxed);
    }

    pub(super) fn gateway_class_inputs_changed(&self) -> bool {
        self.gateway_class_inputs_changed.load(Ordering::Relaxed)
    }

    pub(super) fn clear_ip_binding_errors(&self) {
        self.ip_binding_errors.lock().clear();
    }

    pub(super) fn record_ip_binding_error(&self, error: ReferenceError) {
        let mut errors = self.ip_binding_errors.lock();
        if !errors.contains(&error) {
            errors.push(error);
        }
    }

    pub(super) fn append_ip_binding_errors(&self, errors: &mut Vec<super::ResolvedRefsError>) {
        errors.extend(
            self.ip_binding_errors
                .lock()
                .iter()
                .copied()
                .map(|error| super::ResolvedRefsError::InvalidReference { error }),
        );
    }

    pub(super) fn record_attachment_changes(&self, mut gateways: BTreeSet<String>) {
        if !gateways.is_empty() {
            self.changed_attachment_gateways.lock().append(&mut gateways);
        }
    }

    /// Dispatch after the Route has finalized its parent index. A dropped parent
    /// and a removed listener attachment can identify the same Gateway.
    pub(super) async fn requeue_changed_gateways(&self, additional: impl IntoIterator<Item = String>) {
        let mut gateways = std::mem::take(&mut *self.changed_attachment_gateways.lock());
        gateways.extend(additional);
        for key in gateways {
            self.requeue("Gateway", key).await;
        }
    }

    /// Cross-resource requeue with cascade cycle detection.
    ///
    /// Checks the trigger chain for cycles before enqueueing. If the target
    /// (kind, key) pair has already appeared `max_trigger_cycles` times in
    /// the chain, the requeue is dropped and an error is logged.
    ///
    /// Uses the delay subsystem (`requeue_with_chain`) for coalescing.
    pub async fn requeue(&self, kind: &str, key: String) {
        if self.trigger_chain.depth() >= self.max_trigger_depth {
            tracing::error!(
                target_kind = kind,
                target_key = %key,
                chain = %self.trigger_chain,
                depth = self.trigger_chain.depth(),
                max_depth = self.max_trigger_depth,
                "Trigger chain depth limit reached, dropping requeue"
            );
            return;
        }
        if self
            .trigger_chain
            .would_exceed_cycle_limit(kind, &key, self.max_trigger_cycles)
        {
            tracing::error!(
                target_kind = kind,
                target_key = %key,
                chain = %self.trigger_chain,
                max_cycles = self.max_trigger_cycles,
                "Trigger cycle limit reached, dropping requeue"
            );
            return;
        }
        self.runtime
            .processor_registry
            .requeue_with_chain(kind, key, self.trigger_chain.clone())
            .await;
    }

    /// Clean metadata using the configured filter
    pub fn clean_metadata<K>(&self, obj: &mut K)
    where
        K: kube::Resource,
    {
        if let Some(filter) = &self.metadata_filter {
            crate::conf_mgr::metadata_filter::clean_metadata(obj, filter);
        }
    }
}
