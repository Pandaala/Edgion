//! Pure attachment facts for policy publication. No runtime store reads occur
//! while extracting or comparing these owned inputs.

use edgion_resources::resources::refs::plugin_attachment_fields::{HttpPluginAttachments, StreamPluginAttachment};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::plugins::runtime::gateway_api_filters::extension_ref::extension_ref_key;
#[cfg(test)]
use edgion_resources::constants::annotations::edgion as annotations;
use edgion_resources::resources::common::ParentReference;
use edgion_resources::resources::gateway::{ListenerPolicyDigest, RouteListenerGrant};
use edgion_resources::resources::http_route::RouteParentStatus;
use edgion_resources::resources::refs::route_fields::{GrpcRouteExtensionRefs, HttpRouteExtensionRefs};

use edgion_resources::{GRPCRoute, Gateway, HTTPRoute, HTTPRouteRule, ListenerKey, TCPRoute, TLSRoute, UDPRoute};
use kube::api::ObjectMeta;

use crate::plugins::stream::plugin_generation::StreamStages;
use crate::routes::common::{
    compile_listener_grants, filter_accepted_parent_refs, resolve_parent_refs, resolve_stream_plugin_store_key,
};
use crate::routes::http::delegation_build::child_accepted_keys;
use crate::runtime::matching::route::{check_allowed_routes, ResolvedParentRef};
use crate::runtime::store::listener_gateway_info::{
    gateway_listener_entries, http_attachment_keys, GatewayInfoIndex, ListenerEntry,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GatewayListener {
    pub port: i32,
    pub key: ListenerKey,
    pub name: String,
    pub hostname: Option<String>,
    pub entry: ListenerEntry,
}

#[derive(Clone, Debug)]
pub(crate) struct GatewayInput {
    cache_fingerprint: Option<[u8; 32]>,
    pub class_name: String,
    pub http_keys: Vec<String>,
    pub connection_key: Option<String>,
    pub listeners: Vec<GatewayListener>,
}

impl GatewayInput {
    pub(crate) fn from_gateway(gateway: &Gateway) -> Self {
        let http_keys = http_attachment_keys(HttpPluginAttachments::Gateway(gateway));
        let connection_key = resolve_stream_plugin_store_key(StreamPluginAttachment::Gateway(gateway));
        let listeners = gateway_listener_entries(gateway)
            .into_iter()
            .map(|(key, entry)| GatewayListener {
                port: entry.port,
                name: entry.info.listener_name.clone().expect("projected listener has a name"),
                hostname: entry.hostname.clone(),
                key,
                entry,
            })
            .collect();
        Self {
            cache_fingerprint: gateway_cache_fingerprint(gateway),
            class_name: gateway.spec.gateway_class_name.clone(),
            http_keys,
            connection_key,
            listeners,
        }
    }
    pub(super) fn same_response_cache_inputs(&self, other: &Self) -> bool {
        self.cache_fingerprint.is_some()
            && self.cache_fingerprint == other.cache_fingerprint
            && self.http_keys == other.http_keys
            && self.connection_key == other.connection_key
            && self.listeners.len() == other.listeners.len()
            && self.listeners.iter().zip(&other.listeners).all(|(left, right)| {
                let a = &left.entry.info;
                let b = &right.entry.info;
                a.require_sni_host_match.unwrap_or(false) == b.require_sni_host_match.unwrap_or(false)
                    && a.dns_lookup_family == b.dns_lookup_family
                    && a.dns_resolver_candidate == b.dns_resolver_candidate
            })
    }
}

fn serving_keypair_fingerprint(secret: &k8s_openapi::api::core::v1::Secret) -> Option<[u8; 32]> {
    use edgion_common::link_sys_core::fingerprint::FingerprintHasher;
    use edgion_resources::constants::secret_keys::tls::{CERT, KEY};

    let data = secret.data.as_ref()?;
    let mut digest = FingerprintHasher::new();
    digest.bytes(&data.get(CERT)?.0);
    digest.bytes(&data.get(KEY)?.0);
    Some(digest.finish())
}

/// Compare traffic inputs on the cold path. The store retains only the digest,
/// including when the Gateway carries resolved TLS identity material.
fn gateway_cache_fingerprint(gateway: &Gateway) -> Option<[u8; 32]> {
    use crate::tls::secret_data_fingerprint;
    use edgion_resources::resources::gateway::{
        gateway_listener_has_shared_policy_conflict, gateway_listener_is_explicitly_ineligible, GatewayTLSConfig,
    };
    use edgion_resources::resources::refs::gateway_tls_fields::GatewayTlsRefs;
    use sha2::{Digest, Sha256};

    let meta = &gateway.metadata;
    let spec = &gateway.spec;
    let references = GatewayTlsRefs::from_gateway(gateway);
    let backend_identity = references.backend_client().and_then(|field| {
        field
            .backend_client_material()
            .ok()?
            .material()
            .map(secret_data_fingerprint)
    });
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            &meta.uid,
            &meta.creation_timestamp,
            &meta.deletion_timestamp,
            &spec.gateway_class_name,
            &spec.resolved_inbound_proxy_protocol,
            spec.tls.as_ref().and_then(|tls| tls.frontend.as_ref()),
            backend_identity,
        ),
    )
    .ok()?;
    for listener in spec.listeners.iter().flatten() {
        let name = &listener.name;
        let tls = listener.tls.as_ref().map(
            |GatewayTLSConfig {
                 mode,
                 certificate_refs,
                 options,
                 resolved_certificate_refs,
                 frontend_validation,
                 resolved_frontend_ca_refs,
                 frontend_matcher_eligibility,
             }| {
                let certificates = resolved_certificate_refs.as_deref().map(|refs| {
                    refs.iter()
                        .map(|r| {
                            let secret = r
                                .secret
                                .as_ref()
                                .map(|s| (&s.metadata.name, &s.metadata.namespace, serving_keypair_fingerprint(s)));
                            (r.index, &r.source, &r.error, secret)
                        })
                        .collect::<Vec<_>>()
                });
                (
                    mode,
                    certificate_refs,
                    options,
                    certificates,
                    frontend_validation,
                    resolved_frontend_ca_refs,
                    frontend_matcher_eligibility,
                )
            },
        );
        serde_json::to_writer(
            &mut digest,
            &(
                name,
                &listener.protocol,
                edgion_resources::resources::gateway::HttpServiceDeclaration::from_gateway(gateway, &listener.protocol),
                edgion_resources::listener_key::resolve_listener_addr(gateway, listener.port),
                &listener.hostname,
                &listener.allowed_routes,
                tls,
                gateway_listener_is_explicitly_ineligible(gateway, name),
                gateway_listener_has_shared_policy_conflict(gateway, name),
            ),
        )
        .ok()?;
    }
    Some(digest.finalize().into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RouteKind {
    Http,
    Grpc,
    Tcp,
    Udp,
    Tls,
}

impl RouteKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Http => "HTTPRoute",
            Self::Grpc => "GRPCRoute",
            Self::Tcp => "TCPRoute",
            Self::Udp => "UDPRoute",
            Self::Tls => "TLSRoute",
        }
    }
}

#[derive(Clone, Debug)]
struct ListenerGrant {
    gateway_key: String,
    name: String,
    key: ListenerKey,
    policy: ListenerPolicyDigest,
}

#[derive(Clone, Debug)]
enum RouteAttachments {
    Granted(Vec<ListenerGrant>),
    Stream {
        parents: Vec<ResolvedParentRef>,
        listeners: HashSet<ListenerKey>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct RouteInput {
    pub namespace: String,
    pub kind: RouteKind,
    attachments: RouteAttachments,
    pub http_keys: HashSet<String>,
    pub stream_key: Option<String>,
    pub stages: StreamStages,
    /// Preserve the callback's original Arc for the admission source token.
    pub http_route: Option<Arc<HTTPRoute>>,
    /// A route-delegation child the Gateway accepts into at least one slot.
    /// It has no Gateway attachment of its own; its ExtensionRefs and rule
    /// admissions are published into every Gateway scope (spec §6.4).
    pub delegation_child: bool,
}

impl RouteInput {
    fn base(
        metadata: &ObjectMeta,
        kind: RouteKind,
        parents: Option<&[ParentReference]>,
        status: Option<&[RouteParentStatus]>,
        expected_controller: Option<&str>,
        listeners: Option<&[ListenerKey]>,
        grants: Option<&[RouteListenerGrant]>,
    ) -> Self {
        let namespace = metadata.namespace.as_deref().unwrap_or("default");
        let accepted =
            filter_accepted_parent_refs(parents, status, Some(namespace), expected_controller).unwrap_or_default();
        let listeners: HashSet<_> = listeners.unwrap_or_default().iter().cloned().collect();
        let attachments = match grants {
            Some(projected) => RouteAttachments::Granted(
                compile_listener_grants(&accepted, namespace, projected)
                    .into_iter()
                    .filter_map(|compiled| {
                        let grant = &projected[compiled.grant_index];
                        if !listeners.contains(&grant.attachment.listener_key) {
                            return None;
                        }
                        Some(ListenerGrant {
                            gateway_key: compiled.gateway_key,
                            name: grant.attachment.listener_name.clone(),
                            key: grant.attachment.listener_key.clone(),
                            policy: grant.policy_digest?,
                        })
                    })
                    .collect(),
            ),
            None => RouteAttachments::Stream {
                parents: resolve_parent_refs(&accepted, namespace),
                listeners,
            },
        };
        Self {
            namespace: namespace.to_owned(),
            kind,
            attachments,
            http_keys: HashSet::new(),
            stream_key: None,
            stages: StreamStages::default(),
            http_route: None,
            delegation_child: false,
        }
    }

    pub(crate) fn from_http(route: Arc<HTTPRoute>) -> Self {
        let mut input = Self::base(
            &route.metadata,
            RouteKind::Http,
            route.spec.parent_refs.as_deref(),
            route
                .spec
                .current_status
                .as_ref()
                .map(|status| status.parents.as_slice()),
            route.spec.resolved_status_controller.as_deref(),
            route.spec.resolved_listeners.as_deref(),
            Some(&route.spec.resolved_listener_grants),
        );
        if let Ok(references) = HttpRouteExtensionRefs::from_route(&route) {
            let rules: HashSet<_> = effective_http_rules(&route).map(|(index, _)| index).collect();
            input.http_keys.extend(
                references
                    .effective()
                    .filter(|field| rules.contains(&field.slot().rule()))
                    .filter_map(extension_ref_key),
            );
        }
        input.delegation_child = !child_accepted_keys(&route).is_empty();
        input.http_route = Some(route);
        input
    }

    pub(crate) fn from_grpc(route: &GRPCRoute) -> Self {
        let mut input = Self::base(
            &route.metadata,
            RouteKind::Grpc,
            route.spec.parent_refs.as_deref(),
            route
                .spec
                .current_status
                .as_ref()
                .map(|status| status.parents.as_slice()),
            route.spec.resolved_status_controller.as_deref(),
            route.spec.resolved_listeners.as_deref(),
            Some(&route.spec.resolved_listener_grants),
        );
        let invalid = route.spec.invalid_rule_indices.as_ref();
        if let Ok(references) = GrpcRouteExtensionRefs::from_route(route) {
            input.http_keys.extend(
                references
                    .effective()
                    .filter(|field| !invalid.is_some_and(|indices| indices.contains(&field.slot().rule())))
                    .filter_map(extension_ref_key),
            );
        }
        // Accepted GRPCRoute delegation children (middle levels included)
        // publish their ExtensionRefs into every Gateway scope (spec §6.4).
        input.delegation_child = !crate::routes::grpc::delegation_build::grpc_child_accepted_keys(route).is_empty();
        input
    }

    pub(crate) fn from_tcp(route: &TCPRoute) -> Self {
        let mut input = Self::base(
            &route.metadata,
            RouteKind::Tcp,
            route.spec.parent_refs.as_deref(),
            route
                .spec
                .current_status
                .as_ref()
                .map(|status| status.parents.as_slice()),
            route.spec.resolved_status_controller.as_deref(),
            route.spec.resolved_listeners.as_deref(),
            None,
        );
        input.stream_key = resolve_stream_plugin_store_key(StreamPluginAttachment::Tcp(route));
        input.stages.connection = true;
        input
    }

    pub(crate) fn from_udp(route: &UDPRoute) -> Self {
        let mut input = Self::base(
            &route.metadata,
            RouteKind::Udp,
            route.spec.parent_refs.as_deref(),
            route
                .spec
                .current_status
                .as_ref()
                .map(|status| status.parents.as_slice()),
            route.spec.resolved_status_controller.as_deref(),
            route.spec.resolved_listeners.as_deref(),
            None,
        );
        input.stream_key = resolve_stream_plugin_store_key(StreamPluginAttachment::Udp(route));
        input.stages.connection = true;
        input
    }

    pub(crate) fn from_tls(route: &TLSRoute) -> Self {
        let listeners: Vec<_> = route
            .spec
            .resolved_listeners
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|attachment| attachment.listener_key.clone())
            .collect();
        let mut input = Self::base(
            &route.metadata,
            RouteKind::Tls,
            route.spec.parent_refs.as_deref(),
            route
                .spec
                .current_status
                .as_ref()
                .map(|status| status.parents.as_slice()),
            route.spec.resolved_status_controller.as_deref(),
            Some(&listeners),
            None,
        );
        input.stream_key = resolve_stream_plugin_store_key(StreamPluginAttachment::Tls(route));
        input.stages.tls_route = true;
        input
    }

    /// Whether this route contributes to a scope serving `gateways`: an
    /// accepted delegation child contributes to every scope; any other route
    /// only through its own Gateway attachment.
    pub(crate) fn contributes_to(
        &self,
        gateways: &[(&String, &GatewayInput)],
        indices: &HashMap<ListenerKey, Arc<GatewayInfoIndex>>,
    ) -> bool {
        self.delegation_child
            || gateways
                .iter()
                .any(|(key, gateway)| self.attaches_to(key, gateway, indices))
    }

    /// Demand follows accepted parents and serving listener intersections.
    /// Request hostname matching remains the canonical route matcher's job.
    pub(crate) fn attaches_to(
        &self,
        gateway_key: &str,
        gateway: &GatewayInput,
        indices: &HashMap<ListenerKey, Arc<GatewayInfoIndex>>,
    ) -> bool {
        let allowed = |entry: &ListenerEntry, gateway_ns: &str| {
            check_allowed_routes(&entry.allowed_routes, &self.namespace, self.kind.as_str(), gateway_ns)
        };
        match &self.attachments {
            RouteAttachments::Granted(_) => self
                .granted_listeners(indices, |key| key == gateway_key)
                .next()
                .is_some(),
            RouteAttachments::Stream { parents, listeners } => parents.iter().any(|parent| {
                parent.gateway_key == gateway_key
                    && gateway.listeners.iter().any(|listener| {
                        listeners.contains(&listener.key)
                            && parent.section_name.as_ref().is_none_or(|name| name == &listener.name)
                            && allowed(&listener.entry, &parent.parent_ns)
                    })
            }),
        }
    }

    /// Direct, accepted HTTP/gRPC grants that still match live Listener policy.
    pub(super) fn granted_listeners<'a>(
        &'a self,
        indices: &'a HashMap<ListenerKey, Arc<GatewayInfoIndex>>,
        select: impl Fn(&str) -> bool + 'a,
    ) -> impl Iterator<Item = (&'a ListenerKey, &'a str)> {
        let grants = match &self.attachments {
            RouteAttachments::Granted(grants) => grants.as_slice(),
            RouteAttachments::Stream { .. } => &[],
        };
        grants.iter().filter_map(move |grant| {
            if !select(&grant.gateway_key) {
                return None;
            }
            let entry = indices
                .get(&grant.key)?
                .granted_listener(&grant.gateway_key, &grant.name, &grant.policy)?;
            check_allowed_routes(
                &entry.allowed_routes,
                &self.namespace,
                self.kind.as_str(),
                entry.info.namespace().unwrap_or("default"),
            )
            .then_some((&grant.key, grant.gateway_key.as_str()))
        })
    }
}

/// The servable rule sequence (authored rules minus `invalid_rule_indices`)
/// with original indices, exactly as HTTP route table construction sees it,
/// including native CORS rejection.
pub(crate) fn effective_http_rules(route: &HTTPRoute) -> impl Iterator<Item = (usize, &HTTPRouteRule)> {
    let invalid = route.spec.invalid_rule_indices.as_ref();
    route
        .spec
        .rules
        .as_ref()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(move |(index, rule)| {
            !invalid.is_some_and(|indices| indices.contains(index)) && rule.unsupported_cors_reason().is_none()
        })
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/publication/inputs_test.rs"]
mod tests;
