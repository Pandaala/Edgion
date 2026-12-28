# IMPROVE-RESOURCES-01 — Decode controller status without cloning the JSON tree

- **ID** IMPROVE-RESOURCES-01
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-resources/src/resources/common/controller_status.rs:128-150`

## Summary

Keep the original status value available for opaque fallback while decoding a typed observation from a reference.

## Details

`ControllerStatus<T>::deserialize` constructs a JSON value and passes a deep clone to `serde_json::from_value` for both native and envelope decoding. The original is needed only when returning `Opaque`. Mixed envelopes already return directly.

## Impact

Successful typed decoding duplicates the intermediate JSON tree, including strings and nested observations. A malformed or oversized envelope can pay the same copy cost before fallback. Typed owned fields still require storage.

## Suggested fix

Try `ControllerEnvelope::<T>::deserialize(&value)` or `T::deserialize(&value)` as appropriate. Move the original value into `Opaque` on failure or excess observations. Keep mixed-shape detection, the 32-observation bound, exact unknown data and wire and schema behavior.

## Acceptance and verification

- Run `cargo test -p edgion-resources --lib controller_status` and the current-status transport and envelope tests for all existing owners.
- Compare native, valid partitioned, mixed, malformed nested, unknown, null, 32- and 33-observation inputs. Verify typed variants and round-trip preservation of opaque data. Demonstrate removal of both full-tree clones without claiming zero allocation.

## Notes

Follow `skills/04-review/status/regression-guards/deployment-partitioned-observations.md`. Keep foreign observations intact. Do not widen accepted status shapes.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
