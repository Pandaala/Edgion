use crate::conf_sync::conf_client::ConfigClient;
use crate::observe::access_log::get_access_logger_unchecked;
use crate::observe::AccessLogger;
use crate::runtime::server::downstream_connections::ConnectionCounter;
use crate::runtime::server::downstream_h2::DownstreamH2Policy;
use crate::runtime::server::listener_builder;
use crate::runtime::server::proxy_protocol_policy::{
    get_global_proxy_protocol_policy_runtime, is_tcp_listener, RetainedBind,
};
use crate::runtime::store::get_listener_gateway_info_store;
use crate::runtime::store::listener_gateway_info::{is_listener_conflicted, ListenerGatewayInfoSnapshot};
use anyhow::{Context, Result};
use edgion_resources::listener_key::{resolve_listener_addr, ListenerKey};
use edgion_resources::resources::gateway::Listener;
use edgion_resources::resources::proxy_protocol::ResolvedInboundProxyProtocol;
use edgion_resources::resources::refs::gateway_class_fields::GatewayClassParametersRef;
use edgion_resources::{Gateway, GatewayClass, ResourceMeta};
use kube::ResourceExt;
use pingora_core::server::Server;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

pub struct GatewayBase {
    config_client: Arc<ConfigClient>,
    bind_ip: IpAddr,
}

/// Parse HTTP/2 enable flag from Gateway annotation.
/// Returns `true` if the annotation is absent or any value other than "false", "0", "no", "off".
/// Returns `false` for those falsy values (case-insensitive).
fn parse_enable_http2_annotation(gateway: &Gateway) -> bool {
    matches!(
        edgion_resources::resources::gateway::HttpServiceDeclaration::from_gateway(gateway, "HTTPS"),
        Some(edgion_resources::resources::gateway::HttpServiceDeclaration::Https { enable_http2: true })
    )
}

/// Resolve the class-owned target before querying startup configuration.
fn resolve_gateway_config_name(class: &GatewayClass, mut exists: impl FnMut(&str) -> bool) -> Result<Option<String>> {
    let Some(reference) = GatewayClassParametersRef::from_class(class)? else {
        return Ok(None);
    };
    let name = reference.target().name();
    if !exists(name) {
        anyhow::bail!("referenced EdgionGatewayConfig not found");
    }
    Ok(Some(name.to_owned()))
}

/// A class may become constructible before the Controller has reprocessed all
/// its Gateways. Pin one resolution per class for this exact startup attempt.
pub(crate) struct StartupGateways {
    inventory: Arc<ListenerGatewayInfoSnapshot>,
    gateways: Vec<Gateway>,
    configs: HashMap<String, Result<Option<String>>>,
}

impl StartupGateways {
    fn capture(
        inventory: Arc<ListenerGatewayInfoSnapshot>,
        gateways: Vec<Gateway>,
        mut resolve: impl FnMut(&str) -> Result<Option<String>>,
    ) -> Option<Self> {
        let mut configs = HashMap::new();
        for gateway in &gateways {
            let class = &gateway.spec.gateway_class_name;
            let config = configs.entry(class.clone()).or_insert_with(|| resolve(class));
            if config.is_ok() && gateway.spec.shared_listener_admission_pending {
                return None;
            }
        }
        Some(Self {
            inventory,
            gateways,
            configs,
        })
    }

    pub(crate) async fn load(client: &ConfigClient) -> Result<Self> {
        Self::wait_for_admission(|| {
            // GatewayHandler scopes this list and publishes each batch under one
            // write lock. The raw client cache may still have an unprocessed delta.
            let inventory = get_listener_gateway_info_store().snapshot();
            let gateways = crate::runtime::store::get_global_gateway_store().read().list_gateways();
            // The scoped store may already contain a new batch while its
            // inventory is still pending. Retry before freezing any services.
            if get_global_proxy_protocol_policy_runtime().publication_pending() {
                return None;
            }
            Self::capture(inventory, gateways, |name| {
                let class = client.get_gateway_class(name).context("GatewayClass not found")?;
                resolve_gateway_config_name(&class, |target| client.get_edgion_gateway_config(target).is_some())
            })
        })
        .await
    }

    async fn wait_for_admission(mut capture: impl FnMut() -> Option<Self>) -> Result<Self> {
        // Bound only the late-dependency window. Permanently missing classes
        // and targets are skipped as usual, without delaying healthy Gateways.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(snapshot) = capture() {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .context("Timed out waiting for shared listener admission after GatewayClass configuration became available")
    }
}

impl GatewayBase {
    pub fn new(config_client: Arc<ConfigClient>, bind_ip: Option<IpAddr>) -> Self {
        Self {
            config_client,
            bind_ip: bind_ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        }
    }

    /// Get the access logger
    fn get_access_logger(&self) -> Arc<AccessLogger> {
        get_access_logger_unchecked().clone()
    }

    /// Configure listeners on Pingora server for all Gateway resources.
    ///
    /// This method:
    /// 1. Uses the pinned GatewayClass resolution for each Gateway.
    /// 2. For each listener in the Gateway, adds it to the Pingora server.
    ///
    /// # Startup invariant
    ///
    /// Callers must ensure `GatewayHandler::full_set` has already populated
    /// `GatewayStore` and `ListenerGatewayInfoStore` before invoking this
    /// method. This is enforced by `cli/mod.rs` step 18 (`wait_for_ready`),
    /// which blocks until the gateway cache's `reset()` has synchronously
    /// driven `full_set` (`cache_data.rs::CacheData::reset`).
    pub(crate) fn configure_listeners(
        &self,
        pingora_server: &mut Server,
        snapshot: StartupGateways,
        downstream_h2_policy: &DownstreamH2Policy,
        downstream_connections: &Arc<ConnectionCounter>,
    ) -> Result<()> {
        let StartupGateways {
            inventory,
            gateways,
            configs,
        } = snapshot;
        let policy_runtime = get_global_proxy_protocol_policy_runtime();
        let startup = policy_runtime
            .prepare_startup(gateways.iter())
            .context("inbound PROXY protocol startup preflight failed")?;

        if gateways.is_empty() {
            policy_runtime.freeze_selected(startup, Default::default())?;
            // The cache is marked ready as soon as the first gRPC list response arrives,
            // regardless of item count, so reaching this branch means the controller pushed
            // zero Gateways. Surface the sibling cache counts so the operator can tell
            // "controller never synced anything" from "controller synced but no Gateway CRs
            // matched its class/namespace scope".
            let gateway_class_count = self.config_client.list_gateway_classes().data.len();
            let edgion_gateway_config_count = self.config_client.list_edgion_gateway_configs().data.len();
            tracing::warn!(
                gateway_classes = gateway_class_count,
                edgion_gateway_configs = edgion_gateway_config_count,
                "No Gateway resources synced from controller; starting without data-plane listeners"
            );
            return Ok(());
        }

        tracing::info!("Configuring {} Gateway resources", gateways.len());

        // Get ServerConf Arc from pingora_server for listener creation.
        // GatewayStore and ListenerGatewayInfoStore are already populated by
        // GatewayHandler::full_set (see the method-level startup invariant).
        let server_conf_arc = pingora_server.configuration.clone();
        let mut offload_budget = listener_builder::TlsOffloadBudget::new(&server_conf_arc)?;

        // Collect only constructible candidates. Admitted declarations take
        // precedence over native readiness failures, whose sockets still permit
        // certificate recovery when no admitted service owns the key.
        let mut candidates = Vec::new();

        // Process each Gateway and configure listeners
        for gateway in gateways.iter() {
            let gateway_class_name = &gateway.spec.gateway_class_name;
            let config = configs
                .get(gateway_class_name)
                .context("Missing startup class resolution")?;
            let egc = match config {
                Ok(name) => crate::config::bind_gateway_config(name.as_deref()),
                Err(error) => {
                    tracing::warn!(
                        gateway = %gateway.key_name(),
                        gateway_class = %gateway_class_name,
                        "{error}, skipping Gateway"
                    );
                    continue;
                }
            };

            // Process listeners for this Gateway
            if let Some(listeners) = &gateway.spec.listeners {
                let gateway_bind_ip =
                    edgion_resources::listener_key::gateway_local_bind_ip(gateway).with_context(|| {
                        format!(
                            "Gateway '{}' has an invalid edgion.io/local-bind-ip annotation",
                            gateway.key_name()
                        )
                    })?;
                tracing::info!(
                    "Processing gateway {} with {} listeners",
                    gateway.name_any(),
                    listeners.len()
                );

                // Prepare gateway metadata
                let gateway_namespace = gateway.metadata.namespace.clone();
                let gateway_name = gateway.name_any();

                // Extract gateway annotations (convert BTreeMap to HashMap)
                let gateway_annotations = gateway
                    .metadata
                    .annotations
                    .clone()
                    .map(|btree| btree.into_iter().collect::<std::collections::HashMap<_, _>>())
                    .unwrap_or_default();

                // Parse HTTP/2 setting from Gateway annotation
                let enable_http2 = parse_enable_http2_annotation(gateway);

                if !enable_http2 {
                    tracing::info!(
                        gateway = %gateway.key_name(),
                        "HTTP/2 disabled via annotation"
                    );
                }

                for listener in listeners {
                    let Some(native_fallback) = startup_listener_priority(gateway, listener) else {
                        continue;
                    };
                    let addr = resolve_listener_addr(gateway, listener.port);
                    let listener_key = ListenerKey::new(addr, &listener.protocol);
                    if startup.prepared.is_blocked(&listener_key) {
                        continue;
                    }
                    tracing::info!(
                        "  Listener: name={}, protocol={}, port={}",
                        listener.name,
                        listener.protocol,
                        listener.port
                    );

                    let context = listener_builder::ListenerContext {
                        gateway_namespace: gateway_namespace.clone(),
                        gateway_name: gateway_name.clone(),
                        gateway_key: gateway.key_name(),
                        listener: listener.clone(),
                        listener_key: listener_key.clone(),
                        bind_ip: gateway_bind_ip.unwrap_or(self.bind_ip),
                        access_logger: self.get_access_logger(),
                        egc: Arc::clone(&egc),
                        server_conf: server_conf_arc.clone(),
                        downstream_h2_policy: downstream_h2_policy.clone(),
                        downstream_connections: Arc::clone(downstream_connections),
                        enable_http2,
                        gateway_annotations: gateway_annotations.clone(),
                        proxy_protocol_policy: if is_tcp_listener(listener) {
                            startup.prepared.get(&listener_key).cloned().ok_or_else(|| {
                                anyhow::anyhow!(
                                    "Gateway '{}' listener '{}' has no prepared inbound PROXY protocol policy",
                                    gateway.key_name(),
                                    listener.name
                                )
                            })?
                        } else {
                            Default::default()
                        },
                        proxy_protocol_source: match &gateway.spec.resolved_inbound_proxy_protocol {
                            ResolvedInboundProxyProtocol::Ready {
                                listener_names, source, ..
                            } if listener_names.contains(&listener.name) => Some(*source),
                            _ => None,
                        },
                    };

                    candidates.push(StartupCandidate {
                        context,
                        inherited: gateway_bind_ip.is_none(),
                        fallback_addr: native_fallback.then_some(addr),
                    });
                }
            }
        }

        let StartupSelection {
            contexts: selected,
            retained,
        } = select_startup_listener_contexts(candidates)?;
        policy_runtime.freeze_selected(startup, retained)?;
        // UDP construction binds immediately. Reject unsupported protocols before
        // constructing any service, even when its listener was selected first.
        for context in &selected {
            let listener = &context.listener;
            if !is_tcp_listener(listener) && !listener.protocol.eq_ignore_ascii_case("UDP") {
                return Err(listener_builder::unsupported_protocol(&listener.protocol));
            }
        }
        let listener_count = selected.len();
        let tcp = crate::routes::tcp::get_global_tcp_route_managers();
        let _guard = tcp.lock_rebuild();
        Self::register_startup_listeners(&inventory, &gateways, &selected)?;
        for context in selected {
            listener_builder::add_listener(pingora_server, context, &mut offload_budget)?;
        }
        tracing::info!(listener_count, "Gateway listeners configured");
        Ok(())
    }

    /// Called under the TCP rebuild lock before installing any service.
    fn register_startup_listeners(
        inventory: &ListenerGatewayInfoSnapshot,
        gateways: &[Gateway],
        selected: &[listener_builder::ListenerContext],
    ) -> Result<()> {
        let sources: HashMap<_, _> = gateways.iter().map(|gateway| (gateway.key_name(), gateway)).collect();
        let mut bindings = HashMap::new();
        for context in selected {
            let gateway = sources.get(&context.gateway_key).context("Missing startup Gateway")?;
            if crate::runtime::store::binding::is_redirect(gateway, &context.listener.protocol) {
                continue;
            }
            let binding = crate::runtime::store::binding::ListenerBinding::new(
                context.socket_addr(),
                gateway,
                &context.listener,
            )?;
            bindings.insert(context.listener_key.clone(), binding);
        }
        inventory.register(bindings)?;
        crate::plugins::publication::global_publisher().bind_listener_configs(
            selected
                .iter()
                .map(|context| {
                    (
                        context.listener_key.clone(),
                        context.egc.target_name().map(str::to_owned),
                    )
                })
                .collect(),
            |name, key| {
                sources
                    .get(name)
                    .is_some_and(|gateway| inventory.admits_bind(key, gateway))
            },
        );
        Ok(())
    }
}

fn startup_listener_priority(gateway: &Gateway, listener: &Listener) -> Option<bool> {
    use edgion_resources::resources::gateway::{
        gateway_listener_has_shared_policy_conflict, gateway_listener_is_explicitly_ineligible,
    };
    let listener_name = &listener.name;
    if listener.has_unsupported_tls_mode()
        || gateway_listener_has_shared_policy_conflict(gateway, listener_name)
        || is_listener_conflicted(gateway, listener_name)
    {
        return None;
    }
    Some(gateway_listener_is_explicitly_ineligible(gateway, listener_name))
}

struct StartupSelection {
    contexts: Vec<listener_builder::ListenerContext>,
    retained: BTreeMap<ListenerKey, RetainedBind>,
}

struct StartupCandidate {
    context: listener_builder::ListenerContext,
    inherited: bool,
    fallback_addr: Option<SocketAddr>,
}

// Admitted candidates retain Controller precedence. Between native failures,
// reserve the service that can recover when certificate material arrives.
// Cache iteration order is not stable across replicas.
fn fallback_order(candidate: &StartupCandidate) -> Option<(bool, &str, &str)> {
    use edgion_resources::resources::gateway::{FrontendCAResolutionError, ServingCertificateResolutionError};
    candidate.fallback_addr?;
    let context = &candidate.context;
    let listener = &context.listener;
    let missing_certificate = listener.tls.as_ref().is_some_and(|tls| {
        tls.resolved_certificate_refs
            .iter()
            .flatten()
            .any(|reference| reference.error == Some(ServingCertificateResolutionError::NotFound))
            || tls
                .resolved_frontend_ca_refs
                .iter()
                .flatten()
                .any(|reference| reference.error == Some(FrontendCAResolutionError::NotFound))
    });
    Some((!missing_certificate, &context.gateway_key, &listener.name))
}

struct SelectedSocket {
    egc: Arc<crate::config::GatewayConfigHandle>,
    addr: SocketAddr,
    tls_mode: Option<edgion_resources::resources::gateway::GatewayTlsMode>,
    udp: bool,
    inherited: bool,
}

fn select_startup_listener_contexts(mut candidates: Vec<StartupCandidate>) -> Result<StartupSelection> {
    candidates.sort_by(|left, right| fallback_order(left).cmp(&fallback_order(right)));
    let mut bound_listeners: HashMap<ListenerKey, SelectedSocket> = HashMap::new();
    let mut selected = Vec::new();
    let mut retained = BTreeMap::<ListenerKey, RetainedBind>::new();
    for StartupCandidate {
        fallback_addr,
        inherited,
        context,
    } in candidates
    {
        let socket_addr = context.socket_addr();
        let is_udp = context.listener.protocol.eq_ignore_ascii_case("UDP");
        let tls_mode = crate::runtime::store::binding::tls_mode(&context.listener);
        if let Some(previous) = bound_listeners.get(&context.listener_key) {
            anyhow::ensure!(
                previous.addr == socket_addr,
                "Gateway '{}' listener '{}' shares logical listener '{}' but binds {} instead of {}",
                context.gateway_key,
                context.listener.name,
                context.listener_key,
                socket_addr,
                previous.addr
            );
            anyhow::ensure!(
                previous.inherited == inherited,
                "Listener '{}' mixes inherited and explicit bind addresses on {}",
                context.listener_key,
                socket_addr
            );
            anyhow::ensure!(
                fallback_addr.is_some() || previous.tls_mode == tls_mode,
                "Listener '{}' mixes TLS termination modes",
                context.listener_key
            );
            // bind_gateway_config interns one handle per target, including built-in defaults.
            if !Arc::ptr_eq(&previous.egc, &context.egc) {
                if fallback_addr.is_some() {
                    continue;
                }
                anyhow::bail!(
                    "Listener '{}' has incompatible EdgionGatewayConfig targets",
                    context.listener_key
                );
            }
            if let Some(bind) = retained.get_mut(&context.listener_key) {
                bind.co_owners.insert(context.gateway_key.clone());
            }
            tracing::info!(gateway = %context.gateway_key, listener = %context.listener.name,
                key = %context.listener_key, "Listener skipped - already bound (routes served via global table)");
            continue;
        }
        if let Some((previous_key, previous)) = bound_listeners
            .iter()
            .find(|(_, previous)| socket_bindings_overlap(previous.addr, previous.udp, socket_addr, is_udp))
        {
            // Native readiness failures (e.g. a missing Secret) do not participate
            // in shared admission. Yield only on the same logical AND physical
            // endpoint. Wildcard overlaps and inconsistent bind representations
            // remain startup errors, regardless of map iteration order.
            if previous.addr == socket_addr
                && previous.inherited == inherited
                && is_tcp_listener(&context.listener)
                && previous_key.protocol() != context.listener_key.protocol()
                && fallback_addr.is_some_and(|addr| ListenerKey::new(addr, previous_key.protocol()) == *previous_key)
            {
                continue;
            }
            anyhow::bail!(
                "Gateway '{}' listener '{}' binds {} which overlaps listener '{}' on {}",
                context.gateway_key,
                context.listener.name,
                socket_addr,
                previous_key,
                previous.addr
            );
        }
        bound_listeners.insert(
            context.listener_key.clone(),
            SelectedSocket {
                egc: Arc::clone(&context.egc),
                addr: socket_addr,
                tls_mode,
                udp: is_udp,
                inherited,
            },
        );
        if is_tcp_listener(&context.listener) {
            retained.insert(
                context.listener_key.clone(),
                RetainedBind::new(context.gateway_key.clone(), socket_addr),
            );
        }
        selected.push(context);
    }
    Ok(StartupSelection {
        contexts: selected,
        retained,
    })
}

pub(super) fn socket_bindings_overlap(
    previous: SocketAddr,
    previous_udp: bool,
    current: SocketAddr,
    current_udp: bool,
) -> bool {
    if previous_udp != current_udp || previous.port() != current.port() {
        return false;
    }
    let normalized = |ip: IpAddr| match ip {
        IpAddr::V6(ipv6) => ipv6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(ipv6)),
        other => other,
    };
    match (normalized(previous.ip()), normalized(current.ip())) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a == b || a.is_unspecified() || b.is_unspecified(),
        (IpAddr::V6(a), IpAddr::V6(b)) => a == b || a.is_unspecified() || b.is_unspecified(),
        // Pingora leaves IPV6_V6ONLY at the OS default. An IPv6 wildcard may
        // also claim IPv4, so reject that pairing until socket options fix it.
        (IpAddr::V6(a), IpAddr::V4(_)) | (IpAddr::V4(_), IpAddr::V6(a)) => a.is_unspecified(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/server/base_test.rs"]
mod tests;
