//! Process-lifetime inbound PROXY protocol policy enforcement.
//!
//! Listener sockets are frozen when Pingora starts. This module validates the
//! complete initial Gateway snapshot and prepares one matcher per physical
//! listener. Invalid policy isolates a listener; a valid change to frozen
//! socket semantics still requires a process restart.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use edgion_algo::matcher::radix_ip::IpRadixMatcher;
use edgion_resources::listener_key::{gateway_local_bind_ip, resolve_listener_addr, ListenerKey};
use edgion_resources::resources::gateway::Listener;
use edgion_resources::resources::proxy_protocol::{
    CanonicalProxyProtocolTrustPolicy, ProxyProtocolConfigErrorCode, ResolvedInboundProxyProtocol,
};
use edgion_resources::{Gateway, ResourceMeta};
use parking_lot::Mutex;
use pingora_core::protocols::l4::proxy_protocol::ProxyProtocolTrust;
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProxyProtocolPolicyDeclaration {
    Disabled,
    Required,
    TrustedSources(Vec<String>),
    Blocked(&'static str),
}

impl From<&CanonicalProxyProtocolTrustPolicy> for ProxyProtocolPolicyDeclaration {
    fn from(policy: &CanonicalProxyProtocolTrustPolicy) -> Self {
        match policy {
            CanonicalProxyProtocolTrustPolicy::Required {} => Self::Required,
            CanonicalProxyProtocolTrustPolicy::TrustedSources { trusted_cidrs } => {
                Self::TrustedSources(trusted_cidrs.clone())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ContributorIdentity {
    gateway_key: String,
    listener_name: String,
}

#[derive(Clone, Debug)]
struct FrozenListenerPolicy {
    declaration: ProxyProtocolPolicyDeclaration,
    bindings: BTreeSet<SocketAddr>,
    contributors: BTreeSet<ContributorIdentity>,
}

// Contributor identity is bounded diagnostic metadata, not part of the
// effective socket fingerprint. Adding or removing a redundant logical
// contributor with the same declaration does not require rebinding the socket.
impl PartialEq for FrozenListenerPolicy {
    fn eq(&self, other: &Self) -> bool {
        self.declaration == other.declaration && self.bindings == other.bindings
    }
}

impl Eq for FrozenListenerPolicy {}

type FrozenPolicySnapshot = BTreeMap<ListenerKey, FrozenListenerPolicy>;

pub(super) struct StartupProxyPolicies {
    snapshot: FrozenPolicySnapshot,
    pub(super) prepared: PreparedProxyProtocolPolicies,
}

/// Absent keys are `Disabled`: the socket is still bound with no PROXY header
/// parsing. Adding or removing a Disabled-only listener therefore does not
/// change socket semantics and must not take the whole process down. Required
/// and TrustedSources presence/absence remains fatal.
fn declaration_or_disabled<'a>(
    snapshot: &'a FrozenPolicySnapshot,
    key: &ListenerKey,
) -> &'a ProxyProtocolPolicyDeclaration {
    snapshot
        .get(key)
        .map(|policy| &policy.declaration)
        .unwrap_or(&ProxyProtocolPolicyDeclaration::Disabled)
}

fn blocked(snapshot: &FrozenPolicySnapshot, key: &ListenerKey) -> bool {
    matches!(
        declaration_or_disabled(snapshot, key),
        ProxyProtocolPolicyDeclaration::Blocked(_)
    )
}

fn same_startup_policies(left: &FrozenPolicySnapshot, right: &FrozenPolicySnapshot) -> bool {
    left.keys().chain(right.keys()).all(|key| {
        if let (Some(a), Some(b)) = (left.get(key), right.get(key)) {
            if a.bindings != b.bindings {
                return false;
            }
        }
        let a = declaration_or_disabled(left, key);
        let b = declaration_or_disabled(right, key);
        matches!(
            (a, b),
            (
                ProxyProtocolPolicyDeclaration::Blocked(_),
                ProxyProtocolPolicyDeclaration::Blocked(_)
            )
        ) || a == b
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyProtocolFatalDiagnostic {
    pub code: &'static str,
    pub gateway_key: Option<String>,
    pub listener_name: Option<String>,
    pub listener_key: Option<ListenerKey>,
}

impl fmt::Display for ProxyProtocolFatalDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "inbound PROXY protocol fatal ({})", self.code)?;
        if let Some(gateway_key) = &self.gateway_key {
            write!(f, ", gateway={gateway_key}")?;
        }
        if let Some(listener_name) = &self.listener_name {
            write!(f, ", listener={listener_name}")?;
        }
        if let Some(listener_key) = &self.listener_key {
            write!(f, ", listener_key={listener_key}")?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct PolicyRuntimeState {
    baseline: Option<FrozenPolicySnapshot>,
    retained: BTreeMap<ListenerKey, SocketAddr>,
    latest: Option<std::result::Result<FrozenPolicySnapshot, ProxyProtocolFatalDiagnostic>>,
    fatal_diagnostic: Option<ProxyProtocolFatalDiagnostic>,
    // Created at freeze for startup listeners only. An update can reach a
    // socket before Pingora has installed its admission filter.
    gates: BTreeMap<ListenerKey, Arc<AtomicBool>>,
}

pub enum SnapshotDisposition {
    Publish,
    RejectFatal,
}

pub struct ProxyProtocolPolicyRuntime {
    bind_ip: IpAddr,
    fatal: AtomicBool,
    state: Mutex<PolicyRuntimeState>,
    fatal_tx: watch::Sender<bool>,
}

impl fmt::Debug for ProxyProtocolPolicyRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyProtocolPolicyRuntime")
            .field("fatal", &self.is_fatal())
            .finish_non_exhaustive()
    }
}

impl ProxyProtocolPolicyRuntime {
    pub fn new() -> Self {
        Self::with_bind_ip(None)
    }

    fn with_bind_ip(bind_ip: Option<IpAddr>) -> Self {
        let (fatal_tx, _) = watch::channel(false);
        Self {
            bind_ip: bind_ip.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            fatal: AtomicBool::new(false),
            state: Mutex::new(PolicyRuntimeState::default()),
            fatal_tx,
        }
    }

    pub fn is_fatal(&self) -> bool {
        self.fatal.load(Ordering::Acquire)
    }

    pub fn fatal_diagnostic(&self) -> Option<ProxyProtocolFatalDiagnostic> {
        self.state.lock().fatal_diagnostic.clone()
    }

    pub fn subscribe_fatal(&self) -> watch::Receiver<bool> {
        self.fatal_tx.subscribe()
    }

    /// Pin the physical listener's admission flag once at service construction.
    pub(crate) fn listener_blocked(&self, key: &ListenerKey) -> Arc<AtomicBool> {
        let mut state = self.state.lock();
        let is_blocked = state
            .latest
            .as_ref()
            .and_then(|latest| latest.as_ref().ok())
            .is_some_and(|snapshot| blocked(snapshot, key));
        state
            .gates
            .entry(key.clone())
            .or_insert_with(|| Arc::new(AtomicBool::new(is_blocked)))
            .clone()
    }

    /// Cold-path view of the same isolation decision used for connection admission.
    pub(crate) fn isolated_stream_keys(&self) -> std::collections::HashSet<ListenerKey> {
        let state = self.state.lock();
        state
            .latest
            .as_ref()
            .and_then(|latest| latest.as_ref().ok())
            .into_iter()
            .flatten()
            .filter(|(key, policy)| {
                matches!(key.protocol(), "TCP" | "TLS")
                    && matches!(policy.declaration, ProxyProtocolPolicyDeclaration::Blocked(_))
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// The Gateway handler serializes observe -> publish stores -> finish.
    /// Only this final step may reopen a bound listener.
    pub(crate) fn finish_publication(&self) {
        let state = self.state.lock();
        if let Some(Ok(latest)) = &state.latest {
            for (key, gate) in &state.gates {
                let unavailable =
                    blocked(latest, key) || state.baseline.as_ref().is_some_and(|baseline| blocked(baseline, key));
                gate.store(unavailable, Ordering::Release);
            }
        }
    }

    /// Record a prospective Gateway snapshot before its runtime stores are
    /// published. Initial lists establish only `latest`; startup preflight owns
    /// the baseline. Once frozen, a change in PROXY socket semantics is
    /// process-fatal. Disabled-only keys may appear or disappear.
    pub fn observe_snapshot<'a>(&self, gateways: impl IntoIterator<Item = &'a Gateway>) -> SnapshotDisposition {
        if self.is_fatal() {
            return SnapshotDisposition::RejectFatal;
        }
        let mismatch = {
            let mut state = self.state.lock();
            let prospective = aggregate_snapshot(gateways, self.bind_ip, Some(&state.retained));
            if let Ok(snapshot) = &prospective {
                let previous = state.latest.as_ref().and_then(|latest| latest.as_ref().ok());
                for (key, policy) in snapshot {
                    if let ProxyProtocolPolicyDeclaration::Blocked(code) = &policy.declaration {
                        if let Some(gate) = state.gates.get(key) {
                            gate.store(true, Ordering::Release);
                        }
                        if previous.and_then(|old| old.get(key)) != Some(policy) {
                            tracing::warn!(component = "proxy_protocol_policy", listener_key = %key,
                                error_code = code, "Inbound PROXY protocol listener unavailable");
                        }
                    }
                }
            }
            let mismatch = state.baseline.as_ref().and_then(|baseline| match &prospective {
                Ok(snapshot) => transition_diagnostic(baseline, snapshot),
                Err(diagnostic) => Some(diagnostic.clone()),
            });
            state.latest = Some(prospective);
            mismatch
        };

        if let Some(mismatch) = mismatch {
            self.trip(mismatch);
            SnapshotDisposition::RejectFatal
        } else {
            SnapshotDisposition::Publish
        }
    }

    pub(super) fn prepare_startup<'a>(
        &self,
        gateways: impl IntoIterator<Item = &'a Gateway>,
    ) -> Result<StartupProxyPolicies> {
        let snapshot = aggregate_snapshot(gateways, self.bind_ip, None).map_err(|diagnostic| anyhow!(diagnostic))?;
        let prepared = prepare_policies(&snapshot)?;
        Ok(StartupProxyPolicies { snapshot, prepared })
    }

    /// Freeze selected endpoints together with their validated declaration baseline.
    /// Recheck the latest snapshot under the update lock after service selection.
    pub(super) fn freeze_selected(
        &self,
        startup: StartupProxyPolicies,
        retained: BTreeMap<ListenerKey, SocketAddr>,
    ) -> Result<()> {
        let snapshot = startup.snapshot;
        let mut state = self.state.lock();
        if self.is_fatal() {
            let diagnostic = state
                .fatal_diagnostic
                .clone()
                .unwrap_or_else(|| diagnostic("PolicyFatal", None, None));
            bail!(diagnostic);
        }
        let latest = state
            .latest
            .as_ref()
            .ok_or_else(|| anyhow!("Gateway policy preflight ran before the initial Gateway full snapshot"))?;
        // An absent Disabled key is policy-equivalent, but its selected address
        // was not checked against the latest blocked declarations before freeze.
        if !latest.as_ref().is_ok_and(|latest| {
            same_startup_policies(latest, &snapshot) && retained.keys().all(|key| latest.contains_key(key))
        }) {
            bail!("Gateway policy snapshot changed while startup preflight was being prepared")
        }
        if let Some(baseline) = &state.baseline {
            if !same_startup_policies(baseline, &snapshot) || state.retained != retained {
                bail!("Gateway policy startup baseline was already frozen with different content")
            }
        } else {
            for key in snapshot.keys() {
                state
                    .gates
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(AtomicBool::new(blocked(&snapshot, key))));
            }
            state.baseline = Some(snapshot);
            state.retained = retained;
        }
        Ok(())
    }

    fn trip(&self, diagnostic: ProxyProtocolFatalDiagnostic) {
        if self
            .fatal
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        {
            let mut state = self.state.lock();
            state.fatal_diagnostic = Some(diagnostic.clone());
        }
        self.fatal_tx.send_replace(true);
        let listener_key = diagnostic
            .listener_key
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        tracing::error!(
            component = "proxy_protocol_policy",
            error_code = diagnostic.code,
            gateway = diagnostic.gateway_key.as_deref().unwrap_or(""),
            listener = diagnostic.listener_name.as_deref().unwrap_or(""),
            listener_key = %listener_key,
            "Inbound PROXY protocol listener policy changed after startup; stopping the gateway"
        );
    }
}

impl Default for ProxyProtocolPolicyRuntime {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_POLICY_RUNTIME: OnceLock<Arc<ProxyProtocolPolicyRuntime>> = OnceLock::new();

pub fn init_global_proxy_protocol_policy_runtime(bind_ip: Option<IpAddr>) -> Arc<ProxyProtocolPolicyRuntime> {
    GLOBAL_POLICY_RUNTIME
        .get_or_init(|| Arc::new(ProxyProtocolPolicyRuntime::with_bind_ip(bind_ip)))
        .clone()
}

pub fn get_global_proxy_protocol_policy_runtime() -> Arc<ProxyProtocolPolicyRuntime> {
    init_global_proxy_protocol_policy_runtime(None)
}

#[derive(Clone)]
pub enum PreparedProxyProtocolPolicy {
    Disabled,
    Required,
    TrustedSources {
        trust: Arc<dyn ProxyProtocolTrust>,
        cidr_count: usize,
    },
}

impl fmt::Debug for PreparedProxyProtocolPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("Disabled"),
            Self::Required => f.write_str("Required"),
            Self::TrustedSources { cidr_count, .. } => f
                .debug_struct("TrustedSources")
                .field("cidr_count", cidr_count)
                .finish(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PreparedProxyProtocolPolicies(BTreeMap<ListenerKey, Option<PreparedProxyProtocolPolicy>>);

impl PreparedProxyProtocolPolicies {
    pub fn get(&self, listener_key: &ListenerKey) -> Option<&PreparedProxyProtocolPolicy> {
        self.0.get(listener_key)?.as_ref()
    }

    pub(crate) fn is_blocked(&self, listener_key: &ListenerKey) -> bool {
        matches!(self.0.get(listener_key), Some(None))
    }
}

#[derive(Debug)]
struct CidrProxyProtocolTrust(IpRadixMatcher);

impl ProxyProtocolTrust for CidrProxyProtocolTrust {
    fn is_trusted(&self, addr: &std::net::SocketAddr) -> bool {
        self.0.contains(&addr.ip())
    }
}

fn prepare_policies(snapshot: &FrozenPolicySnapshot) -> Result<PreparedProxyProtocolPolicies> {
    let mut prepared = BTreeMap::new();
    for (listener_key, policy) in snapshot {
        let runtime_policy = match &policy.declaration {
            ProxyProtocolPolicyDeclaration::Blocked(_) => {
                prepared.insert(listener_key.clone(), None);
                continue;
            }
            ProxyProtocolPolicyDeclaration::Disabled => PreparedProxyProtocolPolicy::Disabled,
            ProxyProtocolPolicyDeclaration::Required => PreparedProxyProtocolPolicy::Required,
            ProxyProtocolPolicyDeclaration::TrustedSources(trusted_cidrs) => {
                let mut builder = IpRadixMatcher::builder();
                for cidr in trusted_cidrs {
                    builder.insert(cidr, "proxy-protocol-trusted").with_context(|| {
                        format!("failed to index inbound PROXY protocol policy for listener {listener_key}")
                    })?;
                }
                let matcher = builder.build().with_context(|| {
                    format!("failed to build inbound PROXY protocol matcher for listener {listener_key}")
                })?;
                PreparedProxyProtocolPolicy::TrustedSources {
                    trust: Arc::new(CidrProxyProtocolTrust(matcher)),
                    cidr_count: trusted_cidrs.len(),
                }
            }
        };
        prepared.insert(listener_key.clone(), Some(runtime_policy));
    }
    Ok(PreparedProxyProtocolPolicies(prepared))
}

#[derive(Default)]
struct ListenerContributions {
    // A logical key may have an explicitly configured wildcard address and a
    // process-default address. Keep addresses with their own declarations.
    declarations: BTreeMap<ProxyProtocolPolicyDeclaration, BTreeSet<SocketAddr>>,
    contributors: BTreeSet<ContributorIdentity>,
}

#[allow(clippy::result_large_err)]
fn aggregate_snapshot<'a>(
    gateways: impl IntoIterator<Item = &'a Gateway>,
    bind_ip: IpAddr,
    retained: Option<&BTreeMap<ListenerKey, SocketAddr>>,
) -> std::result::Result<FrozenPolicySnapshot, ProxyProtocolFatalDiagnostic> {
    use ProxyProtocolPolicyDeclaration::Blocked;
    let mut inputs = BTreeMap::new();
    for gateway in gateways {
        add_gateway_contributions(&mut inputs, gateway, bind_ip)?;
    }
    let mut snapshot = BTreeMap::new();
    let mut blocked_by_port: BTreeMap<u16, BTreeSet<SocketAddr>> = BTreeMap::new();
    for (key, input) in inputs {
        let conflict = input
            .declarations
            .keys()
            .filter(|policy| !matches!(policy, Blocked(_)))
            .count()
            > 1;
        let mut bindings = BTreeSet::new();
        let mut valid = ProxyProtocolPolicyDeclaration::Disabled;
        let mut reason = None;
        for (declaration, addrs) in input.declarations {
            if conflict || matches!(declaration, Blocked(_)) {
                for addr in &addrs {
                    blocked_by_port.entry(addr.port()).or_default().insert(*addr);
                }
            }
            bindings.extend(addrs);
            match declaration {
                Blocked(code) => {
                    reason.get_or_insert(code);
                }
                other => valid = other,
            }
        }
        let reason = reason.or(conflict.then_some("SharedListenerPolicyConflict"));
        snapshot.insert(
            key,
            FrozenListenerPolicy {
                declaration: reason.map(Blocked).unwrap_or(valid),
                bindings,
                contributors: input.contributors,
            },
        );
    }

    // Only original invalid/conflicting binds are sources. A wildcard target
    // reached from one specific IP must not propagate the block to other IPs.
    if !blocked_by_port.is_empty() {
        let overlaps = |addr: &SocketAddr| {
            blocked_by_port.get(&addr.port()).is_some_and(|sources| {
                sources
                    .iter()
                    .any(|source| super::base::socket_bindings_overlap(*addr, false, *source, false))
            })
        };
        for policy in snapshot.values_mut() {
            if !matches!(policy.declaration, Blocked(_)) && policy.bindings.iter().any(overlaps) {
                policy.declaration = Blocked("OverlappingBlockedListener");
            }
        }
        // A removed or moved declaration does not unbind its startup socket.
        // Represent that listener in the admission snapshot until it is safe.
        for (key, addr) in retained.into_iter().flatten() {
            if overlaps(addr) {
                let policy = snapshot.entry(key.clone()).or_insert_with(|| FrozenListenerPolicy {
                    declaration: Blocked("OverlappingBlockedListener"),
                    bindings: BTreeSet::from([*addr]),
                    contributors: BTreeSet::new(),
                });
                if !matches!(policy.declaration, Blocked(_)) {
                    policy.declaration = Blocked("OverlappingBlockedListener");
                }
            }
        }
    }
    Ok(snapshot)
}

#[allow(clippy::result_large_err)]
fn add_gateway_contributions(
    inputs: &mut BTreeMap<ListenerKey, ListenerContributions>,
    gateway: &Gateway,
    bind_ip: IpAddr,
) -> std::result::Result<(), ProxyProtocolFatalDiagnostic> {
    let gateway_key = gateway.key_name();
    let bind_ip = gateway_local_bind_ip(gateway)
        .ok()
        .flatten()
        .unwrap_or(bind_ip)
        .to_canonical();
    let listeners = gateway.spec.listeners.as_deref().unwrap_or_default();
    use ProxyProtocolPolicyDeclaration::{Blocked, Disabled};
    // None selects all TCP listeners when the controller could not identify
    // a safe subset. In particular SharedListenerConflict discards the
    // previous Ready declaration, including its non-conflicting selections.
    let (selected, declaration) = match &gateway.spec.resolved_inbound_proxy_protocol {
        ResolvedInboundProxyProtocol::Disabled => (None, Disabled),
        ResolvedInboundProxyProtocol::Ready {
            listener_names, policy, ..
        } => {
            policy
                .validate_transport()
                .map_err(|_| diagnostic("InvalidTransportPolicy", Some(&gateway_key), None))?;
            let names = validated_selection(listeners, listener_names)
                .ok_or_else(|| diagnostic("ImpossibleReadyState", Some(&gateway_key), None))?;
            (Some(names), ProxyProtocolPolicyDeclaration::from(policy))
        }
        ResolvedInboundProxyProtocol::Invalid {
            code, listener_names, ..
        } => {
            use ProxyProtocolConfigErrorCode::*;
            let names = match code {
                InvalidPolicy
                | InvalidReference
                | ReferenceNotFound
                | ReferenceNotPermitted
                | ReferenceDisabled
                | ReferenceActiveUnsupported
                | ReferenceWrongType
                | ReferenceInvalidPolicy => validated_selection(listeners, listener_names),
                _ => None,
            };
            (names, Blocked(error_code_name(*code)))
        }
    };

    for listener in listeners.iter().filter(|listener| is_tcp_listener(listener)) {
        let declaration = if selected
            .as_ref()
            .is_none_or(|names| names.contains(listener.name.as_str()))
        {
            &declaration
        } else {
            &Disabled
        };
        let listener_key = ListenerKey::new(resolve_listener_addr(gateway, listener.port), &listener.protocol);
        let contributor = ContributorIdentity {
            gateway_key: gateway_key.clone(),
            listener_name: listener.name.clone(),
        };

        let input = inputs.entry(listener_key).or_default();
        input.contributors.insert(contributor);
        input
            .declarations
            .entry(declaration.clone())
            .or_default()
            .insert(SocketAddr::new(bind_ip, listener.port as u16));
    }
    Ok(())
}

fn validated_selection<'a>(listeners: &[Listener], names: &'a [String]) -> Option<BTreeSet<&'a str>> {
    if names.is_empty() || names.len() > listeners.len() {
        return None;
    }
    let selected: BTreeSet<_> = names.iter().map(String::as_str).collect();
    (selected.len() == names.len()
        && selected.iter().all(|name| {
            listeners
                .iter()
                .any(|listener| listener.name == *name && is_tcp_listener(listener))
        }))
    .then_some(selected)
}

fn transition_diagnostic(
    baseline: &FrozenPolicySnapshot,
    prospective: &FrozenPolicySnapshot,
) -> Option<ProxyProtocolFatalDiagnostic> {
    let key = baseline.keys().chain(prospective.keys()).find(|key| {
        !blocked(baseline, key)
            && !blocked(prospective, key)
            && declaration_or_disabled(baseline, key) != declaration_or_disabled(prospective, key)
    })?;
    let contributor = prospective
        .get(key)
        .or_else(|| baseline.get(key))
        .and_then(|policy| policy.contributors.first());
    Some(ProxyProtocolFatalDiagnostic {
        code: "ListenerPolicyTransition",
        gateway_key: contributor.map(|identity| identity.gateway_key.clone()),
        listener_name: contributor.map(|identity| identity.listener_name.clone()),
        listener_key: Some(key.clone()),
    })
}

fn error_code_name(code: ProxyProtocolConfigErrorCode) -> &'static str {
    match code {
        ProxyProtocolConfigErrorCode::AnnotationTooLarge => "AnnotationTooLarge",
        ProxyProtocolConfigErrorCode::MalformedJson => "MalformedJson",
        ProxyProtocolConfigErrorCode::InvalidShape => "InvalidShape",
        ProxyProtocolConfigErrorCode::InvalidListenerSelection => "InvalidListenerSelection",
        ProxyProtocolConfigErrorCode::InvalidPolicy => "InvalidPolicy",
        ProxyProtocolConfigErrorCode::InvalidReference => "InvalidReference",
        ProxyProtocolConfigErrorCode::ReferenceNotFound => "ReferenceNotFound",
        ProxyProtocolConfigErrorCode::ReferenceNotPermitted => "ReferenceNotPermitted",
        ProxyProtocolConfigErrorCode::ReferenceDisabled => "ReferenceDisabled",
        ProxyProtocolConfigErrorCode::ReferenceActiveUnsupported => "ReferenceActiveUnsupported",
        ProxyProtocolConfigErrorCode::ReferenceWrongType => "ReferenceWrongType",
        ProxyProtocolConfigErrorCode::ReferenceInvalidPolicy => "ReferenceInvalidPolicy",
        ProxyProtocolConfigErrorCode::SharedListenerConflict => "SharedListenerConflict",
        ProxyProtocolConfigErrorCode::InternalInvariant => "InternalInvariant",
    }
}

fn diagnostic(
    code: &'static str,
    gateway_key: Option<&str>,
    listener_name: Option<&str>,
) -> ProxyProtocolFatalDiagnostic {
    ProxyProtocolFatalDiagnostic {
        code,
        gateway_key: gateway_key.map(str::to_string),
        listener_name: listener_name.map(str::to_string),
        listener_key: None,
    }
}

pub(super) fn is_tcp_listener(listener: &Listener) -> bool {
    matches!(
        listener.protocol.to_ascii_uppercase().as_str(),
        "HTTP" | "HTTPS" | "TCP" | "TLS"
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/server/proxy_protocol_policy_test.rs"]
mod tests;
