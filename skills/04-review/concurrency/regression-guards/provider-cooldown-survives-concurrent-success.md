---
knowledge_type: regression-guards
---

# Provider cooldown survives a concurrent success

Passive ejection distinguishes a consecutive-failure window from an explicit
provider cooldown such as AI credential `Retry-After`. Writers update both
deadlines under the passive state mutex. Credential admission reads the later
deadline under that mutex; timed outbound selection can read the atomic
failure deadline independently.

A normal success from a request that was already in flight resets failure
counters and clears only the failure-ejection window. It must not cancel an
explicit cooldown installed by another request. When that explicit state
exists, normal success also leaves its generation and exclusive probe lease
unchanged. After the effective deadline, the existing single half-open probe
remains required; only its generation-valid success closes both windows.

Do not restore a single undifferentiated `open_until` or make ordinary success
clear the explicit deadline. Tests must cover both directions: concurrent
success preserves provider cooldown and an already-acquired probe, while
success still clears an ordinary failure ejection.

## Overlapping cooldowns

A late provider response can install a new cooldown while an earlier probe is
in flight. Claim the probe slot and capture its generation in the same critical
section as the deadline check. A separate atomic flag previously allowed a
caller that failed revalidation to clear a newer generation's slot. The
`HalfOpenProbe` guard settles or releases only its captured generation, even
when the caller is cancelled.

The unit test `stale_probe_cannot_release_a_newer_cooldown_lease` expires two
cooldowns in order. For each stale outcome (success, failure, or drop), it
checks that a third caller is rejected while the new probe is in flight and
that the new probe's success restores normal admission.

A separate deterministic comparison paused the old admission immediately after
its flag claim and installed a second expired cooldown and probe. On resuming,
the old code admitted a third caller and discarded the second probe's success.
With admission under one lock, the first point where the second cooldown can
intervene is after the first claim has captured its generation. The same
comparison then rejected the third caller and applied the second probe's success.

## Single-probe admission

`exactly_one_half_open_probe_is_admitted` collects every contender's admission
result before counting probes. This keeps the winning lease alive even if a
contender runs late. Holding the lease for a fixed sleep allowed a late caller
to acquire it again and made two sequential admissions look like a violation.
`dropped_probe_releases_without_verdict` separately verifies reacquisition
after the lease is dropped.

## Resolution references

- `gw-07` — 2026-08-09.
- `ai-credential-stale-half-open-probe-lease` — cross-generation probe admission.
- `outlier-half-open-probe-test-scheduling` — same-generation probe exclusivity.
