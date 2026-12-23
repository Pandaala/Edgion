use crate::routes::tcp::route_unit::TcpRouteUnit;
use crate::runtime::{check_gateway_listener_match, GatewayInfoIndex};
use std::collections::HashMap;
use std::sync::Arc;

struct SelectedTcpRoute {
    route_index: usize,
    attachment_index: usize,
}

/// All candidates for one physical TCP listener and its preselected route.
/// A listener ownership change can change the winner without changing any route.
#[derive(Default)]
pub struct TcpRouteTable {
    routes: Vec<Arc<TcpRouteUnit>>,
    selected: Option<SelectedTcpRoute>,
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
            .filter_map(|(route_index, unit)| {
                let key = index.listener_key.as_ref()?;
                let namespace = unit.route().metadata.namespace.as_deref().unwrap_or("default");
                let attachment_index = unit.accepted_attachments().iter().position(|attachment| {
                    &attachment.listener_key == key
                        && check_gateway_listener_match(
                            std::slice::from_ref(&attachment.parent),
                            index,
                            "",
                            namespace,
                            "TCPRoute",
                        )
                        .is_some()
                })?;
                Some(SelectedTcpRoute {
                    route_index,
                    attachment_index,
                })
            })
            .min_by(|a, b| {
                crate::routes::common::compare_l4_routes(
                    routes[a.route_index].route().as_ref(),
                    routes[b.route_index].route().as_ref(),
                )
            });
        Self { routes, selected }
    }

    /// Admission rechecks this one route against the current policy publication.
    pub fn match_route(&self) -> Option<(Arc<TcpRouteUnit>, usize)> {
        let selected = self.selected.as_ref()?;
        Some((
            self.routes.get(selected.route_index)?.clone(),
            selected.attachment_index,
        ))
    }

    pub fn route_count(&self) -> usize {
        self.routes.len()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/routes/tcp/tcp_route_table_test.rs"]
mod tests;
