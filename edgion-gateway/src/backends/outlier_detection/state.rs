//! Metric-free passive-ejection state shared by backend endpoints, managed outbound calls and AI credentials.

use super::config::OutlierDetectionResolved;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// Classification of a recorded upstream failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    Gateway,
    Application,
    LocalOrigin,
}

impl FailureClass {
    #[inline]
    pub fn from_http_status(status: u16) -> Option<Self> {
        if status < 500 {
            return None;
        }
        Some(match status {
            502..=504 => Self::Gateway,
            _ => Self::Application,
        })
    }

    #[inline]
    pub fn metric_label(self) -> &'static str {
        match self {
            Self::Gateway => "gateway",
            Self::Application => "application",
            Self::LocalOrigin => "local_origin",
        }
    }
}

#[derive(Debug, Default)]
struct State {
    app_failures: u32,
    local_origin_failures: u32,
    /// Explicit provider cooldown. An unrelated in-flight success must not
    /// cancel it; only a generation-valid half-open success closes it.
    explicit_cooldown_until: Option<Instant>,
    num_ejections: u32,
    generation: u64,
}

/// Result of recording a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureTransition {
    None,
    Opened,
}

/// Opaque proof that a recorded failure reached an ejection threshold in one
/// state generation. Wrappers use it to defer shared percent arbitration until
/// an endpoint is actually eligible to open.
#[derive(Debug)]
pub(crate) struct FailureCandidate {
    generation: u64,
}

/// Admission result for a target using half-open recovery.
pub enum EjectionAdmission {
    Closed,
    Rejected,
    Probe(HalfOpenProbe),
}

/// One exclusive half-open probe. Dropping it without a verdict releases the
/// lease while leaving the target half-open for a later request.
pub struct HalfOpenProbe {
    state: Arc<PassiveEjectionState>,
    generation: u64,
    completed: bool,
}

impl HalfOpenProbe {
    pub fn success(mut self) {
        self.state.finish_probe(self.generation, true, None);
        self.completed = true;
    }

    pub fn failure(mut self, class: FailureClass) {
        self.state.finish_probe(self.generation, false, Some(class));
        self.completed = true;
    }
}

impl Drop for HalfOpenProbe {
    fn drop(&mut self) {
        if !self.completed {
            self.state.release_probe(self.generation);
        }
    }
}

/// Monotonic nanoseconds since a process-local origin, plus one so zero means
/// available. The range exceeds the maximum configured GEP-2257 duration.
#[derive(Default)]
struct FailureDeadline(AtomicU64);

static DEADLINE_ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);

impl FailureDeadline {
    fn get(&self) -> Option<Instant> {
        let nanos = self.0.load(Ordering::Acquire).checked_sub(1)?;
        DEADLINE_ORIGIN.checked_add(Duration::from_nanos(nanos))
    }

    fn set(&self, deadline: Instant) {
        let nanos = deadline.saturating_duration_since(*DEADLINE_ORIGIN).as_nanos();
        let encoded = u64::try_from(nanos).unwrap_or(u64::MAX).saturating_add(1);
        self.0.store(encoded, Ordering::Release);
    }

    // Callers serialize writes under the passive state lock.
    fn clear(&self) -> bool {
        if self.0.load(Ordering::Relaxed) == 0 {
            return false;
        }
        self.0.store(0, Ordering::Release);
        true
    }
}

/// A bounded, panic-safe Closed/Open/HalfOpen passive-ejection state machine.
///
/// This type deliberately emits no metrics and knows no resource identity.
/// Wrappers own policy arbitration and observability, which keeps Service
/// metric labels unchanged and prevents AI credential aliases from becoming
/// labels.
pub struct PassiveEjectionState {
    config: Option<OutlierDetectionResolved>,
    inner: Mutex<State>,
    // Writers hold inner. Timed admission reads this deadline directly.
    failure_deadline: FailureDeadline,
    // Written under inner; ordinary outbound successes can skip a clean streak.
    gateway_failures: AtomicU32,
    probe_in_flight: AtomicBool,
}

impl PassiveEjectionState {
    pub fn new(config: Option<OutlierDetectionResolved>) -> Arc<Self> {
        Arc::new(Self {
            config,
            inner: Mutex::new(State::default()),
            failure_deadline: FailureDeadline::default(),
            gateway_failures: AtomicU32::new(0),
            probe_in_flight: AtomicBool::new(false),
        })
    }

    pub fn config(&self) -> Option<&OutlierDetectionResolved> {
        self.config.as_ref()
    }

    fn effective_open_until(&self, state: &State) -> Option<Instant> {
        self.failure_deadline.get().max(state.explicit_cooldown_until)
    }

    fn reset_failure_counters(&self, state: &mut State) {
        state.app_failures = 0;
        self.gateway_failures.store(0, Ordering::Relaxed);
        state.local_origin_failures = 0;
    }

    fn threshold_reached(&self, state: &State, config: &OutlierDetectionResolved) -> bool {
        state.app_failures >= config.consecutive_errors
            || self.gateway_failures.load(Ordering::Relaxed) >= config.consecutive_gateway_errors
            || state.local_origin_failures >= config.consecutive_local_origin_failures
    }

    /// Timed admission and pool arbitration read the same authoritative deadline.
    pub(crate) fn is_failure_ejected(&self) -> bool {
        match self.failure_deadline.get() {
            None => false,
            Some(until) if Instant::now() < until => true,
            Some(_) => self.legacy_ejection_status().0,
        }
    }

    /// Admit a normal request or acquire the sole half-open probe after the
    /// open window expires.
    pub fn admit(self: &Arc<Self>) -> EjectionAdmission {
        let (generation, expired) = {
            let state = self.inner.lock();
            match self.effective_open_until(&state) {
                None => return EjectionAdmission::Closed,
                Some(until) => (state.generation, Instant::now() >= until),
            }
        };
        if !expired {
            return EjectionAdmission::Rejected;
        }
        if self
            .probe_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return EjectionAdmission::Rejected;
        }

        // A success, config replacement, or new cooldown may have raced the CAS.
        let valid = {
            let state = self.inner.lock();
            state.generation == generation
                && self
                    .effective_open_until(&state)
                    .is_some_and(|until| Instant::now() >= until)
        };
        if !valid {
            self.probe_in_flight.store(false, Ordering::Release);
            return if self.is_open() {
                EjectionAdmission::Rejected
            } else {
                EjectionAdmission::Closed
            };
        }

        EjectionAdmission::Probe(HalfOpenProbe {
            state: Arc::clone(self),
            generation,
            completed: false,
        })
    }

    /// Record a classified failure. `allow_open` is supplied by the wrapper's
    /// max-ejection-percent arbitration. Counters still advance when opening is
    /// denied, matching the existing Service behavior.
    pub fn record_failure(&self, class: FailureClass, allow_open: bool) -> FailureTransition {
        let Some(candidate) = self.record_failure_candidate(class) else {
            return FailureTransition::None;
        };
        self.finish_failure(candidate, allow_open)
    }

    /// Advance the endpoint-local counter and return a generation-bound
    /// candidate only when an ejection threshold is reached.
    pub(crate) fn record_failure_candidate(&self, class: FailureClass) -> Option<FailureCandidate> {
        let config = self.config.as_ref()?;
        let mut state = self.inner.lock();
        if self.effective_open_until(&state).is_some() {
            return None;
        }
        match class {
            FailureClass::Application => state.app_failures = state.app_failures.saturating_add(1),
            FailureClass::Gateway => {
                let failures = self.gateway_failures.load(Ordering::Relaxed);
                self.gateway_failures
                    .store(failures.saturating_add(1), Ordering::Relaxed);
            }
            FailureClass::LocalOrigin => state.local_origin_failures = state.local_origin_failures.saturating_add(1),
        }
        self.threshold_reached(&state, config).then_some(FailureCandidate {
            generation: state.generation,
        })
    }

    /// Open a previously identified failure candidate after the wrapper has
    /// completed shared percent arbitration. Revalidation prevents a stale
    /// candidate from reopening state cleared by a concurrent success.
    pub(crate) fn finish_failure(&self, candidate: FailureCandidate, allow_open: bool) -> FailureTransition {
        if !allow_open {
            return FailureTransition::None;
        }
        let Some(config) = self.config.as_ref() else {
            return FailureTransition::None;
        };
        let mut state = self.inner.lock();
        if state.generation != candidate.generation
            || self.effective_open_until(&state).is_some()
            || !self.threshold_reached(&state, config)
        {
            return FailureTransition::None;
        }
        state.num_ejections = state.num_ejections.saturating_add(1);
        let duration = ejection_duration(config, state.num_ejections);
        self.failure_deadline.set(instant_deadline(duration));
        state.generation = state.generation.wrapping_add(1);
        self.probe_in_flight.store(false, Ordering::Release);
        FailureTransition::Opened
    }

    /// Apply a bounded explicit cooldown, such as a provider Retry-After hint.
    pub fn open_for(&self, duration: Duration) {
        let mut state = self.inner.lock();
        let until = instant_deadline(duration);
        state.explicit_cooldown_until = Some(
            state
                .explicit_cooldown_until
                .map_or(until, |current| current.max(until)),
        );
        state.generation = state.generation.wrapping_add(1);
        self.probe_in_flight.store(false, Ordering::Release);
    }

    /// Record a Service success and report whether its ejection deadline elapsed.
    pub(crate) fn record_service_success(&self) -> bool {
        let mut state = self.inner.lock();
        self.reset_failure_counters(&mut state);
        state.generation = state.generation.wrapping_add(1);
        if self.failure_deadline.get().is_some_and(|until| Instant::now() >= until) {
            self.failure_deadline.clear();
            return true;
        }
        false
    }

    /// Timed outbound calls use one failure streak. Settle an expired deadline
    /// on completion so a new streak starts at zero even after an idle period.
    pub(crate) fn record_timed_failure_candidate(&self) -> Option<FailureCandidate> {
        if self.is_failure_ejected() {
            return None;
        }
        self.record_failure_candidate(FailureClass::Gateway)
    }

    pub(crate) fn record_timed_success(&self) {
        if self.gateway_failures.load(Ordering::Relaxed) != 0 {
            self.record_service_success();
        }
    }

    /// Only an active probe reaching its healthy threshold can end a timed
    /// ejection early. A probe against a healthy destination preserves its streak.
    pub(crate) fn recover_timed_ejection(&self) {
        let mut state = self.inner.lock();
        if self.failure_deadline.clear() {
            self.reset_failure_counters(&mut state);
            state.generation = state.generation.wrapping_add(1);
        }
    }

    /// Reset all consecutive failure counters and clear any failure-ejection
    /// window immediately. Returns true if a failure-ejection window was removed.
    /// An explicit provider cooldown and its half-open probe lease are preserved.
    ///
    /// AI credential requests use this operation.
    /// Service endpoint completions use `record_service_success` to preserve
    /// a failure-ejection window until its deadline.
    pub fn record_success(&self) -> bool {
        let mut state = self.inner.lock();
        let was_open = self.failure_deadline.clear();
        self.reset_failure_counters(&mut state);
        // An explicit cooldown owns its half-open generation. A success from a
        // request dispatched before that cooldown must neither invalidate the
        // active probe nor release its exclusive lease.
        if state.explicit_cooldown_until.is_none() {
            state.generation = state.generation.wrapping_add(1);
            self.probe_in_flight.store(false, Ordering::Release);
        }
        was_open
    }

    /// Whether the target is in Open or HalfOpen. This quiet inspection is for
    /// wrapper arbitration and cleanup; it does not acquire a probe.
    pub fn is_open(&self) -> bool {
        self.effective_open_until(&self.inner.lock()).is_some()
    }

    /// Compatibility read for existing Service selection. It preserves the
    /// historical automatic recovery until Service callsites retain probe guards.
    pub fn legacy_ejection_status(&self) -> (bool, bool) {
        let mut state = self.inner.lock();
        let Some(until) = self.effective_open_until(&state) else {
            return (false, false);
        };
        if Instant::now() < until {
            return (true, false);
        }
        self.failure_deadline.clear();
        state.explicit_cooldown_until = None;
        self.reset_failure_counters(&mut state);
        state.generation = state.generation.wrapping_add(1);
        self.probe_in_flight.store(false, Ordering::Release);
        (false, true)
    }

    /// Atomically close an expired legacy cooldown while retaining backoff
    /// history. Identity-bound Service runtime calls this at the same expiry
    /// edge that clears its lock-free gate and gauge.
    pub(crate) fn expire_legacy_ejection(&self) -> bool {
        self.legacy_ejection_status().1
    }

    /// Remaining duration of the current legacy ejection window.
    ///
    /// Service selection uses a copied atomic deadline on its ordinary path.
    /// Expiry and retirement reconcile the passive deadline under the endpoint
    /// completion lock before releasing or freezing eligibility.
    pub(crate) fn legacy_ejection_remaining(&self) -> Option<Duration> {
        let state = self.inner.lock();
        self.effective_open_until(&state)
            .map(|until| until.saturating_duration_since(Instant::now()))
    }

    #[cfg(test)]
    pub(crate) fn num_ejections(&self) -> u32 {
        self.inner.lock().num_ejections
    }

    /// Move active open deadlines to an already-expired instant without
    /// changing counters, generation, or the half-open probe lease.
    #[cfg(test)]
    pub(crate) fn expire_deadlines_for_test(&self) {
        let mut state = self.inner.lock();
        let expired = Instant::now();
        if self.failure_deadline.get().is_some() {
            self.failure_deadline.set(expired);
        }
        if state.explicit_cooldown_until.is_some() {
            state.explicit_cooldown_until = Some(expired);
        }
    }

    fn finish_probe(&self, generation: u64, success: bool, class: Option<FailureClass>) {
        let mut state = self.inner.lock();
        if state.generation != generation || !self.probe_in_flight.load(Ordering::Acquire) {
            return;
        }
        if success {
            self.failure_deadline.clear();
            state.explicit_cooldown_until = None;
            self.reset_failure_counters(&mut state);
        } else if let Some(config) = self.config.as_ref() {
            state.num_ejections = state.num_ejections.saturating_add(1);
            self.failure_deadline
                .set(instant_deadline(ejection_duration(config, state.num_ejections)));
            if let Some(class) = class {
                match class {
                    FailureClass::Application => state.app_failures = 1,
                    FailureClass::Gateway => self.gateway_failures.store(1, Ordering::Relaxed),
                    FailureClass::LocalOrigin => state.local_origin_failures = 1,
                }
            }
        }
        state.generation = state.generation.wrapping_add(1);
        self.probe_in_flight.store(false, Ordering::Release);
    }

    fn release_probe(&self, generation: u64) {
        let state = self.inner.lock();
        if state.generation == generation {
            self.probe_in_flight.store(false, Ordering::Release);
        }
    }
}

#[inline]
fn instant_deadline(duration: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(duration).unwrap_or(now)
}

#[inline]
pub fn ejection_duration(config: &OutlierDetectionResolved, num_ejections: u32) -> Duration {
    Duration::from_secs(
        config
            .ejection_seconds
            .saturating_mul(u64::from(num_ejections))
            .min(config.max_ejection_seconds),
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/backends/outlier_detection/state_test.rs"]
mod tests;
