//! Request-owned guest execution. Only short ownership transfers lock; guest
//! callbacks and network waits run with an exclusive loan outside that lock.

use super::vm_manager::{VmLease, WasmRuntime};
use parking_lot::Mutex;
use std::sync::Arc;

pub struct WasmRequestBinding {
    pub(crate) identity: Arc<()>,
    state: Mutex<BindingState>,
    pinned: Option<Option<Arc<super::vm_manager::ModuleEntry>>>,
}

// Allocate the execution once per admitted request. Each streamed callback
// transfers a pointer rather than copying the Store and cached export handles.
enum BindingState {
    PendingResponse,
    Active(Box<Execution>),
    Borrowed,
    Closed,
}

pub(crate) struct Execution {
    pub lease: VmLease,
    pub response_ended: bool,
    pub response_headers_seen: bool,
}

pub(crate) struct ExecutionLoan {
    owner: Arc<WasmRequestBinding>,
    execution: Option<Box<Execution>>,
    returned: bool,
}

impl WasmRequestBinding {
    pub(super) fn pending_label(&self) -> Option<&str> {
        self.pinned.as_ref()?.as_ref().map(|e| e.metrics_label.as_str())
    }
    pub(super) fn pending_with(
        identity: Arc<()>,
        pinned: Option<Option<Arc<super::vm_manager::ModuleEntry>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            identity,
            pinned,
            state: Mutex::new(BindingState::PendingResponse),
        })
    }

    pub(crate) fn new(identity: Arc<()>, lease: VmLease) -> Arc<Self> {
        Arc::new(Self {
            identity,
            pinned: None,
            state: Mutex::new(BindingState::Active(Box::new(Execution {
                lease,
                response_ended: false,
                response_headers_seen: false,
            }))),
        })
    }

    pub(crate) fn take(self: &Arc<Self>) -> Option<ExecutionLoan> {
        self.borrow(false)
    }

    fn borrow(self: &Arc<Self>, allow_pending: bool) -> Option<ExecutionLoan> {
        let mut state = self.state.lock();
        let execution = match std::mem::replace(&mut *state, BindingState::Borrowed) {
            BindingState::Active(execution) => Some(execution),
            BindingState::PendingResponse if allow_pending => None,
            previous => {
                *state = previous;
                return None;
            }
        };
        Some(ExecutionLoan {
            owner: self.clone(),
            execution,
            returned: false,
        })
    }

    /// Claim the response binding before awaiting a cold load. Dropping the
    /// loan during activation closes the claim just like an interrupted hook.
    pub(crate) async fn take_for_response(
        self: &Arc<Self>,
        runtime: &WasmRuntime,
    ) -> Result<Option<ExecutionLoan>, &'static str> {
        let Some(mut loan) = self.borrow(true) else {
            return Ok(None);
        };
        if loan.execution.is_none() {
            let entry = match &self.pinned {
                Some(pin) => pin.clone().ok_or("load")?,
                None => runtime.get_or_load().await.map_err(|_| "load")?,
            };
            if !entry.needs_response_context || !matches!(*self.state.lock(), BindingState::Borrowed) {
                return Ok(None);
            }
            let mut lease = entry.acquire(runtime.config().timeout_ms).map_err(|_| "acquire")?;
            // Context creation is a lifecycle event without header mutations,
            // local replies or request callouts.
            lease.state_mut().frame.read_only = true;
            lease.open_response_context().map_err(|_| "trap")?;
            loan.execution = Some(Box::new(Execution {
                lease,
                response_headers_seen: false,
                response_ended: false,
            }));
        }
        Ok(Some(loan))
    }

    /// Cancellation never re-enters a guest. A borrowed execution observes the
    /// closed state when it tries to return, and is discarded as well.
    pub(crate) fn abort(&self) {
        let previous = std::mem::replace(&mut *self.state.lock(), BindingState::Closed);
        if let BindingState::Active(mut execution) = previous {
            execution.lease.poison();
        }
    }

    /// The universal request terminal hook is the sole normal cleanup owner.
    pub(crate) fn finish(self: &Arc<Self>) -> bool {
        let Some(mut loan) = self.take() else {
            let previous = std::mem::replace(&mut *self.state.lock(), BindingState::Closed);
            return matches!(previous, BindingState::Closed | BindingState::PendingResponse);
        };
        let execution = loan.execution();
        execution.lease.state_mut().frame.read_only = true;
        let ok = execution
            .lease
            .context_id()
            .is_some_and(|id| execution.lease.close_context(id).is_ok());
        let execution = loan.execution.take();
        loan.returned = true;
        *self.state.lock() = BindingState::Closed;
        drop(execution);
        ok
    }
}

impl ExecutionLoan {
    pub(crate) fn execution(&mut self) -> &mut Execution {
        self.execution.as_mut().expect("live execution loan")
    }

    pub(crate) fn complete(mut self) {
        self.returned = true;
        let mut execution = self.execution.take().expect("live execution loan");
        execution.lease.state_mut().release_phase_payloads();
        if !execution.lease.is_healthy() {
            self.owner.abort();
            return;
        }
        let mut state = self.owner.state.lock();
        if matches!(*state, BindingState::Borrowed) {
            *state = BindingState::Active(execution);
        } else {
            drop(state);
            execution.lease.poison();
        }
    }
}

impl Drop for ExecutionLoan {
    fn drop(&mut self) {
        if !self.returned {
            self.owner.abort();
            if let Some(execution) = self.execution.as_mut() {
                execution.lease.poison();
            }
        }
    }
}

/// Empty requests allocate nothing. A hard bound prevents a configuration with
/// many entries from accumulating an unbounded owner list on a single request.
#[derive(Default)]
pub(crate) struct WasmRequestState {
    bindings: Vec<Arc<WasmRequestBinding>>,
}

impl WasmRequestState {
    pub(crate) fn install(&mut self, binding: Arc<WasmRequestBinding>) -> bool {
        if self.bindings.len() >= 64
            || self
                .bindings
                .iter()
                .any(|existing| Arc::ptr_eq(&existing.identity, &binding.identity))
        {
            binding.abort();
            return false;
        }
        self.bindings.push(binding);
        true
    }

    pub(crate) fn get(&self, identity: &Arc<()>) -> Option<Arc<WasmRequestBinding>> {
        self.bindings
            .iter()
            .find(|binding| Arc::ptr_eq(&binding.identity, identity))
            .cloned()
    }

    pub(crate) fn finish(&mut self) -> bool {
        let mut ok = true;
        for binding in self.bindings.drain(..) {
            ok &= binding.finish();
        }
        ok
    }
}

impl Drop for WasmRequestState {
    fn drop(&mut self) {
        for binding in &self.bindings {
            binding.abort();
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/wasm/request_test.rs"]
mod tests;
