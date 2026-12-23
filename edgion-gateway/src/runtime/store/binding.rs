//! Keep startup services attached only across continuous Gateway lifetimes.
//! The live listener index remains the sole source of routing eligibility.

use crate::runtime::store::listener_gateway_info::ListenerGatewayInfoSnapshot;
use edgion_resources::listener_key::{gateway_local_bind_ip, resolve_listener_addr};
use edgion_resources::{Gateway, ListenerKey, ResourceMeta};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;

use edgion_resources::resources::gateway::{GatewayTlsMode, HttpServiceDeclaration, Listener};

/// The physical bind outlives the route manager's logical ownership.
#[derive(Clone, Copy)]
pub(super) struct StartupBind {
    addr: SocketAddr,
    inherited: bool,
}

impl StartupBind {
    pub(super) fn compatible(&self, gateway: &Gateway) -> bool {
        match gateway_local_bind_ip(gateway) {
            Ok(None) => self.inherited,
            Ok(Some(ip)) => !self.inherited && ip == self.addr.ip(),
            Err(_) => false,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ListenerBinding {
    tls: Option<GatewayTlsMode>,
    pub(super) bind: StartupBind,
    owner: Option<Owner>,
    // Only shared co-owners that have already established continuity can
    // bridge a pending GatewayClass or EGC. Empty in steady state.
    pending_owners: HashSet<String>,
    suspended: bool,
}

#[derive(Clone)]
struct Owner {
    key: String,
    uid: Option<String>,
    class: String,
}

impl Owner {
    fn new(gateway: &Gateway) -> Self {
        Self {
            key: gateway.key_name(),
            uid: gateway.metadata.uid.clone(),
            class: gateway.spec.gateway_class_name.clone(),
        }
    }
}

impl ListenerBinding {
    pub(crate) fn new(addr: SocketAddr, gateway: &Gateway, listener: &Listener) -> anyhow::Result<Self> {
        Ok(Self {
            tls: tls_mode(listener),
            bind: StartupBind {
                addr,
                inherited: gateway_local_bind_ip(gateway)?.is_none(),
            },
            owner: Some(Owner::new(gateway)),
            pending_owners: HashSet::new(),
            suspended: false,
        })
    }

    fn same_service(&self, key: &ListenerKey, gateway: &Gateway) -> bool {
        self.bind.compatible(gateway) && self.same_service_mode(key, gateway)
    }

    fn same_service_mode(&self, key: &ListenerKey, gateway: &Gateway) -> bool {
        !is_redirect(gateway, key.protocol())
            && gateway.spec.listeners.iter().flatten().any(|listener| {
                listener.port as u16 == self.bind.addr.port()
                    && listener.protocol.eq_ignore_ascii_case(key.protocol())
                    && self.tls == tls_mode(listener)
            })
    }

    // Only a previously established shared owner counts during a class outage.
    fn unproven_pending(&self, name: &str, gateway: &Gateway) -> bool {
        gateway.spec.shared_listener_admission_pending && !self.pending_owners.contains(name)
    }

    /// A missing projection can bridge only a rejection of the same sole
    /// owner. A declared conflict can bridge a handoff through a common owner.
    pub(crate) fn reconcile(
        &mut self,
        key: &ListenerKey,
        before: &Declarations<'_>,
        after: &Declarations<'_>,
        reset: &dyn Fn(&str) -> bool,
        next: &mut ListenerGatewayInfoSnapshot,
    ) -> bool {
        let old = before.by_listener.get(key);
        let current = after.by_listener.get(key);
        let owner = self.owner.as_ref().filter(|owner| {
            after.gateways.get(&owner.key).is_some_and(|gateway| {
                gateway.metadata.uid == owner.uid
                    && gateway.spec.gateway_class_name == owner.class
                    && !reset(&owner.key)
                    && self.bind.compatible(gateway)
            })
        });
        let exclusive = matches!(key.protocol(), "TCP" | "UDP");
        // A first-time pending declaration cannot interrupt suspension.
        if current.is_none_or(|owners| owners.iter().all(|(name, g)| self.unproven_pending(name, g)))
            && owner.is_some_and(|owner| {
                let sole = old.is_some_and(|owners| {
                    owners.contains_key(&owner.key)
                        && owners
                            .iter()
                            .all(|(name, g)| *name == owner.key || self.unproven_pending(name, g))
                });
                (self.suspended || sole) && after.gateways.get(&owner.key).is_some_and(|gateway| rejected(gateway))
            })
        {
            self.suspended = true;
            self.pending_owners.clear();
            return true;
        }
        let Some(current) = current else { return false };
        let continuing = owner.filter(|owner| current.get(&owner.key).is_some_and(|g| self.same_service(key, g)));
        let mut pending = HashSet::new();
        let mut continuous = continuing.is_some();
        for (name, gateway) in current {
            if exclusive && continuous {
                break;
            }
            let is_pending = gateway.spec.shared_listener_admission_pending;
            if exclusive && is_pending {
                continue;
            }
            let known = continuing.is_some_and(|owner| owner.key == *name)
                || (!self.suspended
                    && old.and_then(|owners| owners.get(name)).is_some_and(|previous| {
                        !reset(name)
                            && previous.metadata.uid == gateway.metadata.uid
                            && previous.spec.gateway_class_name == gateway.spec.gateway_class_name
                            && self.same_service(key, previous)
                            && self.same_service(key, gateway)
                            && !self.unproven_pending(name, previous)
                    }));
            if known {
                continuous = true;
                if is_pending {
                    pending.insert(name.clone());
                }
            }
        }
        if !continuous {
            return false;
        }
        self.suspended = false;
        self.pending_owners = pending;

        // Only a sole owner can bridge a missing listener projection.
        if !exclusive {
            // A bind alias blocks routing while the original service continues.
            // Check every admitted mode before retaining the startup managers.
            if let Some(index) = next.index(key) {
                let mut aliased = false;
                for (name, _) in index.iter_gateways() {
                    let Some(gateway) = current.get(name) else {
                        return false;
                    };
                    if !self.same_service_mode(key, gateway) {
                        return false;
                    }
                    aliased |= !self.bind.compatible(gateway);
                }
                if aliased {
                    next.withhold(key);
                }
            }
            let mut owners = current
                .iter()
                .filter(|(name, gateway)| !self.unproven_pending(name, gateway));
            self.owner = match (owners.next(), owners.next()) {
                (Some((_, gateway)), None) if self.same_service(key, gateway) => Some(Owner::new(gateway)),
                _ => None,
            };
            return true;
        }
        let serving = next.single_owner(key, |name| {
            current.get(name).is_some_and(|gateway| self.bind.compatible(gateway))
        });
        if let Some(name) = serving {
            let Some(gateway) = current.get(name) else {
                return false;
            };
            if continuing.is_none_or(|owner| owner.key != name) {
                self.owner = Some(Owner::new(gateway));
            }
        } else if continuing.is_none() {
            // An old name must not authorize a pending-only claimant later.
            self.owner = None;
        }
        true
    }
}

// H2 transport stays fixed at startup. A later H2 declaration participates
// in shared admission but does not detach the serving route manager.
pub(crate) fn is_redirect(gateway: &Gateway, protocol: &str) -> bool {
    matches!(
        HttpServiceDeclaration::from_gateway(gateway, protocol),
        Some(HttpServiceDeclaration::Redirect { .. })
    )
}

pub(crate) fn tls_mode(listener: &Listener) -> Option<GatewayTlsMode> {
    listener
        .protocol
        .eq_ignore_ascii_case("TLS")
        .then(|| listener.effective_tls_mode())
}

fn rejected(gateway: &Gateway) -> bool {
    let Some(status) = &gateway.spec.current_status else {
        return false;
    };
    let mut accepted = status.conditions.iter().flatten().filter(|c| c.type_ == "Accepted");
    gateway.spec.listeners.is_none()
        && accepted.next().is_some_and(|condition| {
            condition.status == "False" && condition.observed_generation == gateway.metadata.generation
        })
        && accepted.next().is_none()
}

/// Batch-local, including conflicted declarations that cannot currently serve.
#[derive(Default)]
pub(crate) struct Declarations<'a> {
    gateways: HashMap<String, &'a Gateway>,
    by_listener: HashMap<ListenerKey, HashMap<String, &'a Gateway>>,
}

impl<'a> Declarations<'a> {
    pub(crate) fn collect(gateways: impl Iterator<Item = &'a Gateway>) -> Self {
        let mut result = Self::default();
        for gateway in gateways {
            let name = gateway.key_name();
            for listener in gateway.spec.listeners.iter().flatten() {
                let key = ListenerKey::new(resolve_listener_addr(gateway, listener.port), &listener.protocol);
                result.by_listener.entry(key).or_default().insert(name.clone(), gateway);
            }
            result.gateways.insert(name, gateway);
        }
        result
    }
}
