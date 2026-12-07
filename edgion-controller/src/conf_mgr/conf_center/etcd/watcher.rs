//! EtcdWatcher — init-phase full-list + runtime-phase watch stream.
//!
//! Dispatches `EtcdEvent`s to per-kind broadcast channels, mirroring
//! `FileSystemWatcher`'s Init/InitApply/InitDone/Apply/Delete lifecycle.
//!
//! ## Compaction handling
//!
//! When etcd compacts past our last revision, we cannot resume watching.
//! Instead of re-sending Init/InitApply/InitDone (which would confuse
//! already-initialized resource controllers), we perform a **resync**:
//!
//! - Full list → send `Apply` for every current key (idempotent upsert)
//! - Compare with previously known keys → send `Delete` for removed keys
//!
//! This is analogous to Kubernetes informer's "relist" on 410 Gone.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use etcd_client::EventType;
use parking_lot::RwLock as SyncRwLock;
use tokio::sync::{mpsc, RwLock};

use super::event::{EtcdDocument, EtcdEvent};
use crate::conf_mgr::sync_runtime::ShutdownSignal;
use edgion_common::link_sys_core::providers::etcd::EtcdLinkClient;

/// Sender type for per-kind event channels.
pub type KindEventSender = mpsc::Sender<EtcdEvent>;
/// Receiver type for per-kind event channels.
pub type KindEventReceiver = mpsc::Receiver<EtcdEvent>;

/// Snapshot captured by `prime`, consumed by `dispatch_init` / `run_runtime`.
struct PrimedSnapshot {
    /// Resources grouped by kind: kind -> Vec<(key, content)>.
    by_kind: HashMap<&'static str, Vec<(String, EtcdDocument)>>,
    /// Cluster revision at list time; the runtime watch resumes from `revision + 1`.
    revision: i64,
}

/// EtcdWatcher — watches the etcd `{prefix}/conf/` key space.
///
/// - **Init phase**: `get_prefix_with_revision` to list all existing keys, then
///   dispatches `Init → InitApply × N → InitDone` per kind.
/// - **Runtime phase**: `watch_prefix_from_revision` for real-time changes,
///   dispatches `Apply` / `Delete` events.
/// - **Resync** (on compaction): full list → `Apply` for every current key +
///   `Delete` for keys that no longer exist.
pub struct EtcdWatcher {
    client: Arc<EtcdLinkClient>,
    /// The conf-data prefix, e.g. "/edgion/conf/"
    conf_prefix: String,
    /// Per-kind broadcast senders
    senders: Arc<RwLock<HashMap<&'static str, KindEventSender>>>,
    /// Known keys per kind — maintained across init and runtime for resync diff.
    known_keys: Arc<SyncRwLock<HashMap<&'static str, HashSet<String>>>>,
    /// Snapshot captured by `prime`.
    primed: SyncRwLock<Option<PrimedSnapshot>>,
}

impl EtcdWatcher {
    pub fn new(client: Arc<EtcdLinkClient>, key_prefix: &str) -> Self {
        Self {
            client,
            conf_prefix: format!("{}/conf/", key_prefix),
            senders: Arc::new(RwLock::new(HashMap::new())),
            known_keys: Arc::new(SyncRwLock::new(HashMap::new())),
            primed: SyncRwLock::new(None),
        }
    }

    /// Register a kind and get its event receiver.
    /// Must be called before `dispatch_init()`. Each kind may only be subscribed once.
    pub async fn subscribe(&self, kind: &'static str) -> KindEventReceiver {
        let mut senders = self.senders.write().await;
        let (tx, rx) = mpsc::channel(256);
        senders.insert(kind, tx);
        rx
    }

    // ==================== Init Phase ====================

    /// Full-list all existing keys into a snapshot (no dispatch). Records the
    /// cluster revision and populates `known_keys` from the full snapshot so
    /// resync diffs stay correct. Called once at startup, before `dispatch_init`.
    pub async fn prime(&self) -> Result<()> {
        tracing::info!(component = "etcd_watcher", prefix = %self.conf_prefix, "Starting prime (full list)");

        let (kvs, revision) = self.client.get_prefix_with_revision(&self.conf_prefix).await?;

        self.install_prime(&kvs, revision);
        Ok(())
    }

    fn install_prime(&self, kvs: &[(String, Vec<u8>, i64)], revision: i64) {
        let mut by_kind: HashMap<&'static str, Vec<(String, EtcdDocument)>> = HashMap::new();
        let mut new_known: HashMap<&'static str, HashSet<String>> = HashMap::new();
        for (key, value, _rev) in kvs {
            if let Some(kind) = self.parse_kind_from_key(key) {
                by_kind
                    .entry(kind)
                    .or_default()
                    .push((key.clone(), EtcdDocument::from_bytes(value)));
                new_known.entry(kind).or_default().insert(key.clone());
            }
        }
        *self.known_keys.write() = new_known;
        tracing::info!(
            component = "etcd_watcher",
            kinds = by_kind.len(),
            revision,
            "Prime complete"
        );
        *self.primed.write() = Some(PrimedSnapshot { by_kind, revision });
    }

    /// Dispatch `Init` -> `InitApply` x N -> `InitDone` for exactly `kinds`,
    /// drawn from the snapshot captured by `prime`. A kind absent from the
    /// snapshot still receives an empty `Init` + `InitDone`.
    pub async fn dispatch_init(&self, kinds: &[&'static str]) -> Result<()> {
        let senders = self.senders.read().await.clone();
        // Transfer only subscribed kinds; later phases still need their documents.
        let mut per_kind: HashMap<&'static str, Vec<(String, EtcdDocument)>> = {
            let mut guard = self.primed.write();
            let snap = guard
                .as_mut()
                .ok_or_else(|| anyhow!("dispatch_init called before prime"))?;
            kinds
                .iter()
                .filter(|k| senders.contains_key(**k))
                .filter_map(|k| snap.by_kind.remove(*k).map(|v| (*k, v)))
                .collect()
        };

        for kind in kinds {
            let Some(tx) = senders.get(*kind) else {
                continue;
            };
            let _ = tx.send(EtcdEvent::Init).await;
            if let Some(items) = per_kind.remove(kind) {
                for (key, content) in items {
                    let _ = tx.send(EtcdEvent::InitApply { key, content }).await;
                }
            }
            let _ = tx.send(EtcdEvent::InitDone).await;
        }
        Ok(())
    }

    /// Runtime phase only: watch from the primed revision + 1 until shutdown.
    /// `prime` must have been called first.
    pub async fn run_runtime(&self, mut shutdown_signal: ShutdownSignal) -> Result<()> {
        let revision = self.release_primed_documents()?;
        tracing::info!(
            component = "etcd_watcher",
            revision = revision,
            "Starting EtcdWatcher runtime"
        );
        self.runtime_phase(revision, &mut shutdown_signal).await
    }

    fn release_primed_documents(&self) -> Result<i64> {
        let mut guard = self.primed.write();
        let snapshot = guard
            .as_mut()
            .ok_or_else(|| anyhow!("run_runtime called before prime"))?;
        snapshot.by_kind.clear();
        Ok(snapshot.revision)
    }

    // ==================== Resync Phase (compaction recovery) ====================

    /// Re-list all keys after compaction. Unlike init_phase, this sends
    /// `Apply` (not InitApply) for current keys, and `Delete` for keys
    /// that existed before but are now gone.
    async fn resync_phase(&self) -> Result<i64> {
        tracing::info!(
            component = "etcd_watcher",
            "Starting resync phase (compaction recovery)"
        );

        let (kvs, revision) = self.client.get_prefix_with_revision(&self.conf_prefix).await?;

        self.dispatch_resync(&kvs, revision).await;
        Ok(revision)
    }

    async fn dispatch_resync(&self, kvs: &[(String, Vec<u8>, i64)], revision: i64) {
        // Build current key set grouped by kind
        let mut current_by_kind: HashMap<&'static str, HashMap<String, EtcdDocument>> = HashMap::new();
        for (key, value, _rev) in kvs {
            if let Some(kind) = self.parse_kind_from_key(key) {
                current_by_kind
                    .entry(kind)
                    .or_default()
                    .insert(key.clone(), EtcdDocument::from_bytes(value));
            }
        }

        // Clone the snapshot so we don't hold the read guard across `tx.send().await`
        // (same rationale as init_phase / runtime_phase).
        let senders = self.senders.read().await.clone();
        // Take ownership of old keys — they'll be replaced by new_known below anyway.
        let old_known = std::mem::take(&mut *self.known_keys.write());
        let mut new_known: HashMap<&'static str, HashSet<String>> = HashMap::new();

        for (kind, tx) in senders.iter() {
            let current = current_by_kind.get(*kind);
            let old_keys = old_known.get(*kind);

            // Send Apply for all current keys (idempotent upsert)
            if let Some(items) = current {
                for (key, content) in items {
                    let _ = tx
                        .send(EtcdEvent::Apply {
                            key: key.clone(),
                            content: content.clone(),
                        })
                        .await;
                    new_known.entry(kind).or_default().insert(key.clone());
                }
            }

            // Send Delete for keys that existed before but are now gone
            if let Some(old) = old_keys {
                let current_keys: HashSet<&String> = current.map(|m| m.keys().collect()).unwrap_or_default();
                for old_key in old {
                    if !current_keys.contains(old_key) {
                        let _ = tx.send(EtcdEvent::Delete { key: old_key.clone() }).await;
                    }
                }
            }
        }

        *self.known_keys.write() = new_known;

        tracing::info!(
            component = "etcd_watcher",
            count = kvs.len(),
            revision = revision,
            "Resync phase complete"
        );
    }

    // ==================== Runtime Phase ====================

    /// Watch for real-time changes starting from `start_revision + 1`.
    /// Reconnects on error; resyncs on compaction.
    async fn runtime_phase(&self, start_revision: i64, shutdown_signal: &mut ShutdownSignal) -> Result<()> {
        let mut revision = start_revision;
        let mut reconnect_backoff = Duration::from_secs(1);
        const MAX_BACKOFF: Duration = Duration::from_secs(30);

        // Snapshot senders once — they are registered before dispatch_init/run_runtime and never change.
        let senders = self.senders.read().await.clone();

        loop {
            tracing::info!(
                component = "etcd_watcher",
                revision = revision + 1,
                "Starting watch stream"
            );

            match self
                .client
                .watch_prefix_from_revision(&self.conf_prefix, revision + 1)
                .await
            {
                Ok(mut stream) => {
                    loop {
                        tokio::select! {
                            _ = shutdown_signal.wait() => {
                                tracing::info!(component = "etcd_watcher", "Shutdown signal received");
                                return Ok(());
                            }
                            msg = stream.message() => {
                                match msg {
                                    Ok(Some(resp)) => {
                                        // Check for compaction
                                        if resp.compact_revision() > 0 {
                                            tracing::warn!(
                                                component = "etcd_watcher",
                                                compact_revision = resp.compact_revision(),
                                                "Revision compacted, performing resync"
                                            );
                                            // Resync must be resilient: a transient list failure
                                            // here used to terminate the entire controller. Retry
                                            // with exponential backoff until success or shutdown.
                                            let mut resync_backoff = Duration::from_secs(1);
                                            let new_revision = loop {
                                                match self.resync_phase().await {
                                                    Ok(rev) => break rev,
                                                    Err(e) => {
                                                        tracing::error!(
                                                            component = "etcd_watcher",
                                                            error = %e,
                                                            backoff_secs = resync_backoff.as_secs(),
                                                            "Resync failed, retrying after backoff"
                                                        );
                                                        tokio::select! {
                                                            _ = shutdown_signal.wait() => return Ok(()),
                                                            _ = tokio::time::sleep(resync_backoff) => {}
                                                        }
                                                        resync_backoff =
                                                            std::cmp::min(resync_backoff * 2, MAX_BACKOFF);
                                                    }
                                                }
                                            };
                                            revision = new_revision;
                                            break; // Restart watch from new revision
                                        }

                                        if resp.canceled() {
                                            tracing::warn!(component = "etcd_watcher", "Watch canceled, reconnecting");
                                            break;
                                        }
                                        // A rejected create can set both created and canceled.
                                        if resp.created() {
                                            reconnect_backoff = Duration::from_secs(1);
                                        }

                                        // Process events and maintain known_keys
                                        for event in resp.events() {
                                            if let Some(kv) = event.kv() {
                                                self.dispatch_watch_event(
                                                    &senders,
                                                    kv.key_str().unwrap_or(""),
                                                    kv.value(),
                                                    event.event_type(),
                                                    kv.mod_revision(),
                                                    &mut revision,
                                                ).await;
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        tracing::warn!(component = "etcd_watcher", "Watch stream ended");
                                        break; // Reconnect
                                    }
                                    Err(e) => {
                                        tracing::error!(
                                            component = "etcd_watcher",
                                            error = %e,
                                            "Watch stream error"
                                        );
                                        break; // Reconnect
                                    }
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(
                        component = "etcd_watcher",
                        error = %e,
                        "Failed to create watch stream"
                    );
                }
            }

            // Repeated failures back off until etcd accepts a watch.
            tokio::select! {
                _ = shutdown_signal.wait() => return Ok(()),
                _ = tokio::time::sleep(reconnect_backoff) => {}
            }
            reconnect_backoff = std::cmp::min(reconnect_backoff * 2, MAX_BACKOFF);
        }
    }

    async fn dispatch_watch_event(
        &self,
        senders: &HashMap<&'static str, KindEventSender>,
        key: &str,
        value: &[u8],
        event_type: EventType,
        mod_revision: i64,
        revision: &mut i64,
    ) {
        *revision = mod_revision;
        let Some(kind) = self.parse_kind_from_key(key) else {
            return;
        };
        let Some(tx) = senders.get(kind) else {
            return;
        };
        match event_type {
            EventType::Put => {
                let content = EtcdDocument::from_bytes(value);
                let _ = tx
                    .send(EtcdEvent::Apply {
                        key: key.to_owned(),
                        content,
                    })
                    .await;
                self.known_keys.write().entry(kind).or_default().insert(key.to_owned());
            }
            EventType::Delete => {
                let _ = tx.send(EtcdEvent::Delete { key: key.to_owned() }).await;
                if let Some(set) = self.known_keys.write().get_mut(kind) {
                    set.remove(key);
                }
            }
        }
    }

    // ==================== Helpers ====================

    /// Extract the kind from an etcd key like "/edgion/conf/HTTPRoute/default/my-route".
    /// Returns the kind as a `&'static str` via `ResourceKind` mapping.
    fn parse_kind_from_key(&self, key: &str) -> Option<&'static str> {
        let stripped = key.strip_prefix(&self.conf_prefix)?;
        let kind_str = stripped.split('/').next()?;
        let rk = edgion_resources::ResourceKind::from_kind_name(kind_str)?;
        Some(rk.as_str())
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/conf_mgr/conf_center/etcd/watcher_test.rs"]
mod tests;
