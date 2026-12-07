//! Recovery decisions for failed configuration service generations.

use std::time::{Duration, Instant};

const MAX_CONSECUTIVE_FAILURES: u32 = 10;
const STABLE_RUN_DURATION: Duration = Duration::from_secs(300);

pub(super) struct FailureBudget {
    consecutive_failures: u32,
}

pub(super) enum FailureAction {
    Retry(Duration),
    GiveUp,
}

impl FailureBudget {
    pub(super) fn new() -> Self {
        Self {
            consecutive_failures: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.consecutive_failures = 0;
    }

    pub(super) fn on_failure(&mut self, ran_stably: bool) -> FailureAction {
        if ran_stably {
            self.reset();
        }
        self.consecutive_failures += 1;
        if self.consecutive_failures > MAX_CONSECUTIVE_FAILURES {
            FailureAction::GiveUp
        } else {
            FailureAction::Retry(Duration::from_secs(1 << self.consecutive_failures.min(6)))
        }
    }
}

/// Startup and teardown time cannot replenish the consecutive failure budget.
pub(super) fn ran_stably(ready_since: Option<Instant>, stopped_at: Instant) -> bool {
    ready_since.is_some_and(|ready| stopped_at.saturating_duration_since(ready) >= STABLE_RUN_DURATION)
}
