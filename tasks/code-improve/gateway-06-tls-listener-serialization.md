# IMPROVE-GATEWAY-06 — Serialize TLS listener records directly from borrowed fields

- **ID** IMPROVE-GATEWAY-06
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-gateway/src/routes/tls/passthrough_proxy.rs:373-407`, `edgion-gateway/src/routes/tls/proxy.rs:455-491`

## Summary

Avoid building a temporary JSON object tree for each enabled listener disconnect record.

## Details

When TLS logging is enabled and a listener sender exists, the disconnect path first emits the global TLS record, builds a `serde_json::Value` with `json!` and then stringifies it for the listener. The temporary tree includes upstream attempts and diagnostic values. Passthrough is the supported trigger. The retained termination implementation has a related, distinct shape.

## Impact

A connection close materializes an intermediate tree and strings before producing the required output buffer. The cost increases with recorded attempts. Disabled and sender-free paths already bypass this work.

## Suggested fix

Share a borrowed serialization projection between the two listener paths and serialize directly into the final string. Use canonical masking once per field. Preserve explicit nulls, field order, mode-specific fields, plaintext SNI and nested address masking. Do not serialize the entire context or change global TLS/SSL logging, sink ordering or routing support.

## Acceptance and verification

- Run `cargo test -p edgion-gateway --lib tls_log_masks_only_backend_addresses` and related TLS listener tests. Extend both existing tests to compare actual output with the prior projection under Off, Replace and Wrap.
- Include missing and repeated upstream attempts, missing TLS ID, both peer identities and errors. Termination includes `tls_id` even when null. Passthrough emits its `mode` instead. Check disabled and no-sender paths.

## Notes

See `skills/04-review/tls/regression-guards/tls-log-address-redaction.md` and `skills/04-review/routing/regression-guards/tls-terminated-connection-ownership.md`. Preserve the canonical access-log owner and avoid nested masking.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
