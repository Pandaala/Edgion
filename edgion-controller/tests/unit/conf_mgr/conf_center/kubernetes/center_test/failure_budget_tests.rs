use super::*;
use crate::conf_mgr::conf_center::recovery::ran_stably;
use std::time::Instant;

// Operator-visible policy shared with local backends.
const RETRY_DELAYS_SECS: [u64; 10] = [2, 4, 8, 16, 32, 64, 64, 64, 64, 64];

#[test]
fn backoff_grows_then_gives_up_after_max() {
    let mut budget = FailureBudget::new();
    for delay in RETRY_DELAYS_SECS {
        match budget.on_failure(false) {
            FailureAction::Retry(d) => assert_eq!(d, Duration::from_secs(delay)),
            FailureAction::GiveUp => panic!("expected a retry after {delay} seconds"),
        }
    }
    assert!(matches!(budget.on_failure(false), FailureAction::GiveUp));
}

#[test]
fn stable_run_resets_the_counter() {
    let mut budget = FailureBudget::new();
    for _ in RETRY_DELAYS_SECS {
        let _ = budget.on_failure(false);
    }
    // One stable run → the next failure counts as the first again.
    assert!(matches!(budget.on_failure(true), FailureAction::Retry(_)));
    assert!(matches!(budget.on_failure(false), FailureAction::Retry(_)));
}

#[test]
fn benign_reset_clears_the_counter() {
    let mut budget = FailureBudget::new();
    for _ in RETRY_DELAYS_SECS {
        let _ = budget.on_failure(false);
    }
    budget.reset();
    assert!(matches!(budget.on_failure(false), FailureAction::Retry(_)));
}

#[test]
fn only_time_served_after_ready_counts_as_a_stable_run() {
    let now = Instant::now();
    // Never reached CachesReady: a long startup-deadline expiry is not stable,
    // even when cache_ready_deadline_secs >= STABLE_RUN_DURATION.
    assert!(!ran_stably(None, now));
    assert!(!ran_stably(Some(now), now + Duration::from_secs(299)));
    assert!(ran_stably(Some(now), now + Duration::from_secs(300)));
}
