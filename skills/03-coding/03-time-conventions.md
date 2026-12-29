# Time / timestamp / duration conventions

> Canonical rules for how Edgion represents *time* in every surface: operator-facing
> durations, monotonic elapsed measurement, persisted/K8s-facing timestamps, and
> hot-path log timestamps. Four orthogonal concerns, four required shapes — they are
> not interchangeable, and none of them "should be unified" into one.

## The map: which surface → which shape

| Concern (what the value *means*) | Shape | Helper / API | Why this shape |
|----------------------------------|-------|--------------|----------------|
| **Operator-facing duration** (timeout / interval / ttl — "a length of time") | GEP-2257 string (`30s`, `5m`, `1h30m`, `500ms`) | `parse_duration()` / `GEP2257_PATTERN` (`edgion-resources/src/duration.rs`) | Gateway API standard; no bare numbers/decimals/`d` |
| **Monotonic elapsed** ("how long has passed", including process-local retry windows) | `std::time::Duration` from a monotonic clock | `Instant::now().saturating_duration_since(prior)` | Wall-clock adjustments must not change elapsed windows; saturating subtraction also handles anomalous or reversed monotonic samples without panicking |
| **Operator- / K8s-facing timestamp** (status `lastTransitionTime`, ACME `lastRenewalTime`/`lastFailureTime`, EndpointSlice `resolved_at` — "a point in time, persisted") | RFC3339 UTC, **second** precision, `Z`-suffixed (`2026-07-21T10:00:00Z`) | `now_rfc3339()` (`edgion-common/src/time.rs`) | Matches `metav1.Time` serialization — see below |
| **Hot-path wire-/access-log timestamp** ("a point in time, on the fast path") | Unix epoch **millis** (`i64`) | `edgion_common::time::now_epoch_millis()` | Cheaper to encode / index per request; deliberately diverges from the RFC3339 shape |
| **Internal epoch math** (comparison with a token/nonce's absolute expiry) | `std::time::SystemTime` | `duration_since(UNIX_EPOCH)` — **never** a bare `.unwrap()`; use `.unwrap_or_default()` | An absolute timestamp requires a wall-clock comparison; this is not authority to use wall time for elapsed retry windows |

**Rule of thumb:** Jiff-backed RFC3339 for anything persisted / human- / K8s-facing;
`std::time::SystemTime` for absolute epoch comparisons; monotonic time for
elapsed windows. `RetryBudget` samples elapsed milliseconds once per public
operation and passes that sample to both its percentage and minimum-rate windows.
Preserve GEP-2257 millisecond precision when resolving the intervals.

## Kubernetes metadata and complete policy precedence

Kube 5.3 / k8s-openapi 0.29 represents metadata with
`k8s_openapi::jiff::Timestamp`. Keep that type through Controller precedence
indices, `PreparedPolicyPrecedence` and Gateway arbitration. The prepared carrier
preserves nanoseconds even though Kubernetes `Time` serialization rounds metadata
to seconds. Missing timestamps sort last; lexical resource identity breaks ties.
The accepted domain follows Jiff: out-of-range years fail parsing and second 60
normalizes to 59. Full-resource transport supports nonnegative four-digit
metadata years. Upstream `Time` negative-year formatting cannot be parsed back by
Jiff; this also limits FS input. Prepared precedence alone still roundtrips the
full Jiff range. Do not restore Chrono extrema through a conversion shim.

For HTTP/GRPC route precedence in epoch milliseconds, use
`edgion_common::time::kubernetes_timestamp_millis`. It floors negative fractional
milliseconds; Jiff's `as_millisecond()` truncates toward zero and changes ordering
before the epoch. Fresh status strings still use `now_rfc3339()` as above.

## Why operator/K8s timestamps are RFC3339 seconds + `Z` (Gateway-API alignment)

Gateway API status conditions are standard Kubernetes `metav1.Condition`, whose
`LastTransitionTime` field is `metav1.Time`. `metav1.Time` serializes as:

```go
t.UTC().Format(time.RFC3339)   // -> UTC, second precision, "Z" suffix
```

i.e. exactly `2026-07-21T10:00:00Z`. `now_rfc3339()` produces the byte-identical
shape, so Edgion's control-plane output looks like a native K8s object.

An unrestricted formatter may include fractional seconds and a numeric offset
(`2026-07-21T10:00:00.123456789+00:00`). That is still valid RFC3339 and passes the
OpenAPI `format: date-time` check, **but no K8s-native object ever looks like that**,
and mixing both shapes on one field breaks string-diff / dedup logic that assumes a
single form (see the sentinel-timestamp handling in
`edgion-controller/.../resource_processor/handlers/edgion_backend_traffic_policy.rs`).
Therefore every operator/K8s-facing `now()` timestamp goes through `now_rfc3339()`.

> **`Condition.last_transition_time` is typed `String`**
> (`edgion-resources/src/resources/common/mod.rs`) — nothing enforces the shape at
> the type level, which is exactly why the single-helper discipline matters.

### Reformatting an existing `metav1.Time` is not the same as stamping `now()`

Preserve the original instant in policy precedence and certificate validity.
Use `edgion_resources::timestamp::parse_rfc3339_epoch` for configured absolute
times. Use `parse_rfc3339_bound` for TimeRange comparisons so fractional leap
seconds sort before the next minute. Jiff's general parser accepts inputs outside this grammar, including
bracketed time zones. Certificate deadlines use `parse_rfc3339_system_time`
and `format_epoch_seconds` in Common to retain the full four-digit X.509 range,
including the end of year 9999 beyond Jiff's offset-safe `Timestamp` maximum.
For `SourceCount.observed_at` and test reports, `serialize_rfc3339_timestamp`
preserves the UTC suffix and 0, 3, 6 or 9 fractional digits.

Use `edgion_resources::utc_format::write_utc` for operator-supplied UTC
strftime patterns in DSL and Elasticsearch. It preserves the supported directive
set and returns errors without unwinding.

## Do / Don't

- **Do** call `edgion_common::time::now_rfc3339()` for any persisted operator/K8s
  timestamp. There is exactly one implementation; import it, don't inline.
- **Don't** use a default `Timestamp::to_string()` for those
  fields.
- **Don't** hand-roll a duration parser or pull in `humantime` (not a workspace dep);
  `RateLimitLocal` already had to be migrated back once.
- **Don't** use `.elapsed()` / `.duration_since()` for elapsed measurement — always
  `Instant::now().saturating_duration_since(prior)`.
- **Don't** convert the hot-path access-/wire-log epoch-millis timestamps to RFC3339
  "for consistency" — the divergence is intentional and performance-motivated.

## Related canon

- `skills/03-coding/02-rust-coding-rules.md` — the `Instant` / `saturating_duration_since`
  rule (monotonic elapsed) and the `unwrap` ban.
- `skills/00-design-rules.md` §I — the graded one-line index that points here.
