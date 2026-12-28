---
name: leader-lease-observation
description: Use when reviewing Kubernetes follower takeover timing, Lease renewal detection and clock skew.
knowledge_type: regression-guards
---

# Kubernetes follower Lease observation

## Conclusion and scope

Each Kubernetes election loop measures the lifetime of one competing Lease
record with a local monotonic clock. A new follower waits a full advertised
duration, even for an apparently old timestamp. An empty or absent holder
allows immediate competition. Self-renewal bypasses the wait.

## Rationale and evidence

Previously a follower subtracted a remote `renewTime` from local wall time.
Clock offsets could trigger premature replacement or delay failover. CAS
only detects intervening writes, so it could accept an early takeover.

In `edgion-controller/src/conf_mgr/conf_center/kubernetes/leader_election.rs`,
`LeaderElection::run` owns the observation across attempts. After GET,
`try_acquire_or_renew` and `lease_expired` compare UID and `LeaseSpec`.
Recreation or any spec change restarts the interval, including a renewal
whose timestamp moved backwards. A missing timestamp alone cannot release a
named holder. At or beyond the duration, replacement uses the latest read
resourceVersion. Metadata-only changes cannot extend the wait. A 404 clears
the observation. A transient read error cannot authorize a write.

See the [elapsed-time convention](../../../03-coding/03-time-conventions.md)
and [client-go election record comparison](https://github.com/kubernetes/client-go/blob/v0.34.0/tools/leaderelection/leaderelection.go#L428-L435).

## Alternatives and limits

This removes dependence on wall-clock offsets. Relative clock rates, scheduler
stalls, API latency and in-flight writes still matter. The
[leader deadline](leader-pod-label-tick-resync.md) and
[shutdown release](leader-lease-release-on-shutdown.md) remain separate.
The etcd backend has its own election mechanism.

## Verification and re-evaluation

`cargo test -p edgion-controller --lib conf_mgr::conf_center::kubernetes::leader_election::`
passed 25 tests. The three new follower tests failed on the old implementation.
Paused Tokio time and an in-process kube service cover old and future timestamps,
renewal, recreation, metadata-only writes, takeover CAS and vacancy.
A direct test covers timestamp extrema and the exact expiry boundary. No live
cluster was used. Revisit if the election record, release signal, polling
lifecycle or ownership of Lease spec fields changes.

## Resolution references

- `ctrl-center-06` (P3, fixed) — cross-node wall-clock comparison in follower expiry.
