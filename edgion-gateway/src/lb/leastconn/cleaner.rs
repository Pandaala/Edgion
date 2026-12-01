//! Background cleaner task for draining backends.
//!
//! Periodically polls the draining registry and removes backends whose
//! in-flight connection count has reached zero.

use crate::lb::runtime_state;
use tokio::task::JoinHandle;
use tokio::time::{interval, Duration};
use tokio_util::sync::CancellationToken;

pub struct BackendCleaner {
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl BackendCleaner {
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            handle: None,
        }
    }

    pub fn start(&mut self) {
        if self.handle.is_some() {
            tracing::warn!("BackendCleaner already running");
            return;
        }

        let cancel = self.cancel.clone();
        let handle = tokio::spawn(async move {
            let mut tick = interval(Duration::from_secs(10));

            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = cancel.cancelled() => break,
                }

                for (identity, backend) in runtime_state::all_draining_backends() {
                    let count = backend.owned_conn();
                    if count == 0 {
                        if runtime_state::finish_draining_if_idle(&identity, &backend) {
                            tracing::info!(
                                service_key = %identity.service_key,
                                "Backend fully drained, removed state"
                            );
                        }
                    } else {
                        tracing::debug!(
                            service_key = %identity.service_key,
                            backend = %identity.socket,
                            count = count,
                            "Backend still draining"
                        );
                    }
                }
            }
        });

        self.handle = Some(handle);
        tracing::info!("BackendCleaner started");
    }

    pub async fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(h) = self.handle.take() {
            let _ = h.await;
        }
        // Reset token so a subsequent start() gets a fresh, uncancelled token.
        self.cancel = CancellationToken::new();
        tracing::info!("BackendCleaner stopped");
    }
}

impl Default for BackendCleaner {
    fn default() -> Self {
        Self::new()
    }
}
