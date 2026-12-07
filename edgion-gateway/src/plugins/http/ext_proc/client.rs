//! gRPC client for the external processing service.
//!
//! Each destination uses a lazily connected channel which
//! multiplexes request-scoped logical `Process` streams. One matched ExtProc
//! entry retains one logical stream across its request and response phases.
//!
//! TLS is routed through the shared outbound resolver
//! ([`edgion_common::link_sys_core::outbound_tls::resolve_validated_outbound_tls`]) so the
//! ext_proc dial has full parity with the other outbound callers: verify toggle
//! (gated), custom-CA REPLACE, and client mTLS identity. Because tonic's
//! `ClientTlsConfig` exposes none of those knobs, the TLS path is built as a
//! hand-rolled rustls `ClientConfig` plumbed into the channel via a custom
//! `tower` connector (`connect_with_connector_lazy`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use edgion_common::ext_proc::proto::external_processor_client::ExternalProcessorClient;
use edgion_common::ext_proc::proto::{processing_response, ProcessingRequest, ProcessingResponse};
use edgion_common::link_sys_core::outbound_tls::{
    resolve_validated_outbound_tls, validate_active_tls_inheritance, validate_local_tls_selection, EffectiveCa,
    GlobalOutboundTlsSnapshot, ResolvedOutboundTls, ValidatedLocalTlsSelection,
};
use edgion_resources::resources::refs::plugin_fields::{BoundExtProcTarget, BoundPluginEntry};
use edgion_resources::EdgionPlugin;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tonic::transport::{Channel, Endpoint};

use crate::plugins::http::common::outbound::egress::{
    default_block_private, egress_dns_cache_ttl, is_ip_allowed, EgressPolicy, EgressResolver,
};
use edgion_common::dns::ResolverSpec;
use sha2::{Digest, Sha256};

const TARGET_CACHE_CAP: usize = 1_024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

static TARGET_RUNTIMES: LazyLock<Mutex<HashMap<String, Weak<ExtProcTargetRuntime>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

enum ExtProcTargetRuntime {
    Authority(Channel),
    Service(Box<ServiceChannels>),
}

const SERVICE_CHANNEL_CAP: usize = 64;

struct ServiceChannels {
    key: String,
    port: u16,
    cursor: AtomicUsize,
    transport: ChannelTransport,
    policy: EgressPolicy,
    pool: Mutex<EndpointChannels>,
}

#[derive(Default)]
struct EndpointChannels {
    section: Weak<crate::backends::discovery::ResolvedServiceSection>,
    channels: HashMap<SocketAddr, Channel>,
}

impl ServiceChannels {
    #[allow(clippy::result_large_err)]
    fn next_channel(&self) -> Result<Channel, tonic::Status> {
        let mut pool = self.pool.lock();
        let Some(section) = crate::backends::get_roundrobin_store().ready_tcp_service_section(&self.key, self.port)
        else {
            pool.channels.clear();
            pool.section = Weak::new();
            return Err(tonic::Status::unavailable("ext_proc Service has no ready TCP endpoint"));
        };
        if pool.section.as_ptr() != Arc::as_ptr(&section) {
            pool.channels
                .retain(|addr, _| section.slot_for_addr(*addr).is_some_and(|slot| slot.ready));
            pool.section = Arc::downgrade(&section);
        }
        let addr = section
            .select_rr(&self.cursor)
            .ok_or_else(|| tonic::Status::unavailable("ext_proc Service has no ready TCP endpoint"))?;
        if let Some(channel) = pool.channels.get(&addr) {
            return Ok(channel.clone());
        }
        if pool.channels.len() == SERVICE_CHANNEL_CAP {
            // Random replacement avoids cyclic misses when round robin visits cap + 1 Pods.
            let i = rand::random_range(0..SERVICE_CHANNEL_CAP);
            if let Some(key) = pool.channels.keys().nth(i).copied() {
                pool.channels.remove(&key);
            }
        }
        let channel = self.transport.channel(DialTarget::Socket(addr, self.policy));
        pool.channels.insert(addr, channel.clone());
        Ok(channel)
    }
}

#[derive(Clone)]
enum DialTarget {
    Authority {
        host: Arc<str>,
        port: u16,
        resolver: Arc<EgressResolver>,
    },
    Socket(SocketAddr, EgressPolicy),
}

impl DialTarget {
    async fn connect(&self) -> std::io::Result<tokio::net::TcpStream> {
        match self {
            Self::Authority { host, port, resolver } => connect_admitted(resolver, host, *port).await,
            Self::Socket(addr, policy) => {
                let backend = pingora_core::protocols::l4::socket::SocketAddr::Inet(*addr);
                if !is_ip_allowed(addr.ip(), *policy, false)
                    || crate::backends::validate_endpoint_backend_addr(&backend, cfg!(test)).is_err()
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "ext_proc Service endpoint denied by egress policy",
                    ));
                }
                tokio::net::TcpStream::connect(addr).await
            }
        }
    }
}

struct ChannelTransport {
    endpoint: Endpoint,
    tls: Option<(TlsConnector, Arc<str>)>,
}

impl ChannelTransport {
    fn new(authority: &str, host: &str, resolved_tls: Option<&ResolvedOutboundTls>) -> Result<Self, String> {
        // The connector owns TLS. Tonic's dial URI and the HTTP/2 request origin are independent.
        let mut endpoint = Endpoint::from_shared(format!("http://{authority}"))
            .map_err(|_| "invalid ext_proc grpcService.target".to_string())?
            .connect_timeout(CONNECT_TIMEOUT);
        let tls = if let Some(resolved) = resolved_tls {
            let mut origin = endpoint.uri().clone().into_parts();
            origin.scheme = Some(http::uri::Scheme::HTTPS);
            endpoint = endpoint.origin(http::Uri::from_parts(origin).map_err(|_| "invalid ext_proc TLS origin")?);
            Some((
                TlsConnector::from(Arc::new(build_rustls_config(resolved)?)),
                Arc::from(host),
            ))
        } else {
            None
        };
        Ok(Self { endpoint, tls })
    }

    fn channel(&self, dial: DialTarget) -> Channel {
        let endpoint = self.endpoint.clone();
        if let Some((tls, host)) = self.tls.clone() {
            return endpoint.connect_with_connector_lazy(tower::service_fn(move |_| {
                let (dial, tls, host) = (dial.clone(), tls.clone(), Arc::clone(&host));
                async move {
                    let name = ServerName::try_from(host.as_ref()).map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid ext_proc DNS name")
                    })?;
                    let stream = tls.connect(name.to_owned(), dial.connect().await?).await?;
                    Ok::<_, std::io::Error>(TokioIo::new(stream))
                }
            }));
        }
        endpoint.connect_with_connector_lazy(tower::service_fn(move |_| {
            let dial = dial.clone();
            async move { dial.connect().await.map(TokioIo::new) }
        }))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProcessingPhase {
    RequestHeaders,
    ResponseHeaders,
    RequestBody,
    ResponseBody,
    RequestTrailers,
    ResponseTrailers,
}

impl ProcessingPhase {
    #[allow(clippy::result_large_err)]
    fn from_request(request: &ProcessingRequest) -> Result<Self, tonic::Status> {
        use edgion_common::ext_proc::proto::processing_request::Request;

        match request.request {
            Some(Request::RequestHeaders(_)) => Ok(Self::RequestHeaders),
            Some(Request::ResponseHeaders(_)) => Ok(Self::ResponseHeaders),
            Some(Request::RequestBody(_)) => Ok(Self::RequestBody),
            Some(Request::ResponseBody(_)) => Ok(Self::ResponseBody),
            Some(Request::RequestTrailers(_)) => Ok(Self::RequestTrailers),
            Some(Request::ResponseTrailers(_)) => Ok(Self::ResponseTrailers),
            None => Err(tonic::Status::invalid_argument(
                "ext_proc request has no processing phase",
            )),
        }
    }

    fn accepts(self, response: &ProcessingResponse) -> bool {
        use processing_response::Response;

        matches!(
            (self, response.response.as_ref()),
            (Self::RequestHeaders, Some(Response::RequestHeaders(_)))
                | (Self::ResponseHeaders, Some(Response::ResponseHeaders(_)))
                | (Self::RequestBody, Some(Response::RequestBody(_)))
                | (Self::ResponseBody, Some(Response::ResponseBody(_)))
                | (Self::RequestTrailers, Some(Response::RequestTrailers(_)))
                | (Self::ResponseTrailers, Some(Response::ResponseTrailers(_)))
        )
    }
}

#[cfg(test)]
include!("../../../../tests/support/plugins/http/ext_proc/client_test/93_function_item.rs");

#[cfg(test)]
include!("../../../../tests/support/plugins/http/ext_proc/client_test/106_function_item.rs");

async fn send_phase(
    sender: &mut Option<tokio::sync::mpsc::Sender<ProcessingRequest>>,
    request: ProcessingRequest,
    last_phase: bool,
) -> Result<(), tonic::Status> {
    sender
        .as_ref()
        .ok_or_else(|| tonic::Status::internal("ext_proc request stream was already closed"))?
        .send(request)
        .await
        .map_err(|_| tonic::Status::unavailable("ext_proc processor closed the request stream"))?;
    if last_phase {
        sender.take();
    }
    Ok(())
}

/// Thin wrapper around the generated ext_proc gRPC client.
#[derive(Clone)]
pub struct ExtProcClient {
    runtime: Arc<ExtProcTargetRuntime>,
    timeout: Duration,
}

impl ExtProcClient {
    /// Check the actual source and active TLS material before either cache is used.
    pub(super) fn validate_tls_entry<'a>(
        entry: &'a BoundPluginEntry<'_>,
        defaults: &GlobalOutboundTlsSnapshot,
    ) -> Result<Option<ValidatedLocalTlsSelection<'a>>, String> {
        let error = || "ext_proc TLS configuration is invalid".to_string();
        let EdgionPlugin::ExtProc(config) = entry.config() else {
            return Err(error());
        };
        entry.owner_namespace().map_err(|_| error())?;
        if !config.grpc_service.tls.enabled {
            return Ok(None);
        }
        let selection = entry.outbound_tls_selection().map_err(|_| error())?;
        let proof = validate_local_tls_selection(selection).map_err(|_| error())?;
        if proof.active_field().is_none() {
            return Err(error());
        }
        validate_active_tls_inheritance(&proof, defaults).map_err(|_| error())?;
        Ok(Some(proof))
    }

    /// Build a lazily-connecting client from the actual plugin entry and captured TLS defaults.
    ///
    /// Returns `Err` for a structurally invalid target or for any TLS
    /// configuration error surfaced by the shared outbound resolver (missing CA,
    /// invalid client identity, provider-cannot-disable-verify, ...). It never
    /// blocks on the network — the actual connection is established on first use.
    /// The config-layer `validation_error` already gates target/timeout, so a
    /// build failure here is unexpected and `ExtProc::create_attached` fails the plugin
    /// closed (drops it). That fail-closed behavior is intentional for ext_proc;
    /// do NOT add a secure fallback.
    pub fn new(entry: &BoundPluginEntry<'_>, defaults: &GlobalOutboundTlsSnapshot) -> Result<Self, String> {
        let EdgionPlugin::ExtProc(cfg) = entry.config() else {
            return Err("ext_proc TLS configuration is invalid".into());
        };
        let grpc = &cfg.grpc_service;
        let timeout = Duration::from_millis(grpc.timeout_ms);
        let tls_entry = Self::validate_tls_entry(entry, defaults)?;
        let (host, port, authority, service_key) = match entry.ext_proc_target()? {
            BoundExtProcTarget::Authority { host, port, authority } => (host.to_owned(), port, authority, None),
            BoundExtProcTarget::Service { identity, port } => {
                let namespace = identity.scope().namespace().ok_or("invalid ext_proc Service scope")?;
                let name = identity.name();
                let host = format!("{name}.{namespace}.svc");
                let authority = format!("{host}:{port}");
                (host, port, authority, Some(format!("{namespace}/{name}")))
            }
        };
        let resolved_tls = tls_entry
            .as_ref()
            .map(|proof| {
                resolve_validated_outbound_tls(proof, true, defaults)
                    .map_err(|_| "ext_proc TLS configuration is invalid".to_string())
            })
            .transpose()?;
        if let Some(resolved) = resolved_tls.as_ref() {
            validate_effective_tls_capabilities(resolved)?;
        }
        let mut hasher = Sha256::new();
        let block_private = default_block_private();
        hasher.update([u8::from(service_key.is_some())]);
        hasher.update(authority.as_bytes());
        fingerprint_effective_tls(&mut hasher, resolved_tls.as_ref());
        hasher.update([u8::from(block_private)]);
        let cache_key = format!("{:x}", hasher.finalize());
        if let Some(runtime) = TARGET_RUNTIMES.lock().get(&cache_key).and_then(Weak::upgrade) {
            return Ok(Self { runtime, timeout });
        }

        let transport = ChannelTransport::new(&authority, &host, resolved_tls.as_ref())?;
        let policy = EgressPolicy { block_private };
        let runtime = Arc::new(match service_key {
            Some(key) => ExtProcTargetRuntime::Service(Box::new(ServiceChannels {
                key,
                port,
                transport,
                policy,
                cursor: AtomicUsize::new(0),
                pool: Mutex::default(),
            })),
            None => ExtProcTargetRuntime::Authority(transport.channel(DialTarget::Authority {
                host: Arc::from(host),
                port,
                resolver: Arc::new(EgressResolver::new(
                    ResolverSpec::System,
                    policy,
                    egress_dns_cache_ttl(),
                )),
            })),
        });
        let mut cache = TARGET_RUNTIMES.lock();
        cache.retain(|_, runtime| runtime.strong_count() > 0);
        if let Some(existing) = cache.get(&cache_key).and_then(Weak::upgrade) {
            return Ok(Self {
                runtime: existing,
                timeout,
            });
        }
        if cache.len() >= TARGET_CACHE_CAP {
            return Err("ext_proc target cache reached its bounded capacity".to_string());
        }
        cache.insert(cache_key, Arc::downgrade(&runtime));
        Ok(Self { runtime, timeout })
    }

    /// Open one long-lived `Process` stream for a whole-request transaction
    /// (streamed body mode): the request-header verdict and every body-chunk
    /// verdict travel on the same stream, so the processor keeps its state
    /// across phases.
    ///
    /// The open is LAZY: no network work happens here and no response headers
    /// are awaited. The first `exchange` sends its message and only then
    /// awaits the call — a processor whose stack defers response headers
    /// until it has received (or sent) a message (grpc-go's default) would
    /// otherwise deadlock against an eager open until the timeout.
    pub fn open_stream(&self) -> ExtProcStream {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let outbound = tokio_stream::wrappers::ReceiverStream::new(rx);
        ExtProcStream {
            sender: Some(tx),
            inbound: InboundState::Opening(Box::pin(async move {
                let channel = match runtime.as_ref() {
                    ExtProcTargetRuntime::Authority(channel) => channel.clone(),
                    ExtProcTargetRuntime::Service(service) => service.next_channel()?,
                };
                ExternalProcessorClient::new(channel).process(outbound).await
            })),
            timeout: self.timeout,
        }
    }
}

/// Inbound side of a request-scoped stream: the un-awaited `process` call
/// until the first exchange resolves it, the live response stream afterwards.
#[allow(clippy::large_enum_variant)]
enum InboundState {
    Opening(
        futures::future::BoxFuture<
            'static,
            Result<tonic::Response<tonic::Streaming<ProcessingResponse>>, tonic::Status>,
        >,
    ),
    Open(tonic::Streaming<ProcessingResponse>),
    #[cfg(test)]
    Test(tokio::sync::mpsc::Receiver<Result<ProcessingResponse, tonic::Status>>),
}

/// A request-scoped bidirectional ext_proc stream (see
/// [`ExtProcClient::open_stream`]). Dropping it closes the outbound direction;
/// the processor observes the half-close and ends its side.
pub struct ExtProcStream {
    sender: Option<tokio::sync::mpsc::Sender<ProcessingRequest>>,
    inbound: InboundState,
    timeout: Duration,
}

impl ExtProcStream {
    #[allow(clippy::result_large_err)]
    fn reject_observable_unsolicited(&mut self) -> Result<(), tonic::Status> {
        use futures::FutureExt;

        #[cfg(test)]
        if let InboundState::Test(receiver) = &mut self.inbound {
            return match receiver.try_recv() {
                Ok(Ok(_)) => Err(tonic::Status::failed_precondition(
                    "ext_proc processor returned an unsolicited verdict",
                )),
                Ok(Err(status)) => Err(status),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => Ok(()),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    Err(tonic::Status::aborted("ext_proc processor closed the stream"))
                }
            };
        }

        let InboundState::Open(streaming) = &mut self.inbound else {
            return Ok(());
        };
        match streaming.message().now_or_never() {
            None => Ok(()),
            Some(Ok(Some(_))) => Err(tonic::Status::failed_precondition(
                "ext_proc processor returned an unsolicited verdict",
            )),
            Some(Ok(None)) => Err(tonic::Status::aborted("ext_proc processor closed the stream")),
            Some(Err(status)) => Err(status),
        }
    }

    async fn next_response(&mut self) -> Result<Option<ProcessingResponse>, tonic::Status> {
        if let InboundState::Opening(open) = &mut self.inbound {
            self.inbound = InboundState::Open(open.await?.into_inner());
        }
        match &mut self.inbound {
            InboundState::Open(streaming) => streaming.message().await,
            InboundState::Opening(_) => unreachable!("resolved above"),
            #[cfg(test)]
            InboundState::Test(receiver) => match receiver.recv().await {
                Some(result) => result.map(Some),
                None => Ok(None),
            },
        }
    }

    /// Send one message and await its phase-matched verdict under the
    /// per-message timeout (the first call also resolves the lazy stream open
    /// within the same bound). `last` half-closes the outbound direction after
    /// sending, validates the matching verdict, then uses one fresh timeout of
    /// the same configured duration to require clean inbound EOF. Keeping the
    /// terminal drain separately bounded avoids reducing the verdict budget by
    /// processor response latency. `ImmediateResponse` is always accepted; any
    /// other cross-phase verdict is a `failed_precondition`.
    pub async fn exchange(
        &mut self,
        request: ProcessingRequest,
        last: bool,
    ) -> Result<ProcessingResponse, tonic::Status> {
        self.reject_observable_unsolicited()?;
        let phase = ProcessingPhase::from_request(&request)?;
        let timeout = self.timeout;
        let exchange = async {
            send_phase(&mut self.sender, request, last).await?;
            self.next_response().await
        };
        let response = match tokio::time::timeout(timeout, exchange).await {
            Ok(Ok(Some(response))) => response,
            Ok(Ok(None)) => return Err(tonic::Status::aborted("ext_proc processor closed the stream")),
            Ok(Err(status)) => return Err(status),
            Err(_) => return Err(tonic::Status::deadline_exceeded("ext_proc verdict timed out")),
        };
        let terminal = matches!(
            response.response,
            Some(processing_response::Response::ImmediateResponse(_))
        );
        if !terminal && !phase.accepts(&response) {
            return Err(tonic::Status::failed_precondition(
                "ext_proc processor returned a verdict for the wrong phase",
            ));
        }
        if last {
            self.drain_clean_eof("ext_proc terminal drain timed out").await?;
        }
        Ok(response)
    }

    async fn drain_clean_eof(&mut self, timeout_message: &'static str) -> Result<(), tonic::Status> {
        let timeout = self.timeout;
        let drain = async {
            match self.next_response().await {
                Ok(None) => Ok(()),
                Ok(Some(_)) => Err(tonic::Status::failed_precondition(
                    "ext_proc processor returned a verdict after clean half-close",
                )),
                Err(status) => Err(status),
            }
        };
        tokio::time::timeout(timeout, drain)
            .await
            .map_err(|_| tonic::Status::deadline_exceeded(timeout_message))?
    }

    /// Cleanly half-close the outbound Process direction and wait for the
    /// processor to close its response direction. Retaining the inbound stream
    /// until EOF prevents a successful reduction from being observed as RPC
    /// cancellation by the processor.
    pub async fn finish_success(&mut self) -> Result<(), tonic::Status> {
        self.reject_observable_unsolicited()?;
        self.sender.take();
        self.drain_clean_eof("ext_proc clean half-close timed out").await
    }
}

/// Reject effective identity policies the ExtProc transport cannot enforce.
/// Check after inheritance is resolved and before any target runtime is reused.
fn validate_effective_tls_capabilities(resolved: &ResolvedOutboundTls) -> Result<(), String> {
    if let Some(validation) = resolved.san.as_ref() {
        if validation.hostname.is_some() {
            return Err("ext_proc TLS validation.hostname is unsupported; remove the hostname override".to_string());
        }
        if validation
            .subject_alt_names
            .as_ref()
            .is_some_and(|names| !names.is_empty())
        {
            return Err("ext_proc TLS validation.subjectAltNames is unsupported; remove the SAN policy".to_string());
        }
    }
    Ok(())
}

/// Build a rustls [`ClientConfig`] for the ext_proc dial from the resolved
/// outbound TLS settings (verify gate already applied by the resolver).
///
/// Root selection mirrors the LinkSys path:
/// - [`EffectiveCa::Custom`] → the PEM is the ONLY trust root (REPLACE).
/// - [`EffectiveCa::System`] → the process-wide OS trust set
///   ([`edgion_common::system_trust`]).
/// - `verify == false` → an accept-all verifier (reachable only because the
///   resolver honored the operator's verify=false (provider_can_disable=true)).
///
/// ALPN is fixed to `h2` so the gRPC channel negotiates HTTP/2.
fn build_rustls_config(
    resolved: &edgion_common::link_sys_core::outbound_tls::ResolvedOutboundTls,
) -> Result<ClientConfig, String> {
    let builder = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("ext_proc rustls provider error: {e}"))?;

    // Verifier / roots stage.
    let builder = if !resolved.verify {
        // Reachable only because canonical outbound TLS resolution honored the operator's verify=false (provider_can_disable=true).
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAllVerifier::new()))
    } else {
        let roots = match &resolved.ca {
            EffectiveCa::System => edgion_common::system_trust::system_trust().root_store(),
            EffectiveCa::Custom(bundles) => {
                let mut roots = RootCertStore::empty();
                let mut added = 0usize;
                for bundle in bundles {
                    for cert in CertificateDer::pem_slice_iter(bundle) {
                        let cert = cert.map_err(|e| format!("ext_proc TLS: invalid CA certificate PEM: {e}"))?;
                        roots
                            .add(cert)
                            .map_err(|e| format!("ext_proc TLS: failed to add CA certificate: {e}"))?;
                        added += 1;
                    }
                }
                if added == 0 {
                    return Err("ext_proc TLS CA PEM did not contain any valid certificates".to_string());
                }
                Arc::new(roots)
            }
        };
        builder.with_root_certificates(roots)
    };

    // Client identity stage.
    let mut config = match &resolved.client_identity {
        Some((cert_pem, key_pem)) => {
            let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
                .collect::<Result<_, _>>()
                .map_err(|e| format!("ext_proc TLS: invalid client certificate PEM: {e}"))?;
            if certs.is_empty() {
                return Err("ext_proc TLS client certificate PEM did not contain any certificates".to_string());
            }
            let key = PrivateKeyDer::from_pem_slice(key_pem.as_slice())
                .map_err(|e| format!("ext_proc TLS: invalid client private key PEM: {e}"))?;
            builder
                .with_client_auth_cert(certs, key)
                .map_err(|e| format!("ext_proc TLS: failed to configure client authentication: {e}"))?
        }
        None => builder.with_no_client_auth(),
    };

    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(config)
}

fn fingerprint_effective_tls(hasher: &mut Sha256, tls: Option<&ResolvedOutboundTls>) {
    let Some(tls) = tls else {
        hasher.update(b"plaintext");
        return;
    };
    hasher.update(b"tls");
    hasher.update([u8::from(tls.verify)]);
    match &tls.ca {
        EffectiveCa::System => hasher.update(b"system-ca"),
        EffectiveCa::Custom(bundles) => {
            hasher.update(b"custom-ca");
            for bundle in bundles {
                hasher.update((bundle.len() as u64).to_be_bytes());
                hasher.update(bundle);
            }
        }
    }
    if let Some((certificate, key)) = &tls.client_identity {
        hasher.update(b"mtls");
        hasher.update((certificate.len() as u64).to_be_bytes());
        hasher.update(certificate);
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key.as_slice());
    } else {
        hasher.update(b"no-mtls");
    }
    if let Some(san) = &tls.san {
        hasher.update(b"san");
        if let Ok(encoded) = serde_json::to_vec(san) {
            hasher.update(encoded);
        }
    }
}

async fn connect_admitted(
    resolver: &EgressResolver,
    host: &str,
    port: u16,
) -> Result<tokio::net::TcpStream, std::io::Error> {
    let addrs = resolver
        .resolve_socket_addrs(host, port)
        .await
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    let mut last_error = None;
    for addr in addrs {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "ext_proc target has no admitted address",
        )
    }))
}

/// Accept-all server-certificate verifier for the `verify == false` path.
///
/// Reached when an operator explicitly sets `verify=false` and the resolver
/// honored it. The caller owns the security responsibility. It trusts any
/// presented chain and any handshake signature.
#[derive(Debug)]
struct AcceptAllVerifier(rustls::crypto::WebPkiSupportedAlgorithms);

impl AcceptAllVerifier {
    fn new() -> Self {
        Self(rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }
}

impl rustls::client::danger::ServerCertVerifier for AcceptAllVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_schemes()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/ext_proc/client_test.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/ext_proc/client_test/service_ref.rs"]
mod service_ref;
