# IMPROVE-GATEWAY-02 — Borrow Connection fields during credential injection

- **ID** IMPROVE-GATEWAY-02
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-gateway/src/plugins/http/credential_injector/plugin.rs:93-110`, `edgion-gateway/src/plugins/runtime/session_adapter.rs:378-384,1357`

## Summary

Check all Connection field lines in the live request header map before injecting a credential.

## Details

`CredentialInjector::run_request` calls `request_header_values("connection")`. The adapter validates each line with `to_str`, copies it to a String and collects a vector. The plugin splits those strings into tokens for one synchronous comparison, then drops them before changing the request.

## Impact

For a valid nonempty field list this materializes a vector and copies the text of each nonempty line. Missing Connection fields already have no payload to copy. The benefit is confined to requests that reach this plugin.

## Suggested fix

Borrow `session.request_header_map().get_all(CONNECTION)` and reuse `connection_option_tokens`. Remember a case-insensitive target match while validating all lines. Any invalid text must still win over an earlier target match. Release the borrow before request mutation. Keep the final outbound credential checks. Review the now-unused owned helper separately from unrelated bulk APIs.

## Acceptance and verification

- Cover absent, repeated, mixed-case and comma-separated fields. Include a target nomination followed by an invalid field, in both orders.
- Preserve the exact invalid-field and connection-scoped rejection reasons. Neither failure may remove a header or defer credentials.
- Run `cargo test -p edgion-gateway --lib credential_injector` and the session adapter and plugin runtime tests. Transfer existing UTF-8 cases if retiring a helper. Verify the decision has no owned header collection.

## Notes

See `skills/04-review/plugin-runtime/regression-guards/borrowed-plugin-header-access.md`. Keep values out of logs and retain existing expiry and reserved-target precedence.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
