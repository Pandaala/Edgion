//! One OTLP exporter generation owned by the shared persistent runner.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwapOption;
use edgion_common::dns::ResolverSpec;
use edgion_common::link_sys_core::PublishedHealth;
use edgion_resources::resources::link_sys::LinkSys;
use opentelemetry::{logs::LoggerProvider, InstrumentationScope};
use opentelemetry_sdk::logs::{LogBatch, LogExporter, SdkLogRecord, SdkLogger, SdkLoggerProvider};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::apply::OtlpCandidate;
use super::log_sender::build_record;
use super::transport::PreparedTransport;
use crate::link_sys::runtime::apply::{ConnectionCoverage, RuntimeFingerprint};
use crate::link_sys::runtime::health_probe::{
    apply_health_result, new_published_health, spawn_health_probe, ProbeConfig,
};
use crate::link_sys::runtime::runner::ApplyOwner;
use crate::link_sys::{LogMeta, LogType};

type CleanupResult = Result<(), &'static str>;

/// Created only after admission. Cancellation drops both the in-flight batch
/// and any unread records, so each still owns its original failure counter.
struct PendingRecord {
    source: Option<LogType>,
    record: SdkLogRecord,
}

impl Drop for PendingRecord {
    fn drop(&mut self) {
        if let Some(source) = self.source {
            source.record_drops(1);
        }
    }
}

struct Pipeline {
    logger: SdkLogger,
    sender: mpsc::Sender<PendingRecord>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Pipeline {
    fn build(transport: Arc<PreparedTransport>, mut exporter: opentelemetry_otlp::LogExporter) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel(transport.max_queue_records);
        let scope = InstrumentationScope::builder("edgion-gateway").build();
        let resource = opentelemetry_sdk::Resource::builder().build();
        exporter.set_resource(&resource);
        // Use the SDK record factory without a second, unobservable SDK queue.
        let logger = SdkLoggerProvider::builder()
            .with_resource(resource)
            .build()
            .logger_with_scope(scope.clone());
        let worker = tokio::spawn(export_loop(
            receiver,
            exporter,
            scope,
            transport.max_export_batch_size,
            transport.scheduled_delay,
            transport.timeout,
        ));
        Arc::new(Self {
            logger,
            sender,
            worker: Mutex::new(Some(worker)),
        })
    }
}

async fn export_loop(
    mut receiver: mpsc::Receiver<PendingRecord>,
    exporter: impl LogExporter,
    scope: InstrumentationScope,
    limit: usize,
    delay: Duration,
    timeout: Duration,
) {
    let mut batch = Vec::with_capacity(limit);
    while receiver.recv_many(&mut batch, limit).await != 0 {
        let deadline = tokio::time::Instant::now() + delay;
        while batch.len() < limit && tokio::time::Instant::now() < deadline {
            let remaining = limit - batch.len();
            match tokio::time::timeout_at(deadline, receiver.recv_many(&mut batch, remaining)).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let records: Vec<_> = batch.iter().map(|entry| (&entry.record, &scope)).collect();
        // Bound headers, body and trailers together. Never retry ambiguous outcomes.
        if matches!(
            tokio::time::timeout(timeout, exporter.export(LogBatch::new(&records))).await,
            Ok(Ok(()))
        ) {
            for entry in &mut batch {
                entry.source = None;
            }
        }
        batch.clear();
    }
}

/// Retain cleanup even when the shutdown caller is cancelled. Dropping the
/// last sender wakes a partial batch immediately and lets the worker drain.
fn retire(pipeline: Arc<Pipeline>) -> JoinHandle<CleanupResult> {
    let worker = pipeline.worker.lock().take();
    drop(pipeline);
    tokio::spawn(async move {
        let mut worker = worker.ok_or("shutdown_failed")?;
        match tokio::time::timeout(Duration::from_secs(5), &mut worker).await {
            Ok(result) => result.map_err(|_| "shutdown_failed"),
            Err(_) => {
                worker.abort();
                let _ = worker.await;
                Err("shutdown_failed")
            }
        }
    })
}

/// One prepared and eventually published OTLP generation.
/// ```no_run
/// use std::sync::Arc;
/// use edgion_gateway::link_sys::providers::otlp::OtlpLinkClient;
/// let owner = serde_json::from_value(serde_json::json!({"metadata":{"name":"otlp","namespace":"apps"},
///     "spec":{"type":"otlp","config":{"endpoint":"http://collector.example:4317"}}})).unwrap();
/// let client = OtlpLinkClient::from_link_sys(Arc::new(owner)).unwrap();
/// ```
/// Detached construction is unavailable:
/// ```compile_fail
/// use edgion_gateway::link_sys::providers::otlp::OtlpLinkClient;
/// let owner = serde_json::from_value(serde_json::json!({"metadata":{"name":"otlp","namespace":"apps"},
///     "spec":{"type":"otlp","config":{"endpoint":"http://collector.example:4317"}}})).unwrap();
/// let client = OtlpLinkClient::from_linksys("apps/otlp", &owner);
/// ```
pub struct OtlpLinkClient {
    key: String,
    transport: Arc<PreparedTransport>,
    pipeline: ArcSwapOption<Pipeline>,
    fingerprint: RuntimeFingerprint,
    healthy: Arc<PublishedHealth>,
    last_flip_log_ms: AtomicU64,
    retired: Arc<AtomicBool>,
    shutdown_started: AtomicBool,
    probe_shutdown: Mutex<Option<watch::Sender<bool>>>,
    probe: Mutex<Option<JoinHandle<()>>>,
}

impl OtlpLinkClient {
    pub fn from_link_sys(resource: Arc<LinkSys>) -> anyhow::Result<Arc<Self>> {
        let key = resource.key_name_str();
        Self::from_candidate(&key, &OtlpCandidate::new(resource)?, ResolverSpec::System)
    }

    #[cfg(feature = "test-util")]
    pub fn from_link_sys_with_resolver(resource: Arc<LinkSys>, resolver: ResolverSpec) -> anyhow::Result<Arc<Self>> {
        let key = resource.key_name_str();
        Self::from_candidate(&key, &OtlpCandidate::new(resource)?, resolver)
    }

    pub(super) fn from_candidate(
        key: &str,
        candidate: &OtlpCandidate,
        resolver: ResolverSpec,
    ) -> anyhow::Result<Arc<Self>> {
        if candidate.tls.owner().key_name_str() != key {
            anyhow::bail!("invalid_config");
        }
        let transport = PreparedTransport::prepare(Arc::clone(&candidate.tls), resolver).map_err(anyhow::Error::msg)?;
        let fingerprint = super::apply::OtlpApply::fingerprint(candidate)?;
        Ok(Arc::new(Self {
            key: key.to_string(),
            transport,
            pipeline: ArcSwapOption::empty(),
            fingerprint,
            healthy: new_published_health(key, false),
            last_flip_log_ms: AtomicU64::new(0),
            retired: Arc::new(AtomicBool::new(false)),
            shutdown_started: AtomicBool::new(false),
            probe_shutdown: Mutex::new(None),
            probe: Mutex::new(None),
        }))
    }

    pub(crate) fn runtime_fingerprint(&self) -> &RuntimeFingerprint {
        &self.fingerprint
    }

    pub(crate) fn connection_coverage(&self) -> ConnectionCoverage {
        ConnectionCoverage {
            configured: 1,
            live: usize::from(
                self.pipeline.load().is_some() && !self.retired.load(Ordering::Relaxed) && self.healthy(),
            ),
        }
    }

    pub(crate) fn mark_retired(&self) {
        self.healthy.deactivate();
        self.retired.store(true, Ordering::Relaxed);
        if let Some(shutdown) = self.probe_shutdown.lock().take() {
            let _ = shutdown.send(true);
        }
        if let Some(probe) = self.probe.lock().take() {
            probe.abort();
        }
    }

    pub async fn init(&self) -> anyhow::Result<()> {
        if self.shutdown_started.load(Ordering::Acquire) || self.retired.load(Ordering::Relaxed) {
            anyhow::bail!("stopped");
        }
        let exporter = self.transport.prepare_exporter().await.map_err(anyhow::Error::msg)?;
        if self.shutdown_started.load(Ordering::Acquire) || self.retired.load(Ordering::Relaxed) {
            anyhow::bail!("stopped");
        }
        self.pipeline
            .store(Some(Pipeline::build(self.transport.clone(), exporter)));
        apply_health_result(&self.healthy, &self.key, "otlp", &self.last_flip_log_ms, true, false);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let transport = self.transport.clone();
        let retired = self.retired.clone();
        let probe = spawn_health_probe(
            ProbeConfig {
                name: self.key.clone(),
                system_type: "otlp",
                base_interval: Duration::from_secs(10),
                max_backoff: Duration::from_secs(30),
                probe_timeout: Duration::from_secs(8),
                upgrade_only: false,
            },
            self.healthy.clone(),
            shutdown_rx,
            move || {
                let transport = transport.clone();
                let retired = retired.clone();
                async move {
                    if retired.load(Ordering::Relaxed) {
                        return false;
                    }
                    transport.probe().await
                }
            },
        );
        *self.probe_shutdown.lock() = Some(shutdown_tx);
        *self.probe.lock() = Some(probe);
        Ok(())
    }

    pub fn healthy(&self) -> bool {
        !self.retired.load(Ordering::Relaxed) && !self.shutdown_started.load(Ordering::Acquire) && self.healthy.load()
    }

    pub(crate) fn published_health(&self) -> &PublishedHealth {
        &self.healthy
    }

    pub fn name(&self) -> &str {
        &self.key
    }

    pub fn send_with_meta(&self, data: String, meta: &LogMeta<'_>, source: LogType) -> anyhow::Result<()> {
        if !self.healthy() {
            anyhow::bail!("otlp_unavailable");
        }
        let pipeline = self.pipeline.load();
        let pipeline = pipeline.as_ref().ok_or_else(|| anyhow::anyhow!("otlp_unavailable"))?;
        let permit = pipeline
            .sender
            .try_reserve()
            .map_err(|_| anyhow::anyhow!("otlp_queue_unavailable"))?;
        permit.send(PendingRecord {
            source: Some(source),
            record: build_record(&pipeline.logger, data, meta),
        });
        Ok(())
    }

    pub async fn shutdown(&self) -> CleanupResult {
        if self.shutdown_started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.mark_retired();
        self.healthy.update(false, false);
        let Some(pipeline) = self.pipeline.swap(None) else {
            return Ok(());
        };
        retire(pipeline).await.map_err(|_| "shutdown_failed")?
    }

    /// Build a real SDK pipeline without dialing for runtime-store tests.
    #[cfg(test)]
    pub(crate) fn publish_lazy_test_pipeline(&self) -> CleanupResult {
        let channel = tonic::transport::Endpoint::from_static("http://example.test:4317").connect_lazy();
        let exporter = self.transport.exporter(channel)?;
        self.pipeline
            .store(Some(Pipeline::build(self.transport.clone(), exporter)));
        self.healthy.update(true, false);
        Ok(())
    }
}

impl Drop for OtlpLinkClient {
    fn drop(&mut self) {
        if let Some(shutdown) = self.probe_shutdown.lock().take() {
            let _ = shutdown.send(true);
        }
        if let Some(probe) = self.probe.lock().take() {
            probe.abort();
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/link_sys/providers/otlp/client_test.rs"]
mod tests;
