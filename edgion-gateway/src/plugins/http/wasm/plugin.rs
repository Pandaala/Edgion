//! Wasm plugin — executes proxy-wasm guests at the request-header,
//! request-body (buffer mode selected by an exported hook, with optional
//! operator `body:` policy), and
//! response-header phases. See mod.rs docs for scope and limitations.

use bytes::Bytes;
use edgion_resources::response_header_policy::is_protected_response_header;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use async_trait::async_trait;

use std::sync::Arc;

use super::callout::resolve_callouts_on;
use super::host_abi::{
    HeaderOp, LocalResponse, StagedRequestBody, WasmPhase, MAP_HTTP_REQUEST_HEADERS, MAP_HTTP_RESPONSE_HEADERS,
};
use super::vm_manager::{global_vm_manager, CalloutGrant, ModuleEntry, VmLease, WasmRuntime};
use crate::observe::metrics::registry::record_wasm_fail_mode;
use crate::plugins::runtime::log::la;
use crate::plugins::runtime::{DyeOutcome, PluginLog, PluginSession, PluginSessionHeaderExt, RequestFilter};
use crate::request_body::BodyReadError;
use edgion_resources::filters::PluginRunningResult;

use edgion_common::link_sys_core::outbound_tls::{
    validate_active_tls_inheritance, validate_local_tls_selection, GlobalOutboundTlsSnapshot,
    ValidatedLocalTlsSelection,
};
use edgion_resources::resources::refs::plugin_fields::BoundPluginEntry;
use edgion_resources::{EdgionErrorCode, EdgionPlugin};

const PLUGIN_NAME: &str = "Wasm";

pub struct WasmPlugin {
    pub(super) identity: Arc<()>,
    name: String,
    /// Mutable Wasm state belongs to this plugin instance. The common plugin
    /// runtime keeps this owner alive while requests still use the plugin.
    pub(super) runtime: WasmRuntime,
    /// Bounded-cardinality source descriptor for metrics.
    pub(super) metrics_label: String,
    /// Normalized callout allowlist origins, shared into each phase's
    /// `HostState` via `arm_dispatch`. Empty = callouts disabled.
    callout_allowlist: Arc<[String]>,
}

impl WasmPlugin {
    pub(crate) fn create_attached(
        deployments: &mut Vec<Arc<super::vm_manager::artifacts::Deployment>>,
        entry: &BoundPluginEntry<'_>,
        defaults: &GlobalOutboundTlsSnapshot,
    ) -> Option<(
        Box<dyn RequestFilter>,
        Box<dyn crate::plugins::runtime::UpstreamResponse>,
    )> {
        let plugin = Arc::new(Self::build(entry, defaults).ok()?);
        deployments.extend(plugin.runtime.deployment.iter().cloned());
        Some((Box::new(plugin.clone()), Box::new(plugin)))
    }
    pub(crate) fn validate_tls_entry<'a>(
        entry: &'a BoundPluginEntry<'_>,
        defaults: &GlobalOutboundTlsSnapshot,
    ) -> Result<Option<ValidatedLocalTlsSelection<'a>>, String> {
        let error = || "wasm TLS configuration is invalid".to_string();
        let EdgionPlugin::Wasm(config) = entry.config() else {
            return Err(error());
        };
        entry.owner_namespace().map_err(|_| error())?;
        if config.source.url.is_none() {
            return Ok(None);
        }
        let selection = entry.outbound_tls_selection().map_err(|_| error())?;
        let proof = validate_local_tls_selection(selection).map_err(|_| error())?;
        validate_active_tls_inheritance(&proof, defaults).map_err(|_| error())?;
        Ok(Some(proof))
    }

    fn build(entry: &BoundPluginEntry<'_>, defaults: &GlobalOutboundTlsSnapshot) -> Result<Self, String> {
        Self::validate_tls_entry(entry, defaults)?;
        let EdgionPlugin::Wasm(config) = entry.config() else {
            return Err("wasm TLS configuration is invalid".to_string());
        };
        config
            .validate()
            .map_err(|_| "wasm configuration is invalid".to_string())?;
        // Admission validation already rejects malformed entries; a residual
        // bad entry here (e.g. a file-mode gateway without the controller
        // validation) is dropped with a WARN rather than failing the plugin.
        let mut callout_allowlist: Vec<String> = config
            .callout_allowlist
            .iter()
            .filter_map(
                |raw| match edgion_resources::plugin_configs::normalize_callout_origin(raw) {
                    Ok(o) => Some(o),
                    Err(e) => {
                        tracing::warn!(error = %e, "wasm calloutAllowlist entry dropped");
                        None
                    }
                },
            )
            .collect();
        // Keep the normalized authorization set stable and duplicate-free.
        callout_allowlist.sort();
        callout_allowlist.dedup();
        let callout_allowlist: Arc<[String]> = Arc::from(callout_allowlist);
        let runtime = global_vm_manager().new_runtime(
            entry,
            defaults,
            CalloutGrant {
                allowlist: callout_allowlist.clone(),
                timeout_ms: config.callout_timeout_ms,
            },
        )?;
        let plugin = WasmPlugin {
            identity: Arc::new(()),
            name: PLUGIN_NAME.to_string(),
            runtime,
            metrics_label: config.source.metrics_label(),
            callout_allowlist,
        };
        // Warm this runtime so the first request does not pay compile
        // latency (best-effort; lazy load covers the miss).
        plugin.runtime.spawn_preload();
        Ok(plugin)
    }

    pub(crate) fn create_request(
        deployments: &mut Vec<Arc<super::vm_manager::artifacts::Deployment>>,
        entry: &BoundPluginEntry<'_>,
        defaults: &GlobalOutboundTlsSnapshot,
    ) -> Option<Box<dyn RequestFilter>> {
        Self::build(entry, defaults).ok().map(|plugin| {
            deployments.extend(plugin.runtime.deployment.iter().cloned());
            Box::new(plugin) as Box<dyn RequestFilter>
        })
    }

    /// Single choke point for every Wasm fail-open/fail-close decision
    /// (VM trap, callout failure, no-resume, module-load failure, pool-
    /// acquire failure). Also the single choke point for the dye suite's
    /// dependency-failure recording: `record_outcome` is called here, before
    /// returning `PluginRunningResult`, so it is always ordered before the
    /// runtime's own response write. `reason` is not further sub-classified
    /// (e.g. VM trap vs. epoch-deadline trap are not distinguished at this
    /// call site), so the kebab-cased `reason` itself is the most accurate
    /// cause available.
    pub(super) fn fail_mode(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
        reason: &str,
    ) -> PluginRunningResult {
        self.fail_with_label(session, log, reason, &self.metrics_label)
    }

    pub(super) fn fail_with_label(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
        reason: &str,
        label: &str,
    ) -> PluginRunningResult {
        let cause = if reason.contains(' ') {
            Cow::Owned(reason.replace(' ', "-"))
        } else {
            Cow::Borrowed(reason)
        };
        if self.runtime.config().fail_open {
            record_wasm_fail_mode(label, reason, "open");
            log.push_fmt("wasm {}:fail-open", la![reason]);
            session.record_outcome(DyeOutcome::FailOpen, &cause);
            PluginRunningResult::GoodNext
        } else {
            record_wasm_fail_mode(label, reason, "close");
            log.push_fmt("wasm {}:fail-close", la![reason]);
            session.record_outcome(DyeOutcome::FailClose, &cause);
            PluginRunningResult::ErrResponse {
                status: 500,
                body: Some(Bytes::from_static(b"wasm plugin error")),
            }
        }
    }

    pub(super) fn properties(session: &dyn PluginSession, phase: WasmPhase) -> HashMap<String, String> {
        // Five common properties plus the optional response status.
        let mut p = HashMap::with_capacity(6);
        p.insert("request.path".to_string(), session.get_path().to_string());
        p.insert("request.method".to_string(), session.get_method().to_string());
        p.insert(
            "request.host".to_string(),
            session.request_authority().unwrap_or_default().to_owned(),
        );
        p.insert("source.address".to_string(), session.remote_ip().to_string());
        p.insert("plugin_name".to_string(), PLUGIN_NAME.to_string());
        if phase == WasmPhase::ResponseHeaders {
            if let Some(code) = session.get_response_status() {
                p.insert("response.code".to_string(), code.to_string());
            }
        }
        p
    }

    /// Request-headers execution with callout + Pause support. The context
    /// stays open across callout delivery so the paused guest can receive
    /// `proxy_on_http_call_response` and then resume (continue_request) or
    /// short-circuit (send_local_response).
    async fn run_leased_request(
        &self,
        entry: Arc<ModuleEntry>,
        lease: VmLease,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> PluginRunningResult {
        let binding = super::request::WasmRequestBinding::new(self.identity.clone(), lease);
        if !session.install_wasm_binding(binding.clone()) {
            binding.abort();
            return self.fail_with_label(session, log, "binding", &entry.metrics_label);
        }
        let Some(mut loan) = binding.take() else {
            return self.fail_with_label(session, log, "binding", &entry.metrics_label);
        };
        let lease = &mut loan.execution().lease;
        let request_headers = session.request_headers();
        let num_headers = request_headers.len() as i32;
        let props = Self::properties(session, WasmPhase::RequestHeaders);
        // Whole-body mode always has its own terminal callback, even for an
        // empty body. Otherwise use actual transport evidence when available.
        let eos = !entry.has_request_body_hook() && session.request_headers_end_stream() == Some(true);
        lease
            .state_mut()
            .begin_phase(WasmPhase::RequestHeaders, request_headers, Vec::new(), props);
        lease
            .state_mut()
            .arm_dispatch(self.callout_allowlist.clone(), self.runtime.config().callout_timeout_ms);
        let Ok(action) = lease.open_request(num_headers, eos) else {
            return self.fail_with_label(session, log, "trap", &entry.metrics_label);
        };
        let ctx_id = lease.context_id().expect("opened request context");
        let paused = action != 0;
        let had_callouts = !lease.state().frame.pending_callouts.is_empty();
        if paused && had_callouts {
            match self
                .resolve_callouts(
                    lease,
                    ctx_id,
                    log,
                    request_deadline(session.ctx()),
                    &entry.metrics_label,
                )
                .await
            {
                Ok(true) => {}
                Ok(false) if lease.state().frame.local_response.is_some() => {
                    return self.finish_callback(lease, session, log, action, true);
                }
                _ => return self.fail_with_label(session, log, "callout", &entry.metrics_label),
            }
        } else if had_callouts {
            // An undelivered SDK token can outlive a deleted HTTP context.
            // Reject the unsupported fire-and-forget contract and discard.
            return self.fail_with_label(session, log, "callout requires pause", &entry.metrics_label);
        }
        if paused
            && had_callouts
            && !lease.state().frame.continue_requested
            && lease.state().frame.local_response.is_none()
        {
            return self.fail_with_label(session, log, "no-resume", &entry.metrics_label);
        }
        let headers_result = self.finish_callback(lease, session, log, action, had_callouts);
        let result = if matches!(headers_result, PluginRunningResult::GoodNext) {
            self.run_request_body_phase(&entry, lease, session, log).await
        } else {
            headers_result
        };
        loan.complete();
        result
    }

    /// Buffer-mode request-body drive. Runs only when the guest exports
    /// `proxy_on_request_body`. `read_request_body` returns bytes already
    /// captured by an optional pre-execution body gate or lazily captures them
    /// while the request is still in the request-body phase. A mock or alternate
    /// adapter may return `Err(Unimplemented)`, which routes through `fail_mode`
    /// like any other body-read failure. A `NotBuffered` refusal is distinct: it
    /// fails closed unconditionally regardless of `failOpen`, since the guest's
    /// body hook would otherwise inspect nothing (see the read match below).
    /// The existing HTTP object remains alive across capture and publication.
    async fn run_request_body_phase(
        &self,
        entry: &Arc<ModuleEntry>,
        lease: &mut VmLease,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
    ) -> PluginRunningResult {
        if !entry.has_request_body_hook() {
            return PluginRunningResult::GoodNext;
        }
        let cap = session.ctx().request_body_config.max_body_size_bytes;
        let body = match session.read_request_body(Some(cap)).await {
            Ok(b) => b,
            // A refusal is unconditionally fail-close (design R5): the guest's
            // body hook would inspect nothing, and `failOpen` governs wasm
            // runtime failures, not admission. The precise reason is already on
            // ctx as an `EdgionErrorCode`, recorded by the read adapter.
            Err(BodyReadError::NotBuffered) => {
                lease.poison();
                log.push_err("wasm body-refused");
                return PluginRunningResult::ErrResponse {
                    status: 500,
                    body: Some(Bytes::from_static(b"body unavailable")),
                };
            }
            Err(BodyReadError::BufferLimitExceeded { .. }) => {
                lease.poison();
                session.record_error(EdgionErrorCode::BodyReadTooLarge);
                log.push_err("wasm body-buffer-limit");
                return PluginRunningResult::ErrResponse {
                    status: 413,
                    body: None,
                };
            }
            // A capture-storage failure is unconditionally fail-close, matching
            // `body_gate.rs::body_read_failure_result`: consumed bytes were
            // never stored, so no forwarding copy of the body exists and
            // `failOpen` cannot help this request.
            Err(BodyReadError::CapacityExceeded) => {
                return body_capacity_exhausted(lease, session, log);
            }
            Err(BodyReadError::StorageFailure) => {
                lease.poison();
                session.record_error(EdgionErrorCode::BodyCaptureStorageFailed);
                log.push_err("wasm body-storage-failed");
                return PluginRunningResult::ErrResponse {
                    status: 500,
                    body: None,
                };
            }
            // Genuine read failures keep the configured policy, but must still
            // be alertable: `fail_mode` only writes a `PluginLog` line (nested
            // per-plugin array), while the access log's structured diagnostics
            // array is populated solely by `ctx.record_error`. Mirror the
            // `body_gate.rs::body_read_failure_result` mapping so both paths
            // agree.
            Err(err) => {
                lease.poison();
                session.record_error(match err {
                    BodyReadError::TooLarge { .. } => EdgionErrorCode::BodyReadTooLarge,
                    BodyReadError::BufferLimitExceeded { .. } => EdgionErrorCode::BodyReadTooLarge,
                    BodyReadError::Timeout => EdgionErrorCode::BodyReadTimeout,
                    BodyReadError::Incomplete => EdgionErrorCode::BodyReadAborted,
                    BodyReadError::Unimplemented => EdgionErrorCode::BodyReadUnimplemented,
                    // Handled above; unreachable here.
                    BodyReadError::NotBuffered => EdgionErrorCode::BodyRefusedStage,
                    BodyReadError::StorageFailure => EdgionErrorCode::BodyCaptureStorageFailed,
                    BodyReadError::CapacityExceeded => EdgionErrorCode::BodyCaptureCapacityExceeded,
                    BodyReadError::GenerationConflict => EdgionErrorCode::BodyMutationConflict,
                });
                return self.fail_with_label(session, log, "body read", &entry.metrics_label);
            }
        };
        let size = body.len() as i32;
        let request_headers = session.request_headers();
        let props = Self::properties(session, WasmPhase::RequestBody);
        lease
            .state_mut()
            .begin_phase(WasmPhase::RequestBody, request_headers, Vec::new(), props);
        {
            let state = lease.state_mut();
            state.frame.request_body = StagedRequestBody::Original(body);
            state.frame.request_body_lease = session.ctx().request_body.capture_lease();
            state.frame.request_body_limit = usize::try_from(cap).unwrap_or(usize::MAX);
        }
        let action = lease.call_bound("proxy_on_request_body", size, true);
        // SDKs can ignore the SET status, send a local reply, or trap on error.
        // Admission failure takes precedence in all three cases.
        if lease.state().frame.request_body_capacity_exceeded {
            return body_capacity_exhausted(lease, session, log);
        }
        let Ok(action) = action else {
            return self.fail_with_label(session, log, "trap", &entry.metrics_label);
        };
        if lease.state().frame.local_response.is_some() {
            // The proxied request has ended. Finish the deliberate local
            // response without attempting an irrelevant BodyStorage write.
            return self.finish_callback(lease, session, log, action, false);
        }
        let request_body = std::mem::take(&mut lease.state_mut().frame.request_body).into_edited();
        if let Some(body) = request_body {
            if let Err(error) = session.overwrite_admitted_request_body(body).await {
                if matches!(error, BodyReadError::CapacityExceeded) {
                    return body_capacity_exhausted(lease, session, log);
                }
                lease.poison();
                session.record_error(match error {
                    BodyReadError::BufferLimitExceeded { .. } | BodyReadError::TooLarge { .. } => {
                        EdgionErrorCode::BodyReadTooLarge
                    }
                    BodyReadError::StorageFailure => EdgionErrorCode::BodyCaptureStorageFailed,
                    BodyReadError::CapacityExceeded => EdgionErrorCode::BodyCaptureCapacityExceeded,
                    BodyReadError::GenerationConflict => EdgionErrorCode::BodyMutationConflict,
                    BodyReadError::Timeout => EdgionErrorCode::BodyReadTimeout,
                    BodyReadError::Incomplete => EdgionErrorCode::BodyReadAborted,
                    BodyReadError::Unimplemented => EdgionErrorCode::BodyReadUnimplemented,
                    BodyReadError::NotBuffered => EdgionErrorCode::BodyRefusedStage,
                });
                return self.fail_with_label(session, log, "body mutation", &entry.metrics_label);
            }
        }
        // Apply request-header operations only after the Body generation is
        // committed. On fail-open publication failure, neither half of a
        // guest's logically coupled Content-Type/body rewrite leaks through.
        self.finish_callback(lease, session, log, action, false)
    }

    /// Execute queued callouts and deliver each result to the paused guest
    /// (see [`resolve_callouts_on`] for the bounded delivery loop), recording
    /// the delivered/leftover counts in the plugin log. Leftovers after the
    /// round cap or early resume poison the execution. The caller preserves a
    /// successful local response, otherwise applies the configured failure mode.
    async fn resolve_callouts(
        &self,
        lease: &mut VmLease,
        ctx_id: i32,
        log: &mut PluginLog,
        deadline: Option<tokio::time::Instant>,
        label: &str,
    ) -> Result<bool, String> {
        let outcome =
            resolve_callouts_on(lease, ctx_id, self.runtime.config().callout_timeout_ms, label, deadline).await?;
        log.push_fmt("wasm callouts={} leftover={}", la![outcome.delivered, outcome.leftover]);
        Ok(outcome.leftover == 0)
    }

    /// Drain guest results (header ops, local response, logs) onto the
    /// session and translate the guest action into a plugin result.
    pub(super) fn finish_callback(
        &self,
        lease: &mut VmLease,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
        action: i32,
        had_callouts: bool,
    ) -> PluginRunningResult {
        // Drain results out of the store before the lease returns to the pool.
        let state = lease.state_mut();
        let ops = std::mem::take(&mut state.frame.pending_ops);
        let local = state.frame.local_response.take();
        let guest_logs = state.frame.log_lines.len();
        lease.state_mut().release_phase_payloads();

        let op_count = ops.len();
        apply_ops(session, ops);

        if let Some(local) = local {
            return finish_local_response(session, log, local);
        }
        if action != 0 && !had_callouts {
            // Pause without a callout cannot be honored (nothing to wait for).
            log.push_fmt("wasm ok ops={} pause-ignored", la![op_count]);
        } else {
            log.push_fmt("wasm ok ops={} logs={}", la![op_count, guest_logs]);
        }
        PluginRunningResult::GoodNext
    }
}

fn body_capacity_exhausted(
    lease: &mut VmLease,
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
) -> PluginRunningResult {
    lease.poison();
    lease.state_mut().release_phase_payloads();
    session.record_error(EdgionErrorCode::BodyCaptureCapacityExceeded);
    log.push_err("body-capacity-exhausted");
    PluginRunningResult::ErrResponse {
        status: 503,
        body: None,
    }
}

fn apply_ops(session: &mut dyn PluginSession, ops: Vec<HeaderOp>) {
    for op in ops {
        let result = match op {
            HeaderOp::Set {
                map: MAP_HTTP_REQUEST_HEADERS,
                name,
                value,
            } => session.set_request_header(&name, &value),
            HeaderOp::Add {
                map: MAP_HTTP_REQUEST_HEADERS,
                name,
                value,
            } => session.append_request_header(&name, &value),
            HeaderOp::Remove {
                map: MAP_HTTP_REQUEST_HEADERS,
                name,
            } => session.remove_request_header(&name),
            HeaderOp::Set {
                map: MAP_HTTP_RESPONSE_HEADERS,
                name,
                value,
            } => session.set_response_header(&name, &value),
            HeaderOp::Add {
                map: MAP_HTTP_RESPONSE_HEADERS,
                name,
                value,
            } => session.append_response_header(&name, &value),
            HeaderOp::Remove {
                map: MAP_HTTP_RESPONSE_HEADERS,
                name,
            } => session.remove_response_header(&name),
            HeaderOp::ReplaceAll { map, remove, pairs } => {
                // Replace editable fields. Transport-owned response fields survive;
                // omitted ordinary fields (credentials, cookies, identity) do not.
                for name in remove {
                    if map == MAP_HTTP_RESPONSE_HEADERS && is_protected_response_header(&name) {
                        continue;
                    }
                    let _ = match map {
                        MAP_HTTP_REQUEST_HEADERS => session.remove_request_header(&name),
                        MAP_HTTP_RESPONSE_HEADERS => session.remove_response_header(&name),
                        _ => Ok(()),
                    };
                }
                // Install the new vector: `set` (replace-all) for the first
                // occurrence of each name, `append` for subsequent duplicates so
                // repeated values (e.g. multiple Set-Cookie) stay distinct
                // instead of collapsing to the last one.
                let mut seen: HashSet<String> = HashSet::new();
                for (name, value) in pairs {
                    if map == MAP_HTTP_RESPONSE_HEADERS && is_protected_response_header(&name) {
                        continue;
                    }
                    let first = seen.insert(name.to_ascii_lowercase());
                    let _ = match (map, first) {
                        (MAP_HTTP_REQUEST_HEADERS, true) => session.set_request_header(&name, &value),
                        (MAP_HTTP_REQUEST_HEADERS, false) => session.append_request_header(&name, &value),
                        (MAP_HTTP_RESPONSE_HEADERS, true) => session.set_response_header(&name, &value),
                        (MAP_HTTP_RESPONSE_HEADERS, false) => session.append_response_header(&name, &value),
                        _ => Ok(()),
                    };
                }
                Ok(())
            }
            _ => Ok(()), // unknown map id: ignore
        };
        // Header-apply failure on the request hot path: ignored (best-effort op
        // drain); no tracing (Iron rule 3).
        let _ = result;
    }
}

fn finish_local_response(
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
    local: LocalResponse,
) -> PluginRunningResult {
    // The guest header map may repeat a name (e.g. multiple Set-Cookie).
    // Apply the first occurrence of each name with set semantics (replace any
    // carried-over value) and every later occurrence with append semantics, so
    // non-combinable fields like Set-Cookie survive instead of collapsing to
    // the last value. Set-semantics-for-all would drop every value but the last.
    let mut seen: HashSet<Cow<'_, str>> = HashSet::new();
    for (name, value) in &local.headers {
        let normalized = if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name.as_str())
        };
        let _ = if seen.insert(normalized) {
            session.set_response_header(name, value)
        } else {
            session.append_response_header(name, value)
        };
    }
    log.push_fmt("wasm local {}", la![local.status]);
    let body = (!local.body.is_empty()).then(|| Bytes::from(local.body));
    PluginRunningResult::ErrResponse {
        status: local.status,
        body,
    }
}

#[async_trait]
impl RequestFilter for WasmPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    async fn run_request(&self, session: &mut dyn PluginSession, log: &mut PluginLog) -> PluginRunningResult {
        if !self.runtime.config().request_hooks {
            let binding = super::request::WasmRequestBinding::pending_with(
                self.identity.clone(),
                self.runtime.deployment.as_ref().map(|d| d.select()),
            );
            return if session.install_wasm_binding(binding) {
                PluginRunningResult::GoodNext
            } else {
                self.fail_mode(session, log, "binding")
            };
        }
        let Ok(entry) = self.runtime.get_or_load().await else {
            // Hot path: `fail_mode` records the metric and PluginLog entry; no tracing.
            return self.fail_mode(session, log, "load");
        };
        let Ok(lease) = entry.acquire(self.runtime.config().timeout_ms) else {
            return self.fail_with_label(session, log, "acquire", &entry.metrics_label);
        };
        self.run_leased_request(entry, lease, session, log).await
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/wasm/plugin_test.rs"]
pub(super) mod tests;

/// Use the existing absolute transport/request deadlines, never a new Wasm
/// binding lifetime. Long streams without such a deadline remain unbounded.
fn request_deadline(ctx: &crate::EdgionHttpContext) -> Option<tokio::time::Instant> {
    let route = ctx
        .request_timeout()
        .and_then(|timeout| ctx.start_time.checked_add(timeout));
    [route, ctx.request_info.grpc_client_deadline()]
        .into_iter()
        .flatten()
        .min()
        .map(tokio::time::Instant::from_std)
}
