//! Bulk ingest for Elasticsearch.
//!
//! Provides the background loop that receives documents via an mpsc channel,
//! batches them, and sends to ES via the `_bulk` API.
//! Handles retries with exponential backoff.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use edgion_common::link_sys_core::PublishedHealth;
use futures::Stream;
use reqwest::Client;

use crate::util::http_body::stream_body_chunks_capped;
use tokio::sync::{mpsc, watch};

use super::config_mapping::EsBulkConfig;
use crate::link_sys::runtime::health_probe::apply_health_result;

fn apply_published_health(
    healthy: &PublishedHealth,
    last_flip_log: &AtomicU64,
    name: &str,
    ok: bool,
    retired: &AtomicBool,
) {
    if retired.load(Ordering::Relaxed) {
        return;
    }
    apply_health_result(healthy, name, "elasticsearch", last_flip_log, ok, false);
}

// ============================================================================
// Bulk API response types
// ============================================================================

/// Elasticsearch Bulk API response
#[derive(serde::Deserialize, Debug)]
pub struct BulkResponse {
    pub errors: bool,
    #[serde(default)]
    pub items: Vec<BulkResponseItem>,
}

#[derive(serde::Deserialize, Debug)]
pub struct BulkResponseItem {
    #[serde(default)]
    pub index: Option<BulkItemResult>,
}

#[derive(serde::Deserialize, Debug)]
pub struct BulkItemResult {
    pub status: u16,
}

/// A fixed diagnostic category; receipt content is never retained in errors.
#[derive(Debug, PartialEq, Eq)]
enum BulkReceiptError {
    TooLarge,
    Read,
    Parse,
}

async fn read_bulk_receipt(resp: reqwest::Response, max_bytes: usize) -> Result<BulkResponse, BulkReceiptError> {
    let declared_length = resp.content_length();
    read_bulk_receipt_stream(declared_length, resp.bytes_stream(), max_bytes).await
}

async fn read_bulk_receipt_stream<S, E>(
    declared_length: Option<u64>,
    stream: S,
    max_bytes: usize,
) -> Result<BulkResponse, BulkReceiptError>
where
    S: Stream<Item = Result<Bytes, E>>,
{
    if declared_length.is_some_and(|length| length > max_bytes as u64) {
        return Err(BulkReceiptError::TooLarge);
    }
    let (body, truncated) = stream_body_chunks_capped(stream, max_bytes)
        .await
        .map_err(|_| BulkReceiptError::Read)?;
    if truncated {
        return Err(BulkReceiptError::TooLarge);
    }
    // Ignored metadata is traversed without retaining arbitrary JSON trees.
    // The input limit bounds receiving bytes, not the total exchange heap.
    serde_json::from_slice(&body).map_err(|_| BulkReceiptError::Parse)
}

#[derive(Debug, PartialEq, Eq)]
struct BulkItemSummary {
    retryable_indices: Vec<usize>,
    permanent_failures: usize,
}

/// Classify a parsed Bulk API response against the submitted documents.
///
/// Elasticsearch and OpenSearch return `items` in request order. Require an
/// exact one-to-one response before using that ordering so a malformed or
/// filtered response can never make us retry an already-indexed document.
/// Only 429 is retryable: it is the protocol's explicit overload signal.
fn classify_bulk_items(response: &BulkResponse, expected_items: usize) -> Result<BulkItemSummary, &'static str> {
    if response.items.len() != expected_items {
        return Err("response item count does not match request item count");
    }

    let mut retryable_indices = Vec::new();
    let mut permanent_failures = 0;
    for (index, item) in response.items.iter().enumerate() {
        let result = item.index.as_ref().ok_or("response item is not an index result")?;
        if result.status == 429 {
            retryable_indices.push(index);
        } else if result.status >= 400 {
            permanent_failures += 1;
        }
    }

    Ok(BulkItemSummary {
        retryable_indices,
        permanent_failures,
    })
}

// ============================================================================
// Bulk ingest loop
// ============================================================================

/// Background bulk ingest loop.
///
/// Receives docs via channel, batches them, and sends to ES via Bulk API.
/// Flushes on `batch_size` threshold or `flush_interval`, whichever comes first.
#[allow(clippy::too_many_arguments)]
pub async fn bulk_ingest_loop(
    client: Client,
    endpoints: Vec<String>,
    config: EsBulkConfig,
    healthy: Arc<PublishedHealth>,
    last_flip_log: Arc<AtomicU64>,
    name: String,
    mut rx: mpsc::Receiver<String>,
    mut shutdown: watch::Receiver<bool>,
    retired: Arc<AtomicBool>,
) {
    let mut buffer: Vec<String> = Vec::with_capacity(config.batch_size);
    let mut endpoint_idx: usize = 0;
    let flush_interval = tokio::time::interval(config.flush_interval);
    tokio::pin!(flush_interval);

    loop {
        tokio::select! {
            // Receive a new document
            doc = rx.recv() => {
                match doc {
                    Some(doc) => {
                        buffer.push(doc);
                        if buffer.len() >= config.batch_size {
                            let batch = std::mem::replace(
                                &mut buffer,
                                Vec::with_capacity(config.batch_size),
                            );
                            let endpoint = &endpoints[endpoint_idx % endpoints.len().max(1)];
                            endpoint_idx = endpoint_idx.wrapping_add(1);
                            flush_batch(
                                &client, endpoint, &config, &healthy, &last_flip_log, &name, batch, &shutdown, &retired,
                            ).await;
                        }
                    }
                    None => {
                        // Channel closed — flush remaining and exit
                        if !buffer.is_empty() {
                            let batch = std::mem::take(&mut buffer);
                            let endpoint = &endpoints[endpoint_idx % endpoints.len().max(1)];
                            flush_batch(
                                &client, endpoint, &config, &healthy, &last_flip_log, &name, batch, &shutdown, &retired,
                            ).await;
                        }
                        tracing::info!("ES [{}] bulk ingest loop exiting (channel closed)", name);
                        return;
                    }
                }
            }
            // Flush interval tick
            _ = flush_interval.tick() => {
                if !buffer.is_empty() {
                    let batch = std::mem::replace(
                        &mut buffer,
                        Vec::with_capacity(config.batch_size),
                    );
                    let endpoint = &endpoints[endpoint_idx % endpoints.len().max(1)];
                    endpoint_idx = endpoint_idx.wrapping_add(1);
                    flush_batch(
                        &client, endpoint, &config, &healthy, &last_flip_log, &name, batch, &shutdown, &retired,
                    ).await;
                }
            }
            // Shutdown signal
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    if !buffer.is_empty() {
                        let batch = std::mem::take(&mut buffer);
                        let endpoint = &endpoints[endpoint_idx % endpoints.len().max(1)];
                        flush_batch(
                            &client, endpoint, &config, &healthy, &last_flip_log, &name, batch, &shutdown, &retired,
                        ).await;
                    }
                    tracing::info!("ES [{}] bulk ingest loop exiting (shutdown)", name);
                    return;
                }
            }
        }
    }
}

/// Flush a batch of documents to ES via the Bulk API.
///
/// Partitions `docs` into sub-batches whose NDJSON body stays within
/// `config.max_body_bytes`, then sends each sub-batch independently. Without
/// this split the operator-configured ceiling is never enforced — a large
/// batch could exceed ES's `http.max_content_length` and get reset, feeding the
/// retry loop until the whole batch is lost. A single document that on its own
/// exceeds the limit can never be batched safely and is dropped with a warning.
/// In the common case (batch already within the limit) this produces exactly
/// one sub-batch, byte-identical to the unpartitioned path.
#[allow(clippy::too_many_arguments)]
async fn flush_batch(
    client: &Client,
    endpoint: &str,
    config: &EsBulkConfig,
    healthy: &Arc<PublishedHealth>,
    last_flip_log: &AtomicU64,
    name: &str,
    docs: Vec<String>,
    shutdown: &watch::Receiver<bool>,
    retired: &AtomicBool,
) {
    let Ok(index_name) = config.current_index_name() else {
        tracing::error!(
            component = "link_sys",
            key_name = %name,
            dropped_documents = docs.len(),
            "Elasticsearch index date formatting failed; dropping batch"
        );
        return;
    };
    let bulk_url = format!("{}/_bulk", endpoint);

    let header_line = ndjson_header_line(&index_name);
    let (sub_batches, dropped) = partition_into_sub_batches(&docs, header_line.len() + 2, config.max_body_bytes);
    if dropped > 0 {
        tracing::warn!(
            "ES [{}] bulk: dropped {} document(s) each exceeding max_body_bytes ({})",
            name,
            dropped,
            config.max_body_bytes
        );
    }

    for sub_batch in sub_batches {
        // The final drain (shutdown arm / channel-closed arm) calls this with
        // `shutdown` already signaled, so every sub-batch must still be sent to
        // honor the "flush buffered docs before exit" contract. Bounding the
        // post-shutdown work is left to `send_bulk_request` (which aborts its
        // retry loop on shutdown) plus the 10s drain timeout + task abort in
        // `EsLinkClient::shutdown`.
        send_bulk_request(
            client,
            &bulk_url,
            sub_batch,
            &header_line,
            config,
            healthy,
            last_flip_log,
            name,
            shutdown,
            retired,
        )
        .await;
    }
}

#[derive(Default)]
struct SubBatch<'a> {
    docs: Vec<&'a str>,
    wire_bytes: usize,
}

impl SubBatch<'_> {
    fn retain_retryable(&mut self, indices: &[usize], per_doc_overhead: usize) {
        // classify_bulk_items returns strictly increasing positions in this attempt.
        // Each write is at or before its read, so unread documents stay intact.
        self.wire_bytes = 0;
        for (target, &source) in indices.iter().enumerate() {
            let doc = self.docs[source];
            self.docs[target] = doc;
            self.wire_bytes += per_doc_overhead + doc.len();
        }
        self.docs.truncate(indices.len());
    }
}

/// Partition `docs` into sub-batches whose NDJSON body stays within
/// `max_body_bytes`, using `per_doc_overhead` (header line + two newlines) plus
/// the document length as each document's wire cost.
///
/// Documents that individually exceed the limit cannot be batched safely and
/// are excluded; the second return value reports how many were dropped so the
/// caller can emit a single aggregated warning.
fn partition_into_sub_batches(
    docs: &[String],
    per_doc_overhead: usize,
    max_body_bytes: usize,
) -> (Vec<SubBatch<'_>>, usize) {
    let mut sub_batches = Vec::new();
    let mut current = SubBatch::default();
    let mut dropped = 0usize;

    for doc in docs {
        let doc_cost = per_doc_overhead + doc.len();
        if doc_cost > max_body_bytes {
            dropped += 1;
            continue;
        }
        if current.wire_bytes + doc_cost > max_body_bytes {
            sub_batches.push(std::mem::take(&mut current));
        }
        current.docs.push(doc);
        current.wire_bytes += doc_cost;
    }
    if !current.docs.is_empty() {
        sub_batches.push(current);
    }

    (sub_batches, dropped)
}

/// Wait for the retry delay while allowing shutdown to cancel it.
///
/// Returns `true` when the delay elapsed and another request may start. A
/// closed channel is treated like shutdown. Non-shutdown watch updates are
/// ignored without restarting the delay.
async fn wait_for_retry(backoff: std::time::Duration, shutdown: &watch::Receiver<bool>) -> bool {
    let mut shutdown_wait = shutdown.clone();
    tokio::select! {
        biased;
        _ = shutdown_wait.wait_for(|stop| *stop) => false,
        // Shutdown can arrive between polling the receiver and the timer.
        _ = tokio::time::sleep(backoff) => !shutdown.is_closed() && !*shutdown.borrow(),
    }
}

fn bulk_request(client: &Client, bulk_url: &str, body: String) -> reqwest::RequestBuilder {
    client
        .post(bulk_url)
        .header("Content-Type", "application/x-ndjson")
        .body(body)
}

/// Send one NDJSON body to ES via the Bulk API.
///
/// Handles retries with exponential backoff.
/// On permanent failure, logs error and drops the sub-batch.
// Passes each concern as a separate argument; a context struct would not
// improve clarity for a single private helper.
#[allow(clippy::too_many_arguments)]
async fn send_bulk_request(
    client: &Client,
    bulk_url: &str,
    batch: SubBatch<'_>,
    header_line: &str,
    config: &EsBulkConfig,
    healthy: &Arc<PublishedHealth>,
    last_flip_log: &AtomicU64,
    name: &str,
    shutdown: &watch::Receiver<bool>,
    retired: &AtomicBool,
) {
    send_bulk_request_using(
        |body| bulk_request(client, bulk_url, body).send(),
        batch,
        header_line,
        config,
        healthy,
        last_flip_log,
        name,
        shutdown,
        retired,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn send_bulk_request_using<F, Fut>(
    mut send: F,
    mut pending: SubBatch<'_>,
    header_line: &str,
    config: &EsBulkConfig,
    healthy: &Arc<PublishedHealth>,
    last_flip_log: &AtomicU64,
    name: &str,
    shutdown: &watch::Receiver<bool>,
    retired: &AtomicBool,
) where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    let mut retries = 0u32;
    let mut backoff = config.backoff;

    loop {
        let body = encode_ndjson(&pending.docs, header_line, pending.wire_bytes);
        match send(body).await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    match read_bulk_receipt(resp, config.max_response_bytes).await {
                        Ok(bulk_resp) => {
                            if bulk_resp.errors {
                                let summary = match classify_bulk_items(&bulk_resp, pending.docs.len()) {
                                    Ok(summary) => summary,
                                    Err(reason) => {
                                        tracing::warn!("ES [{}] bulk response correlation error: {}", name, reason);
                                        // The server-side outcome is ambiguous. Do not retry the
                                        // whole request and risk duplicating successful documents.
                                        apply_published_health(healthy, last_flip_log, name, true, retired);
                                        return;
                                    }
                                };
                                let retryable_count = summary.retryable_indices.len();
                                let failed_count = retryable_count + summary.permanent_failures;
                                tracing::warn!(
                                    "ES [{}] bulk: {}/{} items failed ({} retryable)",
                                    name,
                                    failed_count,
                                    pending.docs.len(),
                                    retryable_count
                                );
                                if retryable_count == 0 {
                                    apply_published_health(healthy, last_flip_log, name, true, retired);
                                    return;
                                }
                                pending.retain_retryable(&summary.retryable_indices, header_line.len() + 2);
                            } else {
                                tracing::debug!(
                                    "ES [{}] bulk: {} items indexed successfully",
                                    name,
                                    pending.docs.len()
                                );
                                apply_published_health(healthy, last_flip_log, name, true, retired);
                                return;
                            }
                        }
                        Err(e) => {
                            tracing::warn!("ES [{}] bulk acknowledgement rejected: {:?}", name, e);
                            // HTTP success leaves delivery ambiguous. Do not replay the batch.
                            apply_published_health(healthy, last_flip_log, name, true, retired);
                            return;
                        }
                    }
                } else if status.is_server_error() {
                    tracing::warn!("ES [{}] bulk: server error {}", name, status);
                    apply_published_health(healthy, last_flip_log, name, false, retired);
                    // Fall through to retry
                } else {
                    // 4xx: client error, don't retry
                    tracing::error!("ES [{}] bulk: client error {}", name, status);
                    return;
                }
            }
            Err(e) => {
                tracing::warn!("ES [{}] bulk: network error: {}", name, super::http_error_kind(&e));
                apply_published_health(healthy, last_flip_log, name, false, retired);
                // Fall through to retry
            }
        }

        // Retry with exponential backoff
        retries += 1;
        if retries > config.max_retries {
            tracing::error!(
                "ES [{}] bulk: max retries ({}) exhausted, {} items lost",
                name,
                config.max_retries,
                pending.docs.len()
            );
            apply_published_health(healthy, last_flip_log, name, false, retired);
            return;
        }

        // Stop retrying promptly once shutdown is signaled. The retry loop is
        // otherwise unbounded relative to the 10s drain budget enforced by
        // EsLinkClient::shutdown: a slow/unreachable ES endpoint would let this
        // task outlive shutdown by up to max_retries * request_timeout.
        if *shutdown.borrow() {
            tracing::info!(
                "ES [{}] bulk: shutdown signaled, aborting retry ({} items dropped)",
                name,
                pending.docs.len()
            );
            return;
        }

        tracing::info!(
            "ES [{}] bulk: retry {}/{} after {:?}",
            name,
            retries,
            config.max_retries,
            backoff
        );
        if !wait_for_retry(backoff, shutdown).await {
            tracing::info!(
                "ES [{}] bulk: shutdown signaled during retry backoff ({} items dropped)",
                name,
                pending.docs.len()
            );
            return;
        }
        backoff = backoff.mul_f64(2.0).min(std::time::Duration::from_secs(30));
    }
}

/// Build NDJSON body for ES Bulk API.
///
/// Format:
/// ```text
/// {"index":{"_index":"edgion-logs-2026.02.11"}}
/// {"message":"log line 1"}
/// {"index":{"_index":"edgion-logs-2026.02.11"}}
/// {"message":"log line 2"}
/// ```
pub fn build_ndjson_body<S: AsRef<str>>(docs: &[S], index_name: &str) -> String {
    let header_line = ndjson_header_line(index_name);
    let wire_bytes = docs.iter().map(|doc| header_line.len() + 2 + doc.as_ref().len()).sum();
    encode_ndjson(docs, &header_line, wire_bytes)
}

#[cfg(not(test))]
use self::encode_ndjson_body as encode_ndjson;
#[cfg(test)]
use tests::encode_ndjson;

fn encode_ndjson_body<S: AsRef<str>>(docs: &[S], header_line: &str, wire_bytes: usize) -> String {
    let mut body = String::with_capacity(wire_bytes);
    for doc in docs {
        body.push_str(header_line);
        body.push('\n');
        body.push_str(doc.as_ref());
        body.push('\n');
    }
    body
}

/// Build the per-document index-action header line for the ES Bulk API.
///
/// Built via serde_json so any special characters in `index_name` (e.g. `"` or
/// `\`) are correctly escaped and the NDJSON stays valid. The line is constant
/// for a given index name, so callers hoist it out of the per-document loop.
fn ndjson_header_line(index_name: &str) -> String {
    #[derive(serde::Serialize)]
    struct IndexAction<'a> {
        index: IndexMetadata<'a>,
    }
    #[derive(serde::Serialize)]
    struct IndexMetadata<'a> {
        _index: &'a str,
    }
    let header = IndexAction {
        index: IndexMetadata { _index: index_name },
    };
    serde_json::to_string(&header).unwrap_or_default()
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
#[path = "../../../../tests/unit/link_sys/providers/elasticsearch/bulk_test.rs"]
mod tests;
