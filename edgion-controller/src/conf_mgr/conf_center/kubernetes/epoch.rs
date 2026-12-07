//! Publication and service lifetime of one Kubernetes resource generation.

use crate::conf_mgr::conf_center::recovery::ran_stably;
use crate::conf_sync::conf_server::ConfigSyncServer;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::time::Instant;

#[derive(Default)]
enum Publication {
    #[default]
    Initializing,
    Serving {
        server: Arc<ConfigSyncServer>,
        since: Instant,
    },
    Retired {
        served_stably: bool,
    },
}

#[derive(Default)]
pub(super) struct ResourceEpoch {
    publication: RwLock<Publication>,
}

impl ResourceEpoch {
    /// The callback installs synchronous readiness side effects before admission opens.
    pub(super) fn publish(&self, server: Arc<ConfigSyncServer>, prepare: impl FnOnce() -> bool) -> bool {
        let mut state = self.publication.write();
        if !matches!(*state, Publication::Initializing) || !prepare() {
            return false;
        }
        *state = Publication::Serving {
            server,
            since: Instant::now(),
        };
        Self::log_publication(true);
        true
    }

    pub(super) fn server(&self) -> Option<Arc<ConfigSyncServer>> {
        match &*self.publication.read() {
            Publication::Serving { server, .. } => Some(server.clone()),
            _ => None,
        }
    }

    pub(super) fn while_serving(&self, action: impl FnOnce()) -> bool {
        let state = self.publication.read();
        if matches!(*state, Publication::Serving { .. }) {
            action();
            true
        } else {
            false
        }
    }

    pub(super) fn retire(&self) -> bool {
        let stopped_at = Instant::now();
        let mut state = self.publication.write();
        let served_stably = match &*state {
            Publication::Retired { served_stably } => return *served_stably,
            Publication::Serving { since, .. } => ran_stably(Some((*since).into_std()), stopped_at.into_std()),
            Publication::Initializing => false,
        };
        let was_serving = matches!(*state, Publication::Serving { .. });
        *state = Publication::Retired { served_stably };
        if was_serving {
            Self::log_publication(false);
        }
        served_stably
    }

    fn log_publication(is_ready: bool) {
        tracing::info!(
            component = "kubernetes_center",
            event = "config_sync_server_state_changed",
            was_ready = !is_ready,
            is_ready,
            "ConfigSyncServer state changed"
        );
    }
}
