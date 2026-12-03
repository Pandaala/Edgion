//! Common reusable types for Edgion custom resources.

pub mod byte_size;
pub mod controller_status;
pub mod dns_lookup_family;
pub mod dns_resolution_mode;
pub mod external_http;
pub mod group_name;
pub(crate) mod kubernetes_name;
pub mod log_labels;
pub mod outbound_request;
pub mod outbound_tls;
pub mod policy_precedence;
pub mod request_template;
pub mod secret_object_ref;
pub mod secret_slot;
pub mod service_backend_kind;
pub mod success;
pub mod tls;

pub use byte_size::parse_byte_size;
pub use controller_status::{
    ConditionsStatus, ControllerEnvelope, ControllerObservation, ControllerStatus, MAX_CONTROLLER_OBSERVATIONS,
};
pub use dns_lookup_family::DnsLookupFamily;
pub use dns_resolution_mode::DnsResolutionMode;
pub use external_http::{
    validate_connection_target, validate_webhook_target, ActiveHealthCheck, ExternalHttpConnection, PassiveHealthCheck,
    ResolvedSecrets, TargetKind, WebhookHealthCheck, WebhookRateLimit, WebhookRetry, WebhookServiceRef, WebhookTarget,
};
pub use log_labels::resolve_log_labels;
pub use outbound_request::{
    CustomField, CustomSource, ListFields, MethodSpec, OriginField, OutboundRequestSpec, PathSpec, PresencePolicy,
};
pub use outbound_tls::{CustomCACertificateRef, OutboundTlsConfig, OutboundTlsLocal, OutboundTlsValidation};
pub use secret_object_ref::SecretObjectReference;
pub use secret_slot::SecretSlot;
pub use service_backend_kind::ServiceBackendKind;
pub use success::{classify_detail, validate_success, BodyPredicate, PredicateOp, SuccessOutcome, SuccessSpec};
pub use tls::TlsConfig;

// ---- Types shared across all route resources ----
// (HTTPRoute, GRPCRoute, TCPRoute, UDPRoute, TLSRoute, etc.)

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Helper for `#[serde(skip_serializing_if)]` on `bool` fields.
pub fn is_false(v: &bool) -> bool {
    !*v
}

/// Accept the empty Kubernetes core group and the finite Edgion custom `core` alias.
/// Native Gateway API fields do not use this convenience profile.
#[inline]
pub fn is_core_api_group(group: &str) -> bool {
    group.is_empty() || group == "core"
}

/// Controller-resolved identity shared by stream routes and ACME challenges.
/// Gateway and listener names distinguish owners sharing one physical listener.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Ord, PartialOrd)]
#[serde(rename_all = "camelCase")]
pub struct RouteListenerAttachment {
    pub gateway_namespace: String,
    pub gateway_name: String,
    pub listener_name: String,
    pub listener_key: crate::ListenerKey,
}

/// ParentReference identifies a parent resource (usually Gateway)
///
/// This type is shared across all route resources and follows the
/// Gateway API specification for parent references.
#[derive(Deserialize, Serialize, Clone, Debug, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParentReference {
    /// Group is the group of the referent
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,

    /// Kind is the kind of the referent
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,

    /// Namespace is the namespace of the referent
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    /// Name is the name of the referent
    pub name: String,

    /// SectionName is the name of a section within the target resource
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_name: Option<String>,

    /// Port is the network port this Route targets
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = crate::gwapi_types::PORT_MIN, max = crate::gwapi_types::PORT_MAX))]
    pub port: Option<i32>,
}

impl ParentReference {
    /// Build parent key (gateway key) from parent_ref and route metadata
    ///
    /// Priority:
    /// 1. parent_ref.namespace if present
    /// 2. route_namespace if present
    /// 3. "default" as fallback
    ///
    /// Returns: "{namespace}/{name}"
    pub fn build_parent_key(&self, route_namespace: Option<&str>) -> String {
        let namespace = self.namespace.as_deref().or(route_namespace).unwrap_or("default");
        format!("{}/{}", namespace, self.name)
    }
}

/// PolicyAncestorStatus describes the status of a policy with respect to an
/// ancestor resource. Ancestors refer to the Gateway(s) that this policy
/// is associated with.
#[derive(Deserialize, Serialize, Clone, Debug, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAncestorStatus {
    /// AncestorRef corresponds with a ParentRef in the spec that this
    /// PolicyAncestorStatus struct describes the status of.
    pub ancestor_ref: ParentReference,

    /// ControllerName is a domain/path string that indicates the name of the
    /// controller that wrote this status.
    pub controller_name: String,

    /// Conditions describes the status of the Policy with respect to the given Ancestor.
    pub conditions: Vec<Condition>,
}

/// Cross-namespace reference denial info
///
/// Set by Controller when a cross-namespace reference is not permitted
/// (no matching ReferenceGrant). This info is synced to Gateway and used
/// to reject requests and log denial details to access log.
#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RefDenied {
    /// The target namespace that was denied
    pub target_namespace: String,

    /// The target resource name that was denied
    pub target_name: String,

    /// Optional reason for denial (e.g., "NoMatchingReferenceGrant")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Condition contains details for one aspect of the current state of this API Resource.
#[derive(Deserialize, Serialize, Clone, Debug, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// LastTransitionTime is the last time the condition transitioned from one status to another.
    pub last_transition_time: String,

    /// Message is a human readable message indicating details about the transition.
    pub message: String,

    /// ObservedGeneration represents the .metadata.generation that the condition was set based upon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,

    /// Reason contains a programmatic identifier indicating the reason for the condition's last transition.
    pub reason: String,

    /// Status of the condition, one of True, False, Unknown.
    pub status: String,

    /// Type of condition.
    #[serde(rename = "type")]
    pub type_: String,
}

/// Resolved, comparable TCP keepalive configuration for an L4 upstream.
///
/// Deliberately an Edgion-local type rather than a data-plane runtime type so
/// the shared schema crate does not depend on a specific proxy implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpKeepaliveConfig {
    pub idle: std::time::Duration,
    pub interval: std::time::Duration,
    pub count: usize,
}

/// Discard opaque config for a non-executable unsupported extension sentinel.
/// Known variants still deserialize their concrete configuration normally.
pub(crate) fn discard_unsupported_config<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    <serde::de::IgnoredAny as serde::Deserialize>::deserialize(deserializer).map(|_| ())
}

/// Borrowed adjacent-tag envelope shared by resource extension serializers.
/// Delegating the config keeps its normal redaction adapters and avoids a JSON copy.
#[derive(serde::Serialize)]
pub(crate) struct ExtensionEnvelope<'a, T: serde::Serialize + ?Sized> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub config: &'a T,
}

/// Required config envelope for unsupported extensions, with no retained payload.
#[derive(serde::Serialize)]
pub(crate) struct EmptyExtensionConfig {}

pub mod policy_ancestor_admission;
pub mod policy_candidates;
