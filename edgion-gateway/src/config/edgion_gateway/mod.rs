mod conf_handler_impl;

pub(crate) use conf_handler_impl::init_shared_defaults;

pub use conf_handler_impl::{
    bind_gateway_config, count_edgion_gateway_configs, create_edgion_gateway_config_handler, default_gateway_config,
    gateway_config_binding_stats, shared_external_name_dns, GatewayConfigBindingStats, GatewayConfigHandle,
    ResolvedDnsResolverDefault, ResolvedGatewayConfig, ResolvedL4Timeouts,
};
