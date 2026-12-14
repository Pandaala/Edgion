use super::budget::Reservation;
use crate::EdgionHttpContext;
use edgion_resources::grpc_transcoding::{CompiledBinding, CompiledGrpcTranscoder};
use parking_lot::Mutex;
use pingora_http::{RequestHeader, ResponseHeader};
use pingora_proxy::{
    ResponseHeadBoundary, ResponseHeadBoundaryAction, ResponseHeadCommitPlan, ResponseHeadHoldLimits,
    ResponseHeadReplacement, ResponseHeadSource,
};
use std::{
    hash::{Hash, Hasher},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Pending,
    Success,
    RpcStatus,
    MissingStatus,
    InvalidFraming,
    InvalidMedia,
    Expired,
    OutputLimit,
    Interrupted,
    OwnerConflict,
}
impl Outcome {
    fn failure(self) -> bool {
        !matches!(self, Self::Pending | Self::Success)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Pending | Self::Interrupted => "exchange interrupted",
            Self::Success => "exchange completed",
            Self::RpcStatus => "upstream status failed",
            Self::MissingStatus => "terminal status invalid",
            Self::InvalidFraming => "response framing invalid",
            Self::InvalidMedia => "response media invalid",
            Self::Expired => "exchange deadline expired",
            Self::OutputLimit => "output budget exhausted",
            Self::OwnerConflict => "conversion owner conflict",
        }
    }
}
struct TerminalOutcome {
    kind: Outcome,
    status: Option<u8>,
    logged: bool,
}
impl TerminalOutcome {
    fn interrupt_pending(&mut self) {
        if self.kind == Outcome::Pending {
            self.kind = Outcome::Interrupted;
        }
    }
}

/// Request-owned upstream RPC intent. This never changes downstream protocol flags.
pub struct GrpcTranscodingPlan {
    pub(crate) compiled: Arc<CompiledGrpcTranscoder>,
    pub(crate) binding: Arc<CompiledBinding>,
    reservation: Mutex<Option<Arc<Reservation>>>,
    pub(crate) deadline: Instant,
    pub(crate) deadline_source: crate::response::deadline::DeadlineSource,
    pub(crate) request_len: usize,
    pub(crate) generation: Option<u64>,
    pub(crate) conflict: AtomicBool,
    pub(crate) invalid_response: AtomicBool,
    pub(crate) template: Mutex<Option<ResponseHeader>>,
    pub(crate) ready: Mutex<Option<ResponseHeadReplacement>>,
    pub(crate) terminal: Mutex<Option<bytes::Bytes>>,
    outcome: Mutex<TerminalOutcome>,
}
impl GrpcTranscodingPlan {
    pub(super) fn new(
        compiled: Arc<CompiledGrpcTranscoder>,
        binding: Arc<CompiledBinding>,
        reservation: Arc<Reservation>,
        request_len: usize,
    ) -> Self {
        let deadline = Instant::now() + compiled.timeout;
        Self {
            compiled,
            binding,
            reservation: Mutex::new(Some(reservation)),
            request_len,
            deadline,
            deadline_source: crate::response::deadline::DeadlineSource::Hold,
            generation: None,
            conflict: AtomicBool::new(false),
            invalid_response: AtomicBool::new(false),
            template: Mutex::new(None),
            ready: Mutex::new(None),
            terminal: Mutex::new(None),
            outcome: Mutex::new(TerminalOutcome {
                kind: Outcome::Pending,
                status: None,
                logged: false,
            }),
        }
    }
    pub(crate) fn output(&self, bytes: Vec<u8>) -> Result<bytes::Bytes, ()> {
        let result = self.reservation.lock().as_ref().ok_or(())?.output(bytes);
        if result.is_err() {
            self.record(Outcome::OutputLimit);
        }
        result
    }
    pub(crate) fn record(&self, kind: Outcome) {
        let mut outcome = self.outcome.lock();
        if !outcome.kind.failure() {
            outcome.kind = kind;
        }
    }
    pub(crate) fn record_status(&self, status: u8) {
        self.outcome.lock().status.get_or_insert(status);
    }
    pub(crate) fn interrupted(&self) {
        self.outcome.lock().interrupt_pending();
    }
    pub(crate) fn response_valid(&self) -> bool {
        if self.conflict.load(Ordering::Acquire) {
            self.record(Outcome::OwnerConflict);
            return false;
        }
        if self.expired() {
            self.record(Outcome::Expired);
            return false;
        }
        !self.invalid_response.load(Ordering::Acquire)
    }
    pub(crate) fn finalize_log(&self, ctx: &mut EdgionHttpContext) {
        let mut outcome = self.outcome.lock();
        outcome.interrupt_pending();
        if outcome.logged {
            return;
        }
        outcome.logged = true;
        if let Some(status) = outcome.status {
            ctx.request_info.set_grpc_status(status.into());
        }
        // Enrich the one request-stage plugin entry after all streaming work.
        for stage in ctx.stage_logs_mut() {
            for log in stage.filters.iter_mut().chain(
                stage
                    .edgion_plugins
                    .iter_mut()
                    .flat_map(|resource| resource.logs.iter_mut()),
            ) {
                if log.name == "GrpcJsonTranscoder" {
                    if outcome.kind.failure() {
                        log.push_err(outcome.kind.label());
                    } else {
                        log.push(outcome.kind.label());
                    }
                    return;
                }
            }
        }
    }
    pub(crate) fn release_reservation(&self) {
        self.reservation.lock().take();
    }
    pub(crate) fn streaming(&self) -> bool {
        self.binding.method.is_server_streaming()
    }
    pub(super) fn converts_status(&self) -> bool {
        self.compiled.converts_status() && !self.streaming()
    }
    pub(crate) fn discard_consumed_status(&self, trailers: &mut http::HeaderMap) {
        // Hold charges the original trailers before downstream trailer filtering.
        // Keep all unrelated metadata subject to its existing aggregate limit.
        if self.converts_status() && self.outcome.lock().kind == Outcome::RpcStatus {
            for name in ["grpc-status", "grpc-message", "grpc-status-details-bin"] {
                trailers.remove(name);
            }
        }
    }
    pub(crate) fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
    pub(crate) fn reject_mutation(&self) {
        self.conflict.store(true, Ordering::Release);
        self.record(Outcome::OwnerConflict);
    }
    pub(crate) fn head_plan(
        &self,
        source: ResponseHeadSource,
        response: &ResponseHeader,
    ) -> pingora_core::Result<ResponseHeadCommitPlan> {
        if !self.response_valid()
            || source != ResponseHeadSource::Origin
            || response.status.as_u16() != 200
            || !super::response::json_headers_valid(response, self.streaming(), self.compiled.format)
        {
            self.record(Outcome::InvalidMedia);
            return Err(failure());
        }
        if self.streaming() {
            return Ok(ResponseHeadCommitPlan::Immediate);
        }
        let mut size = 0usize;
        let mut fields = 0;
        for (name, value) in &response.headers {
            size = size.saturating_add(name.as_str().len() + value.as_bytes().len() + 4);
            fields += 1;
            if size > 8192 || fields > 64 {
                return Err(failure());
            }
        }
        *self.template.lock() = Some(response.clone());
        Ok(ResponseHeadCommitPlan::hold(ResponseHeadHoldLimits::new(
            self.compiled.limits.response + 5,
            self.compiled.limits.json,
            8,
            4096,
            8192,
            4096,
            self.deadline.saturating_duration_since(Instant::now()),
        )))
    }
    pub(crate) fn boundary(&self, boundary: ResponseHeadBoundary) -> ResponseHeadBoundaryAction {
        if self.response_valid() && boundary == ResponseHeadBoundary::CleanTerminalWithoutDecision {
            if let Some(ready) = self.ready.lock().take() {
                return ResponseHeadBoundaryAction::Replace(ready);
            }
        }
        self.record(Outcome::Interrupted);
        self.ready.lock().take();
        ResponseHeadBoundaryAction::Fail(failure())
    }
    pub(crate) fn clear_output(&self) {
        self.ready.lock().take();
        self.terminal.lock().take();
        self.template.lock().take();
        self.release_reservation();
    }
}
pub(crate) fn failure() -> Box<pingora_core::Error> {
    let mut e = pingora_core::Error::explain(pingora_core::ErrorType::HTTPStatus(502), "gRPC transcoding failed");
    e.set_retry(false);
    e
}
pub(crate) fn validate_request(request: &RequestHeader, ctx: &EdgionHttpContext) -> pingora_core::Result<()> {
    let Some(plan) = &ctx.grpc_transcoding else {
        return Ok(());
    };
    if ctx.has_request_body_stream_handlers() || ctx.ai_state().is_some() {
        plan.reject_mutation();
        return Err(failure());
    }
    if !plan.response_valid()
        || request.method != http::Method::POST
        || request.uri.path_and_query().map(|p| p.as_str()) != Some(plan.binding.rpc_path.as_str())
        || ctx.request_body.generation() != plan.generation
    {
        return Err(failure());
    }
    Ok(())
}
pub(crate) fn require_h2(peer: &mut pingora_core::upstreams::peer::HttpPeer) {
    peer.options.set_http_version(2, 2);
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    ("edgion.mandatory-h2.v1", peer.group_key).hash(&mut hash);
    peer.group_key = hash.finish();
}
pub(crate) fn prepare_attempt(request: &mut RequestHeader, ctx: &EdgionHttpContext) -> pingora_core::Result<()> {
    validate_request(request, ctx)?;
    let Some(plan) = &ctx.grpc_transcoding else {
        return Ok(());
    };
    if request.version != http::Version::HTTP_2 {
        return Err(failure());
    }
    for name in ["content-encoding", "transfer-encoding", "grpc-encoding", "grpc-timeout"] {
        request.remove_header(name);
    }
    request.insert_header("content-type", "application/grpc+proto")?;
    request.insert_header("te", "trailers")?;
    request.insert_header("grpc-accept-encoding", "identity")?;
    request.insert_header("content-length", plan.request_len.to_string())?;
    let remaining = plan.deadline.saturating_duration_since(Instant::now());
    request.insert_header("grpc-timeout", crate::routes::grpc::format_grpc_timeout(remaining))?;
    Ok(())
}
pub(crate) fn protected(name: &str) -> bool {
    [
        "content-type",
        "content-length",
        "transfer-encoding",
        "content-encoding",
        "grpc-encoding",
        "grpc-accept-encoding",
        "grpc-timeout",
        "te",
        "connection",
    ]
    .iter()
    .any(|field| name.eq_ignore_ascii_case(field))
}
pub(crate) fn validate_attempt(request: &RequestHeader, ctx: &EdgionHttpContext) -> pingora_core::Result<()> {
    validate_request(request, ctx)?;
    let Some(plan) = &ctx.grpc_transcoding else {
        return Ok(());
    };
    if request.version != http::Version::HTTP_2
        || request
            .headers
            .get("content-type")
            .is_none_or(|v| v != "application/grpc+proto")
        || request.headers.get("te").is_none_or(|v| v != "trailers")
        || request
            .headers
            .get("grpc-accept-encoding")
            .is_none_or(|v| v != "identity")
        || request
            .headers
            .get("content-length")
            .is_none_or(|v| v.to_str().ok().and_then(|v| v.parse::<usize>().ok()) != Some(plan.request_len))
        || ["content-encoding", "grpc-encoding", "transfer-encoding", "connection"]
            .iter()
            .any(|n| request.headers.contains_key(*n))
    {
        return Err(failure());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/grpc_json_transcoder/transport_test.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::context as test_transcoding_context;
