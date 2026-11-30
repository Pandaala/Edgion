//! gRPC Routes Module
//!
//! This module implements gRPC and gRPC-Web routing based on GatewayAPI GRPCRoute CRD.
//! It provides service/method based routing with minimal integration into the HTTP pipeline.

mod conf_handler_impl;
pub mod delegation_build;
mod grpc_timeout;
mod integration;
mod match_engine;
mod match_unit;
mod routes_mgr;

// Export core types
pub use conf_handler_impl::create_grpc_route_handler;
#[cfg(test)]
pub(crate) use conf_handler_impl::parse_route_to_units_for_test;
pub use grpc_timeout::{format_grpc_timeout, parse_grpc_timeout};
pub use match_engine::{GrpcMatchEngine, GrpcRouteMatchResult};
pub use match_unit::{
    CompiledGrpcBackend, GrpcBackendHandle, GrpcMatchInfo, GrpcRouteInfo, GrpcRouteRuleUnit, GrpcRuleRuntime,
    SelectedGrpcBackend,
};
pub use routes_mgr::{
    get_global_grpc_route_managers, DomainGrpcRouteRules, GlobalGrpcRouteManagers, GrpcPortRouteManager,
    GrpcRouteManagerStats, GrpcRouteRules,
};

// Export integration interface for the HTTP pipeline to call.
pub use integration::{handle_grpc_upstream, is_grpc_protocol};
pub(crate) use integration::{try_match_grpc_route, GrpcDispatch};
