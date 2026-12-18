use super::transport::Outcome;
use super::{failure, GrpcTranscodingPlan};
use crate::plugins::resource_budget::{self, Workspace};
use crate::{
    ctx::ResponseStreamKind,
    plugins::runtime::traits::{ResponseStreamSession, StreamingResponseEvent, StreamingResponseProcessor},
    sse::window::{RawWindow, WindowDecision, WindowOutput, WindowRecord},
};
use async_trait::async_trait;
use bytes::Bytes;
use edgion_resources::grpc_transcoding::{CappedWriter, GrpcJsonStreamFormat};
use http::HeaderMap;
use pingora_http::ResponseHeader;
use pingora_proxy::{ResponseBodySink, ResponseHeadReplacement};
use std::{
    io::Write,
    sync::{atomic::Ordering, Arc},
};

#[cfg(not(test))]
fn callback_writer() -> CappedWriter {
    CappedWriter::new(1024 * 1024)
}
#[cfg(test)]
use tests::callback_writer;

pub(crate) const ERROR_JSON: &[u8] = b"{\"error\":\"gRPC upstream exchange failed\"}";
fn status(headers: &HeaderMap) -> Result<Option<u8>, ()> {
    let mut all = headers.get_all("grpc-status").iter();
    let Some(value) = all.next() else {
        return Ok(None);
    };
    if all.next().is_some() {
        return Err(());
    }
    match value.as_bytes() {
        [digit @ b'0'..=b'9'] => Ok(Some(*digit - b'0')),
        [b'1', digit @ b'0'..=b'6'] => Ok(Some(10 + *digit - b'0')),
        _ => Err(()),
    }
}

fn pin_metadata(headers: &HeaderMap, evidence: &mut HeaderMap) {
    for (name, cap) in [("grpc-message", 4096), ("grpc-status-details-bin", 8192)] {
        let mut values = headers.get_all(name).iter();
        if let Some(value) = values.next() {
            // Detach from the transport buffer before awaiting trailer companions.
            if values.next().is_none() && value.len() <= cap {
                if let Ok(mut copy) = http::HeaderValue::from_bytes(value.as_bytes()) {
                    copy.set_sensitive(true);
                    evidence.insert(name, copy);
                }
            }
        }
    }
}

/// Pin validated transport evidence before mutable trailer companions run.
/// An empty evidence map deliberately preserves missing/invalid status failure.
pub(crate) fn status_evidence(headers: &HeaderMap, plan: &GrpcTranscodingPlan) -> HeaderMap {
    let mut evidence = HeaderMap::new();
    if let Ok(Some(code)) = status(headers) {
        const CODES: [&str; 17] = [
            "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
        ];
        evidence.insert("grpc-status", http::HeaderValue::from_static(CODES[code as usize]));
        if code != 0 && plan.converts_status() {
            pin_metadata(headers, &mut evidence);
        }
    }
    evidence
}
fn mapped_status(code: u8) -> u16 {
    match code {
        0 => 200,
        1 => 499,
        3 | 9 | 11 => 400,
        4 => 504,
        5 => 404,
        6 | 10 => 409,
        7 => 403,
        8 => 429,
        12 => 501,
        14 => 503,
        16 => 401,
        _ => 502,
    }
}
fn media(format: GrpcJsonStreamFormat, streaming: bool) -> &'static str {
    if !streaming {
        "application/json"
    } else {
        match format {
            GrpcJsonStreamFormat::Ndjson => "application/x-ndjson",
            GrpcJsonStreamFormat::Sse => "text/event-stream",
        }
    }
}
pub(super) fn json_headers_valid(header: &ResponseHeader, streaming: bool, format: GrpcJsonStreamFormat) -> bool {
    header
        .headers
        .get("content-type")
        .is_some_and(|v| v == media(format, streaming))
        && ![
            "content-length",
            "content-encoding",
            "grpc-encoding",
            "grpc-status",
            "grpc-message",
            "grpc-status-details-bin",
            "trailer",
        ]
        .iter()
        .any(|n| header.headers.contains_key(*n))
}
fn terminal(format: GrpcJsonStreamFormat, code: Option<u8>) -> Vec<u8> {
    match (format, code) {
        (GrpcJsonStreamFormat::Ndjson, Some(0)) => b"{\"type\":\"end\"}\n".to_vec(),
        (GrpcJsonStreamFormat::Sse, Some(0)) => b"event: rpc_end\ndata: {}\n\n".to_vec(),
        (GrpcJsonStreamFormat::Ndjson, Some(code)) => {
            format!("{{\"type\":\"error\",\"grpcStatus\":{code},\"message\":\"gRPC upstream exchange failed\"}}\n")
                .into_bytes()
        }
        (GrpcJsonStreamFormat::Sse, Some(code)) => format!(
            "event: rpc_error\ndata: {{\"grpcStatus\":{code},\"message\":\"gRPC upstream exchange failed\"}}\n\n"
        )
        .into_bytes(),
        (GrpcJsonStreamFormat::Ndjson, None) => {
            b"{\"type\":\"error\",\"message\":\"gRPC upstream exchange failed\"}\n".to_vec()
        }
        (GrpcJsonStreamFormat::Sse, None) => {
            b"event: rpc_error\ndata: {\"message\":\"gRPC upstream exchange failed\"}\n\n".to_vec()
        }
    }
}

#[derive(Debug)]
enum FeedError {
    Invalid,
    OutputLimit,
}

async fn response_workspace(plan: &GrpcTranscodingPlan) -> Option<Workspace<'static>> {
    let Some(workspace) = resource_budget::process().response_workspace(plan.deadline).await else {
        plan.record(Outcome::Expired);
        return None;
    };
    // Waiting may have consumed the deadline or overlapped a late conflict.
    plan.response_valid().then_some(workspace)
}

pub(crate) struct GrpcResponseProcessor {
    plan: Arc<GrpcTranscodingPlan>,
    prefix: [u8; 5],
    prefix_len: usize,
    expected: usize,
    received: usize,
    window: RawWindow,
    unary: Vec<u8>,
    messages: usize,
    header_status: Result<Option<u8>, ()>,
    header_metadata: Option<Box<HeaderMap>>,
    finished: bool,
}
impl GrpcResponseProcessor {
    pub(crate) fn new(plan: Arc<GrpcTranscodingPlan>) -> Self {
        Self {
            plan,
            prefix: [0; 5],
            prefix_len: 0,
            expected: 0,
            received: 0,
            window: RawWindow::new(),
            unary: Vec::new(),
            messages: 0,
            header_status: Ok(None),
            header_metadata: None,
            finished: false,
        }
    }
    async fn feed(&mut self, chunk: Bytes) -> Result<Bytes, FeedError> {
        let mut workspace = None;
        let mut output = None;
        let mut pos = 0;
        let mut records = 0usize;
        while pos < chunk.len() {
            if !self.plan.response_valid() {
                return Err(FeedError::Invalid);
            }
            if self.prefix_len < 5 {
                let n = (5 - self.prefix_len).min(chunk.len() - pos);
                self.prefix[self.prefix_len..self.prefix_len + n].copy_from_slice(&chunk[pos..pos + n]);
                self.prefix_len += n;
                pos += n;
                if self.prefix_len != 5 {
                    break;
                }
                self.expected =
                    u32::from_be_bytes(self.prefix[1..5].try_into().map_err(|_| FeedError::Invalid)?) as usize;
                if self.prefix[0] != 0
                    || self.expected > self.plan.compiled.limits.response
                    || (!self.plan.streaming() && self.messages != 0)
                {
                    return Err(FeedError::Invalid);
                }
                self.received = 0;
                if !self.plan.streaming() {
                    self.unary = Vec::with_capacity(self.expected);
                }
            }
            let n = (self.expected - self.received).min(chunk.len() - pos);
            if self.plan.streaming() {
                if n != 0 {
                    self.window
                        .retain(WindowRecord::binary(chunk.slice(pos..pos + n)))
                        .map_err(|_| FeedError::Invalid)?;
                }
            } else {
                self.unary.extend_from_slice(&chunk[pos..pos + n]);
            }
            pos += n;
            self.received += n;
            if self.received == self.expected {
                records += 1;
                if records > 256 {
                    return Err(FeedError::Invalid);
                }
                self.messages = self.messages.checked_add(1).ok_or(FeedError::Invalid)?;
                if self.plan.streaming() {
                    // Charge once at the first complete frame. The rest of this
                    // callback runs synchronously through output-credit transfer.
                    if workspace.is_none() {
                        workspace = Some(response_workspace(&self.plan).await.ok_or(FeedError::Invalid)?);
                    }
                    let json = {
                        let payload = self.window.binary_bytes().map_err(|_| FeedError::Invalid)?;
                        self.plan
                            .binding
                            .decode(&payload, self.plan.compiled.limits, Some(self.plan.compiled.format))
                            .map_err(|_| FeedError::Invalid)?
                    };
                    let WindowOutput::Replace(json) = self
                        .window
                        .resolve(WindowDecision::Replace(Bytes::from(json)))
                        .map_err(|_| FeedError::Invalid)?
                    else {
                        return Err(FeedError::Invalid);
                    };
                    output
                        .get_or_insert_with(callback_writer)
                        .write_all(&json)
                        .map_err(|_| FeedError::Invalid)?;
                    self.window.start_next().map_err(|_| FeedError::Invalid)?;
                }
                self.prefix_len = 0;
                self.expected = 0;
                self.received = 0;
            }
        }
        match output {
            Some(_) if !self.plan.response_valid() => Err(FeedError::Invalid),
            Some(writer) => self
                .plan
                .output(writer.into_bytes())
                .map_err(|_| FeedError::OutputLimit),
            None => Ok(Bytes::new()),
        }
    }
    async fn settle(&mut self, code: Option<u8>, metadata: Option<&HeaderMap>) -> pingora_core::Result<()> {
        if self.finished {
            return Err(failure());
        }
        self.finished = true;
        let valid = self.plan.response_valid() && self.prefix_len == 0;
        if let Some(code) = code {
            self.plan.record_status(code);
        }
        if self.prefix_len != 0 {
            self.plan.record(Outcome::InvalidFraming);
        }
        // Fixed error bodies and stream terminal records fit in retained memory.
        let decode_message = code == Some(0) && self.messages == 1 && !self.plan.streaming();
        let convert_status = matches!(code, Some(1..)) && self.messages == 0 && self.plan.converts_status();
        let _workspace = if valid && (decode_message || convert_status) {
            Some(response_workspace(&self.plan).await.ok_or_else(failure)?)
        } else {
            None
        };
        if valid {
            self.plan.record(match code {
                Some(0) => Outcome::Success,
                Some(_) => Outcome::RpcStatus,
                None => Outcome::MissingStatus,
            });
        }
        if self.plan.streaming() {
            let _ = self.window.finish(WindowDecision::Discard);
            let code = if valid { code } else { None };
            let output = terminal(self.plan.compiled.format, code);
            if output.len() > self.plan.compiled.limits.json {
                return Err(failure());
            }
            *self.plan.terminal.lock() = Some(self.plan.output(output).map_err(|_| failure())?);
            self.plan.release_reservation();
            return Ok(());
        }
        if !valid || code.is_none() || code == Some(0) && self.messages != 1 {
            if code == Some(0) && self.messages != 1 {
                self.plan.record(Outcome::InvalidFraming);
            }
            self.unary.clear();
            return Err(failure());
        }
        let code = code.ok_or_else(failure)?;
        let output = if decode_message {
            self.plan
                .binding
                .decode(&self.unary, self.plan.compiled.limits, None)
                .map_err(|_| {
                    self.plan.record(Outcome::InvalidFraming);
                    failure()
                })?
        } else if convert_status {
            let message = metadata
                .and_then(|h| h.get("grpc-message"))
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.contains('%') || !edgion_resources::path_normalization::has_invalid_percent_encoding(v))
                .and_then(|v| percent_encoding::percent_decode_str(v).decode_utf8().ok())
                .unwrap_or_default();
            let details = metadata
                .and_then(|h| h.get("grpc-status-details-bin"))
                .map(|v| v.as_bytes());
            self.plan
                .compiled
                .render_status(code, &message, details)
                .unwrap_or_else(|| ERROR_JSON.to_vec())
        } else {
            ERROR_JSON.to_vec()
        };
        self.unary = Vec::new();
        if !self.plan.response_valid() || output.len() > self.plan.compiled.limits.json {
            return Err(failure());
        }
        let body = self.plan.output(output).map_err(|_| failure())?;
        let mut header = self.plan.template.lock().take().ok_or_else(failure)?;
        // Replacement bypasses the fork's origin-header version normalization.
        // H1 writers require HTTP/1.1; H2 writers ignore this status-line version.
        header.set_version(http::Version::HTTP_11);
        header.set_status(mapped_status(code))?;
        header.insert_header("content-type", "application/json")?;
        header.insert_header("content-length", body.len().to_string())?;
        header.remove_header("transfer-encoding");
        *self.plan.ready.lock() = Some(ResponseHeadReplacement::new(Box::new(header), vec![body]));
        self.plan.release_reservation();
        Ok(())
    }
    fn abort(&mut self, sink: &mut ResponseBodySink) {
        self.release();
        if self.plan.streaming() || sink.fail_response_head(failure()).is_err() {
            // Immediate responses have no held head to fail. Terminate is the
            // canonical pump cancellation seam; missing terminal means incomplete.
            sink.terminate();
        }
    }
    fn release(&mut self) {
        self.plan.interrupted();
        self.finished = true;
        self.header_metadata = None;
        self.unary = Vec::new();
        let _ = self.window.finish(WindowDecision::Discard);
        self.plan.clear_output();
    }
}
#[async_trait]
impl StreamingResponseProcessor for GrpcResponseProcessor {
    fn on_response_header(&mut self, response: &mut ResponseHeader) {
        self.header_status = status(&response.headers);
        self.header_metadata = if matches!(self.header_status, Ok(Some(1..))) && self.plan.converts_status() {
            let mut metadata = Box::new(HeaderMap::new());
            pin_metadata(&response.headers, &mut metadata);
            Some(metadata)
        } else {
            None
        };
        let valid = response.status.as_u16() == 200
            && response
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| {
                    let v = v.split(';').next().unwrap_or("").trim();
                    v == "application/grpc" || v == "application/grpc+proto"
                })
            && ["content-encoding", "grpc-encoding"]
                .iter()
                .all(|n| response.headers.get(*n).is_none_or(|v| v == "identity"));
        self.plan.invalid_response.store(!valid, Ordering::Release);
        if !valid {
            self.plan.record(Outcome::InvalidMedia);
        }
        for name in [
            "content-length",
            "content-encoding",
            "grpc-encoding",
            "grpc-accept-encoding",
            "grpc-status",
            "grpc-message",
            "grpc-status-details-bin",
            "trailer",
        ] {
            response.remove_header(name);
        }
        let _ = response.insert_header("content-type", media(self.plan.compiled.format, self.plan.streaming()));
    }
    fn changes_body_length(&self) -> bool {
        true
    }
    fn release_inflight(&mut self) {
        self.release();
    }
    fn finalize_incomplete(&mut self, _: &'static str, _: &'static str) {
        self.release();
    }
    fn on_terminal_preempted(&mut self, _: crate::response::terminal::ResponseTerminalCause) {
        self.release();
    }
    async fn on_actual_upstream_trailers(
        &mut self,
        trailers: Option<&HeaderMap>,
        header_end_stream: bool,
    ) -> pingora_core::Result<()> {
        if self.finished {
            return Ok(());
        }
        let code = match trailers {
            Some(trailers) if self.header_status == Ok(None) => status(trailers).ok().flatten(),
            Some(_) => None,
            None if header_end_stream => self.header_status.ok().flatten(),
            None => None,
        };
        let header_metadata = self.header_metadata.take();
        self.settle(code, trailers.or(header_metadata.as_deref())).await
    }
    async fn on_event(
        &mut self,
        chunk: &mut Option<Bytes>,
        event: StreamingResponseEvent,
        _: ResponseStreamKind,
        sink: &mut ResponseBodySink,
        _: &mut dyn ResponseStreamSession,
    ) {
        if self.finished {
            *chunk = None;
            return;
        }
        let input = chunk.take();
        let output = if !self.plan.response_valid() {
            Err(FeedError::Invalid)
        } else {
            match input {
                Some(input) => self.feed(input).await,
                None => Ok(Bytes::new()),
            }
        };
        match output {
            Ok(output) if !output.is_empty() => *chunk = Some(output),
            Ok(_) => {}
            Err(FeedError::OutputLimit) => self.abort(sink),
            Err(FeedError::Invalid) => {
                self.plan.record(Outcome::InvalidFraming);
                if self.plan.streaming() {
                    match self
                        .settle(None, None)
                        .await
                        .and_then(|_| self.plan.terminal.lock().take().ok_or_else(failure))
                    {
                        Ok(error) => {
                            *chunk = Some(error);
                            sink.terminate();
                        }
                        Err(_) => {
                            self.abort(sink);
                        }
                    }
                } else {
                    self.abort(sink);
                }
            }
        }
        // Real trailers own success. Pre-trailer and no-trailers boundaries
        // never fabricate a grpc-status; the core finalizer supplies evidence.
        let _ = event;
    }
    async fn on_chunk(
        &mut self,
        chunk: &mut Option<Bytes>,
        eos: bool,
        kind: ResponseStreamKind,
        sink: &mut ResponseBodySink,
        session: &mut dyn ResponseStreamSession,
    ) {
        self.on_event(
            chunk,
            StreamingResponseEvent::Data { end_of_stream: eos },
            kind,
            sink,
            session,
        )
        .await;
    }
}
#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/grpc_json_transcoder/response_test.rs"]
mod tests;
