//! Process-lifetime inbound PROXY protocol policy enforcement.
//!
//! Listener sockets are frozen when Pingora starts. This module validates the
//! complete initial Gateway snapshot and prepares one matcher per physical
//! listener. Valid policy updates publish at handshake granularity on retained
//! sockets. Invalid policy isolates a listener before connection admission.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use arc_swap::ArcSwap;
use edgion_algo::matcher::radix_ip::IpRadixMatcher;
use edgion_resources::listener_key::{gateway_local_bind_ip, resolve_listener_addr, ListenerKey};
use edgion_resources::resources::gateway::{gateway_listener_is_explicitly_ineligible, Listener};
use edgion_resources::resources::proxy_protocol::{
    CanonicalProxyProtocolTrustPolicy, ProxyProtocolConfigErrorCode, ResolvedInboundProxyProtocol,
};
use edgion_resources::resources::refs::plugin_attachment_fields::StreamPluginAttachment;
use edgion_resources::{Gateway, ResourceMeta};
use parking_lot::Mutex;
use pingora_core::protocols::l4::proxy_protocol::{ProxyProtocolAction, ProxyProtocolTrust};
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
    addr: SocketAddr,
    has_stream_plugins: bool,
}

#[derive(Clone, Debug)]
struct FrozenListenerPolicy {
    declaration: ProxyProtocolPolicyDeclaration,
    bindings: BTreeSet<SocketAddr>,
    contributors: BTreeSet<ContributorIdentity>,
}

// Aggregate equality compares policy and declared addresses. Physical bind
// continuity is checked separately against the startup selection.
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

pub(super) struct RetainedBind {
    primary: String,
    addr: SocketAddr,
    pub(super) co_owners: BTreeSet<String>,
}

impl RetainedBind {
    pub(super) fn new(primary: String, addr: SocketAddr) -> Self {
        Self {
            primary,
            addr: SocketAddr::new(addr.ip().to_canonical(), addr.port()),
            co_owners: BTreeSet::new(),
        }
    }

    fn primary_addr(&self, policy: &FrozenListenerPolicy) -> Option<SocketAddr> {
        // The local bind override applies to every listener on the Gateway.
        policy
            .contributors
            .iter()
            .find(|c| c.gateway_key == self.primary)
            .map(|c| c.addr)
    }

    fn matches(&self, policy: &FrozenListenerPolicy) -> bool {
        match self.primary_addr(policy) {
            Some(addr) => addr == self.addr,
            None => policy
                .contributors
                .iter()
                .any(|c| c.addr == self.addr && self.co_owners.contains(&c.gateway_key)),
        }
    }
}

struct BoundProxyListener {
    bind: RetainedBind,
    policy: Arc<ListenerProxyPolicy>,
    stream_plugin_warning_active: bool,
}

#[derive(Default)]
struct PolicyRuntimeState {
    baseline: Option<FrozenPolicySnapshot>,
    retained: BTreeMap<ListenerKey, BoundProxyListener>,
    // Some from observe_snapshot until the handler finishes publishing its stores.
    pending: Option<Vec<PolicyUpdate>>,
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

impl PolicyRuntimeState {
    fn update_stream_plugin_warnings(&mut self) {
        let Some(Ok(latest)) = &self.latest else { return };
        for (key, bound) in &mut self.retained {
            let owner = latest.get(key).and_then(|policy| match policy.declaration {
                ProxyProtocolPolicyDeclaration::Required | ProxyProtocolPolicyDeclaration::TrustedSources(_) => policy
                    .contributors
                    .iter()
                    .find(|owner| owner.has_stream_plugins && owner.addr == bound.bind.addr),
                _ => None,
            });
            if let Some(owner) = owner.filter(|_| !bound.stream_plugin_warning_active) {
                tracing::warn!(
                    component = "proxy_protocol_policy",
                    gateway = %owner.gateway_key,
                    listener = %owner.listener_name,
                    "edgion-stream-plugins runs before the PROXY header is read, so its IP rules see the load balancer address, not the real client"
                );
            }
            bound.stream_plugin_warning_active = owner.is_some();
        }
    }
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

    /// Test teardown checks the applied policy before removing Gateway resources.
    pub(crate) fn can_wipe_gateways(&self) -> bool {
        let state = self.state.lock();
        !self.is_fatal()
            && state.pending.is_none()
            && state
                .baseline
                .as_ref()
                .is_some_and(|baseline| prepare_updates(&state, baseline, &BTreeMap::new()).is_ok())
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

    pub(super) fn publication_pending(&self) -> bool {
        self.state.lock().pending.is_some()
    }

    /// The Gateway handler serializes observe -> publish stores -> finish.
    /// Only this final step may reopen a bound listener.
    pub(crate) fn finish_publication(&self) {
        let mut state = self.state.lock();
        for (handle, policy) in state.pending.take().into_iter().flatten() {
            handle.0.store(policy);
        }
        state.update_stream_plugin_warnings();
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
    /// the baseline. Prepare valid changes for the final publication boundary.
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
            let changes = match (&state.baseline, &prospective) {
                (Some(baseline), Ok(snapshot)) => prepare_updates(&state, baseline, snapshot),
                (Some(_), Err(diagnostic)) => Err(diagnostic.clone()),
                (None, _) => Ok(Vec::new()),
            };
            let mismatch = match changes {
                Ok(changes) => {
                    state.pending = Some(changes);
                    None
                }
                Err(diagnostic) => Some(diagnostic),
            };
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
        retained: BTreeMap<ListenerKey, RetainedBind>,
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
        // The service context was built for the primary Gateway. An equivalent
        // aggregate can hide two Gateways exchanging addresses during startup.
        if !latest.as_ref().is_ok_and(|latest| {
            same_startup_policies(latest, &snapshot)
                && retained
                    .iter()
                    .all(|(key, bind)| latest.get(key).and_then(|p| bind.primary_addr(p)) == Some(bind.addr))
        }) {
            bail!("Gateway policy snapshot changed while startup preflight was being prepared")
        }
        // Each prepare_startup creates new socket callbacks. Installing a second
        // set would leave one set detached from future policy publications.
        if state.baseline.is_some() {
            bail!("Gateway policy startup baseline was already frozen")
        }
        let bound = retained
            .into_iter()
            .map(|(key, bind)| {
                let policy = startup
                    .prepared
                    .get(&key)
                    .ok_or_else(|| anyhow!("selected listener {key} has no prepared PROXY policy"))?;
                Ok((
                    key,
                    BoundProxyListener {
                        bind,
                        policy: Arc::clone(policy),
                        stream_plugin_warning_active: false,
                    },
                ))
            })
            .collect::<Result<_>>()?;
        for key in snapshot.keys() {
            // Startup may race an observed repair before its stores are published.
            let unavailable = state.pending.is_some() || blocked(&snapshot, key);
            state
                .gates
                .entry(key.clone())
                .or_insert_with(|| Arc::new(AtomicBool::new(unavailable)))
                .store(unavailable, Ordering::Release);
        }
        state.baseline = Some(snapshot);
        state.retained = bound;
        if state.pending.is_none() {
            state.update_stream_plugin_warnings();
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
pub struct PreparedProxyProtocolPolicies(BTreeMap<ListenerKey, Option<Arc<ListenerProxyPolicy>>>);

impl PreparedProxyProtocolPolicies {
    pub fn get(&self, listener_key: &ListenerKey) -> Option<&Arc<ListenerProxyPolicy>> {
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

/// Stable socket callback. The decision never holds a policy guard across I/O.
#[derive(Debug)]
pub struct ListenerProxyPolicy(ArcSwap<PreparedProxyProtocolPolicy>);

impl Default for ListenerProxyPolicy {
    fn default() -> Self {
        Self(ArcSwap::from_pointee(PreparedProxyProtocolPolicy::Disabled))
    }
}

impl ListenerProxyPolicy {
    pub(super) fn current(&self) -> arc_swap::Guard<Arc<PreparedProxyProtocolPolicy>> {
        self.0.load()
    }
}

impl ProxyProtocolTrust for ListenerProxyPolicy {
    fn action(&self, peer: Option<&SocketAddr>) -> pingora_core::Result<ProxyProtocolAction> {
        match self.current().as_ref() {
            PreparedProxyProtocolPolicy::Disabled => Ok(ProxyProtocolAction::Skip),
            PreparedProxyProtocolPolicy::Required => Ok(ProxyProtocolAction::Required),
            PreparedProxyProtocolPolicy::TrustedSources { trust, .. } => trust.action(peer),
        }
    }
}

fn compile_policy(declaration: &ProxyProtocolPolicyDeclaration) -> Result<Option<PreparedProxyProtocolPolicy>> {
    let policy = match declaration {
        ProxyProtocolPolicyDeclaration::Blocked(_) => return Ok(None),
        ProxyProtocolPolicyDeclaration::Disabled => PreparedProxyProtocolPolicy::Disabled,
        ProxyProtocolPolicyDeclaration::Required => PreparedProxyProtocolPolicy::Required,
        ProxyProtocolPolicyDeclaration::TrustedSources(cidrs) => {
            let mut builder = IpRadixMatcher::builder();
            for cidr in cidrs {
                builder.insert(cidr, "proxy-protocol-trusted")?;
            }
            PreparedProxyProtocolPolicy::TrustedSources {
                trust: Arc::new(CidrProxyProtocolTrust(builder.build()?)),
                cidr_count: cidrs.len(),
            }
        }
    };
    Ok(Some(policy))
}

fn prepare_policies(snapshot: &FrozenPolicySnapshot) -> Result<PreparedProxyProtocolPolicies> {
    let mut prepared = BTreeMap::new();
    for (key, policy) in snapshot {
        let compiled = compile_policy(&policy.declaration)
            .with_context(|| format!("failed to prepare inbound PROXY policy for listener {key}"))?;
        prepared.insert(
            key.clone(),
            compiled.map(|policy| Arc::new(ListenerProxyPolicy(ArcSwap::from_pointee(policy)))),
        );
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
    retained: Option<&BTreeMap<ListenerKey, BoundProxyListener>>,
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
        for (key, bound) in retained.into_iter().flatten() {
            let addr = &bound.bind.addr;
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

    let has_stream_plugins = matches!(StreamPluginAttachment::Gateway(gateway).key(), Ok(Some(_)));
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
        let addr = SocketAddr::new(bind_ip, listener.port as u16);
        let contributor = ContributorIdentity {
            gateway_key: gateway_key.clone(),
            listener_name: listener.name.clone(),
            addr,
            has_stream_plugins: has_stream_plugins
                && !gateway_listener_is_explicitly_ineligible(gateway, &listener.name),
        };

        let input = inputs.entry(listener_key).or_default();
        input.contributors.insert(contributor);
        input.declarations.entry(declaration.clone()).or_default().insert(addr);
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

type PolicyUpdate = (Arc<ListenerProxyPolicy>, Arc<PreparedProxyProtocolPolicy>);

#[allow(clippy::result_large_err)]
fn prepare_updates(
    state: &PolicyRuntimeState,
    baseline: &FrozenPolicySnapshot,
    prospective: &FrozenPolicySnapshot,
) -> std::result::Result<Vec<PolicyUpdate>, ProxyProtocolFatalDiagnostic> {
    use ProxyProtocolPolicyDeclaration::{Blocked, Disabled};
    let mut updates = Vec::new();
    let previous = state.latest.as_ref().and_then(|latest| latest.as_ref().ok());
    // Include removed keys so dropping an enabled socket cannot silently disable its protection.
    for key in prospective
        .keys()
        .chain(baseline.keys().filter(|key| !prospective.contains_key(*key)))
    {
        let next = declaration_or_disabled(prospective, key);
        if matches!(next, Blocked(_)) || blocked(baseline, key) {
            continue;
        }
        let problem = |code| {
            let owner = prospective
                .get(key)
                .or_else(|| baseline.get(key))
                .and_then(|p| p.contributors.first());
            ProxyProtocolFatalDiagnostic {
                code,
                gateway_key: owner.map(|o| o.gateway_key.clone()),
                listener_name: owner.map(|o| o.listener_name.clone()),
                listener_key: Some(key.clone()),
            }
        };
        let Some(bound) = state.retained.get(key) else {
            if next != declaration_or_disabled(baseline, key) {
                return Err(problem("ListenerPolicyTransition"));
            }
            continue;
        };
        let same_socket = prospective.get(key).is_some_and(|policy| bound.bind.matches(policy));
        if !same_socket {
            if *next != Disabled || !matches!(bound.policy.current().as_ref(), PreparedProxyProtocolPolicy::Disabled) {
                return Err(problem("ListenerPolicyTransition"));
            }
            continue;
        }
        if previous.is_some_and(|last| declaration_or_disabled(last, key) == next) {
            continue;
        }
        if *next != Disabled && previous.is_some_and(|last| !last.contains_key(key)) {
            return Err(problem("ListenerPolicyTransition"));
        }
        if let Some(policy) = compile_policy(next).map_err(|_| problem("InvalidTransportPolicy"))? {
            updates.push((Arc::clone(&bound.policy), Arc::new(policy)));
        }
    }
    Ok(updates)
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
