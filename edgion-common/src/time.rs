//! Time / timestamp formatting helpers shared across control-plane code.

use edgion_resources::timestamp::{fractional_digits, parse_rfc3339_epoch};
use jiff::{civil, SignedDuration, Timestamp};
use std::time::{Duration, SystemTime};

const UTC_EPOCH: civil::DateTime = civil::datetime(1970, 1, 1, 0, 0, 0, 0);

/// Convert Kubernetes metadata to epoch milliseconds, flooring before the epoch.
/// Jiff's millisecond accessor truncates toward zero, which can change route
/// precedence. Jiff's entire millisecond range fits i64.
pub fn kubernetes_timestamp_millis(timestamp: Timestamp) -> i64 {
    timestamp.as_nanosecond().div_euclid(1_000_000) as i64
}

/// Sample the wall clock once for wire and access-log timestamps.
pub fn now_epoch_millis() -> i64 {
    kubernetes_timestamp_millis(Timestamp::now())
}

/// Preserve auto-grouped fractional precision for JSON reports and observations.
pub fn serialize_rfc3339_timestamp<S: serde::Serializer>(
    timestamp: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let precision = fractional_digits(*timestamp);
    serializer.collect_str(&format_args!("{timestamp:.precision$}"))
}

/// Current wall-clock time as an RFC3339 UTC string at **second** precision with a
/// `Z` suffix (e.g. `2026-07-21T10:00:00Z`).
///
/// This is the canonical shape for every operator-/K8s-facing timestamp: status
/// `lastTransitionTime`, ACME `lastRenewalTime` / `lastFailureTime`, the
/// `EndpointSlice` `resolved_at` annotation, and so on. It matches how Kubernetes
/// `metav1.Time` — the type behind Gateway API `Condition.LastTransitionTime` —
/// serializes (`t.UTC().Format(time.RFC3339)`), so control-plane output is shaped
/// identically to K8s-native objects.
///
/// Do not serialize the full timestamp for these fields. Mixing fractional and
/// whole-second shapes on one field breaks string-diff / dedup logic
/// that assumes a single form. For hot-path wire-/access-log timestamps use epoch
/// millis instead. See `skills/03-coding/03-time-conventions.md`.
pub fn now_rfc3339() -> String {
    format_rfc3339(SystemTime::now())
}

/// Format an arbitrary wall-clock instant in the canonical Kubernetes-facing
/// RFC3339 UTC seconds shape.
pub fn format_rfc3339(time: SystemTime) -> String {
    let utc = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => UTC_EPOCH.saturating_add(duration),
        Err(error) => UTC_EPOCH.saturating_sub(error.duration()),
    };
    format!("{utc:.0}Z")
}

/// Format X.509 times including the no-expiration sentinel at the end of year
/// 9999, outside Jiff's narrower offset-safe Timestamp range.
pub fn format_epoch_seconds(seconds: i64) -> Option<String> {
    let utc = UTC_EPOCH.checked_add(SignedDuration::from_secs(seconds)).ok()?;
    Some(format!("{utc:.0}Z"))
}

/// Parse an absolute timestamp without treating negative fractions as epoch zero.
pub fn parse_rfc3339_system_time(value: &str) -> Option<SystemTime> {
    let duration = parse_rfc3339_epoch(value).ok()?;
    if duration.is_negative() {
        SystemTime::UNIX_EPOCH.checked_sub(duration.unsigned_abs())
    } else {
        SystemTime::UNIX_EPOCH.checked_add(duration.unsigned_abs())
    }
}

/// Parse an HTTP `Retry-After` value as delta-seconds or an HTTP date relative
/// to the supplied wall clock. Invalid values return `None`; zero and past
/// values produce `Duration::ZERO` so callers can apply their own policy.
pub fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let when = httpdate::parse_http_date(value).ok()?;
    Some(when.duration_since(now).unwrap_or(Duration::ZERO))
}

/// Parse a provider rate-limit reset hint relative to `now`.
///
/// Supported wire forms are the bounded Edgion/Gateway API duration grammar
/// used by OpenAI-style `x-ratelimit-reset-*` headers, an absolute Unix epoch
/// second, or an absolute RFC3339 timestamp. Invalid and overflowing values
/// return `None`; RFC3339 timestamps before the Unix epoch also return `None`.
/// Supported past absolute timestamps return zero so callers can reject them
/// without treating malformed data as a cooldown.
pub fn parse_rate_limit_reset(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(epoch_seconds) = value.parse::<u64>() {
        let reset = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(epoch_seconds))?;
        return Some(reset.duration_since(now).unwrap_or(Duration::ZERO));
    }
    // A date separator cannot occur in a GEP-2257 duration. Skip its owned
    // error for date-shaped hints; the RFC3339 parser still validates them.
    if value.as_bytes().get(4) != Some(&b'-') {
        if let Ok(duration) = edgion_resources::duration::parse_duration(value) {
            return Some(duration);
        }
    }
    parse_rfc3339_deadline(value, now)
}

/// Parse one strict RFC3339 absolute deadline relative to `now`.
///
/// Unlike [`parse_rate_limit_reset`], this accepts no duration or epoch-number
/// alternatives. Past deadlines return `Duration::ZERO`; malformed or
/// unrepresentable timestamps and timestamps before the Unix epoch return `None`.
pub fn parse_rfc3339_deadline(value: &str, now: SystemTime) -> Option<Duration> {
    let deadline = parse_rfc3339_system_time(value.trim())?;
    if deadline < SystemTime::UNIX_EPOCH {
        return None;
    }
    Some(deadline.duration_since(now).unwrap_or(Duration::ZERO))
}

#[cfg(test)]
#[path = "../tests/unit/time_test.rs"]
mod tests;
