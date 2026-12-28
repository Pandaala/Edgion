# IMPROVE-GATEWAY-03 — Serialize Gateway admin resources from shared snapshots

- **ID** IMPROVE-GATEWAY-03
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-gateway/src/conf_sync/cache_client/cache.rs:121-128,193-199`, `edgion-gateway/src/api/mod.rs:138-158`

## Summary

Remove the intermediate owned resource collection from Gateway `/configclient` JSON reads.

## Details

List and named reads both use `list_client_resources`. Its synchronous `AdminRedactGuard` wraps `list_json_dyn`, which calls `list_owned`. Under a cache read lock, `(**arc).clone()` clones every resource of the requested kind. The JSON path consumes the data and discards the list version.

## Impact

Configured resources can contain large owned strings, vectors and resolved material. Their clones add transient storage and work under the read lock, even when looking up one name. This is an admin-path cost. The existing output is redacted.

## Suggested fix

Capture a vector of cloned Arc handles in a short read scope. Drop the lock before converting `item.as_ref()` to JSON, synchronously on the guarded thread. Keep the existing iteration order, serialization-error filtering, name and namespace matching and typed `list_owned` callers. Do not change lookup semantics or cache serialized secrets.

## Acceptance and verification

- Add a clone-counting test proving that JSON listing does not clone resource payloads. Check a captured generation survives replacement and the read lock is free during serialization.
- Run `cargo test -p edgion-gateway --lib api::` including `admin_serialization_redacts_private_keys` and `configclient_redacts_ai_credential_and_retains_inactive_resources`. Verify list and named GET, missing names and unchanged unguarded sync serialization.

## Notes

Follow `skills/04-review/admin-api/mandatory-design/gateway-admin-configclient-redaction.md`. The guard is thread-local. Do not move serialization into a worker or an async gap.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
