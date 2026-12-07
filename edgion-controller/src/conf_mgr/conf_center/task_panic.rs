//! Panic reporting at the task that owns the resource work. Returning errors
//! through parent tasks cannot count the same panic a second time.

use edgion_common::observe::metrics_facade::{fixed_counter, FixedCounter};
use std::future::Future;

use crate::conf_mgr::sync_runtime::metrics::names::RESOURCE_TASK_PANICS_TOTAL;

/// JoinError's Display and Debug may include arbitrary panic payloads.
pub(super) fn join_failure(error: tokio::task::JoinError) -> &'static str {
    if error.is_panic() {
        "panicked"
    } else {
        "cancelled"
    }
}

struct ResourceTask {
    backend: &'static str,
    kind: &'static str,
    role: &'static str,
    panics: FixedCounter,
}

pub(super) fn observe_worker<F: Future>(
    backend: &'static str,
    kind: &'static str,
    work: F,
) -> impl Future<Output = F::Output> {
    observe(backend, kind, "worker", work)
}

pub(super) fn observe_controller<F: Future>(
    backend: &'static str,
    kind: &'static str,
    work: F,
) -> impl Future<Output = F::Output> {
    observe(backend, kind, "controller", work)
}

async fn observe<F: Future>(backend: &'static str, kind: &'static str, role: &'static str, work: F) -> F::Output {
    // Register while healthy, before the first panic, so scrapes can see zero.
    let _task = ResourceTask {
        backend,
        kind,
        role,
        panics: fixed_counter!(RESOURCE_TASK_PANICS_TOTAL),
    };
    edgion_common::startup::redact_task_panic(work).await
}

impl Drop for ResourceTask {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.panics.increment(1);
            tracing::error!(
                component = "resource_controller",
                event = "resource_task_panic",
                backend = self.backend,
                kind = self.kind,
                task_role = self.role,
                "Required resource task panicked"
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_mgr/conf_center/task_panic_test.rs"]
mod tests;
