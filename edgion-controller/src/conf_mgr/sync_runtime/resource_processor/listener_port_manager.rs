//! Listener Port Manager
//!
//! Within a Gateway, group by local address and transport before comparing
//! protocols and hostnames. Across shared Gateways, retain compatible groups
//! and reject all indistinguishable listeners on a shared bind.

use super::{BidirectionalRefManager, ResourceRef};
use edgion_resources::constants::annotations::edgion::{key, ReadAnnotation};
use edgion_resources::listener_key::resolve_listener_addr;
use edgion_resources::resources::gateway::HttpServiceDeclaration;
use edgion_resources::{Gateway, ListenerKey, ResourceKind, ResourceMeta};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

/// Listener reference (gateway + listener name + hostname for conflict checking)
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ListenerRef {
    /// Gateway key in "namespace/name" format
    pub gateway_key: String,
    /// Listener name within the gateway
    pub listener_name: String,
    pub protocol: String,
    /// Hostname (None = wildcard, matches everything)
    pub hostname: Option<String>,
}

impl ListenerRef {
    pub fn new(
        gateway_key: impl Into<String>,
        listener_name: impl Into<String>,
        protocol: String,
        hostname: Option<String>,
    ) -> Self {
        Self {
            gateway_key: gateway_key.into(),
            listener_name: listener_name.into(),
            protocol,
            hostname,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PortKey {
    addr: SocketAddr,
    udp: bool,
}

/// Physical socket and the protocol that would have to serve it.
#[derive(Debug, Eq, PartialEq)]
pub struct ConflictKey {
    socket: PortKey,
    protocol: String,
}

pub fn make_conflict_key(addr: SocketAddr, protocol: &str) -> ConflictKey {
    ConflictKey {
        socket: PortKey {
            addr,
            udp: protocol.eq_ignore_ascii_case("UDP"),
        },
        protocol: protocol.to_ascii_uppercase(),
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct ListenerConflict {
    pub protocol_conflict: bool,
    pub message: String,
}

/// Check if two listener hostnames are identical (i.e. truly conflict).
///
/// Within one HTTP, HTTPS or TLS protocol, identical names conflict.
/// Overlapping hostnames (e.g. wildcard vs specific) are handled by routing
/// priority and are explicitly allowed when GatewayHTTPListenerIsolation is supported.
///
/// - None == None → conflict (both are wildcard)
/// - `foo.example.com` == `foo.example.com` → conflict (identical)
/// - None vs `foo.example.com` → no conflict (different, just overlapping)
/// - `*.example.com` vs `foo.example.com` → no conflict (different, just overlapping)
fn hostnames_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    a == b
}

/// A shared service member. Indistinguishable declarations remain indexed during conflicts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharedListenerMember {
    pub gateway_key: String,
    pub listener_name: String,
    pub protocol: String,
    hostname: Option<String>,
    // Losing a duplicate peer does not grant admission before our own requeue.
    rejection: Option<SharedConflict>,
    declaration: Option<HttpServiceDeclaration>,
    config_target: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SharedConflict {
    Protocol,
    Duplicate,
    ServicePolicy(&'static str),
}

pub(crate) struct SharedRejection {
    pub conflict: SharedConflict,
    pub blockers: Vec<SharedListenerMember>,
    pub omitted: usize,
}

// Each peer list can be repeated in three conditions on 64 listeners.
// Sample before cloning or formatting, independently of dependency tracking.
fn conflict_sample<T>(mut peers: Vec<T>, compare: impl FnMut(&T, &T) -> std::cmp::Ordering) -> (Vec<T>, usize) {
    const MAX_PEERS: usize = 4;
    peers.sort_unstable_by(compare);
    let omitted = peers.len().saturating_sub(MAX_PEERS);
    peers.truncate(MAX_PEERS);
    (peers, omitted)
}

/// Multiple conflict categories can share the same Gateway condition.
/// Bound each list before joining them so their combined message fits the CRD.
pub(super) fn summarize_conflicting_listeners(names: Vec<&str>) -> String {
    let (sample, omitted) = conflict_sample(names, Ord::cmp);
    if omitted == 0 {
        format!("{sample:?}")
    } else {
        format!("{sample:?} (omitted listeners: {omitted})")
    }
}

impl SharedListenerMember {
    fn reserves_protocol(&self) -> bool {
        !matches!(self.rejection, Some(SharedConflict::ServicePolicy(_)))
    }

    fn policy_conflict(
        &self,
        declaration: Option<HttpServiceDeclaration>,
        config_target: Option<&str>,
    ) -> Option<SharedConflict> {
        if self.config_target.as_deref() != config_target {
            return Some(SharedConflict::ServicePolicy("GatewayClass.spec.parametersRef"));
        }
        self.declaration
            .zip(declaration)
            .filter(|(owner, candidate)| owner != candidate)
            .map(|(owner, candidate)| SharedConflict::ServicePolicy(owner.conflicting_field(candidate)))
    }
}
/// Indistinguishable declarations cannot decide service policy for
/// unrelated hostnames. Keep them indexed for symmetric conflict recovery.
fn policy_members<'a>(members: &'a [SharedListenerMember], protocol: &str) -> Vec<&'a SharedListenerMember> {
    let peers = members.iter().filter(|member| member.protocol == protocol);
    let mut counts = HashMap::new();
    for member in peers.clone() {
        *counts.entry(&member.hostname).or_insert(0usize) += 1;
    }
    peers
        .filter(|member| member.rejection.is_none() && counts[&member.hostname] == 1)
        .collect()
}

/// An inherited address is a placeholder. Only the Gateway process knows
/// whether it overlaps an explicitly configured IPv4 wildcard.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct SharedBind {
    udp: bool,
    addr: SocketAddr,
    inherited: bool,
}

#[derive(Default)]
struct SharedListenerState {
    groups: HashMap<SharedBind, Vec<SharedListenerMember>>,
    gateway_groups: HashMap<String, HashSet<SharedBind>>,
    /// Gateway keys to requeue after publishing the changed membership.
    changed: HashMap<String, HashSet<String>>,
}
#[derive(serde::Serialize)]
pub struct SharedListenerStats {
    pub groups: usize,
    pub members: usize,
    pub group_keys: Vec<String>,
    pub gateway_keys: Vec<String>,
    pub pending_publications: usize,
    pub pending_gateway_keys: Vec<String>,
    pub blocker_gateways: usize,
    pub blocked_gateways: usize,
    pub blocker_references: usize,
    pub blocker_keys: Vec<String>,
    pub blocked_keys: Vec<String>,
}

/// Tracks native intra-Gateway socket conflicts and shared listener groups.
pub struct ListenerPortManager {
    shared: RwLock<SharedListenerState>,
    blockers: BidirectionalRefManager<ResourceRef>,
    /// Forward index: conflict_key → listeners using this socket address
    port_to_listeners: RwLock<HashMap<PortKey, HashSet<ListenerRef>>>,

    /// Reverse index: gateway_key → conflict_keys it uses
    gateway_to_ports: RwLock<HashMap<String, HashSet<PortKey>>>,
}

impl ListenerPortManager {
    pub fn new() -> Self {
        Self {
            shared: RwLock::new(SharedListenerState::default()),
            blockers: BidirectionalRefManager::with_component("shared_listener_blockers"),
            port_to_listeners: RwLock::new(HashMap::new()),
            gateway_to_ports: RwLock::new(HashMap::new()),
        }
    }

    /// Replace this worker item's admission and complete blocking dependency set.
    /// Native listener validation has already run; compatible admitted peers remain.
    pub(crate) fn replace_shared_listeners(
        &self,
        gateway: &Gateway,
        eligible: &HashSet<String>,
        config_target: Option<&str>,
    ) -> HashMap<String, SharedRejection> {
        let key = gateway.key_name();
        let owner = ResourceRef::new(
            ResourceKind::Gateway,
            gateway.metadata.namespace.clone(),
            gateway.metadata.name.clone().unwrap_or_default(),
        );
        let mut state = self.shared.write();
        let mut previous = Vec::new();
        let mut affected_sources = HashSet::from([key.clone()]);
        for domain in state.gateway_groups.remove(&key).unwrap_or_default() {
            if let Some(members) = state.groups.get_mut(&domain) {
                affected_sources.extend(members.iter().map(|member| member.gateway_key.clone()));
                previous.extend(
                    members
                        .iter()
                        .filter(|member| member.gateway_key == key)
                        .cloned()
                        .map(|member| (domain, member)),
                );
                members.retain(|member| member.gateway_key != key);
                if members.is_empty() {
                    state.groups.remove(&domain);
                }
            }
        }
        self.blockers.clear_value_refs(&owner);
        let dedicated = gateway
            .annotation(key::DEDICATED_GATEWAY_INSTANCE)
            .is_some_and(|value| value == "true");
        let mut incoming = Vec::new();
        let mut rejected = HashMap::new();
        let mut domains = HashSet::new();
        if !dedicated {
            let inherited = gateway.annotation(key::LOCAL_BIND_IP).is_none();
            let mut candidates: Vec<_> = gateway
                .spec
                .listeners
                .iter()
                .flatten()
                .filter(|listener| eligible.contains(&listener.name))
                .map(|listener| {
                    let protocol = listener.protocol.to_ascii_uppercase();
                    let hostname = if matches!(protocol.as_str(), "TCP" | "UDP") {
                        None
                    } else {
                        listener
                            .hostname
                            .as_deref()
                            .filter(|name| !name.is_empty())
                            .map(str::to_ascii_lowercase)
                    };
                    let domain = SharedBind {
                        udp: protocol == "UDP",
                        addr: resolve_listener_addr(gateway, listener.port),
                        inherited,
                    };
                    (listener, protocol, hostname, domain)
                })
                .collect();
            // Register duplicate hosts before evaluating healthy siblings.
            // Otherwise an earlier sibling can inherit a conflicting peer's policy.
            candidates.sort_by_key(|(_, protocol, hostname, domain)| {
                !state.groups.get(domain).is_some_and(|peers| {
                    peers
                        .iter()
                        .any(|peer| peer.protocol == *protocol && peer.hostname == *hostname)
                })
            });
            for (listener, protocol, hostname, domain) in candidates {
                let declaration = HttpServiceDeclaration::from_gateway(gateway, &protocol);
                let local = state.groups.get(&domain).map_or(&[][..], Vec::as_slice);
                // The Gateway publishes routes by ListenerKey even before a restart.
                // An inherited bind and an explicit wildcard may be distinct sockets,
                // but identical listener keys must still agree on service policy.
                // A local protocol conflict takes priority over policy admission.
                let alias = SharedBind {
                    inherited: !inherited,
                    ..domain
                };
                let aliases = state.groups.get(&alias);
                // A peer blocked by the other representation's service policy
                // must learn about a newly admitted local protocol as well.
                affected_sources.extend(
                    local
                        .iter()
                        .chain(aliases.into_iter().flatten())
                        .map(|member| member.gateway_key.clone()),
                );
                let active = local.iter().filter(|peer| peer.reserves_protocol());
                let compatible = active.clone().all(|peer| peer.protocol == protocol);
                // Only an exact bind can have symmetric duplicates. Aliased
                // wildcard declarations still participate in policy checks.
                let duplicates: Vec<_> = local
                    .iter()
                    .filter(|peer| compatible && peer.protocol == protocol && peer.hostname == hostname)
                    .collect();
                let duplicate = !duplicates.is_empty();
                let (members, conflict) = if duplicate {
                    (duplicates, Some(SharedConflict::Duplicate))
                } else if !compatible {
                    (active.collect(), Some(SharedConflict::Protocol))
                } else if declaration.is_some() || protocol == "TLS" {
                    let mut members = policy_members(local, &protocol);
                    if let Some(aliases) = aliases {
                        members.extend(policy_members(aliases, &protocol));
                    }
                    let conflict = members
                        .iter()
                        .find_map(|member| member.policy_conflict(declaration, config_target));
                    (members, conflict)
                } else {
                    (Vec::new(), None)
                };
                if let Some(conflict) = conflict {
                    // Group membership tracks duplicate peers, without a
                    // quadratic graph of directional blocker edges.
                    let (sample, omitted) = conflict_sample(members.clone(), |a, b| {
                        (&a.gateway_key, &a.listener_name).cmp(&(&b.gateway_key, &b.listener_name))
                    });
                    rejected.insert(
                        listener.name.clone(),
                        SharedRejection {
                            conflict,
                            blockers: sample.into_iter().cloned().collect(),
                            omitted,
                        },
                    );
                    if !duplicate {
                        for member in members {
                            self.blockers.add_ref(member.gateway_key.clone(), owner.clone());
                        }
                        if matches!(conflict, SharedConflict::Protocol) {
                            continue;
                        }
                    }
                }
                let member = SharedListenerMember {
                    gateway_key: key.clone(),
                    listener_name: listener.name.clone(),
                    protocol,
                    hostname,
                    rejection: conflict,
                    declaration,
                    config_target: config_target.map(str::to_owned),
                };
                incoming.push((domain, member.clone()));
                state.groups.entry(domain).or_default().push(member);
                domains.insert(domain);
            }
        }
        if !domains.is_empty() {
            state.gateway_groups.insert(key.clone(), domains);
        }
        let normalize = |entries: &mut Vec<(SharedBind, SharedListenerMember)>| {
            entries.sort_by(|a, b| (&a.0, &a.1.listener_name).cmp(&(&b.0, &b.1.listener_name)))
        };
        normalize(&mut previous);
        normalize(&mut incoming);
        if previous != incoming {
            let mut dependents: HashSet<_> = affected_sources
                .into_iter()
                .flat_map(|source| self.blockers.get_refs(&source))
                .map(|peer| peer.resource_key())
                .collect();
            // Both joining and leaving change the conflict status or diagnostics
            // of the remaining declarations on that exact bind.
            for (domain, member) in previous.iter().chain(&incoming) {
                dependents.extend(
                    state
                        .groups
                        .get(domain)
                        .into_iter()
                        .flatten()
                        .filter(|peer| {
                            peer.gateway_key != key
                                && peer.protocol == member.protocol
                                && peer.hostname == member.hostname
                        })
                        .map(|peer| peer.gateway_key.clone()),
                );
            }
            dependents.remove(&key);
            state.changed.entry(key).or_default().extend(dependents);
        }
        rejected
    }

    pub(crate) fn published_shared_dependents(&self, key: &str) -> HashSet<String> {
        self.shared.write().changed.remove(key).unwrap_or_default()
    }
    pub(crate) fn remove_shared_gateway(&self, gateway: &Gateway) -> HashSet<String> {
        self.replace_shared_listeners(gateway, &HashSet::new(), None);
        let key = gateway.key_name();
        let mut dependents = self.published_shared_dependents(&key);
        dependents.extend(
            self.blockers
                .clear_source_refs(&key)
                .into_iter()
                .map(|peer| peer.resource_key()),
        );
        dependents
    }
    pub fn shared_stats(&self) -> SharedListenerStats {
        let state = self.shared.read();
        let mut gateway_keys = state.gateway_groups.keys().cloned().collect::<Vec<_>>();
        gateway_keys.sort();
        let mut blocker_keys = self.blockers.all_source_keys();
        blocker_keys.sort();
        let mut group_keys = state
            .groups
            .iter()
            .filter_map(|(bind, members)| {
                members
                    .iter()
                    .find(|member| member.reserves_protocol())
                    .or_else(|| members.first())
                    .map(|member| ListenerKey::new(bind.addr, &member.protocol).to_string())
            })
            .collect::<Vec<_>>();
        group_keys.sort();
        let mut pending_gateway_keys = state.changed.keys().cloned().collect::<Vec<_>>();
        pending_gateway_keys.sort();
        let mut blocked_keys = blocker_keys
            .iter()
            .flat_map(|key| self.blockers.get_refs(key))
            .map(|value| value.resource_key())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        blocked_keys.sort();
        let refs = self.blockers.stats();
        SharedListenerStats {
            groups: state.groups.len(),
            members: state.groups.values().map(Vec::len).sum(),
            gateway_keys,
            pending_publications: state.changed.len(),
            blocker_gateways: refs.source_count,
            blocked_gateways: refs.value_count,
            blocker_references: refs.total_references,
            blocker_keys,
            group_keys,
            pending_gateway_keys,
            blocked_keys,
        }
    }

    /// Register a gateway's listeners.
    ///
    /// Each listener is a tuple of (listener_name, conflict_key, hostname).
    ///
    /// # Lock Order
    /// Always acquires locks in order: gateway_to_ports -> port_to_listeners
    pub fn register_gateway(&self, gateway_key: &str, listeners: &[(String, ConflictKey, Option<String>)]) {
        let mut gw_map = self.gateway_to_ports.write();
        let mut port_map = self.port_to_listeners.write();

        // Clear old registrations
        if let Some(old_conflict_keys) = gw_map.remove(gateway_key) {
            for conflict_key in &old_conflict_keys {
                if let Some(listeners_set) = port_map.get_mut(conflict_key) {
                    listeners_set.retain(|l| l.gateway_key != gateway_key);
                    if listeners_set.is_empty() {
                        port_map.remove(conflict_key);
                    }
                }
            }
        }

        // Add new registrations
        let mut conflict_keys = HashSet::new();

        for (listener_name, conflict_key, hostname) in listeners {
            // Normalize empty hostname to None (wildcard)
            let hostname = hostname
                .as_deref()
                .filter(|h| !h.is_empty())
                .map(str::to_ascii_lowercase);
            let listener_ref = ListenerRef::new(
                gateway_key,
                listener_name.clone(),
                conflict_key.protocol.clone(),
                hostname,
            );
            port_map.entry(conflict_key.socket).or_default().insert(listener_ref);
            conflict_keys.insert(conflict_key.socket);
        }

        if !conflict_keys.is_empty() {
            gw_map.insert(gateway_key.to_string(), conflict_keys);
        }

        tracing::debug!(
            gateway = %gateway_key,
            listener_count = listeners.len(),
            "Registered gateway listeners to port manager"
        );
    }

    /// Unregister a gateway and clean up all its port registrations.
    ///
    /// # Lock Order
    /// Always acquires locks in order: gateway_to_ports -> port_to_listeners
    pub fn unregister_gateway(&self, gateway_key: &str) {
        let mut gw_map = self.gateway_to_ports.write();
        let mut port_map = self.port_to_listeners.write();

        let conflict_keys = gw_map.remove(gateway_key).unwrap_or_default();

        for conflict_key in &conflict_keys {
            if let Some(listeners) = port_map.get_mut(conflict_key) {
                listeners.retain(|l| l.gateway_key != gateway_key);
                if listeners.is_empty() {
                    port_map.remove(conflict_key);
                }
            }
        }

        if !conflict_keys.is_empty() {
            tracing::debug!(
                gateway = %gateway_key,
                socket_count = conflict_keys.len(),
                "Unregistered gateway from port manager"
            );
        }
    }

    /// Detect intra-gateway port conflicts for a specific gateway.
    ///
    /// Edgion cannot multiplex distinct TCP services on a socket. Within a
    /// single protocol only HTTP, HTTPS and TLS can distinguish hostnames.
    ///
    /// # Lock Order
    /// Always acquires locks in order: gateway_to_ports -> port_to_listeners
    pub fn detect_conflicts(&self, gateway_key: &str) -> HashMap<String, ListenerConflict> {
        let mut conflicts = HashMap::new();

        let gw_map = self.gateway_to_ports.read();
        let port_map = self.port_to_listeners.read();

        let Some(port_keys) = gw_map.get(gateway_key) else {
            return conflicts;
        };

        for conflict_key in port_keys {
            let Some(listeners) = port_map.get(conflict_key) else {
                continue;
            };

            // Collect same-gateway listeners on this socket address
            let same_gw: Vec<&ListenerRef> = listeners.iter().filter(|l| l.gateway_key == gateway_key).collect();

            if same_gw.len() < 2 {
                continue;
            }

            let protocol_conflict = same_gw.iter().any(|other| other.protocol != same_gw[0].protocol);
            let port_only = matches!(same_gw[0].protocol.as_str(), "TCP" | "UDP");
            for (i, listener) in same_gw.iter().enumerate() {
                let others: Vec<&str> = same_gw
                    .iter()
                    .enumerate()
                    .filter(|(j, other)| {
                        *j != i
                            && (protocol_conflict
                                || port_only
                                || hostnames_conflict(listener.hostname.as_deref(), other.hostname.as_deref()))
                    })
                    .map(|(_, l)| l.listener_name.as_str())
                    .collect();
                // Condition messages are semantic status: hash iteration must
                // not turn a status-only WATCH into another status write.
                if !others.is_empty() {
                    let (sample, omitted) = conflict_sample(others, Ord::cmp);
                    let mut message = format!("Socket {}: conflicts with: {}", conflict_key.addr, sample.join(", "));
                    if omitted > 0 {
                        message.push_str(&format!("; omitted listeners: {omitted}"));
                    }
                    if protocol_conflict {
                        message.push_str(". Use a separate port for each TCP-based protocol");
                    }
                    conflicts.insert(
                        listener.listener_name.clone(),
                        ListenerConflict {
                            protocol_conflict,
                            message,
                        },
                    );
                }
            }
        }

        conflicts
    }

    /// Clear all registrations (e.g. during reload/re-election).
    ///
    /// # Lock Order
    /// Always acquires locks in order: gateway_to_ports -> port_to_listeners
    pub fn clear(&self) {
        *self.shared.write() = SharedListenerState::default();
        self.blockers.clear();
        let mut gw_map = self.gateway_to_ports.write();
        let mut port_map = self.port_to_listeners.write();
        gw_map.clear();
        port_map.clear();
        tracing::info!("ListenerPortManager cleared");
    }

    /// Get statistics for debugging/metrics
    ///
    /// # Lock Order
    /// Always acquires locks in order: gateway_to_ports -> port_to_listeners
    pub fn stats(&self) -> (usize, usize) {
        let gw_map = self.gateway_to_ports.read();
        let port_map = self.port_to_listeners.read();
        (port_map.len(), gw_map.len())
    }
}

impl Default for ListenerPortManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/listener_port_manager_test.rs"]
mod tests;
