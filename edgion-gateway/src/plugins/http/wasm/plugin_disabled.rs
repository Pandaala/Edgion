//! Wasm plugin placeholder for builds without the `wasm` feature.
//!
//! No filter is constructed. The runtime marks Wasm entries invalid.

use std::convert::Infallible;

use edgion_resources::resources::refs::plugin_fields::BoundPluginEntry;

use crate::plugins::runtime::{RequestFilter, UpstreamResponse};

pub struct WasmPlugin {
    _never: Infallible,
}

impl WasmPlugin {
    pub(crate) fn create_attached(
        _entry: &BoundPluginEntry<'_>,
    ) -> Option<(Box<dyn RequestFilter>, Box<dyn UpstreamResponse>)> {
        None
    }

    pub fn create_request(_entry: &BoundPluginEntry<'_>) -> Option<Box<dyn RequestFilter>> {
        None
    }
}
