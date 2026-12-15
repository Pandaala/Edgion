pub mod edgion_gateway;
pub mod gateway_class;

pub use edgion_gateway::{bind_gateway_config, default_gateway_config, GatewayConfigHandle, ResolvedGatewayConfig};
pub use edgion_gateway::{
    count_edgion_gateway_configs, create_edgion_gateway_config_handler, shared_external_name_dns,
    ResolvedDnsResolverDefault, ResolvedL4Timeouts,
};
pub use gateway_class::create_gateway_class_handler;
