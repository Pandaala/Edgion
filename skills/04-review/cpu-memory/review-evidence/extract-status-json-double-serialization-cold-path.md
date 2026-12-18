---
name: extract-status-json-double-serialization-cold-path
description: Distinguish status snapshots from whole-object serialization during Controller reconciliation.
knowledge_type: review-evidence
---

# Controller status comparisons need two different snapshots

## Conclusion and scope

The historical performance report proposed reusing one serialized value before
and after handler processing. That would miss changes from parse or update_status.
Reconciliation is control-plane work across Kubernetes, FileSystem and etcd.
No profiling result here establishes a material CPU saving.

## Rationale and evidence

Before ctrl-proc-06 the generic extractor serialized the whole object to access
status. The earlier review correctly rejected reuse of the old snapshot but its
API constraint no longer applies. The [typed status boundary](../../deserialization/regression-guards/status-seed-must-preserve-ingest-sidecars.md)
now supplies JSON for just the status subtree. In processor.rs, existing sidecar
JSON or extract_status_json captures old status before parsing. The new comparison
uses the computed persistence payload. Kubernetes also needs the raw resource to
prove ownership. That snapshot has a distinct purpose.

## Verification and re-evaluation

Keep parse_status_change_is_compared_against_persisted_status when changing the
snapshot order. Revisit optimization only with measurements and preserve semantic
comparison, including transition-time-only echoes.
