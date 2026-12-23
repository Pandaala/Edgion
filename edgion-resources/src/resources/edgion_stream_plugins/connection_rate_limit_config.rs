//! L4 connection-rate-limit plugin config for `EdgionStreamPlugin::ConnectionRateLimit`.
//!
//! Two independently optional dimensions: `perListener` (process-level backstop;
//! a local in-process gate plus an optional Redis fleet-wide cap) and
//! `perSourceIp` (local, Redis, or both). Per-dimension `onRedisFailure`
//! defaults differ: perListener => Deny (fail-close), perSourceIp => Allow (fail-open).

use super::connection_ip_restriction_rules::default_stream_ip_source;
use crate::duration::parse_duration;
use crate::redis_rate_limit::{validate_rate_limit_units, validate_rate_limit_window};
use crate::resources::edgion_plugins::{IpSource, OnRedisFailure, PluginValidation, RateLimitAlgorithm};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

fn default_key_prefix() -> String {
    "edgion:crl:".to_string()
}
fn default_on_redis_failure_deny() -> OnRedisFailure {
    OnRedisFailure::Deny
}
fn default_on_redis_failure_allow() -> OnRedisFailure {
    OnRedisFailure::Allow
}

/// Maximum allowed L4 accept-path Redis timeout. The check runs pre-TLS on the
/// inbound accept path; a large value holds inbound fds/tasks during a Redis
/// brownout, so the configurable value is hard-capped here.
pub const MAX_REDIS_ACCEPT_TIMEOUT_MS: u64 = 1_000;

fn default_redis_timeout() -> String {
    "100ms".to_string()
}

/// Per-listener connection-rate limit: enforced by a local in-process gate, and
/// optionally also as a fleet-wide cap in Redis when `redisDistributed` is set.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PerListenerLimit {
    /// Listener bucket capacity and refill per interval. Also the optional Redis quota.
    #[schemars(range(min = 1, max = 1000000))]
    pub rate: u64,
    /// Interval GEP-2257 duration string (e.g. "1s", "500ms").
    #[schemars(pattern(crate::duration::GEP2257_PATTERN))]
    pub interval: String,
    /// Also enforce a fleet-wide cap in Redis (requires `redisRef`). Default false.
    #[serde(default)]
    pub redis_distributed: bool,
    /// Redis-failure policy for the distributed cap. Default Deny (fail-close).
    #[serde(default = "default_on_redis_failure_deny")]
    pub on_redis_failure: OnRedisFailure,
    /// Parsed interval (runtime only).
    #[serde(skip)]
    #[schemars(skip)]
    pub interval_duration: Option<Duration>,
}

/// Enforcement for each selected source IP on a listener port.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum PerSourceIpMode {
    /// Use only the distributed quota. This is the default when mode is omitted.
    #[default]
    Redis,
    /// Use only the process-local token bucket.
    Local,
    /// Require local admission before checking the distributed quota.
    LocalAndRedis,
}

impl PerSourceIpMode {
    pub fn uses_local(self) -> bool {
        matches!(self, Self::Local | Self::LocalAndRedis)
    }

    pub fn uses_redis(self) -> bool {
        matches!(self, Self::Redis | Self::LocalAndRedis)
    }
}

/// Per-source-IP connection-rate limit.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PerSourceIpLimit {
    /// Where to enforce the configured rate and interval. Defaults to Redis.
    #[serde(default)]
    pub mode: PerSourceIpMode,
    /// TCPRoute can select the trusted transport client after PROXY processing.
    #[serde(default = "default_stream_ip_source")]
    pub ip_source: IpSource,
    /// Per-IP local bucket capacity and refill per interval, or Redis quota, or both.
    #[schemars(range(min = 1, max = 1000000))]
    pub rate: u64,
    /// Interval GEP-2257 duration string (e.g. "1s", "500ms").
    #[schemars(pattern(crate::duration::GEP2257_PATTERN))]
    pub interval: String,
    /// Redis-failure policy. Default Allow. A local denial always stops admission.
    #[serde(default = "default_on_redis_failure_allow")]
    pub on_redis_failure: OnRedisFailure,
    /// Parsed interval (runtime only).
    #[serde(skip)]
    #[schemars(skip)]
    pub interval_duration: Option<Duration>,
}

/// L4 connection-rate-limit plugin configuration.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRateLimitConfig {
    /// Redis LinkSys ref ("namespace/name"). Required only when a Redis-backed
    /// dimension is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redis_ref: Option<String>,
    /// Redis rate-limit algorithm. Local limits always use token buckets.
    #[serde(default)]
    pub algorithm: RateLimitAlgorithm,
    /// Redis key prefix (must end with ':'). Default "edgion:crl:".
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,
    /// Per-listener limiter (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_listener: Option<PerListenerLimit>,
    /// Per-source-IP limiter (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_source_ip: Option<PerSourceIpLimit>,
    /// Accept-path timeout for the Redis rate-limit check (duration string,
    /// e.g. "100ms"). Default "100ms"; clamped to 1s at runtime. Kept tight
    /// because the check runs on the pre-TLS accept path — a large value holds
    /// inbound connections during a Redis brownout. See the plugin docs.
    #[serde(default = "default_redis_timeout")]
    #[schemars(pattern(crate::duration::GEP2257_PATTERN))]
    pub redis_timeout: String,
}

impl ConnectionRateLimitConfig {
    /// Both target validation and reference owner checks use this predicate.
    pub fn needs_redis(&self) -> bool {
        self.per_source_ip.as_ref().is_some_and(|s| s.mode.uses_redis())
            || self.per_listener.as_ref().is_some_and(|l| l.redis_distributed)
    }

    fn check_rate_interval(label: &str, rate: u64, interval: &str) -> Option<String> {
        if let Err(error) = validate_rate_limit_units(rate) {
            return Some(format!("{label}.rate {error}"));
        }
        match parse_duration(interval) {
            Err(e) => Some(format!("{label}.interval: {e}")),
            Ok(duration) => validate_rate_limit_window(duration)
                .err()
                .map(|error| format!("{label}.interval {error}")),
        }
    }

    fn check_redis_ref(&self) -> Option<String> {
        let Some(r) = &self.redis_ref else {
            return Some("redisRef is required when a Redis-backed dimension is enabled".to_string());
        };
        let parts: Vec<&str> = r.split('/').collect();
        let ok = parts.len() == 2
            && !parts[0].is_empty()
            && !parts[1].is_empty()
            && parts
                .iter()
                .all(|p| p.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'));
        if ok {
            None
        } else {
            Some(format!(
                "Invalid redisRef '{r}': must be 'namespace/name' (alphanumeric, '-', '_' only)"
            ))
        }
    }
}

impl PluginValidation for ConnectionRateLimitConfig {
    fn validation_error(&self) -> Option<String> {
        if self.per_listener.is_none() && self.per_source_ip.is_none() {
            return Some("At least one of 'perListener' or 'perSourceIp' must be set".to_string());
        }
        if let Some(l) = &self.per_listener {
            if let Some(e) = Self::check_rate_interval("perListener", l.rate, &l.interval) {
                return Some(e);
            }
        }
        if let Some(s) = &self.per_source_ip {
            if let Some(e) = Self::check_rate_interval("perSourceIp", s.rate, &s.interval) {
                return Some(e);
            }
        }
        if self.needs_redis() {
            if let Some(e) = self.check_redis_ref() {
                return Some(e);
            }
        }
        if self.key_prefix.is_empty() || !self.key_prefix.ends_with(':') {
            return Some("key_prefix must be non-empty and end with ':'".to_string());
        }
        match parse_duration(&self.redis_timeout) {
            Err(e) => return Some(format!("redisTimeout: {e}")),
            // A zero accept-path timeout would make every Redis check elapse
            // immediately, silently turning the dimension into its onRedisFailure
            // policy. Reject it (symmetry with the HTTP requestTimeout guard).
            Ok(d) if d.is_zero() => return Some("redisTimeout must be > 0".to_string()),
            Ok(_) => {}
        }
        None
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_stream_plugins/connection_rate_limit_config_test.rs"]
mod tests;
