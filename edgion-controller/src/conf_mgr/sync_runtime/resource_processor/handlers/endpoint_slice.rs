//! EndpointSlices are published through conf_sync for Gateway service discovery.
//! Routes and backend policies resolve Service configuration in the Controller.
//! The DNS resolver's synthetic slices use the same publication path as sourced slices.

use k8s_openapi::api::discovery::v1::EndpointSlice;

use crate::conf_mgr::sync_runtime::resource_processor::ProcessorHandler;

/// EndpointSlice handler
pub struct EndpointSliceHandler;

impl EndpointSliceHandler {
    pub fn new() -> Self {
        Self
    }
}

impl Default for EndpointSliceHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl ProcessorHandler<EndpointSlice> for EndpointSliceHandler {
    fn synthetic_object(&self, key: &str, runtime: &crate::conf_mgr::ControllerRuntime) -> Option<EndpointSlice> {
        runtime.dns_synthetic_slices.get(key)
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/endpoint_slice_test.rs"]
mod tests;
