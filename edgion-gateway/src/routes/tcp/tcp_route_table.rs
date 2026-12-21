use crate::routes::tcp::route_unit::TcpRouteUnit;
use crate::runtime::{check_gateway_listener_match, GatewayInfoIndex};
use std::collections::HashMap;
use std::sync::Arc;

/// All candidates for one physical TCP listener and its preselected route.
/// A listener ownership change can change the winner without changing any route.
#[derive(Default)]
pub struct TcpRouteTable {
    routes: Vec<Arc<TcpRouteUnit>>,
    selected: Option<usize>,
}

impl TcpRouteTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rank only accepted parents with a serving listener. Keep every cached
    /// unit for snapshot accounting and preserve its compiled backend cursor.
    /// Policy availability and plugin decisions never participate in ranking.
    pub fn from_units(units: &HashMap<String, Arc<TcpRouteUnit>>, index: &GatewayInfoIndex) -> Self {
        let routes: Vec<_> = units.values().cloned().collect();
        let selected = routes
            .iter()
            .enumerate()
            .filter(|(_, unit)| {
                let namespace = unit.route().metadata.namespace.as_deref().unwrap_or("default");
                check_gateway_listener_match(unit.resolved_parent_refs(), index, "", namespace, "TCPRoute").is_some()
            })
            .min_by_key(|(_, unit)| (routes.len() > 1).then(|| unit.key_name()))
            .map(|(i, _)| i);
        Self { routes, selected }
    }

    /// Admission rechecks this one route against the current policy publication.
    pub fn match_route(&self) -> Option<Arc<TcpRouteUnit>> {
        self.routes.get(self.selected?).cloned()
    }

    pub fn route_count(&self) -> usize {
        self.routes.len()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/routes/tcp/tcp_route_table_test.rs"]
mod tests;
