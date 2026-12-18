//! Gateway API and Edgion annotation constants

/// Edgion-specific annotations
pub mod edgion {
    use std::collections::BTreeMap;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Category {
        Operator,
        Prefix,
        Internal,
        Test,
    }

    struct Annotation {
        key: &'static str,
        category: Category,
        kinds: &'static [&'static str],
    }

    /// Borrow an operator annotation only from a registered resource type.
    ///
    /// ```compile_fail
    /// use edgion_resources::{HTTPRoute, constants::annotations::edgion::{key, ReadAnnotation}};
    /// fn misplaced(route: &HTTPRoute) {
    ///     route.annotation(key::ENABLE_HTTP2);
    /// }
    /// ```
    pub trait ReadAnnotation<K> {
        fn annotation(&self, key: K) -> Option<&str>;
    }

    macro_rules! define_annotations {
        (@owner Service) => { k8s_openapi::api::core::v1::Service };
        (@owner $kind:ident) => { crate::$kind };
        (@reader $name:ident, Operator, [$($kind:ident),+]) => {
            #[allow(non_camel_case_types)]
            pub struct $name;
            $(
                impl super::ReadAnnotation<$name> for define_annotations!(@owner $kind) {
                    #[inline]
                    fn annotation(&self, _: $name) -> Option<&str> {
                        self.metadata.annotations.as_ref()?.get(super::$name).map(String::as_str)
                    }
                }
            )+
        };
        (@reader $name:ident, $category:ident, [$($kind:ident),*]) => {};
        (@scope Internal, [$($kind:ident),*]) => { &[$(stringify!($kind)),*] };
        (@scope Test, [$($kind:ident),*]) => { &[$(stringify!($kind)),*] };
        // Operator-facing keys require at least one real resource kind.
        (@scope $category:ident, [$($kind:ident),+]) => {
            &[$(crate::resource::kind::ResourceKind::$kind.as_str()),+]
        };
        ($($(#[$doc:meta])* $name:ident => $key:literal, $category:ident, [$($kind:ident),*];)*) => {
            $($(#[$doc])* pub const $name: &str = $key;)*
            /// Zero-sized keys for typed operator annotation reads.
            pub mod key {
                $(define_annotations!(@reader $name, $category, [$($kind),*]);)*
            }
            const REGISTRY: &[Annotation] = &[
                $(Annotation {
                    key: $name,
                    category: Category::$category,
                    kinds: define_annotations!(@scope $category, [$($kind),*]),
                },)*
            ];
        };
    }

    define_annotations! {
        /// Reserved Controller-resolved transport marker for ConfigMap CA material.
        /// Ordinary fetched Secrets have this marker removed before embedding.
        CONTROLLER_CA_SOURCE => "edgion.io/controller-ca-source", Internal, [Secret];
        /// Gateway-local traffic socket IP, independent of Gateway API external addresses.
        LOCAL_BIND_IP => "edgion.io/local-bind-ip", Operator, [Gateway];
        /// Service annotation naming the Gateway whose external address it serves.
        /// The value is `namespace/name`; the matching Gateway UID is required too.
        GATEWAY_SERVICE_REF => "edgion.io/gateway-service-ref", Operator, [Service];
        /// Service annotation binding an ingress Service to one Gateway instance.
        GATEWAY_SERVICE_UID => "edgion.io/gateway-service-uid", Operator, [Service];
        /// Gateway annotation requiring its UID-bound dedicated ingress Service.
        DEDICATED_GATEWAY_INSTANCE => "edgion.io/dedicated-gateway-instance", Operator, [Gateway];
        /// Enable HTTP/2 support on the listener
        ENABLE_HTTP2 => "edgion.io/enable-http2", Operator, [Gateway];
        /// Enable automatic HTTP to HTTPS redirect
        HTTP_TO_HTTPS_REDIRECT => "edgion.io/http-to-https-redirect", Operator, [Gateway];
        /// Target port for HTTPS redirect
        HTTPS_REDIRECT_PORT => "edgion.io/https-redirect-port", Operator, [Gateway];
        /// Expose mTLS client certificate info to plugin layer via TLS digest extension
        EXPOSE_CLIENT_CERT => "edgion.io/expose-client-cert", Operator, [EdgionTls];

        /// Proxy Protocol version to send to upstream.
        /// Value: "v2" to enable PP2.
        PROXY_PROTOCOL => "edgion.io/proxy-protocol", Operator, [TLSRoute];

        /// Strict JSON configuration for inbound PROXY protocol parsing on a
        /// Gateway. This is unrelated to [`PROXY_PROTOCOL`], which configures the
        /// outbound Gateway-to-upstream direction.
        INBOUND_PROXY_PROTOCOL => "edgion.io/inbound-proxy-protocol", Operator, [Gateway];

        /// Per-route opt-out / opt-in for upstream path forwarding view.
        /// Three-state on HTTPRoute.metadata.annotations:
        ///   "true"  — force raw forward (overrides global forward_normalized_path / region_route default)
        ///   "false" — force normalized forward (overrides region_route's preserve_raw_path)
        ///   absent  — fall through to default flow
        /// Invalid values are logged at INFO and treated as absent.
        FORWARD_RAW_PATH => "edgion.io/forward-raw-path", Operator, [HTTPRoute];

        /// Max upstream connect retries for TLSRoute.
        /// Value: unsigned integer string (default: 2 attempts).
        /// Gateway API TLSRoute has no retry spec, so this is Edgion-specific.
        MAX_CONNECT_RETRIES => "edgion.io/max-connect-retries", Operator, [TLSRoute];

        /// Per-route opt-in to retry non-idempotent methods (POST/PATCH/CONNECT,
        /// and all gRPC since it is POST at the HTTP layer) on the reused-connection
        /// retry path. Two-state on HTTPRoute/GRPCRoute.metadata.annotations:
        ///   "true"  — allow the reused-connection retry to replay a non-idempotent
        ///             request body (matches the pre-guard behavior).
        ///   absent / other — keep the safe default: a reused keepalive connection
        ///             reset mid-request is NOT retried for non-idempotent methods,
        ///             because replaying the buffered body risks a silent duplicate
        ///             mutation. Idempotent methods (GET/HEAD/PUT/DELETE/OPTIONS/
        ///             TRACE) are unaffected and still retried.
        /// Invalid values are logged at INFO and treated as absent (safe default).
        /// The Gateway API HTTPRouteRetry CRD is a standard structural schema that
        /// prunes unknown fields, so this knob lives in an annotation rather than a
        /// new spec field.
        RETRY_NON_IDEMPOTENT => "edgion.io/retry-non-idempotent", Operator, [HTTPRoute, GRPCRoute];

        /// RequestMirror tuning annotations on HTTPRoute.metadata.annotations,
        /// applied to every RequestMirror filter under the route. These knobs live
        /// in annotations rather than on `HTTPRequestMirrorFilter` because the
        /// vendored Gateway API CRD is a structural schema that silently prunes
        /// undeclared filter fields in K8s conf-center mode. Invalid values are
        /// logged at INFO and fall back to the field default.
        ///
        /// Connection timeout for the mirror backend, in milliseconds
        /// (default: 1000).
        MIRROR_CONNECT_TIMEOUT_MS => "edgion.io/mirror-connect-timeout-ms", Operator, [HTTPRoute];
        /// Write/send timeout for the mirror backend, in milliseconds
        /// (default: 1000).
        MIRROR_WRITE_TIMEOUT_MS => "edgion.io/mirror-write-timeout-ms", Operator, [HTTPRoute];
        /// Max milliseconds to wait for channel space when the mirror body channel
        /// is full before abandoning the mirror (default: 0 = abandon immediately;
        /// the gateway clamps values above 1000).
        MIRROR_CHANNEL_FULL_TIMEOUT_MS => "edgion.io/mirror-channel-full-timeout-ms", Operator, [HTTPRoute];
        /// Max number of body chunks buffered for the mirror when it is slower
        /// than the main request (default: 5; range: 1..=1024).
        MIRROR_MAX_BUFFERED_CHUNKS => "edgion.io/mirror-max-buffered-chunks", Operator, [HTTPRoute];
        /// Maximum retained body bytes per mirror (default: 1MiB; range: 1B..=1GiB).
        MIRROR_MAX_BUFFERED_BYTES => "edgion.io/mirror-max-buffered-bytes", Operator, [HTTPRoute];
        /// Whether the mirror emits a dedicated mirror-log line: "true" / "false"
        /// (default: true).
        MIRROR_LOG => "edgion.io/mirror-log", Operator, [HTTPRoute];
        /// Max concurrent mirror tasks per plugin instance (default: 1024;
        /// range: 1..=65536), subject to the shared process limit.
        MIRROR_MAX_CONCURRENT => "edgion.io/mirror-max-concurrent", Operator, [HTTPRoute];

        /// Idle seconds before the first TCP keepalive probe on L4 upstream
        /// connections. Presence of this annotation (parsed to a positive integer)
        /// is the enablement trigger for upstream keepalive; absent = disabled.
        /// Value: integer seconds, clamped to 1-7200.
        TCP_KEEPALIVE_TIME => "edgion.io/tcp-keepalive-time", Operator, [TCPRoute, TLSRoute];

        /// Seconds between TCP keepalive probes on L4 upstream connections.
        /// Only applied when `TCP_KEEPALIVE_TIME` is set. Value: integer seconds,
        /// clamped to 1-75; absent = 75 (OS default).
        TCP_KEEPALIVE_INTERVAL => "edgion.io/tcp-keepalive-interval", Operator, [TCPRoute, TLSRoute];

        /// Number of failed TCP keepalive probes before the upstream connection is
        /// considered dead. Only applied when `TCP_KEEPALIVE_TIME` is set.
        /// Value: integer, clamped to 1-20; absent = 9 (OS default).
        TCP_KEEPALIVE_PROBES => "edgion.io/tcp-keepalive-probes", Operator, [TCPRoute, TLSRoute];

        /// Controller-written UID of the EdgionAcme that issued a TLS Secret.
        ACME_RESOURCE_UID => "edgion.io/acme-resource-uid", Internal, [Secret];

        /// Sync version injected by gateway after gRPC sync.
        /// Used for correlating data-plane logs with control-plane events.
        SYNC_VERSION => "edgion.io/sync-version", Internal, [];

        // ========== Test metrics annotations ==========
        /// Test identifier for metrics filtering
        /// Example: edgion.io/metrics-test-key: "lb-test-001"
        METRICS_TEST_KEY => "edgion.io/metrics-test-key", Test, [];
        /// Test type for metrics collection (lb/retry/latency)
        /// Example: edgion.io/metrics-test-type: "lb"
        METRICS_TEST_TYPE => "edgion.io/metrics-test-type", Test, [];

        /// Reference an EdgionStreamPlugins resource for TCP-level connection filtering.
        /// Use a local name. L4 routes may also qualify it with their own namespace.
        EDGION_STREAM_PLUGINS => "edgion.io/edgion-stream-plugins", Operator, [Gateway, TCPRoute, TLSRoute, UDPRoute];

        /// Per-Gateway override for SNI-Host mismatch detection (421 Misdirected Request).
        /// When global `requireSniHostMatch` is false, set this to "true" on a Gateway
        /// to enable listener-level 421 detection for that Gateway's HTTPS listeners.
        REQUIRE_SNI_HOST_MATCH => "edgion.io/require-sni-host-match", Operator, [Gateway];

        /// Prefix for operator-defined log labels on resources whose handshake layer
        /// has no plugin chain and no `logging()` stage to hook an `AccessLogExtern`
        /// declaration onto. Any `metadata.annotations` or `metadata.labels` entry
        /// whose key starts with this prefix contributes `<suffix> = <value>` to the
        /// resource's `rsc.labels` in the TLS log.
        /// Example: `edgion.io/log-label.tenant: internal` -> label `tenant=internal`.
        /// Supported on EdgionTls and TLSRoute. HTTPRoute/GRPCRoute log projection is
        /// declared via `AccessLogExtern` instead (see `resources::edgion_plugins`).
        LOG_LABEL_PREFIX => "edgion.io/log-label.", Prefix, [TLSRoute, EdgionTls];

        /// Reference EdgionPlugins resources to run for every request on this Gateway
        /// (L7, before route-level plugins). Value: comma/space-separated "namespace/name"
        /// list (bare names and explicit references must resolve in the Gateway namespace).
        EDGION_PLUGINS => "edgion.io/edgion-plugins", Operator, [Gateway];

        /// Per-Service DNS resolution mode for an `ExternalName` Service backend.
        /// Value: `gateway` | `system` | `controller` (see `DnsResolutionMode`).
        /// - `gateway`: the Gateway resolves in the background and publishes the
        ///   full address set as a Gateway-local EndpointSlice.
        /// - `system`: the Gateway asks the OS resolver per request / connection.
        /// - `controller`: the Controller resolves and publishes the endpoints; the
        ///   Gateway reads only those (no fallback to Gateway resolution).
        ///
        /// Set on a Service. Absent: the EGC `dnsResolver.endpointTable` default
        /// (`gateway` when true, `system` when false). Invalid values fail closed.
        DNS_RESOLUTION_MODE => "edgion.io/dns-resolution-mode", Operator, [Service];

        /// Backend DNS family override: ipv4Only, ipv6Only, or all. On a Service it
        /// applies to that `ExternalName` backend; on a Gateway it applies only to
        /// AI endpoints and external jumps (an `ExternalName` inherits Service ->
        /// EGC -> ipv4Only in `gateway`/`system` mode, Service -> Controller config
        /// -> ipv4Only in `controller` mode). Absence inherits; invalid values fail
        /// DNS dispatch closed.
        DNS_LOOKUP_FAMILY => "edgion.io/dns-lookup-family", Operator, [Gateway, Service];

        /// Inline standard-DNS resolver override. Value: a comma/space-separated
        /// server list (`ip[:port]`). On a Service it selects the resolver of a
        /// `gateway`- or `controller`-mode `ExternalName` (`system` mode always uses
        /// the OS resolver); on a Gateway it applies only to AI endpoints and
        /// external jumps. Mutually exclusive with `DNS_RESOLVER_REF`.
        DNS_RESOLVER => "edgion.io/dns-resolver", Operator, [Gateway, Service];

        /// httpdns LinkSys resolver override. Value: `namespace/name` (explicit
        /// namespace required; bare names are rejected). Same scope as
        /// `DNS_RESOLVER`. Mutually exclusive with `DNS_RESOLVER`.
        DNS_RESOLVER_REF => "edgion.io/dns-resolver-ref", Operator, [Gateway, Service];

        LEADER_LABEL_WRITE_ID_ANNOTATION => "edgion.io/leader-label-write-id", Internal, [Pod];
        LEADER_TERM_ANNOTATION => "edgion.io/leader-term", Internal, [Lease];
        CONSUMER_UID_ANNOTATION => "edgion.io/credential-consumer-uid", Internal, [Secret];
        SOURCE_UID_ANNOTATION => "edgion.io/credential-source-uid", Internal, [Secret];
        SOURCE_GENERATION_ANNOTATION => "edgion.io/credential-source-generation", Internal, [Secret];
        VALID_UNTIL_ANNOTATION => "edgion.io/credential-valid-until", Internal, [Secret];
        BINDING_REVISION_ANNOTATION => "edgion.io/credential-binding-revision", Internal, [Secret];
        ANNOTATION_CONSUMER_NAME => "edgion.io/credential-consumer-name", Internal, [Secret];
        ANNOTATION_CONSUMER_GENERATION => "edgion.io/credential-consumer-generation", Internal, [Secret];
        ANNOTATION_SOURCE_NAME => "edgion.io/credential-source-name", Internal, [Secret];
        ANNOTATION_PUBLICATION_GENERATION => "edgion.io/credential-publication-generation", Internal, [Secret];
        ANNOTATION_SOURCE_INPUT_REVISION => "edgion.io/credential-source-input-revision", Internal, [Secret];
        ANNOTATION_ISSUED_AT => "edgion.io/credential-issued-at", Internal, [Secret];
        ANNOTATION_LEADER_TERM => "edgion.io/credential-leader-term", Internal, [Secret];
        HOSTNAME_RESOLUTION => "edgion.io/hostname-resolution", Internal, [HTTPRoute, GRPCRoute];
        SKIP_LOAD_VALIDATION => "edgion.io/skip-load-validation", Test, [];
        FORCE_SYNC => "edgion.io/force-sync", Test, [Secret];
    }

    /// Exact source kind carried by [`CONTROLLER_CA_SOURCE`].
    pub const CONTROLLER_CA_SOURCE_CONFIG_MAP: &str = "ConfigMap";

    /// Advisory diagnostics for Edgion metadata annotations. Never include
    /// values or unbounded free-form keys from non-Kubernetes sources.
    pub fn annotation_issues(kind: &str, annotations: &BTreeMap<String, String>) -> Vec<String> {
        const MAX_ISSUES: usize = 10;
        let mut issues = Vec::new();
        let mut omitted = 0;
        for (key, value) in annotations {
            let Some(name) = key.strip_prefix("edgion.io/") else {
                continue;
            };
            let entry = REGISTRY.iter().find(|entry| match entry.category {
                Category::Prefix => key.starts_with(entry.key) && key.len() > entry.key.len(),
                _ => key == entry.key,
            });
            let reason = match entry {
                None => "unknown annotation",
                Some(entry) if matches!(entry.category, Category::Internal | Category::Test) => continue,
                Some(entry) if !entry.kinds.contains(&kind) => "unsupported resource",
                Some(_) if !valid_value(key, value) => "invalid value",
                _ => continue,
            };
            if issues.len() == MAX_ISSUES {
                omitted += 1;
                continue;
            }
            let safe_key = if name.len() <= 63
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
            {
                key.as_str()
            } else {
                "edgion.io/<invalid-key>"
            };
            issues.push(format!("{safe_key} ({reason})"));
        }
        if omitted > 0 {
            issues.push(format!("(+{omitted} more)"));
        }
        issues
    }

    fn valid_value(key: &str, value: &str) -> bool {
        use crate::resources::http_route::MirrorTuning;
        match key {
            FORWARD_RAW_PATH | RETRY_NON_IDEMPOTENT => value.parse::<bool>().is_ok(),
            _ if MirrorTuning::ANNOTATION_KEYS.contains(&key) => MirrorTuning::default().apply_annotation(key, value),
            // Other keys retain their own validation and fallback policies.
            _ => true,
        }
    }

    /// Tokenize `edgion.io/edgion-plugins` before owner validation into an ordered,
    /// de-duplicated list of "namespace/name" store keys. Bare names (no `/`) are expanded
    /// with `default_ns`. Blank entries are skipped.
    pub fn parse_plugin_ref_list(value: &str, default_ns: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tok in value.split([',', ' ', '\t', '\n']) {
            let tok = tok.trim();
            if tok.is_empty() {
                continue;
            }
            let key = if tok.contains('/') {
                tok.to_string()
            } else {
                format!("{}/{}", default_ns, tok)
            };
            if !out.contains(&key) {
                out.push(key);
            }
        }
        out
    }

    #[cfg(test)]
    #[path = "../../../../tests/unit/constants/annotations_test/edgion/plugin_ref_list_tests.rs"]
    mod plugin_ref_list_tests;
}

#[cfg(test)]
#[path = "../../tests/unit/constants/annotations_test.rs"]
mod tests;
