---
name: local-file-per-batch-size-rotation
description: Review LocalFile batch rotation, archive name discovery and retention boundaries.
knowledge_type: regression-guards
---

# LocalFile rotation and archive retention

## Conclusion and scope

The LocalFile worker checks size after each successful batch flush. Daily and
hourly rotation use the timer. The one-batch overshoot bound assumes successful
rotation and accurate size tracking. See [disk recovery limits](../../link-sys/intentional-design/healthy-semantics-intentional-non-flips.md)
and the [operator configuration](../../../../docs/en/ops-guide/configuration/gateway-config.md).

## Rationale and evidence

In [the writer](../../../../edgion-gateway/src/link_sys/providers/local_file/data_sender_impl.rs),
`rotate_for_size` rescans after a no-replace collision. Previously an extensionless
path generated `fallback.1.log` but discovery and retention expected a trailing
dot. All three attempts could select 1 again, including after restart (R1).
After reopening the base, `rotate_active_file` calls `cleanup_old_files`.
Previously a loose prefix and extension match could expire `access.audit.log`
or displace a real archive from the retention count (R2).

[Rotation helpers](../../../../edgion-gateway/src/link_sys/providers/local_file/rotation.rs)
share the effective stem and extension. Only archives default to `.log`.
Discovery considers occupied canonical positive u32 indices. Cleanup counts
regular files with those indices or exact calendar dates with optional two-digit
hours (00-23). All formats share one modification-time budget across strategy
changes. Zero disables cleanup.

The worker passes the archive it just created to cleanup. Modification time
remains the primary key. Equal timestamps previously left retention to
directory enumeration order, which could discard the new batch. Ties now
favor that archive, then descending numeric indices, then descending
fixed-width calendar names. This is a deterministic policy, not a record of
the creation order of older tied files.

When the maximum u32 index is occupied, a second scan sorts occupied indices
and finds the first positive gap. Directories and other non-files also reserve
indices. The usual scan still takes constant auxiliary space. If no index
is available the worker keeps the active file, and no-replace creation still
handles races. Never widen the recognized suffix range to recover from
exhaustion because that would also expand the set of files eligible for deletion.

## Alternatives and limits

A name alone cannot distinguish a foreign file with an exact archive name.
Reserve these names per directory, including the shared namespace of
`fallback` and `fallback.log`. No-replace creation protects existing paths
during rotation. It does not exempt matching archives from later retention.

## Verification and re-evaluation

The original implementation failed the restart and neighbor preservation
tests. After the follow-up fixes, all 32 tests passed with
`cargo test -p edgion-gateway --lib link_sys::providers::local_file`.
The follow-up cases cover tied timestamps, a shared mixed-strategy budget
with conflicting filename and modification order, and index reuse around
occupied names at the u32 limit. The timestamp fixtures use writable handles.
The LocalFile unit suite exercises repeated flushed batches, existing
archives, both base name forms, malformed and overlapping names, and finite
and unlimited retention for size, daily and hourly archives. Tests drive the
sink and filesystem helpers directly without waiting for a clock boundary.
Recheck both generation and recognition when changing naming, rotation
scheduling, collision handling or retention.

## Resolution references

- `link-sys-F010` (2026-05-25) moved size checks out of the timer block.
- `gw-infra2-02 follow-up R1` corrected extensionless archive discovery and retention.
- `gw-infra2-02 follow-up R2` restricted cleanup to generated archive names.
