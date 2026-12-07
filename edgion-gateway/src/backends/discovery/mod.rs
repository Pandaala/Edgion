mod coordinator;
pub mod dns_cache;
pub mod dns_table;
pub mod endpoint_slice;
pub mod services;

pub use coordinator::{
    get_service_discovery_coordinator, AvailableServiceProjection, LegacyRawProjection, ResolvedBackendSlot,
    ResolvedServiceSection, ServiceDiscoveryCoordinator, ServiceDiscoveryStatsSnapshot, ServicePublishedState,
    ServiceRuntimeSnapshot, ServiceSectionInvalid, ServiceSectionKey, ServiceSectionOutcome, ServiceSelectorGeneration,
    ServiceUnavailableReason,
};
pub(crate) use coordinator::{round_robin_pick, EndpointRuntimeState, HealthPolicyIdentity, OutlierPolicyIdentity};
pub use dns_cache::{upstream_dns_cache, DEFAULT_DNS_CACHE_TTL};
pub use dns_table::{dns_endpoint_table, DnsEndpointTable, DnsEndpointTableStats, DnsRefreshPolicy};
pub use endpoint_slice::{create_ep_slice_handler, get_roundrobin_store, EpSliceStore};
pub use services::{create_service_handler, get_global_service_store, ServiceStore};
