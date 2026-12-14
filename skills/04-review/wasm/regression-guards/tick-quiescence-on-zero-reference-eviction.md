---
name: wasm-plugin-owner-background-shutdown
description: Review Wasm owner destruction, late publication, tick cancellation, and request lease survival.
knowledge_type: regression-guards
---

# Wasm plugin destruction closes its background work

## Conclusion and scope

A WasmArtifact slot owns acquisition and registry polling. Each private guest generation owns tick work and its callout grant. Close publication and cancel work for the retired owner, including late completions after a replacement. Keep live requests pinned through cleanup. Test removal of the final plugin while an artifact is still warm, slot withdrawal while requests drain, and repeated OCI refresh with no duplicate timer.

## Historical correction

`wasm-tick-retention-exceeds-residue-deadline` (2026-09-23) established that
removing a global cache entry and relying on `ModuleEntry::drop` was insufficient:
a tick could hold the entry across roughly 80 seconds of serial callouts. The old
fix explicitly awaited tick shutdown after the 60-second eviction grace. Its
64-test Wasm run was historical verification of that manager implementation.

The plugin-owned design removes both the grace and the global eviction mechanism.
It preserves the underlying correction: owner retirement explicitly cancels work;
the tick's own strong entry reference cannot postpone the cancellation signal.
The earlier knowledge claim that OCI refresh could publish into a removed slot
was already stale before this redesign: current-at-review refresh code rechecked
slot identity after awaiting stop and held its map guard through publication.

## Verification and re-evaluation

The 2026-09-23 ownership run passed all 226 selected Gateway Wasm tests and the
generic task-scope test. Coverage includes owner destruction, rejected late publication,
disabled entries refusing tick restart, request lease survival, and cancellation
discarding poisoned VMs. Historical grace/zero-reference tests were replaced
with these ownership boundaries without compatibility APIs.
The same run passed the dynamic ownership scenario, all nine static Wasm
integration tests, and the final cache-residue gate after resource deletion.

Re-evaluate if tasks gain owner references, publication bypasses the active gate,
guest execution loses epoch bounds, or cancellation ceases to discard dirty VMs.

## Resolution references

- `wasm-tick-retention-exceeds-residue-deadline`: explicit background cancellation
  remains necessary; its former awaited global eviction implementation is historical.
- `wasm-tick-callout-grant-eviction-race`: plugin-owned runtime replacement.
